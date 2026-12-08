//! On-disk state: `config.toml` (providers, models, defaults) and
//! `credentials.toml` (secrets, mode 0600). Users manage both through
//! `sqwrt provider …`; editing by hand is possible but never required.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::Protocol;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    /// `provider/model`
    pub default_model: Option<String>,
    /// The effort chosen per `provider/model`; a model without one runs at
    /// its own default.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub effort: BTreeMap<String, sqwrt_llm::Effort>,
    #[serde(default, rename = "provider")]
    pub providers: Vec<ProviderConfig>,
    /// Providers whose sign-in risk notice the user has accepted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acknowledged: Vec<String>,
    /// When each provider's model list was fetched, in seconds since 1970.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models_at: BTreeMap<String, u64>,
    /// Chains of models by name. `combo/<name>` is used like a model: its
    /// first model answers, and the next one when that cannot.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub combos: BTreeMap<String, Vec<String>>,
}

/// What a chain's `provider/model` starts with; no provider may take the name.
pub const COMBO: &str = "combo";

impl Config {
    /// Replace a provider's model list with one fetched just now.
    pub fn set_models(&mut self, provider: &str, models: Vec<ModelInfo>) {
        if let Some(p) = self.provider_mut(provider) {
            p.models = models;
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            self.models_at.insert(provider.to_owned(), now);
        }
    }

    /// The providers whose model list is older than `ttl` seconds at `now`,
    /// or of unknown age.
    pub fn stale(&self, now: u64, ttl: u64) -> Vec<&ProviderConfig> {
        self.providers.iter().filter(|p| self.models_at.get(&p.id).is_none_or(|at| now.saturating_sub(*at) > ttl)).collect()
    }

    pub fn provider(&self, id: &str) -> Option<&ProviderConfig> {
        self.providers.iter().find(|p| p.id == id)
    }

    pub fn provider_mut(&mut self, id: &str) -> Option<&mut ProviderConfig> {
        self.providers.iter_mut().find(|p| p.id == id)
    }

    /// The models of the chain `model_ref` names, when it is `combo/<name>`.
    pub fn chain(&self, model_ref: &str) -> Option<&[String]> {
        let name = model_ref.strip_prefix(COMBO)?.strip_prefix('/')?;
        self.combos.get(name).map(Vec::as_slice)
    }

    /// The model whose settings stand for `model_ref`: a chain's first
    /// model, which answers unless it cannot; else the model itself.
    fn lead<'a>(&'a self, model_ref: &'a str) -> &'a str {
        self.chain(model_ref).and_then(|c| c.first()).map_or(model_ref, String::as_str)
    }

    /// The context window of `provider/model`, when its model list said; a
    /// chain's is the smallest of its models', since any may get the request.
    pub fn context_window(&self, model_ref: &str) -> Option<u64> {
        if let Some(chain) = self.chain(model_ref) {
            return chain.iter().filter_map(|m| self.context_window(m)).min();
        }
        let (p, model) = self.resolve(model_ref).ok()?;
        p.models.iter().find(|m| m.id == model)?.context
    }

    /// Whether `provider/model` takes pictures, when its model list said; a
    /// chain does not when one of its models does not.
    pub fn vision(&self, model_ref: &str) -> Option<bool> {
        if let Some(chain) = self.chain(model_ref) {
            let each: Vec<Option<bool>> = chain.iter().map(|m| self.vision(m)).collect();
            return if each.contains(&Some(false)) { Some(false) } else { each.first().copied().flatten() };
        }
        let (p, model) = self.resolve(model_ref).ok()?;
        p.models.iter().find(|m| m.id == model)?.vision
    }

    /// The effort chosen for `provider/model`, if it still takes it.
    pub fn effort(&self, model_ref: &str) -> Option<sqwrt_llm::Effort> {
        let chosen = *self.effort.get(model_ref)?;
        chosen.within(&self.efforts(model_ref))
    }

    /// The efforts `provider/model` offers: what its model list said, else
    /// every level the protocol can carry. Empty for an unknown provider.
    pub fn efforts(&self, model_ref: &str) -> Vec<sqwrt_llm::Effort> {
        let Ok((p, model)) = self.resolve(self.lead(model_ref)) else { return Vec::new() };
        match p.models.iter().find(|m| m.id == model).and_then(|m| m.efforts.clone()) {
            Some(listed) => listed,
            None => crate::efforts(p.protocol, model).to_vec(),
        }
    }

    /// What `provider/model` costs, when its model list said.
    pub fn price(&self, model_ref: &str) -> Option<Price> {
        let (p, model) = self.resolve(self.lead(model_ref)).ok()?;
        p.models.iter().find(|m| m.id == model)?.price
    }

    /// The effort `provider/model` runs at when none is sent, when its list said.
    pub fn default_effort(&self, model_ref: &str) -> Option<sqwrt_llm::Effort> {
        let (p, model) = self.resolve(self.lead(model_ref)).ok()?;
        p.models.iter().find(|m| m.id == model)?.default_effort
    }

    /// Split `provider/model`. Model ids may themselves contain `/`
    /// (OpenRouter's `anthropic/claude-…`), provider ids may not.
    pub fn resolve<'a>(&'a self, model_ref: &'a str) -> Result<(&'a ProviderConfig, &'a str)> {
        let Some((provider, model)) = model_ref.split_once('/') else {
            bail!("model must be `provider/model`, got `{model_ref}`");
        };
        if provider == COMBO {
            bail!("no chain `{model}` — make one with `sqwrt combo set {model} provider/model provider/model`");
        }
        let Some(p) = self.provider(provider) else {
            bail!("unknown provider `{provider}` — add it with `sqwrt provider add`");
        };
        Ok((p, model))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub id: String,
    pub protocol: Protocol,
    pub base_url: String,
    #[serde(default)]
    pub strategy: Strategy,
    /// Account labels, in pool order. Secrets live in credentials.toml.
    #[serde(default)]
    pub accounts: Vec<String>,
    #[serde(default)]
    pub models: Vec<ModelInfo>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Strategy {
    /// Use the first healthy account; move on only when it is rate-limited or broken.
    #[default]
    FillFirst,
    /// Spread requests evenly across healthy accounts.
    RoundRobin,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Context window in tokens, when the model list says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<u64>,
    /// The efforts the model takes, when the model list says (Anthropic,
    /// OpenRouter); empty when it says there are none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub efforts: Option<Vec<sqwrt_llm::Effort>>,
    /// The effort it runs at when none is sent, when the list says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<sqwrt_llm::Effort>,
    /// What it costs, when the list says (OpenRouter).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price: Option<Price>,
    /// Whether it takes pictures, when the list says (OpenRouter).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision: Option<bool>,
}

/// A model's price in USD per token, as OpenRouter lists it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Price {
    pub prompt: f64,
    pub completion: f64,
    /// Prompt tokens read from the cache; None when they cost a full prompt token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<f64>,
    /// Prompt tokens written to the cache; None when they cost a full prompt token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<f64>,
}

impl Price {
    /// What `tokens` cost at this price, in USD. The cached parts of the
    /// prompt are priced apart from the rest of it.
    pub fn usd(&self, tokens: &sqwrt_llm::Tokens) -> f64 {
        let fresh = tokens.input.saturating_sub(tokens.cache_read + tokens.cache_write);
        fresh as f64 * self.prompt
            + tokens.cache_read as f64 * self.cache_read.unwrap_or(self.prompt)
            + tokens.cache_write as f64 * self.cache_write.unwrap_or(self.prompt)
            + tokens.output as f64 * self.completion
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Secret {
    ApiKey { key: String },
    /// A ChatGPT account signed in with ChatGPT; its plan pays.
    #[serde(rename = "chatgpt")]
    ChatGpt(crate::chatgpt::PlanToken),
    /// A Google account signed in through the Gemini CLI client; its plan
    /// pays through Cloud Code Assist.
    #[serde(rename = "google")]
    Google(crate::google::GoogleToken),
    /// A Kiro account signed in the way kiro-cli does; its subscription
    /// pays through the Kiro Runtime Service.
    #[serde(rename = "kiro")]
    Kiro(crate::kiro::KiroToken),
    /// An account of a coding subscription signed in through its vendor's
    /// own client: Kimi Code, Grok, Copilot, Cline, Claude and the rest.
    #[serde(rename = "oauth")]
    OAuth(crate::oauth::OAuthToken),
}

impl Secret {
    /// The plan that pays, in words worth showing; None for an API key.
    pub fn plan(&self) -> Option<String> {
        match self {
            Secret::ApiKey { .. } => None,
            Secret::ChatGpt(t) => Some(t.plan()),
            Secret::Google(t) => Some(t.plan().to_owned()),
            Secret::Kiro(t) => Some(t.plan()),
            Secret::OAuth(t) => Some(t.plan()),
        }
    }
}

impl Secret {
    /// Whether a sign-in ran out at `now` (Unix seconds) with nothing to
    /// renew it with, so that only signing in again brings it back. Read
    /// from the token alone: an access token that expired but can be
    /// renewed is not lapsed, it is renewed on its next use.
    pub fn lapsed(&self, now: u64) -> bool {
        let (expires_at, refresh) = match self {
            Secret::ApiKey { .. } => return false,
            Secret::ChatGpt(t) => (t.expires_at, &t.refresh_token),
            Secret::Google(t) => (t.expires_at, &t.refresh_token),
            Secret::Kiro(t) => (t.expires_at, &t.refresh_token),
            Secret::OAuth(t) => (t.expires_at, &t.refresh_token),
        };
        expires_at != 0 && expires_at <= now && refresh.is_empty()
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Secret::ApiKey { .. } => f.write_str("ApiKey(***)"),
            Secret::ChatGpt(t) => write!(f, "ChatGpt({})", t.email),
            Secret::Google(t) => write!(f, "Google({})", t.email),
            Secret::Kiro(t) => write!(f, "Kiro({})", t.email),
            Secret::OAuth(t) => write!(f, "OAuth({}, {})", t.service, t.email),
        }
    }
}

/// provider id → account label → secret
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Credentials(pub BTreeMap<String, BTreeMap<String, Secret>>);

impl Credentials {
    pub fn get(&self, provider: &str, account: &str) -> Option<&Secret> {
        self.0.get(provider)?.get(account)
    }

    pub fn set(&mut self, provider: &str, account: &str, secret: Secret) {
        self.0.entry(provider.to_owned()).or_default().insert(account.to_owned(), secret);
    }

    pub fn remove_account(&mut self, provider: &str, account: &str) {
        if let Some(accounts) = self.0.get_mut(provider) {
            accounts.remove(account);
        }
    }

    pub fn remove_provider(&mut self, provider: &str) {
        self.0.remove(provider);
    }
}

#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    /// `$SQWRT_HOME`, else `$XDG_CONFIG_HOME/sqwrt`.
    pub fn open() -> Result<Self> {
        let dir = match std::env::var_os("SQWRT_HOME") {
            Some(dir) => PathBuf::from(dir),
            None => dirs::config_dir().context("no config directory on this system")?.join("sqwrt"),
        };
        Ok(Self::at(dir))
    }

    pub fn at(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn load_config(&self) -> Result<Config> {
        load(&self.dir.join("config.toml"))
    }

    pub fn save_config(&self, config: &Config) -> Result<()> {
        save(&self.dir.join("config.toml"), config, false)
    }

    pub fn load_credentials(&self) -> Result<Credentials> {
        load(&self.dir.join("credentials.toml"))
    }

    pub fn save_credentials(&self, creds: &Credentials) -> Result<()> {
        save(&self.dir.join("credentials.toml"), creds, true)
    }

    /// Read, change and write the credentials while holding a lock, so two
    /// sqwrt processes renewing the same rotating token do not race.
    pub fn update_credentials<T>(&self, f: impl FnOnce(&mut Credentials) -> T) -> Result<T> {
        fs::create_dir_all(&self.dir)?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join("credentials.lock"))
            .context("opening the credentials lock")?;
        lock.lock().context("locking the credentials")?;
        let mut creds = self.load_credentials()?;
        let out = f(&mut creds);
        self.save_credentials(&creds)?;
        Ok(out)
    }
}

fn load<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> Result<T> {
    match fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).map_err(|e| broken(path, &text, &e)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Where a file does not parse and why, in one line a person can act on:
/// `config.toml:3:9: invalid basic string`.
fn broken(path: &Path, text: &str, e: &toml::de::Error) -> anyhow::Error {
    let place = e.span().map(|span| {
        let before = &text[..span.start.min(text.len())];
        let line = before.matches('\n').count() + 1;
        let column = before.rsplit('\n').next().unwrap_or_default().chars().count() + 1;
        format!(":{line}:{column}")
    });
    let path = path.display().to_string().replace(std::path::MAIN_SEPARATOR, "/");
    anyhow::anyhow!("{path}{}: {}; fix the file, or move it away to start over", place.unwrap_or_default(), e.message().trim().replace('\n', ", "))
}

/// Write via a temp file and rename, so a crash never leaves half a config.
fn save<T: Serialize>(path: &Path, value: &T, secret: bool) -> Result<()> {
    let dir = path.parent().expect("store paths have a parent");
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let text = toml::to_string_pretty(value)?;
    let tmp = path.with_extension("toml.tmp");

    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    if secret {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = secret;

    let mut file = opts.open(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_broken_config_says_where_and_what_to_do() {
        let dir = std::env::temp_dir().join(format!("sqwrt-store-broken-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.toml"), "default_model = \"or/x\"\n[[provider]\n").unwrap();
        let e = Store::at(dir.clone()).load_config().unwrap_err().to_string();
        assert!(e.contains("config.toml:2:") && e.ends_with("; fix the file, or move it away to start over"), "{e}");
        assert!(!e.contains('\n'), "one line: {e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_sign_in_that_cannot_be_renewed_lapses() {
        let oauth = |refresh: &str, expires_at: u64| -> Secret {
            let token = serde_json::json!({ "service": "kimi", "email": "a@b", "access_token": "t", "refresh_token": refresh, "expires_at": expires_at });
            Secret::OAuth(serde_json::from_value(token).unwrap())
        };
        let now = 1_000;
        for (secret, lapsed, why) in [
            (Secret::ApiKey { key: "k".into() }, false, "a key does not expire"),
            (oauth("", 0), false, "an access token that never expires"),
            (oauth("", 2_000), false, "not expired yet"),
            (oauth("r", 500), false, "expired, renewed on its next use"),
            (oauth("", 500), true, "expired, nothing to renew it with"),
        ] {
            assert_eq!(secret.lapsed(now), lapsed, "{why}");
        }
    }

    #[test]
    fn round_trip_and_credentials_are_private() {
        let dir = std::env::temp_dir().join(format!("sqwrt-store-test-{}", std::process::id()));
        let store = Store::at(dir.clone());

        let mut config = Config { default_model: Some("or/anthropic/claude".into()), ..Default::default() };
        config.effort.insert("or/anthropic/claude".into(), sqwrt_llm::Effort::XHigh);
        config.providers.push(ProviderConfig {
            id: "or".into(),
            protocol: Protocol::OpenAi,
            base_url: "https://openrouter.ai/api/v1".into(),
            strategy: Strategy::RoundRobin,
            accounts: vec!["main".into()],
            models: vec![ModelInfo {
                id: "anthropic/claude".into(),
                price: Some(Price { prompt: 3e-6, completion: 1.5e-5, cache_read: Some(3e-7), cache_write: None }),
                ..Default::default()
            }],
        });
        store.save_config(&config).unwrap();

        let mut creds = Credentials::default();
        creds.set("or", "main", Secret::ApiKey { key: "sk-test".into() });
        store.save_credentials(&creds).unwrap();

        let loaded = store.load_config().unwrap();
        let (p, model) = loaded.resolve("or/anthropic/claude").unwrap();
        assert_eq!((p.id.as_str(), model), ("or", "anthropic/claude"));
        assert_eq!(loaded.effort("or/anthropic/claude"), Some(sqwrt_llm::Effort::XHigh));
        assert_eq!(loaded.effort("or/other"), None);

        // A list's age: unknown until it is fetched, then counted from the fetch.
        let mut fetched = loaded.clone();
        assert_eq!(fetched.stale(u64::MAX, 60).len(), 1, "never fetched, as far as the file says");
        fetched.set_models("or", vec![ModelInfo { id: "new/model".into(), ..Default::default() }]);
        store.save_config(&fetched).unwrap();
        let fetched = store.load_config().unwrap();
        let at = fetched.models_at["or"];
        assert_eq!(fetched.provider("or").unwrap().models[0].id, "new/model");
        assert!(fetched.stale(at + 60, 60).is_empty() && fetched.stale(at + 61, 60).len() == 1);
        assert_eq!(loaded.price("or/anthropic/claude"), config.price("or/anthropic/claude"));
        assert!(loaded.price("or/anthropic/claude").is_some() && loaded.price("or/other").is_none());
        assert_eq!(store.load_credentials().unwrap().get("or", "main"), creds.get("or", "main"));

        // A chain is used like a model; its first model's settings stand for it.
        let mut chained = loaded.clone();
        chained.provider_mut("or").unwrap().models.push(ModelInfo { id: "small".into(), context: Some(8_000), vision: Some(false), ..Default::default() });
        chained.provider_mut("or").unwrap().models[0].context = Some(200_000);
        chained.combos.insert("main".into(), vec!["or/anthropic/claude".into(), "or/small".into()]);
        store.save_config(&chained).unwrap();
        let chained = store.load_config().unwrap();
        assert_eq!(chained.chain("combo/main").unwrap(), ["or/anthropic/claude", "or/small"]);
        assert_eq!(chained.context_window("combo/main"), Some(8_000), "the smallest: any of them may answer");
        assert_eq!(chained.vision("combo/main"), Some(false));
        assert_eq!(chained.price("combo/main"), chained.price("or/anthropic/claude"));
        assert!(chained.resolve("combo/nope").unwrap_err().to_string().contains("no chain `nope`"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.join("credentials.toml")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn prices_cached_tokens_apart() {
        let price = Price { prompt: 3e-6, completion: 1.5e-5, cache_read: Some(3e-7), cache_write: Some(3.75e-6) };
        let tokens = sqwrt_llm::Tokens { input: 1_000_000, output: 100_000, cache_read: 600_000, cache_write: 200_000 };
        // 200k fresh at $3/M, 600k read at $0.30/M, 200k written at $3.75/M, 100k out at $15/M.
        let usd = price.usd(&tokens);
        assert!((usd - (0.6 + 0.18 + 0.75 + 1.5)).abs() < 1e-9, "{usd}");

        // Without cache prices every prompt token costs the same.
        let flat = Price { cache_read: None, cache_write: None, ..price };
        assert!((flat.usd(&tokens) - (3.0 + 1.5)).abs() < 1e-9);
        assert_eq!(price.usd(&sqwrt_llm::Tokens::default()), 0.0);
    }
}
