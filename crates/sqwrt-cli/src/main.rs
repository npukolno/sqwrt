mod acp;
mod agent;
mod agents;
mod checkpoints;
mod context;
mod front;
mod hooks;
mod i18n;
mod market;
mod permissions;
mod providers;
mod running;
mod run;
mod sandbox;
mod sessions;
mod settings;
mod signin;
mod skills;
mod text;
mod trail;
mod trust;
mod tui;

use std::io::IsTerminal;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use sqwrt_providers::{Protocol, Store, Strategy};

/// sqwrt — a coding agent that spreads like slime mold.
#[derive(Parser)]
#[command(name = "sqwrt", version, about, args_conflicts_with_subcommands = true)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// Run this prompt and exit (plain output). Without it, open the TUI.
    prompt: Option<String>,

    /// Model as `provider/model`. Defaults to the one set with `sqwrt use`.
    #[arg(short, long, global = true)]
    model: Option<String>,

    /// Bypass permissions: every tool call runs without asking. Also makes
    /// the bypass mode reachable with shift+tab in the TUI.
    #[arg(long, global = true)]
    yolo: bool,

    /// Fail unless the agent can look at the desktop and use the pointer
    /// and keyboard. It can whenever sqwrt runs under Hyprland; looking and
    /// acting ask like other tools, and `sqwrt stop` interrupts it from
    /// anywhere.
    #[arg(long, global = true)]
    computer: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Manage providers and their account pools.
    #[command(subcommand)]
    Provider(ProviderCmd),
    /// List models, optionally for one provider.
    Models { provider: Option<String> },
    /// Set the default model (`provider/model`).
    Use { model: String },
    /// Chains of models: the first answers, the next when it cannot.
    #[command(subcommand)]
    Combo(ComboCmd),
    /// Interrupt every running sqwrt, as esc does. Bind it to a key in the
    /// compositor to stop an agent that has the pointer and keyboard.
    Stop,
    /// Find skills others have written and install them.
    #[command(subcommand)]
    Skill(SkillCmd),
    /// Find MCP servers in the registry and add them.
    #[command(subcommand)]
    Mcp(McpCmd),
    /// Be the agent of an editor that speaks the Agent Client Protocol
    /// (Zed and others), on stdin and stdout.
    Acp,
}

#[derive(Subcommand)]
enum SkillCmd {
    /// Search skills.sh.
    Find {
        #[arg(required = true)]
        query: Vec<String>,
    },
    /// Install skills from a git repository or a folder.
    Add {
        /// `owner/repo` on GitHub, a git URL, or a folder.
        source: String,
        /// The skills to take; needed when the source has several.
        names: Vec<String>,
        /// Take every skill the source has.
        #[arg(long)]
        all: bool,
        /// A branch, tag or commit instead of the default branch.
        #[arg(long = "ref")]
        reference: Option<String>,
        /// Into the project's `.sqwrt/skills` instead of your own.
        #[arg(long)]
        project: bool,
        /// Do not ask.
        #[arg(short, long)]
        yes: bool,
    },
    /// The skills in use here and where each came from.
    List,
    /// Fetch installed skills again and take what changed.
    Update {
        /// Only these.
        names: Vec<String>,
        /// Do not ask.
        #[arg(short, long)]
        yes: bool,
    },
    /// Remove a skill that `add` installed.
    Remove {
        name: String,
        /// From the project's `.sqwrt/skills`.
        #[arg(long)]
        project: bool,
    },
}

#[derive(Subcommand)]
enum McpCmd {
    /// Search the registry by name.
    Find {
        #[arg(required = true)]
        query: Vec<String>,
    },
    /// Add a server from the registry to `mcp.json`.
    Add {
        /// Its name in the registry, as `find` prints it.
        name: String,
        /// What to call it here; the last part of its name otherwise.
        #[arg(long = "as")]
        alias: Option<String>,
        /// Into the project's `.mcp.json` instead of your own.
        #[arg(long)]
        project: bool,
        /// The server its makers run, not the package run here.
        #[arg(long)]
        remote: bool,
        /// Do not ask.
        #[arg(short, long)]
        yes: bool,
        /// More arguments for the server, after `--`.
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// The servers configured here.
    List,
    /// Remove a server from `mcp.json`.
    Remove {
        name: String,
        /// From the project's `.mcp.json`.
        #[arg(long)]
        project: bool,
    },
}

#[derive(Subcommand)]
enum ComboCmd {
    /// Make or replace a chain; it is then used as `combo/NAME`.
    Set {
        name: String,
        /// The models, in the order they are tried, as `provider/model`.
        #[arg(required = true)]
        models: Vec<String>,
    },
    /// Remove a chain.
    Remove { name: String },
    /// List the chains.
    List,
}

#[derive(Subcommand)]
enum ProviderCmd {
    /// Add a provider: give it a URL and a key, sqwrt figures out the rest.
    Add {
        /// Base URL, e.g. https://openrouter.ai/api or http://localhost:11434
        #[arg(long)]
        url: Option<String>,
        /// API key. Prompted for (hidden) when omitted; empty for local servers.
        #[arg(long)]
        key: Option<String>,
        /// Provider id used in `provider/model`. Derived from the URL when omitted.
        #[arg(long)]
        name: Option<String>,
        /// Skip auto-detection.
        #[arg(long)]
        protocol: Option<Protocol>,
    },
    /// Sign in with a subscription account: `chatgpt` (Sign in with ChatGPT),
    /// `antigravity` (Google, through the Gemini CLI client), `kiro` (the way
    /// kiro-cli signs in), or `claude`, `copilot`, `kimi`, `grok`, `xai-plan`,
    /// `cline`, `kilo`, `megabrain`, `muse`, `codebuddy`, `codebuddy-cn` (the
    /// way each vendor's own CLI signs in), or `devin` (a Devin account,
    /// answered by the Devin CLI's agent over ACP). Run again to add more
    /// accounts; they rotate when one hits its limit.
    Login {
        provider: String,
        /// Sign this existing account in again instead of adding one.
        #[arg(long)]
        again: Option<String>,
        /// Accept the provider's ban-risk notice without asking.
        #[arg(short, long)]
        yes: bool,
    },
    /// Sign a subscription account out and forget it.
    Logout { provider: String, label: String },
    /// List providers, their accounts and model counts.
    List,
    /// Remove a provider and its credentials.
    Remove { id: String },
    /// Re-fetch model lists (all providers when no id is given).
    Refresh { id: Option<String> },
    /// Set how the account pool picks accounts.
    Strategy {
        id: String,
        #[arg(value_parser = parse_strategy)]
        strategy: Strategy,
    },
    /// Manage accounts in a provider's pool.
    #[command(subcommand)]
    Account(AccountCmd),
}

#[derive(Subcommand)]
enum AccountCmd {
    /// Add another account (API key) to a provider's pool.
    Add {
        provider: String,
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        key: Option<String>,
    },
    /// Remove an account from a provider's pool.
    Remove { provider: String, label: String },
    /// Make an account the one tried first (the active one for sign-ins).
    Use { provider: String, label: String },
}

fn parse_strategy(s: &str) -> Result<Strategy, String> {
    match s {
        "fill-first" | "fill_first" => Ok(Strategy::FillFirst),
        "round-robin" | "round_robin" => Ok(Strategy::RoundRobin),
        _ => Err("expected fill-first or round-robin".into()),
    }
}

fn main() -> ExitCode {
    // The sandbox helper confines itself before any thread exists, so it
    // comes before the runtime.
    if std::env::args_os().nth(1).is_some_and(|a| a == sandbox::ARG) {
        sandbox::enter(std::env::args_os().skip(2).collect());
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(e) => return failed(&e.into()),
    };
    let result = runtime.block_on(cli());
    // Dropping the sessions stops the commands they run. A read of the
    // terminal that will never return is not waited for.
    runtime.shutdown_timeout(std::time::Duration::from_secs(2));
    result.unwrap_or_else(|e| failed(&e))
}

/// An error and what caused it, in the user's language.
fn failed(e: &anyhow::Error) -> ExitCode {
    eprintln!("{} {}", i18n::t!("Error:"), i18n::tr(&e.to_string()));
    for cause in e.chain().skip(1) {
        eprintln!("  {} {}", i18n::t!("caused by:"), i18n::tr(&cause.to_string()));
    }
    ExitCode::FAILURE
}

/// Resolves when sqwrt is asked to end from outside: SIGTERM, or SIGHUP when
/// its terminal goes away. Commands run in process groups of their own, so
/// neither signal reaches them; leaving through the door lets the sessions
/// stop them.
pub(crate) async fn asked_to_stop() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let (Ok(mut term), Ok(mut hup)) = (signal(SignalKind::terminate()), signal(SignalKind::hangup())) {
            tokio::select! {
                _ = term.recv() => {}
                _ = hup.recv() => {}
            }
            return;
        }
    }
    std::future::pending::<()>().await
}

async fn cli() -> anyhow::Result<ExitCode> {
    let store = Store::open()?;
    // The language comes before the arguments, for `--help`; a settings
    // file that does not parse stops everything else.
    let settings = settings::check(store.dir());
    i18n::init(settings.as_ref().ok().and_then(|s| s.lang));
    let cli = Cli::parse();
    if let Err(e) = settings {
        eprintln!("sqwrt: {}", i18n::tr(&e.to_string()));
        eprintln!("{}", i18n::t!("sqwrt does not start while its settings are broken: fix the file, or move it away to start with the defaults."));
        return Ok(ExitCode::from(2));
    }
    // The desktop tools come wherever sqwrt knows how to operate the desktop.
    match sqwrt_desktop::detect() {
        Ok(desktop) => agent::enable_desktop(desktop),
        Err(e) if cli.computer => anyhow::bail!("--computer: {e}"),
        Err(_) => {}
    }

    let done: anyhow::Result<()> = match cli.command {
        None if cli.prompt.is_none() && std::io::stdout().is_terminal() && std::io::stdin().is_terminal() => {
            let _running = running::mark(&store);
            tui::run(store, cli.model, cli.yolo).await
        }
        None => {
            let _running = running::mark(&store);
            // A turn that did not finish fails the command, for scripts.
            let finished = tokio::select! {
                result = run::run(&store, cli.model, cli.prompt, cli.yolo) => result?,
                () = asked_to_stop() => anyhow::bail!("stopped by a signal"),
            };
            return Ok(if finished { ExitCode::SUCCESS } else { ExitCode::FAILURE });
        }
        Some(Command::Models { provider }) => providers::models(&store, provider.as_deref()),
        Some(Command::Use { model }) => providers::use_model(&store, &model),
        Some(Command::Combo(ComboCmd::Set { name, models })) => providers::combo_set(&store, &name, models),
        Some(Command::Combo(ComboCmd::Remove { name })) => providers::combo_remove(&store, &name),
        Some(Command::Combo(ComboCmd::List)) => providers::combo_list(&store),
        Some(Command::Stop) => running::stop(&store),
        Some(Command::Acp) => {
            let _running = running::mark(&store);
            acp::run(store, cli.model, cli.yolo).await
        }
        Some(Command::Skill(cmd)) => match cmd {
            SkillCmd::Find { query } => market::skills::find(&query.join(" ")).await,
            SkillCmd::Add { source, names, all, reference, project, yes } => {
                market::skills::add(&store, &source, &names, all, project, reference.as_deref(), yes)
            }
            SkillCmd::List => market::skills::list(&store),
            SkillCmd::Update { names, yes } => market::skills::update(&store, &names, yes),
            SkillCmd::Remove { name, project } => market::skills::remove(&store, &name, project),
        },
        Some(Command::Mcp(cmd)) => match cmd {
            McpCmd::Find { query } => market::servers::find(&query.join(" ")).await,
            McpCmd::Add { name, alias, project, remote, yes, args } => {
                market::servers::add(&store, &name, alias, project, remote, yes, &args).await
            }
            McpCmd::List => market::servers::list(&store),
            McpCmd::Remove { name, project } => market::servers::remove(&store, &name, project),
        },
        Some(Command::Provider(cmd)) => match cmd {
            ProviderCmd::Add { url, key, name, protocol } => providers::add(&store, url, key, name, protocol).await,
            ProviderCmd::Login { provider, again, yes } => {
                if !signin::signs_in(&provider) {
                    anyhow::bail!(
                        "no sign-in for `{provider}` (available: {}). Add other providers with `sqwrt provider add`",
                        signin::sign_ins().join(", ")
                    );
                }
                signin::login_command(&store, &provider, again, yes).await
            }
            ProviderCmd::Logout { provider, label } => {
                if !signin::signs_in(&provider) {
                    anyhow::bail!("`{provider}` has no sign-in; remove keys with `sqwrt provider account remove`");
                }
                let revoked = signin::sign_out(&store, &provider, &label).await?;
                eprintln!(
                    "signed out {label}{}",
                    if revoked { "" } else { " here; the vendor did not confirm, disconnect sqwrt in the account's settings to be sure" }
                );
                Ok(())
            }
            ProviderCmd::List => providers::list(&store),
            ProviderCmd::Remove { id } => providers::remove(&store, &id),
            ProviderCmd::Refresh { id } => providers::refresh(&store, id.as_deref()).await,
            ProviderCmd::Strategy { id, strategy } => providers::set_strategy(&store, &id, strategy),
            ProviderCmd::Account(AccountCmd::Add { provider, label, key }) => {
                providers::account_add(&store, &provider, label, key).await
            }
            ProviderCmd::Account(AccountCmd::Remove { provider, label }) => {
                providers::account_remove(&store, &provider, &label)
            }
            ProviderCmd::Account(AccountCmd::Use { provider, label }) => {
                providers::account_use(&store, &provider, &label)?;
                eprintln!("`{provider}` now uses {label} first");
                Ok(())
            }
        },
    };
    done.map(|()| ExitCode::SUCCESS)
}
