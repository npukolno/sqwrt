mod agent;
mod agents;
mod checkpoints;
mod context;
mod hooks;
mod providers;
mod running;
mod run;
mod sandbox;
mod sessions;
mod signin;
mod skills;
mod trail;
mod trust;
mod tui;

use std::io::IsTerminal;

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

    /// Let the agent look at the desktop and use the pointer and keyboard
    /// (Hyprland). Looking and acting ask like other tools; `sqwrt stop`
    /// interrupts it from anywhere.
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
    /// Sign in with a subscription account: `chatgpt` (Sign in with ChatGPT)
    /// or `antigravity` (Google, through the Gemini CLI client). Run again to
    /// add more accounts; they rotate when one hits its limit.
    Login {
        provider: String,
        /// Sign this existing account in again instead of adding one.
        #[arg(long)]
        again: Option<String>,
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

fn main() -> anyhow::Result<()> {
    // The sandbox helper confines itself before any thread exists, so it
    // comes before the runtime.
    if std::env::args_os().nth(1).is_some_and(|a| a == sandbox::ARG) {
        sandbox::enter(std::env::args_os().skip(2).collect());
    }
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let result = runtime.block_on(cli());
    // Dropping the sessions stops the commands they run. A read of the
    // terminal that will never return is not waited for.
    runtime.shutdown_timeout(std::time::Duration::from_secs(2));
    result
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

async fn cli() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let store = Store::open()?;
    if cli.computer {
        agent::enable_desktop(sqwrt_desktop::detect().map_err(|e| anyhow::anyhow!("--computer: {e}"))?);
    }

    match cli.command {
        None if cli.prompt.is_none() && std::io::stdout().is_terminal() && std::io::stdin().is_terminal() => {
            let _running = running::mark(&store);
            tui::run(store, cli.model, cli.yolo).await
        }
        None => {
            let _running = running::mark(&store);
            tokio::select! {
                result = run::run(&store, cli.model, cli.prompt, cli.yolo) => result,
                () = asked_to_stop() => anyhow::bail!("stopped by a signal"),
            }
        }
        Some(Command::Models { provider }) => providers::models(&store, provider.as_deref()),
        Some(Command::Use { model }) => providers::use_model(&store, &model),
        Some(Command::Combo(ComboCmd::Set { name, models })) => providers::combo_set(&store, &name, models),
        Some(Command::Combo(ComboCmd::Remove { name })) => providers::combo_set(&store, &name, Vec::new()),
        Some(Command::Combo(ComboCmd::List)) => providers::combo_list(&store),
        Some(Command::Stop) => running::stop(&store),
        Some(Command::Provider(cmd)) => match cmd {
            ProviderCmd::Add { url, key, name, protocol } => providers::add(&store, url, key, name, protocol).await,
            ProviderCmd::Login { provider, again } => {
                if !signin::signs_in(&provider) {
                    anyhow::bail!(
                        "no sign-in for `{provider}` (available: {}). Add other providers with `sqwrt provider add`",
                        signin::SIGN_INS.join(", ")
                    );
                }
                signin::login_command(&store, &provider, again).await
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
    }
}
