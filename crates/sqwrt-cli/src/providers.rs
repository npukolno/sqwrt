use anyhow::{Context, Result, bail};
use dialoguer::{Input, Password};
use crate::i18n::t;
use sqwrt_providers::{
    Credentials, Discovered, ModelInfo, Protocol, ProviderConfig, Secret, Store, Strategy, discover, list_models,
};

pub(crate) fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("sqwrt/", env!("CARGO_PKG_VERSION")))
        // A server that takes no connection would hold the turn forever.
        // Answers stream for as long as they take, so only connecting is timed.
        .connect_timeout(std::time::Duration::from_secs(20))
        .build()
        .expect("http client")
}

fn prompt_key(what: &str) -> Result<String> {
    Ok(Password::new()
        .with_prompt(t!("{} (empty for none)", what))
        .allow_empty_password(true)
        .interact()?)
}

/// `https://api.openai.com/v1` → `openai`, `http://localhost:11434` → `localhost`.
pub(crate) fn id_from_url(url: &str) -> String {
    let host = url.split("://").nth(1).unwrap_or(url).split(['/', ':']).next().unwrap_or("provider");
    if host == "localhost" || host.parse::<std::net::Ipv4Addr>().is_ok() {
        return "local".into();
    }
    let labels: Vec<&str> = host.split('.').filter(|l| !matches!(*l, "api" | "www")).collect();
    let id = match labels.as_slice() {
        [] => "provider",
        [one] => one,
        [.., name, _tld] => name,
    };
    id.to_ascii_lowercase()
}

pub async fn add(
    store: &Store,
    url: Option<String>,
    key: Option<String>,
    name: Option<String>,
    protocol: Option<Protocol>,
) -> Result<()> {
    let url = match url {
        Some(u) => u,
        None => Input::new().with_prompt(t!("Endpoint URL")).interact_text()?,
    };
    let key = match key {
        Some(k) => k,
        None => prompt_key(t!("API key"))?,
    };

    eprintln!("{}", t!("probing {} …", url));
    let mut found = discover(&client(), &url, &key, protocol).await?;
    enrich(store, true, &found.base_url, &mut found.models).await;
    eprintln!("✓ {}", t!("{} at {} — {} models", found.protocol, found.base_url, found.models.len()));

    let id = match name {
        Some(n) => n,
        None => Input::new().with_prompt(t!("Name")).default(id_from_url(&found.base_url)).interact_text()?,
    };
    save_new_provider(store, &id, found, key)?;

    eprintln!("{}", t!("added `{0}`. See models with `sqwrt models {0}`, pick one with `sqwrt use {0}/<model>`", id));
    Ok(())
}

/// Persist a freshly discovered provider with one `default` account.
pub(crate) fn save_new_provider(store: &Store, id: &str, found: Discovered, key: String) -> Result<()> {
    if id.contains('/') || id.trim().is_empty() {
        bail!(t!("provider name must be non-empty and contain no `/`"));
    }
    if id == sqwrt_providers::COMBO {
        bail!(t!("`{}` names chains of models; pick another name for the provider", id));
    }
    let mut config = store.load_config()?;
    if config.provider(id).is_some() {
        bail!(t!("provider `{0}` already exists — add more keys with `sqwrt provider account add {0}`", id));
    }
    let mut creds = store.load_credentials()?;
    config.providers.push(ProviderConfig {
        id: id.to_owned(),
        protocol: found.protocol,
        base_url: found.base_url,
        strategy: Strategy::default(),
        accounts: vec!["default".into()],
        models: found.models,
    });
    // The list came with the discovery, just now.
    let models = config.provider(id).map(|p| p.models.clone()).unwrap_or_default();
    config.set_models(id, models);
    creds.set(id, "default", Secret::ApiKey { key });
    store.save_credentials(&creds)?;
    store.save_config(&config)
}

pub fn list(store: &Store) -> Result<()> {
    let config = store.load_config()?;
    if config.providers.is_empty() {
        println!("{}", t!("no providers yet — `sqwrt provider add`"));
        return Ok(());
    }
    for p in &config.providers {
        let strategy = format!("{:?}", p.strategy);
        println!("{}", t!("{}  {}  {}  {} models  {}", p.id, p.protocol, p.base_url, p.models.len(), strategy));
        for a in &p.accounts {
            println!("    · {a}");
        }
    }
    if let Some(m) = &config.default_model {
        println!("\n{}", t!("default model: {}", m));
    }
    Ok(())
}

pub fn remove(store: &Store, id: &str) -> Result<()> {
    remove_provider(store, id)?;
    eprintln!("{}", t!("removed `{}`", id));
    Ok(())
}

pub(crate) fn remove_provider(store: &Store, id: &str) -> Result<()> {
    let mut config = store.load_config()?;
    let before = config.providers.len();
    config.providers.retain(|p| p.id != id);
    if config.providers.len() == before {
        bail!(t!("no provider `{}`", id));
    }
    config.models_at.remove(id);
    if config.default_model.as_deref().is_some_and(|m| m.split('/').next() == Some(id)) {
        config.default_model = None;
    }
    let mut creds = store.load_credentials()?;
    creds.remove_provider(id);
    store.save_config(&config)?;
    store.save_credentials(&creds)
}

pub async fn refresh(store: &Store, only: Option<&str>) -> Result<()> {
    let mut config = store.load_config()?;
    let creds = store.load_credentials()?;
    let mut touched = false;

    let wanted: Vec<ProviderConfig> = config.providers.iter().filter(|p| only.is_none_or(|id| p.id == id)).cloned().collect();
    for p in wanted {
        touched = true;
        match fetch_models(store, &p, &creds).await {
            Ok(models) => {
                eprintln!("{}", t!("{}: {} models", p.id, models.len()));
                config.set_models(&p.id, models);
            }
            Err(e) => eprintln!("{}: {}", p.id, t!("failed — {}", crate::run::chain(&e))),
        }
    }
    if !touched {
        bail!(t!("no provider `{}`", only.unwrap_or_default()));
    }
    store.save_config(&config)
}

pub fn set_strategy(store: &Store, id: &str, strategy: Strategy) -> Result<()> {
    let mut config = store.load_config()?;
    config.provider_mut(id).with_context(|| t!("no provider `{}`", id))?.strategy = strategy;
    store.save_config(&config)
}

pub async fn account_add(store: &Store, provider: &str, label: Option<String>, key: Option<String>) -> Result<()> {
    if crate::signin::signs_in(provider) {
        bail!(t!("`{0}` accounts are added by signing in: `sqwrt provider login {0}`", provider));
    }
    let config = store.load_config()?;
    let p = config.provider(provider).with_context(|| t!("no provider `{}`", provider))?;

    let label = match label {
        Some(l) => l,
        None => Input::new()
            .with_prompt(t!("Account label"))
            .default(format!("account-{}", p.accounts.len() + 1))
            .interact_text()?,
    };
    if p.accounts.contains(&label) {
        bail!(t!("`{}` already has an account `{}`", provider, label));
    }
    let key = match key {
        Some(k) => k,
        None => prompt_key(t!("API key"))?,
    };

    if let Err(e) = list_models(&client(), p.protocol, &p.base_url, &key, "").await {
        let why = checked(&e, &p.base_url);
        return Err(anyhow::Error::new(e).context(why));
    }

    let pool_size = save_account(store, provider, &label, key)?;
    eprintln!("✓ {}", t!("`{}` added to `{}` — pool now has {} accounts", label, provider, pool_size));
    Ok(())
}

/// What a failed check of a key at `url` says about it: a server that was
/// not reached has not rejected anything.
pub(crate) fn checked(e: &sqwrt_llm::LlmError, url: &str) -> String {
    use sqwrt_llm::LlmError;
    match e {
        LlmError::Transport(_) => t!("could not reach {}", url),
        LlmError::Api { status: 401 | 403, .. } => t!("key rejected by {}", url),
        LlmError::Api { .. } | LlmError::Decode(_) => t!("{} did not list its models with this key", url),
    }
}

/// Add an already checked key to a provider's pool; returns the pool size.
pub(crate) fn save_account(store: &Store, provider: &str, label: &str, key: String) -> Result<usize> {
    let mut config = store.load_config()?;
    let mut creds = store.load_credentials()?;
    let p = config.provider_mut(provider).with_context(|| t!("no provider `{}`", provider))?;
    if p.accounts.iter().any(|a| a == label) {
        bail!(t!("`{}` already has an account `{}`", provider, label));
    }
    p.accounts.push(label.to_owned());
    let pool_size = p.accounts.len();
    creds.set(provider, label, Secret::ApiKey { key });
    store.save_credentials(&creds)?;
    store.save_config(&config)?;
    Ok(pool_size)
}

/// Fetch a provider's model list with the first account that works,
/// renewing sign-ins on the way.
pub(crate) async fn fetch_models(store: &Store, p: &ProviderConfig, creds: &Credentials) -> Result<Vec<ModelInfo>> {
    let pool = sqwrt_providers::Pool::new(client(), p, creds)?.saving_to(store.clone());
    let mut models = pool.models().await?;
    enrich(store, !crate::signin::signs_in(&p.id), &p.base_url, &mut models).await;
    Ok(models)
}

/// How old the copy of the models.dev catalogue may get.
const CATALOGUE_TTL: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 60 * 60);

/// The models.dev catalogue: the copy kept in `$SQWRT_HOME`, fetched anew
/// when it is missing or over a week old. None with neither a copy nor a
/// network; the lists then stay as the providers gave them.
async fn catalogue(store: &Store) -> Option<serde_json::Value> {
    let path = store.dir().join("models.dev.json");
    let age = std::fs::metadata(&path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
    // Tests work from a copy they put there, never from the network.
    if age.is_none_or(|age| age > CATALOGUE_TTL) && !cfg!(test) {
        let fetched = async {
            let request = client().get(sqwrt_providers::metadata::CATALOGUE_URL).timeout(std::time::Duration::from_secs(30));
            request.send().await.ok()?.error_for_status().ok()?.bytes().await.ok()
        };
        // Whole or not at all: a half-written copy would read as a broken one.
        if let Some(bytes) = fetched.await.filter(|b| serde_json::from_slice::<serde_json::Value>(b).is_ok()) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::create_dir_all(store.dir()).is_ok() && std::fs::write(&tmp, &bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }
    serde_json::from_slice(&std::fs::read(&path).ok()?).ok()
}

/// Fill in from the catalogue what a provider's list left out: context
/// windows, vision, efforts and, for accounts that pay per token, prices.
pub(crate) async fn enrich(store: &Store, priced: bool, base_url: &str, models: &mut [ModelInfo]) {
    if let Some(catalogue) = catalogue(store).await {
        sqwrt_providers::metadata::fill(models, &catalogue, base_url, priced);
    }
}

/// `sk-or-v1-abcdef…1234` → `sk-or…1234`; short keys are fully hidden.
pub(crate) fn mask_key(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    match chars.len() {
        0 => t!("no key").into(),
        n if n < 12 => "•".repeat(n.min(8)),
        n => format!("{}…{}", chars[..5].iter().collect::<String>(), chars[n - 4..].iter().collect::<String>()),
    }
}

/// Make `label` the account a provider tries first.
pub fn account_use(store: &Store, provider: &str, label: &str) -> Result<()> {
    let mut config = store.load_config()?;
    let p = config.provider_mut(provider).with_context(|| t!("no provider `{}`", provider))?;
    let i = p.accounts.iter().position(|a| a == label).with_context(|| t!("`{}` has no account `{}`", provider, label))?;
    let a = p.accounts.remove(i);
    p.accounts.insert(0, a);
    store.save_config(&config)
}

pub fn account_remove(store: &Store, provider: &str, label: &str) -> Result<()> {
    let mut config = store.load_config()?;
    let p = config.provider_mut(provider).with_context(|| t!("no provider `{}`", provider))?;
    let before = p.accounts.len();
    p.accounts.retain(|a| a != label);
    if p.accounts.len() == before {
        bail!(t!("`{}` has no account `{}`", provider, label));
    }
    let mut creds = store.load_credentials()?;
    creds.remove_account(provider, label);
    store.save_config(&config)?;
    store.save_credentials(&creds)?;
    Ok(())
}

pub fn models(store: &Store, provider: Option<&str>) -> Result<()> {
    let config = store.load_config()?;
    let mut any = false;
    for p in config.providers.iter().filter(|p| provider.is_none_or(|id| p.id == id)) {
        any = true;
        for m in &p.models {
            match &m.name {
                Some(name) => println!("{}/{}  {name}", p.id, m.id),
                None => println!("{}/{}", p.id, m.id),
            }
        }
    }
    if !any {
        bail!(t!("no matching providers — `sqwrt provider add`"));
    }
    if provider.is_none() {
        for (name, models) in &config.combos {
            println!("{}/{name}  {}", sqwrt_providers::COMBO, models.join(" → "));
        }
    }
    Ok(())
}

/// Remove the chain `name`, and stop using it by default if it was.
pub fn combo_remove(store: &Store, name: &str) -> Result<()> {
    let mut config = store.load_config()?;
    config.combos.remove(name).with_context(|| t!("no chain `{}`", name))?;
    if config.default_model.as_deref() == Some(format!("{}/{name}", sqwrt_providers::COMBO).as_str()) {
        config.default_model = None;
    }
    store.save_config(&config)?;
    eprintln!("{}", t!("removed the chain {}", name));
    Ok(())
}

/// Make or replace the chain `name`.
pub fn combo_set(store: &Store, name: &str, models: Vec<String>) -> Result<()> {
    let mut config = store.load_config()?;
    if models.is_empty() {
        bail!(t!("a chain needs a model at least"));
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) || name.is_empty() {
        bail!(t!("a chain's name is letters, digits, `-`, `_` and `.`"));
    }
    for m in &models {
        // Each must be a real model of a connected provider, not a chain.
        config.resolve(m)?;
    }
    eprintln!("{}/{name}: {}", sqwrt_providers::COMBO, models.join(" → "));
    config.combos.insert(name.to_owned(), models);
    store.save_config(&config)
}

pub fn combo_list(store: &Store) -> Result<()> {
    let config = store.load_config()?;
    for (name, models) in &config.combos {
        println!("{}/{name}  {}", sqwrt_providers::COMBO, models.join(" → "));
    }
    if config.combos.is_empty() {
        eprintln!("{}", t!("no chains — `sqwrt combo set NAME provider/model provider/model`"));
    }
    Ok(())
}

pub fn use_model(store: &Store, model_ref: &str) -> Result<()> {
    let mut config = store.load_config()?;
    if config.chain(model_ref).is_none() {
        let (p, model) = config.resolve(model_ref)?;
        if !p.models.is_empty() && !p.models.iter().any(|m| m.id == model) {
            eprintln!("{}", t!("warning: `{}` is not in `{}`'s model list (try `sqwrt provider refresh {}`)", model, p.id, p.id));
        }
    }
    config.default_model = Some(model_ref.to_owned());
    store.save_config(&config)?;
    eprintln!("{}", t!("default model: {}", model_ref));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{account_add, id_from_url, mask_key};
    use sqwrt_providers::{Config, ModelInfo, Protocol, ProviderConfig, Store, Strategy};

    #[test]
    fn masks_keys() {
        assert_eq!(mask_key("sk-or-v1-0123456789abcdef"), "sk-or…cdef");
        assert_eq!(mask_key("short"), "•••••");
        assert_eq!(mask_key(""), "no key");
    }

    #[test]
    fn derives_ids() {
        assert_eq!(id_from_url("https://api.openai.com/v1"), "openai");
        assert_eq!(id_from_url("https://openrouter.ai/api/v1"), "openrouter");
        assert_eq!(id_from_url("https://api.anthropic.com/v1"), "anthropic");
        assert_eq!(id_from_url("http://localhost:11434/v1"), "local");
        assert_eq!(id_from_url("http://127.0.0.1:8080"), "local");
        assert_eq!(id_from_url("https://llm.corp.example.com/v1"), "example");
    }

    #[tokio::test]
    async fn a_server_that_is_not_there_has_not_rejected_the_key() {
        let dir = std::env::temp_dir().join(format!("sqwrt-account-add-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::at(dir.clone());
        // Nothing listens on the discard port.
        let provider = ProviderConfig {
            id: "far".into(),
            protocol: Protocol::OpenAi,
            base_url: "http://127.0.0.1:9/v1".into(),
            strategy: Strategy::FillFirst,
            accounts: vec![],
            models: vec![ModelInfo { id: "m".into(), ..Default::default() }],
        };
        store.save_config(&Config { providers: vec![provider], ..Default::default() }).unwrap();
        let e = account_add(&store, "far", Some("b".into()), Some("sk-test-0123456789abcd".into())).await.unwrap_err();
        let said = format!("{e:#}");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(said.starts_with("could not reach http://127.0.0.1:9/v1: transport error"), "{said}");
        assert!(!said.contains("rejected"), "{said}");
    }

    #[test]
    fn a_refusal_is_told_by_what_the_server_said() {
        use sqwrt_llm::LlmError;
        let url = "https://example.com/v1";
        assert_eq!(super::checked(&LlmError::Api { status: 401, body: String::new() }, url), "key rejected by https://example.com/v1");
        assert_eq!(super::checked(&LlmError::Api { status: 404, body: String::new() }, url), "https://example.com/v1 did not list its models with this key");
        assert_eq!(super::checked(&LlmError::Transport("refused".into()), url), "could not reach https://example.com/v1");
    }
}
