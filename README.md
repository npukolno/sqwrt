# myxo

A coding agent harness in Rust.

*Physarum polycephalum* is a slime mold with no brain. Put it in a maze and it
spreads into every corridor, thickens the tubes that lead to food and lets the
dead ends wither. Put oat flakes where Tokyo's suburbs are and it grows a
network close to the real rail map.

That is the idea of myxo: explore wide, reinforce what works, prune the rest.
The same goes for where it gets its intelligence: any endpoint, any number of
accounts, routed around rate limits.

## Providers

No per-vendor code and no config files to hand-edit. Give myxo a URL and a key;
it finds the API base, detects the protocol and pulls the model list.

```sh
myxo provider add --url https://openrouter.ai/api      # prompts for the key
myxo provider add --url http://localhost:11434          # ollama, no key
myxo provider account add openrouter                    # second key → pool
myxo provider strategy openrouter round-robin
myxo models openrouter
myxo use openrouter/anthropic/claude-sonnet-4.5
myxo "explain this repo"
```

A provider holds a **pool** of accounts. A rate-limited account (429) cools
down for `retry-after`; a rejected one (401/403/402) is set aside; the request
moves to the next account before any output is streamed. Strategies:
`fill-first` (default) and `round-robin`.

State lives in `$MYXO_HOME` (default `~/.config/myxo`): `config.toml` and
`credentials.toml` (mode 0600).

## Glossary

| myxo           | means                                                    |
|----------------|----------------------------------------------------------|
| plasmodium     | the main agent session                                   |
| hyphae         | subagents: child sessions with their own context and policy |
| spores         | skills: small, portable bundles of instructions          |
| roots          | MCP servers: how the organism reaches the outside world  |
| substrate      | the sandbox the agent grows in                           |

## Architecture

```
crates/
  myxo-protocol   Op (client → core) / Event (core → client), tagged by SessionId
  myxo-llm        Provider trait and provider-agnostic message types
  myxo-tools      Tool trait, registry, built-in tools
  myxo-providers  wire adapters, discovery, account pools, store
  myxo-core       agent loop, sessions, approval policy
  myxo-cli        the `myxo` binary
```

The core never talks to a terminal. It takes `Op`s and emits `Event`s, so the
TUI, a headless runner, an IDE plugin and subagents are all just clients of the
same protocol. Every event carries a session id, and subagent sessions publish
to the same bus as their parent.

## Roadmap

- [x] agent loop: streaming, tool calls, approvals, interrupt
- [x] approval policy: allow / ask / deny per risk class and per tool
- [x] built-in tools: `read_file`, `bash`
- [x] wire protocols: OpenAI-compatible, Anthropic
- [x] providers as data: URL + key, protocol and models auto-detected
- [x] account pools with failover (fill-first / round-robin)
- [ ] subscription logins (OAuth) as account type
- [ ] cross-provider fallback chains (`combo`: model A → model B → …)
- [ ] wire protocols: OpenAI Responses, Gemini
- [ ] `/connect` flow inside the TUI
- [ ] built-in tools: `edit` (str_replace), `write`, `grep`, `glob`
- [ ] TUI (ratatui)
- [ ] session persistence (SQLite), resume
- [ ] context compaction
- [ ] substrate: Landlock + seccomp sandbox for `bash`
- [ ] roots: MCP client (`rmcp`)
- [ ] hyphae: subagents
- [ ] spores: skills
- [ ] hooks
- [ ] headless mode / JSON-RPC server

## Development

```sh
cargo test
```
