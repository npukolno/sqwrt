//! `sqwrt doctor`: whether sqwrt can work here, a line a finding, each
//! marked ✓ (fine), ! (works, but look) or ✗ (broken), with what to do.
//! It reads files and looks for programs; it starts no server and, unless
//! `--online`, asks no provider anything.
//!
//! The checks are [`CHECKS`], in the order they are told: a new check is a
//! function from [`Ctx`] to its lines, and a line in that table.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use sqwrt_core::ModelResolver;
use sqwrt_providers::{Config, Credentials, Store};
use sqwrt_tools::Sandbox;
use sqwrt_tools::platform::{self, Shell, shown};

use crate::i18n::{self, plural, t, tr, tr_static};
use crate::notices::Notices;
use crate::sandbox::Off;
use crate::settings::{Broken, Settings};

/// How long `--online` waits for a provider's model list.
const ONLINE_WAIT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Good,
    Warn,
    Bad,
}

impl Mark {
    pub fn glyph(self) -> &'static str {
        match self {
            Mark::Good => "✓",
            Mark::Warn => "!",
            Mark::Bad => "✗",
        }
    }
}

/// One finding: how it stands, what it is, and what to do about it.
#[derive(Debug, Clone)]
pub struct Line {
    pub mark: Mark,
    pub text: String,
    pub hint: Option<String>,
}

fn good(text: impl Into<String>) -> Line {
    Line { mark: Mark::Good, text: text.into(), hint: None }
}

fn warn(text: impl Into<String>, hint: impl Into<String>) -> Line {
    Line { mark: Mark::Warn, text: text.into(), hint: Some(hint.into()).filter(|h: &String| !h.is_empty()) }
}

fn bad(text: impl Into<String>, hint: impl Into<String>) -> Line {
    Line { mark: Mark::Bad, text: text.into(), hint: Some(hint.into()).filter(|h: &String| !h.is_empty()) }
}

struct Check {
    /// What it is about, in English: the left column, in the user's language.
    name: &'static str,
    run: fn(&Ctx) -> Vec<Line>,
}

/// Every check, in the order they are told.
const CHECKS: &[Check] = &[
    Check { name: "version", run: version },
    Check { name: "shell", run: shell },
    Check { name: "home folder", run: home },
    Check { name: "settings.json", run: settings },
    Check { name: "config.toml", run: config },
    Check { name: "credentials.toml", run: credentials },
    Check { name: "providers", run: providers },
    Check { name: "model", run: model },
    Check { name: "sandbox", run: sandbox },
    Check { name: "git", run: git },
    Check { name: "language servers", run: lsp },
    Check { name: "MCP", run: mcp },
    Check { name: "hooks", run: hooks },
    Check { name: "subagents", run: agents },
    Check { name: "logs", run: logs },
    Check { name: "language", run: language },
];

/// What the checks look at, read once.
pub struct Ctx {
    store: Store,
    cwd: PathBuf,
    /// `--debug` was given.
    debug: bool,
    settings: Result<Settings, Broken>,
    config: Result<Config, String>,
    creds: Result<Credentials, String>,
    sandbox: Result<Sandbox, Off>,
    notices: Notices,
    /// With `--online`, what each provider answered: how many models, or why not.
    answers: Option<BTreeMap<String, Result<usize, String>>>,
    /// Unix seconds.
    now: u64,
}

impl Ctx {
    pub fn new(store: &Store, cwd: &Path, debug: bool) -> Self {
        let home = store.dir();
        // Tests check no sandbox of this machine's: the probe would run
        // the test binary.
        let sandbox = if cfg!(test) { Err(Off::Disabled) } else { crate::sandbox::setup(home, cwd) };
        Self {
            store: store.clone(),
            cwd: cwd.to_owned(),
            debug,
            settings: crate::settings::check(home),
            config: store.load_config().map_err(|e| e.to_string()),
            creds: store.load_credentials().map_err(|e| e.to_string()),
            sandbox,
            notices: Notices::read(home, cwd),
            answers: None,
            now: crate::text::now(),
        }
    }

    /// Ask every provider with credentials for its models, all at once.
    pub async fn ask(&mut self) {
        let (Ok(config), Ok(creds)) = (&self.config, &self.creds) else {
            self.answers = Some(BTreeMap::new());
            return;
        };
        let asked = config.providers.iter().filter_map(|p| {
            let pool = sqwrt_providers::Pool::new(crate::providers::client(), p, creds).ok()?.saving_to(self.store.clone());
            Some(async move {
                let answer = match tokio::time::timeout(ONLINE_WAIT, pool.models()).await {
                    Ok(Ok(models)) => Ok(models.len()),
                    Ok(Err(e)) => {
                        // What a server said can quote what it was sent.
                        let said = crate::logs::redact(&e.to_string()).into_owned();
                        Err(format!("{}: {}", crate::providers::checked(&e, &p.base_url), crate::text::cut(&crate::text::squash(&said), 160)))
                    }
                    Err(_) => Err(t!("no answer in {}s", ONLINE_WAIT.as_secs())),
                };
                (p.id.clone(), answer)
            })
        });
        self.answers = Some(futures::future::join_all(asked).await.into_iter().collect());
    }

    fn home(&self) -> &Path {
        self.store.dir()
    }
}

/// What the checks found, by the name of the check.
pub struct Report {
    pub lines: Vec<(&'static str, Line)>,
}

impl Report {
    pub fn of(ctx: &Ctx) -> Self {
        Self { lines: CHECKS.iter().flat_map(|c| (c.run)(ctx).into_iter().map(|l| (c.name, l))).collect() }
    }

    fn count(&self, mark: Mark) -> usize {
        self.lines.iter().filter(|(_, l)| l.mark == mark).count()
    }

    /// Something is broken.
    pub fn failed(&self) -> bool {
        self.count(Mark::Bad) > 0
    }

    /// The lines as they are printed, the summary last.
    pub fn render(&self) -> String {
        let names: Vec<&str> = self.lines.iter().map(|(name, _)| tr_static(name)).collect();
        let width = names.iter().map(|n| n.chars().count()).max().unwrap_or(0);
        let mut out = String::new();
        let mut last = "";
        for (name, (_, line)) in names.iter().zip(&self.lines) {
            // A check of several lines names itself once.
            let shown = if *name == last { "" } else { name };
            last = name;
            out.push_str(&format!("{} {shown:<width$}  {}\n", line.mark.glyph(), line.text));
            if let Some(hint) = &line.hint {
                out.push_str(&format!("  {:width$}  → {hint}\n", ""));
            }
        }
        let (bad, warned) = (self.count(Mark::Bad), self.count(Mark::Warn));
        out.push('\n');
        out.push_str(&match (bad, warned) {
            (0, 0) => t!("everything is in order").to_owned(),
            (0, w) => plural(w as u64, "{} warning", "{} warnings"),
            (b, 0) => plural(b as u64, "{} problem", "{} problems"),
            (b, w) => format!("{}, {}", plural(b as u64, "{} problem", "{} problems"), plural(w as u64, "{} warning", "{} warnings")),
        });
        out.push('\n');
        out
    }
}

/// `sqwrt doctor`: the report on stdout; it fails when something is broken.
pub async fn run(store: &Store, online: bool, debug: bool) -> anyhow::Result<ExitCode> {
    let mut ctx = Ctx::new(store, &std::env::current_dir()?, debug);
    if online {
        ctx.ask().await;
    }
    let report = Report::of(&ctx);
    print!("{}", report.render());
    Ok(if report.failed() { ExitCode::FAILURE } else { ExitCode::SUCCESS })
}

fn version(_: &Ctx) -> Vec<Line> {
    vec![good(format!("sqwrt {} · {} {}", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH))]
}

fn shell(_: &Ctx) -> Vec<Line> {
    let shell = Shell::get();
    let mut path = shown(shell.program());
    if std::env::var_os(platform::SHELL_ENV).is_some_and(|v| !v.is_empty()) {
        path.push_str(&format!(" ({})", platform::SHELL_ENV));
    }
    if platform::find_program(shell.program()).is_none() {
        return vec![bad(t!("commands run in {}, which is not there", path), t!("install bash, or name a shell in SQWRT_SHELL"))];
    }
    match shell {
        Shell::PowerShell(_) => vec![warn(
            t!("commands run in PowerShell: {}", path),
            t!("auto mode cannot read PowerShell, so it asks about every command: install Git for Windows (https://gitforwindows.org) and sqwrt runs them in its bash"),
        )],
        Shell::Posix(_) => vec![good(t!("commands run in {}", path))],
    }
}

fn home(ctx: &Ctx) -> Vec<Line> {
    let dir = ctx.home();
    let mut path = shown(dir);
    if std::env::var_os("SQWRT_HOME").is_some() {
        path.push_str(" (SQWRT_HOME)");
    }
    match std::fs::metadata(dir) {
        Ok(meta) if meta.is_dir() => vec![good(path)],
        Ok(_) => vec![bad(t!("{} is not a folder", path), t!("move it away, or point SQWRT_HOME at a folder"))],
        Err(_) => vec![good(t!("{} (made when something is first saved)", path))],
    }
}

/// `file` in sqwrt's folder: that it reads, or that there is none.
fn file(ctx: &Ctx, name: &str, read: Result<(), String>, hint: &str) -> Line {
    let path = ctx.home().join(name);
    match read {
        Err(e) => bad(tr(&e), hint),
        Ok(()) if path.is_file() => good(t!("reads")),
        Ok(()) => good(t!("none yet")),
    }
}

fn settings(ctx: &Ctx) -> Vec<Line> {
    let read = ctx.settings.as_ref().map(|_| ()).map_err(|e| e.to_string());
    vec![file(ctx, "settings.json", read, t!("sqwrt does not start while its settings are broken: fix the file, or move it away to start with the defaults."))]
}

fn config(ctx: &Ctx) -> Vec<Line> {
    vec![file(ctx, "config.toml", ctx.config.as_ref().map(|_| ()).map_err(Clone::clone), "")]
}

fn credentials(ctx: &Ctx) -> Vec<Line> {
    let read = file(ctx, "credentials.toml", ctx.creds.as_ref().map(|_| ()).map_err(Clone::clone), "");
    std::iter::once(read).chain(loose(&ctx.home().join("credentials.toml"))).collect()
}

/// That others than the user can read the secrets at `path`.
#[cfg(unix)]
fn loose(path: &Path) -> Option<Line> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path).ok()?.permissions().mode() & 0o777;
    (mode & 0o077 != 0).then(|| warn(t!("others can read it (mode {})", format!("{mode:o}")), t!("chmod 600 {}", shown(path))))
}

#[cfg(not(unix))]
fn loose(_: &Path) -> Option<Line> {
    None
}

fn providers(ctx: &Ctx) -> Vec<Line> {
    let Ok(config) = &ctx.config else { return Vec::new() };
    if config.providers.is_empty() {
        return vec![bad(
            t!("none configured"),
            t!("add one: `sqwrt provider add --url URL` with a key, `sqwrt provider login NAME` with a subscription, or /providers in the TUI"),
        )];
    }
    let mut out = Vec::new();
    for p in &config.providers {
        let models = plural(p.models.len() as u64, "{} model", "{} models");
        let Ok(creds) = &ctx.creds else {
            out.push(good(format!("{} · {models}", p.id)));
            continue;
        };
        let add = if crate::signin::signs_in(&p.id) {
            t!("sign in with `sqwrt provider login {}`", p.id)
        } else {
            t!("add a key with `sqwrt provider account add {}`", p.id)
        };
        let (with, without): (Vec<&String>, Vec<&String>) = p.accounts.iter().partition(|a| creds.get(&p.id, a).is_some());
        if with.is_empty() {
            out.push(bad(t!("{}: no account with credentials", p.id), add));
            continue;
        }
        out.push(good(format!("{} · {} · {models}", p.id, plural(with.len() as u64, "{} account", "{} accounts"))));
        for label in without {
            out.push(warn(t!("{}: account `{}` has no credentials", p.id, label), t!("remove it with `sqwrt provider account remove {} {}`, or add it again", p.id, label)));
        }
        for label in with.iter().filter(|a| creds.get(&p.id, a).is_some_and(|s| s.lapsed(ctx.now))) {
            out.push(warn(t!("{}: the sign-in of `{}` has expired", p.id, label), t!("sign in again with `sqwrt provider login {} --again {}`", p.id, label)));
        }
        if p.models.is_empty() {
            out.push(warn(t!("{}: no models listed", p.id), t!("fetch them with `sqwrt provider refresh {}`", p.id)));
        }
        match ctx.answers.as_ref().and_then(|a| a.get(&p.id)) {
            Some(Ok(n)) => out.push(good(t!("{} answers: {}", p.id, plural(*n as u64, "{} model", "{} models")))),
            Some(Err(why)) => out.push(bad(format!("{}: {why}", p.id), t!("check the key, the address and the network; `sqwrt --debug provider refresh {}` logs the exchange", p.id))),
            None => {}
        }
    }
    out
}

fn model(ctx: &Ctx) -> Vec<Line> {
    let Ok(config) = &ctx.config else { return Vec::new() };
    let Some(model_ref) = &config.default_model else {
        return vec![warn(t!("no default model"), t!("set one with `sqwrt use provider/model`, or pick one with ctrl+p in the TUI"))];
    };
    // As a session would find it: chains, providers and their accounts.
    let resolver = crate::agent::StoreResolver::new(ctx.store.clone());
    if let Err(e) = resolver.resolve(model_ref) {
        return vec![bad(format!("{model_ref}: {}", tr(&e)), t!("set another with `sqwrt use provider/model`"))];
    }
    let members = config.chain(model_ref).map_or_else(|| vec![model_ref.clone()], <[String]>::to_vec);
    let mut out = vec![good(model_ref.clone())];
    for member in members {
        let Ok((p, model)) = config.resolve(&member) else { continue };
        if !p.models.is_empty() && !p.models.iter().any(|m| m.id == model) {
            out.push(warn(t!("`{}` is not in the model list of {}", model, p.id), t!("`sqwrt models {0}` lists them; `sqwrt provider refresh {0}` fetches them again", p.id)));
        }
    }
    out
}

/// The Landlock ABI, where there is one.
fn abi() -> Option<String> {
    #[cfg(target_os = "linux")]
    return crate::sandbox::landlock_abi().map(|a| a.to_string());
    #[cfg(not(target_os = "linux"))]
    None
}

fn sandbox(ctx: &Ctx) -> Vec<Line> {
    let on_in_settings = |pick: fn(&Settings) -> bool| ctx.settings.as_ref().map_or(true, pick);
    match &ctx.sandbox {
        Ok(s) => {
            let abi = abi().unwrap_or_else(|| "?".into());
            let places = plural(s.writable.len().saturating_sub(1) as u64, "{} other place", "{} other places");
            let mut out = vec![good(t!("commands run confined by Landlock ABI {}: they write only to the project and {}", abi, places))];
            match (s.network, abi.parse::<u32>().unwrap_or(0)) {
                (true, _) => out.push(good(t!("commands may connect out"))),
                (false, 4..) => out.push(good(t!("commands cannot connect out, localhost included"))),
                (false, _) => out.push(warn(t!("the network cannot be cut off on this kernel: that takes Landlock ABI 4"), t!("commands can still connect out"))),
            }
            if !on_in_settings(|s| s.sandbox.mcp.enabled) {
                out.push(warn(t!("MCP servers run unconfined: their sandbox is off in settings.json"), t!("turn it on in /sandbox in the TUI")));
            }
            out
        }
        Err(Off::Disabled) => vec![warn(t!("off in settings.json: commands run as they are"), t!("turn it on in /sandbox in the TUI"))],
        Err(Off::System) => vec![warn(
            t!("there is no sandbox on this system — the settings are kept and take effect on Linux"),
            t!("the permission modes are what stands between the model and this machine"),
        )],
        Err(Off::Unsupported(why)) => vec![warn(t!("the sandbox cannot start here: {}", tr(why)), t!("commands run unconfined; Linux 5.13 or newer with Landlock on confines them"))],
    }
}

fn git(_: &Ctx) -> Vec<Line> {
    let missing = || warn(t!("git is not installed"), t!("checkpoints (/rewind), worktrees and `sqwrt skill add` need it"));
    let Some(path) = platform::find_program("git") else { return vec![missing()] };
    let out = std::process::Command::new(&path).arg("--version").stdin(std::process::Stdio::null()).output();
    match out {
        Ok(out) if out.status.success() => vec![good(String::from_utf8_lossy(&out.stdout).trim().to_owned())],
        _ => vec![warn(t!("{} does not run", shown(&path)), t!("checkpoints (/rewind), worktrees and `sqwrt skill add` need it"))],
    }
}

fn lsp(ctx: &Ctx) -> Vec<Line> {
    use sqwrt_tools::lsp::KINDS;
    if ctx.settings.as_ref().is_ok_and(|s| !s.lsp.enabled) {
        return vec![good(t!("off in settings.json"))];
    }
    let installed: Vec<&str> = KINDS.iter().filter(|k| k.command().is_some()).map(|k| k.name).collect();
    let mut out = vec![good(if installed.is_empty() { t!("none installed").to_owned() } else { installed.join(", ") })];
    let root = crate::trust::project_root(&ctx.cwd);
    for kind in KINDS.iter().filter(|k| k.marks(root) && k.command().is_none()) {
        out.push(warn(
            t!("this project is one for {}, and it is not installed", kind.name),
            t!("install `{}`: it tells the agent of the errors in what it writes", kind.program()),
        ));
    }
    out
}

/// The notices of `part`: a file that does not read is broken, what
/// waits for trust only held.
fn noticed(ctx: &Ctx, part: &str) -> Vec<Line> {
    let list = ctx.notices.list().into_iter().filter(|n| n.part == part);
    list.map(|n| if n.broken { bad(n.text, t!("fix the file; what it configures is left out meanwhile")) } else { warn(n.text, "") }).collect()
}

fn mcp(ctx: &Ctx) -> Vec<Line> {
    let loaded = sqwrt_mcp::config::load(ctx.home(), &ctx.cwd, crate::agent::others().as_deref());
    let off = loaded.off.len();
    let mut count = plural(loaded.servers.len() as u64, "{} server", "{} servers");
    if off > 0 {
        count = t!("{} ({} off)", count, off);
    }
    let mut out = vec![good(count)];
    out.extend(noticed(ctx, "mcp"));
    out
}

fn hooks(ctx: &Ctx) -> Vec<Line> {
    let hooks = crate::hooks::HookRunner::load(ctx.home(), &ctx.cwd).hooks();
    let mut out = vec![good(plural(hooks.len() as u64, "{} hook", "{} hooks"))];
    out.extend(noticed(ctx, "hooks"));
    out
}

fn agents(ctx: &Ctx) -> Vec<Line> {
    let agents = crate::agents::Agents::load(ctx.home(), &ctx.cwd);
    let mut out = vec![good(t!("{} offered to the model", agents.offered.len()))];
    out.extend(noticed(ctx, "agents"));
    out
}

fn logs(ctx: &Ctx) -> Vec<Line> {
    let dir = shown(&crate::logs::dir(ctx.home()));
    match crate::logs::wanted(ctx.debug) {
        Some(level) => vec![good(t!("written at {} to {}", level.as_str().to_ascii_lowercase(), dir))],
        None => vec![good(t!("off; `--debug` or SQWRT_LOG=debug writes them to {}", dir))],
    }
}

fn language(ctx: &Ctx) -> Vec<Line> {
    let saved = ctx.settings.as_ref().ok().and_then(|s| s.lang);
    let (_, source) = i18n::chosen(saved);
    let from = match source {
        i18n::Source::Env => "SQWRT_LANG".to_owned(),
        i18n::Source::Settings => t!("\"lang\" in settings.json").to_owned(),
        i18n::Source::System(var, value) => format!("{var}={value}"),
        i18n::Source::Default => t!("nothing chose another").to_owned(),
    };
    let mut out = vec![good(format!("{} ({from})", i18n::get().name()))];
    if let Some(v) = std::env::var("SQWRT_LANG").ok().filter(|v| !v.is_empty() && i18n::Lang::parse(v).is_none()) {
        out.push(warn(t!("SQWRT_LANG={} is not a language sqwrt speaks", v), t!("`en` or `ru`")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Lang, scoped};

    fn home(name: &str) -> (Store, PathBuf) {
        let base = std::env::temp_dir().join(format!("sqwrt-doctor-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (home, cwd) = (base.join("home"), base.join("work"));
        std::fs::create_dir_all(&cwd).unwrap();
        (Store::at(home), cwd)
    }

    /// The lines of check `name`.
    fn of<'a>(report: &'a Report, name: &str) -> Vec<&'a Line> {
        report.lines.iter().filter(|(n, _)| *n == name).map(|(_, l)| l).collect()
    }

    #[test]
    fn every_check_has_a_name_of_its_own() {
        let mut names: Vec<&str> = CHECKS.iter().map(|c| c.name).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), CHECKS.len());
    }

    #[test]
    fn a_fresh_home_needs_a_provider() {
        let _en = scoped(Lang::En);
        let (store, cwd) = home("fresh");
        let report = Report::of(&Ctx::new(&store, &cwd, false));
        let providers = of(&report, "providers");
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].mark, Mark::Bad);
        assert!(providers[0].hint.as_deref().is_some_and(|h| h.contains("sqwrt provider add") && h.contains("sqwrt provider login")), "{:?}", providers[0]);
        let model = of(&report, "model");
        assert!(model[0].mark == Mark::Warn && model[0].hint.as_deref().is_some_and(|h| h.contains("sqwrt use")), "{model:?}");
        for name in ["settings.json", "config.toml", "credentials.toml", "home folder"] {
            assert!(of(&report, name).iter().all(|l| l.mark == Mark::Good), "{name}: {:?}", of(&report, name));
        }
        assert!(report.failed(), "no provider is a problem: sqwrt cannot answer");
        let text = report.render();
        assert!(text.contains("✗ providers ") && text.contains("→ add one"), "{text}");
        assert!(text.contains("\n1 problem"), "{text}");
        let _ = std::fs::remove_dir_all(store.dir().parent().unwrap());
    }

    #[test]
    fn broken_settings_are_a_problem_with_their_place() {
        let _en = scoped(Lang::En);
        let (store, cwd) = home("settings");
        std::fs::create_dir_all(store.dir()).unwrap();
        std::fs::write(store.dir().join("settings.json"), "{ \"sandbox\": { \"enabeld\": true } }").unwrap();
        let report = Report::of(&Ctx::new(&store, &cwd, false));
        let settings = of(&report, "settings.json");
        assert_eq!(settings[0].mark, Mark::Bad);
        assert!(settings[0].text.contains("settings.json:1:") && settings[0].text.contains("enabeld"), "{:?}", settings[0]);
        assert!(settings[0].hint.as_deref().is_some_and(|h| h.contains("fix the file")));
        assert!(report.failed());
        let _ = std::fs::remove_dir_all(store.dir().parent().unwrap());
    }

    #[test]
    fn a_provider_without_credentials_says_how_to_add_them() {
        let _en = scoped(Lang::En);
        let (store, cwd) = home("creds");
        let provider = sqwrt_providers::ProviderConfig {
            id: "far".into(),
            protocol: sqwrt_providers::Protocol::OpenAi,
            base_url: "http://127.0.0.1:9/v1".into(),
            strategy: Default::default(),
            accounts: vec!["main".into()],
            models: vec![sqwrt_providers::ModelInfo { id: "m".into(), ..Default::default() }],
        };
        let config = Config { providers: vec![provider], default_model: Some("far/m".into()), ..Default::default() };
        store.save_config(&config).unwrap();
        let report = Report::of(&Ctx::new(&store, &cwd, false));
        let providers = of(&report, "providers");
        assert!(providers[0].mark == Mark::Bad && providers[0].text == "far: no account with credentials", "{providers:?}");
        assert_eq!(providers[0].hint.as_deref(), Some("add a key with `sqwrt provider account add far`"));
        // The default model is there, but no session could use it.
        let model = of(&report, "model");
        assert!(model[0].mark == Mark::Bad && model[0].text.contains("has no accounts with credentials"), "{model:?}");
        assert!(report.failed());

        // With a key, all is well offline; nothing asked the server.
        let mut creds = Credentials::default();
        creds.set("far", "main", sqwrt_providers::Secret::ApiKey { key: "sk-test-0123456789abcdef".into() });
        store.save_credentials(&creds).unwrap();
        let report = Report::of(&Ctx::new(&store, &cwd, false));
        assert!(of(&report, "providers").iter().all(|l| l.mark == Mark::Good), "{:?}", of(&report, "providers"));
        assert!(of(&report, "model").iter().all(|l| l.mark == Mark::Good), "{:?}", of(&report, "model"));
        assert!(!report.render().contains("sk-test"), "keys are never shown");
        let _ = std::fs::remove_dir_all(store.dir().parent().unwrap());
    }

    #[test]
    fn in_russian() {
        let _ru = scoped(Lang::Ru);
        let (store, cwd) = home("ru");
        let report = Report::of(&Ctx::new(&store, &cwd, false));
        let text = report.render();
        for said in ["✗ провайдеры", "не настроены", "→ добавьте", "1 проблема"] {
            assert!(text.contains(said), "{said:?} in\n{text}");
        }
        let _ = std::fs::remove_dir_all(store.dir().parent().unwrap());
    }
}
