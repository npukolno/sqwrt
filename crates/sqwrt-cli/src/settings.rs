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
    serde_json::from_str::<Settings>(&text).map_err(|e| Broken {
        path: path.to_owned(),
        line: e.line(),
        column: e.column(),
        message: message(&e),
    })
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
    let settings: Settings = serde_json::from_str(&text).map_err(|e| Broken {
        path: path.clone(),
        line: 0,
        column: 0,
        message: format!("the change would break it: {}", message(&e)),
    })?;
    std::fs::create_dir_all(home)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)?;
    GOOD.lock().unwrap().get_or_insert_with(HashMap::new).insert(path, settings);
    Ok(())
}

/// The object at `keys` under `root`, made when it is not there (or is
/// not an object).
#[cfg_attr(not(test), allow(dead_code))] // for settings below the top level; only `/lang` writes one so far, at the top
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
