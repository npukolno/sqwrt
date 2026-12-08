//! The user's settings: `$SQWRT_HOME/settings.json`, and only the user's,
//! so a repository can neither loosen its own sandbox nor allow its own
//! commands.
//!
//! ```json
//! { "lang": "ru",
//!   "sandbox": { "enabled": true, "network": true, "writable": ["~/notes"],
//!                "mcp": { "enabled": true, "hidden": ["~/keys"], "unconfined": ["browser"] } },
//!   "lsp": { "enabled": true },
//!   "permissions": { "allow": ["bash(npm test *)"], "ask": [], "deny": ["bash(git push *)"],
//!                    "projects": { "/home/me/app": { "allow": ["edit(src/**)"] } } },
//!   "hooks": { … } }
//! ```
//!
//! A file that does not parse, or names a setting sqwrt does not know,
//! stops sqwrt at the start: silently dropping a typo in `"sandbox"` would
//! run commands under looser rules than the user wrote. sqwrt never writes
//! over such a file either.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Deserialize;
use serde_json::{Map, Value};

use sqwrt_core::List;

use crate::i18n::Lang;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    #[serde(rename = "$schema")]
    pub schema: Option<String>,
    /// The language sqwrt speaks to the user (`/lang`).
    pub lang: Option<Lang>,
    pub sandbox: Sandbox,
    pub lsp: Lsp,
    pub permissions: Permissions,
    /// Read by `hooks.rs`, which has its own types for them.
    pub hooks: Value,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Sandbox {
    pub enabled: bool,
    pub network: bool,
    pub writable: Vec<String>,
    pub mcp: Servers,
}

impl Default for Sandbox {
    fn default() -> Self {
        Self { enabled: true, network: true, writable: Vec::new(), mcp: Servers::default() }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Servers {
    pub enabled: bool,
    /// More to keep from them, besides the sandbox's secrets and sqwrt's own folder.
    pub hidden: Vec<String>,
    /// Servers, by name, that run as they always did.
    pub unconfined: Vec<String>,
}

impl Default for Servers {
    fn default() -> Self {
        Self { enabled: true, hidden: Vec::new(), unconfined: Vec::new() }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Lsp {
    pub enabled: bool,
}

impl Default for Lsp {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// Rules for every project, and for some projects only (by root folder).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Permissions {
    pub allow: Vec<String>,
    pub ask: Vec<String>,
    pub deny: Vec<String>,
    pub projects: BTreeMap<String, Rules>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Rules {
    pub allow: Vec<String>,
    pub ask: Vec<String>,
    pub deny: Vec<String>,
}

/// Why the file cannot be used: where, and what is wrong there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Broken {
    pub path: PathBuf,
    /// 1-based; 0 when the problem is not at a place in the file.
    pub line: usize,
    pub column: usize,
    pub message: String,
}

impl std::fmt::Display for Broken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let path = sqwrt_tools::platform::shown(&self.path);
        match self.line {
            0 => write!(f, "{path}: {}", self.message),
            line => write!(f, "{path}:{line}:{}: {}", self.column, self.message),
        }
    }
}

impl std::error::Error for Broken {}

pub fn path(home: &Path) -> PathBuf {
    home.join("settings.json")
}

/// The last version of each file that parsed: a file broken while sqwrt
/// runs keeps the rules it started with rather than falling back to the
/// defaults.
static GOOD: Mutex<Option<HashMap<PathBuf, Settings>>> = Mutex::new(None);

/// The settings, or why the file cannot be used. No file is the defaults.
pub fn load(home: &Path) -> Result<Settings, Broken> {
    let path = path(home);
    let parsed = parse(&path);
    let mut good = GOOD.lock().unwrap();
    let good = good.get_or_insert_with(HashMap::new);
    match parsed {
        Ok(settings) => {
            good.insert(path, settings.clone());
            Ok(settings)
        }
        Err(e) => good.get(&path).cloned().ok_or(e),
    }
}

/// The file as it is now, or why it cannot be used: no earlier version
/// stands in. What a screen that changes it shows.
pub fn read(home: &Path) -> Result<Settings, Broken> {
    parse(&path(home))
}

/// Checked once at the start: sqwrt does not run on a file it cannot read.
pub fn check(home: &Path) -> Result<Settings, Broken> {
    let settings = parse(&path(home))?;
    GOOD.lock().unwrap().get_or_insert_with(HashMap::new).insert(path(home), settings.clone());
    Ok(settings)
}

fn parse(path: &Path) -> Result<Settings, Broken> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Settings::default()),
        Err(e) => return Err(Broken { path: path.to_owned(), line: 0, column: 0, message: e.to_string() }),
    };
    if text.trim().is_empty() {
        return Ok(Settings::default());
    }
    let settings = serde_json::from_str::<Settings>(&text).map_err(|e| Broken {
        path: path.to_owned(),
        line: e.line(),
        column: e.column(),
        message: message(&e),
    })?;
    valid(&settings).map_err(|message| Broken { path: path.to_owned(), line: 0, column: 0, message })?;
    Ok(settings)
}

/// Every permission rule reads: a rule sqwrt would skip could leave a
/// call allowed that the user meant to deny.
fn valid(settings: &Settings) -> Result<(), String> {
    let p = &settings.permissions;
    let places = std::iter::once(("permissions".to_owned(), (&p.allow, &p.ask, &p.deny)))
        .chain(p.projects.iter().map(|(root, r)| (format!("permissions.projects[{root:?}]"), (&r.allow, &r.ask, &r.deny))));
    for (place, (allow, ask, deny)) in places {
        for (list, rules) in [(List::Allow, allow), (List::Ask, ask), (List::Deny, deny)] {
            for rule in rules {
                sqwrt_core::Rule::parse(rule).map_err(|e| format!("{place}.{}: {e}", list.name()))?;
            }
        }
    }
    Ok(())
}

/// The rules that hold in the project at `root` (see
/// `crate::trust::project_root`): the lists for every project, then its own.
pub fn rules(settings: &Settings, root: &Path) -> Result<sqwrt_core::Rules, String> {
    let p = &settings.permissions;
    let own = p.projects.get(&project_key(root));
    let join = |all: &[String], one: Option<&Vec<String>>| all.iter().chain(one.into_iter().flatten()).cloned().collect::<Vec<_>>();
    sqwrt_core::Rules::parse(
        &join(&p.allow, own.map(|r| &r.allow)),
        &join(&p.ask, own.map(|r| &r.ask)),
        &join(&p.deny, own.map(|r| &r.deny)),
    )
}

/// How a project's root is written under `permissions.projects`.
pub fn project_key(root: &Path) -> String {
    sqwrt_tools::platform::shown(root)
}

/// Add `rules` to a list, for every project or for the one at `project`
/// (its root); those it has already stay once.
pub fn add_rules(home: &Path, project: Option<&Path>, list: List, rules: &[String]) -> anyhow::Result<()> {
    for rule in rules {
        sqwrt_core::Rule::parse(rule).map_err(anyhow::Error::msg)?;
    }
    update(home, |root| {
        let listed = list_at(root, project, list);
        for rule in rules {
            if !listed.iter().any(|r| r.as_str() == Some(rule)) {
                listed.push(rule.as_str().into());
            }
        }
    })
}

/// Take `rule` out of a list; whether it was there.
pub fn remove_rule(home: &Path, project: Option<&Path>, list: List, rule: &str) -> anyhow::Result<bool> {
    let mut found = false;
    update(home, |root| {
        let listed = list_at(root, project, list);
        let before = listed.len();
        listed.retain(|r| r.as_str() != Some(rule));
        found = listed.len() != before;
    })?;
    Ok(found)
}

/// Move `rule` from one list to another, the project's (by its root) or
/// every project's, in one change: it is never in neither.
pub fn move_rule(home: &Path, rule: &str, from: (Option<&Path>, List), to: (Option<&Path>, List)) -> anyhow::Result<()> {
    update(home, |root| {
        list_at(root, from.0, from.1).retain(|r| r.as_str() != Some(rule));
        let listed = list_at(root, to.0, to.1);
        if !listed.iter().any(|r| r.as_str() == Some(rule)) {
            listed.push(rule.into());
        }
    })
}

/// Add `value` to the array at `keys`, such as `["sandbox", "writable"]`,
/// unless it is there.
pub fn add_to(home: &Path, keys: &[&str], value: &str) -> anyhow::Result<()> {
    update(home, |root| {
        let listed = array_at(root, keys);
        if !listed.iter().any(|v| v.as_str() == Some(value)) {
            listed.push(value.into());
        }
    })
}

/// Take `value` out of the array at `keys`; whether it was there.
pub fn remove_from(home: &Path, keys: &[&str], value: &str) -> anyhow::Result<bool> {
    let mut found = false;
    update(home, |root| {
        let listed = array_at(root, keys);
        let before = listed.len();
        listed.retain(|v| v.as_str() != Some(value));
        found = listed.len() != before;
    })?;
    Ok(found)
}

/// Set the switch at `keys`, such as `["sandbox", "network"]`.
pub fn set(home: &Path, keys: &[&str], on: bool) -> anyhow::Result<()> {
    let (last, at) = keys.split_last().expect("a setting has a name");
    update(home, |root| {
        object(root, at).insert(last.to_string(), on.into());
    })
}

/// The array at `keys` under `root`, made when it is not there.
fn array_at<'a>(root: &'a mut Map<String, Value>, keys: &[&str]) -> &'a mut Vec<Value> {
    let (last, at) = keys.split_last().expect("an array has a name");
    let slot = object(root, at).entry(last.to_string()).or_insert_with(|| Value::Array(Vec::new()));
    if !slot.is_array() {
        *slot = Value::Array(Vec::new());
    }
    slot.as_array_mut().expect("made an array above")
}

/// The array of a list's rules in the file, made when it is not there.
fn list_at<'a>(root: &'a mut Map<String, Value>, project: Option<&Path>, list: List) -> &'a mut Vec<Value> {
    let key = project.map(project_key);
    let place = match &key {
        Some(key) => object(root, &["permissions", "projects", key]),
        None => object(root, &["permissions"]),
    };
    let slot = place.entry(list.name()).or_insert_with(|| Value::Array(Vec::new()));
    if !slot.is_array() {
        *slot = Value::Array(Vec::new());
    }
    slot.as_array_mut().expect("made an array above")
}

/// serde's message without the " at line 3 column 5" it ends with: the
/// place is shown before it.
fn message(e: &serde_json::Error) -> String {
    let text = e.to_string();
    match text.rfind(" at line ") {
        Some(at) => text[..at].to_owned(),
        None => text,
    }
}

/// Change the file: `change` gets its top-level object. The rest of the
/// file stays as it was (keys come out sorted). Refuses a file that does
/// not parse now, and a change that would leave it so.
pub fn update(home: &Path, change: impl FnOnce(&mut Map<String, Value>)) -> anyhow::Result<()> {
    let path = path(home);
    parse(&path)?;
    let mut root = match std::fs::read_to_string(&path) {
        Ok(text) if !text.trim().is_empty() => match serde_json::from_str::<Value>(&text)? {
            Value::Object(map) => map,
            _ => anyhow::bail!("{}: not a JSON object", sqwrt_tools::platform::shown(&path)),
        },
        _ => Map::new(),
    };
    change(&mut root);
    let text = serde_json::to_string_pretty(&Value::Object(root))? + "\n";
    let broken = |why: String| Broken { path: path.clone(), line: 0, column: 0, message: format!("the change would break it: {why}") };
    let settings: Settings = serde_json::from_str(&text).map_err(|e| broken(message(&e)))?;
    valid(&settings).map_err(broken)?;
    std::fs::create_dir_all(home)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)?;
    GOOD.lock().unwrap().get_or_insert_with(HashMap::new).insert(path, settings);
    Ok(())
}

/// The object at `keys` under `root`, made when it is not there (or is
/// not an object).
pub fn object<'a>(root: &'a mut Map<String, Value>, keys: &[&str]) -> &'a mut Map<String, Value> {
    let mut at = root;
    for key in keys {
        let slot = at.entry(key.to_string()).or_insert_with(|| Value::Object(Map::new()));
        if !slot.is_object() {
            *slot = Value::Object(Map::new());
        }
        at = slot.as_object_mut().expect("made an object above");
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(name: &str) -> PathBuf {
        let home = std::env::temp_dir().join(format!("sqwrt-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        home
    }

    #[test]
    fn no_file_and_an_empty_file_are_the_defaults() {
        let home = home("none");
        assert!(load(&home).unwrap().sandbox.enabled);
        std::fs::write(path(&home), "  \n").unwrap();
        assert!(load(&home).unwrap().sandbox.network);
    }

    #[test]
    fn a_typo_is_refused_with_its_place() {
        let home = home("typo");
        std::fs::write(path(&home), "{\n  \"sandbox\": {\n    \"netwrk\": false\n  }\n}\n").unwrap();
        let e = check(&home).unwrap_err();
        assert_eq!((e.line, e.column), (3, 12), "{e}");
        assert!(e.message.starts_with("unknown field `netwrk`"), "{}", e.message);
        assert!(e.to_string().ends_with(&format!("settings.json:3:12: {}", e.message)), "{e}");

        std::fs::write(path(&home), "{ \"sandbx\": {} }").unwrap();
        assert!(check(&home).unwrap_err().message.starts_with("unknown field `sandbx`"));
        std::fs::write(path(&home), "{ \"sandbox\": { \"network\": false, } }").unwrap();
        assert!(check(&home).is_err(), "a trailing comma is not JSON");
        std::fs::write(path(&home), "{ \"lang\": \"klingon\" }").unwrap();
        assert!(check(&home).is_err());
    }

    #[test]
    fn a_file_broken_while_running_keeps_what_it_said_before() {
        let home = home("later");
        std::fs::write(path(&home), r#"{ "sandbox": { "network": false } }"#).unwrap();
        assert!(!check(&home).unwrap().sandbox.network);
        std::fs::write(path(&home), r#"{ "sandbox": { "network": false "#).unwrap();
        assert!(!load(&home).unwrap().sandbox.network, "not the looser default");
        assert!(check(&home).is_err());
    }

    #[test]
    fn a_bad_rule_is_refused_by_name() {
        let home = home("rule");
        std::fs::write(path(&home), r#"{ "permissions": { "allow": ["bash(npm test *)"], "deny": ["bash(git push"] } }"#).unwrap();
        let e = check(&home).unwrap_err();
        assert_eq!((e.line, e.message.as_str()), (0, "permissions.deny: `bash(git push`: the pattern must end with `)`"));
        std::fs::write(path(&home), r#"{ "permissions": { "projects": { "/w": { "ask": ["grep(x)"] } } } }"#).unwrap();
        assert!(check(&home).unwrap_err().message.starts_with("permissions.projects[\"/w\"].ask: `grep(x)`"));
    }

    #[test]
    fn a_project_gets_the_rules_for_all_and_its_own() {
        let home = home("effective");
        let (app, other) = (Path::new("/work/app"), Path::new("/work/other"));
        add_rules(&home, None, List::Deny, &["bash(rm *)".into()]).unwrap();
        add_rules(&home, Some(app), List::Allow, &["bash(npm test *)".into(), "edit(src/**)".into()]).unwrap();
        add_rules(&home, Some(app), List::Allow, &["bash(npm test *)".into()]).unwrap();
        add_rules(&home, None, List::Allow, &["web_fetch(domain:docs.rs)".into()]).unwrap();
        let settings = load(&home).unwrap();
        let texts = |root: &Path, list: List| -> Vec<String> {
            rules(&settings, root).unwrap().list(list).iter().map(|r| r.text().to_owned()).collect()
        };
        assert_eq!(texts(app, List::Allow), ["web_fetch(domain:docs.rs)", "bash(npm test *)", "edit(src/**)"], "once each");
        assert_eq!(texts(other, List::Allow), ["web_fetch(domain:docs.rs)"]);
        assert_eq!((texts(app, List::Deny), texts(other, List::Ask)), (vec!["bash(rm *)".to_owned()], vec![]));

        assert!(add_rules(&home, None, List::Ask, &["bash(".into()]).unwrap_err().to_string().contains("`bash(`"));
        assert!(remove_rule(&home, Some(app), List::Allow, "edit(src/**)").unwrap());
        assert!(!remove_rule(&home, Some(app), List::Allow, "edit(src/**)").unwrap(), "gone already");
        assert!(!remove_rule(&home, None, List::Allow, "bash(npm test *)").unwrap(), "it is the project's");
        assert_eq!(texts_after(&home, app), ["web_fetch(domain:docs.rs)", "bash(npm test *)"]);
        // Writing a bad rule by hand into the file is refused by the next change too.
        std::fs::write(path(&home), r#"{ "permissions": { "allow": ["bash("] } }"#).unwrap();
        assert!(add_rules(&home, None, List::Allow, &["bash".into()]).is_err());
    }

    #[test]
    fn rules_move_between_lists_and_places_and_switches_and_lists_change() {
        let home = home("move");
        let app = Path::new("/work/app");
        add_rules(&home, Some(app), List::Allow, &["bash(make *)".into()]).unwrap();
        move_rule(&home, "bash(make *)", (Some(app), List::Allow), (Some(app), List::Ask)).unwrap();
        move_rule(&home, "bash(make *)", (Some(app), List::Ask), (None, List::Ask)).unwrap();
        let p = load(&home).unwrap().permissions;
        assert_eq!((p.ask, p.projects["/work/app"].allow.len(), p.projects["/work/app"].ask.len()), (vec!["bash(make *)".to_owned()], 0, 0));

        set(&home, &["sandbox", "network"], false).unwrap();
        set(&home, &["lsp", "enabled"], false).unwrap();
        add_to(&home, &["sandbox", "writable"], "~/notes").unwrap();
        add_to(&home, &["sandbox", "writable"], "~/notes").unwrap();
        add_to(&home, &["sandbox", "mcp", "unconfined"], "browser").unwrap();
        let s = load(&home).unwrap();
        assert_eq!((s.sandbox.network, s.lsp.enabled, s.sandbox.writable.as_slice()), (false, false, &["~/notes".to_owned()][..]), "once");
        assert_eq!(s.sandbox.mcp.unconfined, ["browser"]);
        assert!(remove_from(&home, &["sandbox", "mcp", "unconfined"], "browser").unwrap());
        assert!(!remove_from(&home, &["sandbox", "mcp", "unconfined"], "browser").unwrap());
        assert!(read(&home).unwrap().sandbox.mcp.unconfined.is_empty());
        std::fs::write(path(&home), "{ oops").unwrap();
        assert!(read(&home).is_err() && load(&home).is_ok(), "read has no older version to fall back on");
        assert!(set(&home, &["sandbox", "enabled"], false).is_err());
    }

    fn texts_after(home: &Path, root: &Path) -> Vec<String> {
        rules(&load(home).unwrap(), root).unwrap().allow.iter().map(|r| r.text().to_owned()).collect()
    }

    #[test]
    fn updates_keep_the_rest_and_refuse_a_broken_file() {
        let home = home("update");
        std::fs::write(path(&home), r#"{ "hooks": { "Stop": [] }, "sandbox": { "writable": ["~/notes"] } }"#).unwrap();
        update(&home, |root| {
            object(root, &["sandbox"]).insert("network".into(), false.into());
            root.insert("lang".into(), "ru".into());
        })
        .unwrap();
        let s = load(&home).unwrap();
        assert_eq!((s.sandbox.network, s.sandbox.writable.as_slice(), s.lang), (false, &["~/notes".to_owned()][..], Some(Lang::Ru)));
        assert_eq!(s.hooks, serde_json::json!({ "Stop": [] }));

        assert!(update(&home, |root| { root.insert("sandbx".into(), true.into()); }).is_err(), "would break it");
        std::fs::write(path(&home), "{ oops").unwrap();
        assert!(update(&home, |root| { root.insert("lang".into(), "en".into()); }).is_err());
        assert_eq!(std::fs::read_to_string(path(&home)).unwrap(), "{ oops", "left as it was");
    }
}
