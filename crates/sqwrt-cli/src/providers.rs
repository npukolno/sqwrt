use anyhow::{Context, Result, bail};
use dialoguer::{Input, Password};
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
        .with_prompt(format!("{what} (empty for none)"))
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
        None => Input::new().with_prompt("Endpoint URL").interact_text()?,
    };
    let key = match key {
        Some(k) => k,
        None => prompt_key("API key")?,
    };

    eprintln!("probing {url} …");
    let mut found = discover(&client(), &url, &key, protocol).await?;
    enrich(store, true, &found.base_url, &mut found.models).await;
    eprintln!("✓ {} at {} — {} models", found.protocol, found.base_url, found.models.len());

    let id = match name {
        Some(n) => n,
        None => Input::new().with_prompt("Name").default(id_from_url(&found.base_url)).interact_text()?,
    };
    save_new_provider(store, &id, found, key)?;

    eprintln!("added `{id}`. See models with `sqwrt models {id}`, pick one with `sqwrt use {id}/<model>`");
    Ok(())
}

/// Persist a freshly discovered provider with one `default` account.
pub(crate) fn save_new_provider(store: &Store, id: &str, found: Discovered, key: String) -> Result<()> {
    if id.contains('/') || id.trim().is_empty() {
        bail!("provider name must be non-empty and contain no `/`");
    }
    if id == sqwrt_providers::COMBO {
        bail!("`{id}` names chains of models; pick another name for the provider");
    }
    let mut config = store.load_config()?;
    if config.provider(id).is_some() {
        bail!("provider `{id}` already exists — add more keys with `sqwrt provider account add {id}`");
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
        println!("no providers yet — `sqwrt provider add`");
        return Ok(());
    }
    for p in &config.providers {
        println!(
            "{}  {}  {}  {} models  {:?}",
            p.id,
            p.protocol,
            p.base_url,
            p.models.len(),
            p.strategy
        );
        for a in &p.accounts {
            println!("    · {a}");
        }
    }
    if let Some(m) = &config.default_model {
        println!("\ndefault model: {m}");
    }
    Ok(())
}

pub fn remove(store: &Store, id: &str) -> Result<()> {
    remove_provider(store, id)?;
    eprintln!("removed `{id}`");
    Ok(())
}

pub(crate) fn remove_provider(store: &Store, id: &str) -> Result<()> {
    let mut config = store.load_config()?;
    let before = config.providers.len();
    config.providers.retain(|p| p.id != id);
    if config.providers.len() == before {
        bail!("no provider `{id}`");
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
                eprintln!("{}: {} models", p.id, models.len());
                config.set_models(&p.id, models);
            }
            Err(e) => eprintln!("{}: failed — {e:#}", p.id),
        }
    }
    if !touched {
        bail!("no provider `{}`", only.unwrap_or_default());
    }
    store.save_config(&config)
}

pub fn set_strategy(store: &Store, id: &str, strategy: Strategy) -> Result<()> {
    let mut config = store.load_config()?;
    config.provider_mut(id).with_context(|| format!("no provider `{id}`"))?.strategy = strategy;
    store.save_config(&config)
}

pub async fn account_add(store: &Store, provider: &str, label: Option<String>, key: Option<String>) -> Result<()> {
    if crate::signin::signs_in(provider) {
        bail!("`{provider}` accounts are added by signing in: `sqwrt provider login {provider}`");
    }
    let config = store.load_config()?;
    let p = config.provider(provider).with_context(|| format!("no provider `{provider}`"))?;

    let label = match label {
        Some(l) => l,
        None => Input::new()
            .with_prompt("Account label")
            .default(format!("account-{}", p.accounts.len() + 1))
            .interact_text()?,
    };
    if p.accounts.contains(&label) {
        bail!("`{provider}` already has an account `{label}`");
    }
    let key = match key {
        Some(k) => k,
        None => prompt_key("API key")?,
    };

    list_models(&client(), p.protocol, &p.base_url, &key, "")
        .await
        .with_context(|| format!("key rejected by {}", p.base_url))?;

    let pool_size = save_account(store, provider, &label, key)?;
    eprintln!("✓ `{label}` added to `{provider}` — pool now has {pool_size} accounts");
    Ok(())
}

/// Add an already checked key to a provider's pool; returns the pool size.
pub(crate) fn save_account(store: &Store, provider: &str, label: &str, key: String) -> Result<usize> {
    let mut config = store.load_config()?;
    let mut creds = store.load_credentials()?;
    let p = config.provider_mut(provider).with_context(|| format!("no provider `{provider}`"))?;
    if p.accounts.iter().any(|a| a == label) {
        bail!("`{provider}` already has an account `{label}`");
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
        0 => "no key".into(),
        n if n < 12 => "•".repeat(n.min(8)),
        n => format!("{}…{}", chars[..5].iter().collect::<String>(), chars[n - 4..].iter().collect::<String>()),
    }
}

/// Make `label` the account a provider tries first.
pub fn account_use(store: &Store, provider: &str, label: &str) -> Result<()> {
    let mut config = store.load_config()?;
    let p = config.provider_mut(provider).with_context(|| format!("no provider `{provider}`"))?;
    let i = p.accounts.iter().position(|a| a == label).with_context(|| format!("`{provider}` has no account `{label}`"))?;
    let a = p.accounts.remove(i);
    p.accounts.insert(0, a);
    store.save_config(&config)
}

pub fn account_remove(store: &Store, provider: &str, label: &str) -> Result<()> {
    let mut config = store.load_config()?;
    let p = config.provider_mut(provider).with_context(|| format!("no provider `{provider}`"))?;
    let before = p.accounts.len();
    p.accounts.retain(|a| a != label);
    if p.accounts.len() == before {
        bail!("`{provider}` has no account `{label}`");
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
        bail!("no matching providers — `sqwrt provider add`");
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
    config.combos.remove(name).with_context(|| format!("no chain `{name}`"))?;
    if config.default_model.as_deref() == Some(format!("{}/{name}", sqwrt_providers::COMBO).as_str()) {
        config.default_model = None;
    }
    store.save_config(&config)?;
    eprintln!("removed the chain {name}");
    Ok(())
}

/// Make or replace the chain `name`.
pub fn combo_set(store: &Store, name: &str, models: Vec<String>) -> Result<()> {
    let mut config = store.load_config()?;
    if models.is_empty() {
        bail!("a chain needs a model at least");
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) || name.is_empty() {
        bail!("a chain's name is letters, digits, `-`, `_` and `.`");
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
        eprintln!("no chains — `sqwrt combo set NAME provider/model provider/model`");
    }
    Ok(())
}

pub fn use_model(store: &Store, model_ref: &str) -> Result<()> {
    let mut config = store.load_config()?;
    if config.chain(model_ref).is_none() {
        let (p, model) = config.resolve(model_ref)?;
        if !p.models.is_empty() && !p.models.iter().any(|m| m.id == model) {
            eprintln!("warning: `{model}` is not in `{}`'s model list (try `sqwrt provider refresh {}`)", p.id, p.id);
        }
    }
    config.default_model = Some(model_ref.to_owned());
    store.save_config(&config)?;
    eprintln!("default model: {model_ref}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{id_from_url, mask_key};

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
}
