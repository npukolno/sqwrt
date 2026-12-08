# Changelog

What changed in each version of sqwrt. Versions before 0.8.0 were tagged
afterwards, on the commits where each step ended; their binaries were never
released and still say `0.1.0`.

## [0.8.1] - 2026-12-08

### Fixed
- On Windows, copying (ctrl+y, a selection) goes through the system's
  clipboard. A copied sign-in link used to carry an invisible character in
  front that browsers took for part of the address ("https//…", site not
  found), and short Cyrillic could come out garbled.
- MCP servers Claude Code keeps for one project (`claude mcp add` without
  `--scope`) are found on Windows too.
- An MCP server that never answers is explained by the last warning or error
  it printed, not by its last line.

## [0.8.0] - 2026-12-08

### Added
- Permission rules: `bash(npm test *)`, `edit(src/**)`, `web_fetch(domain:docs.rs)`,
  `mcp__server__*`, in allow, ask and deny lists for every project or for one.
  Deny beats ask beats allow; every part of `a && b` must match an allow rule.
  They live in the user's `settings.json` only, so a repository cannot add any.
- The approval question offers Allow, Always (saves the suggested rules, which
  `e` edits first), This session and Deny. Questions no rule can lift
  (leaving the sandbox, a secret a subagent could send out) offer only Allow
  and Deny.
- `/permissions`: the rules, to add, delete and move between lists and between
  this project and all; and the sandbox (`/sandbox`): on/off, network, MCP,
  language servers, the folders commands may write to, the servers that run
  unconfined and the folders kept from them. Changes reach running sessions
  at their next command; MCP servers whose confinement changed restart.
- Russian. `/lang` picks English or Russian and saves it; `SQWRT_LANG`
  overrides it, and the system's locale is the default. The TUI, line mode,
  ACP, `--help` and errors follow it; what the model reads stays English.
- Line mode for scripts: `--json` writes every event as a JSON line and a
  `result` object after each turn (session, finished, text, usage,
  duration); `--resume <id>` and `-c/--continue` carry a session on; the
  session id is printed at the start.
- Logs in `$SQWRT_HOME/logs`, one file a day kept for 7 days, with
  `--debug` or `SQWRT_LOG=debug|trace`: requests, retries, failover, MCP
  servers, hooks, the sandbox. Keys, tokens and secrets are redacted.
- `sqwrt doctor` checks the setup and says what to fix; `sqwrt completions
  <shell>` prints shell completions.
- Releases: binaries for Linux (x86_64, aarch64, static), macOS (x86_64,
  arm64) and Windows (x86_64) on every tag, with `install.sh` and
  `install.ps1`.

### Changed
- A one-shot `sqwrt "prompt"` whose turn fails exits with 1; a broken
  `settings.json` exits with 2.
- `settings.json` is read strictly: a typo or an unknown setting stops sqwrt
  with the file, line and column, instead of quietly falling back to looser
  defaults. `config.toml` errors say where and what to do too.
- "Always" no longer allows a whole tool for the session.

### Fixed
- `/export` writes `name-1.md` next to an existing file instead of over it.
- An unreachable provider is reported as such, not as a rejected key, and its
  retries no longer say the accounts are rate-limited.

## [0.7.0] - 2026-12-08

### Added
- Sandboxed commands may write where the user's tools keep their things
  (caches, `~/.config`, toolchains' folders, the git folder of a worktree);
  what a write there would run later stays read-only.
- A project's subagents wait for trust, like its hooks and MCP servers.

### Changed
- One shared layer for what every frontend reads from events, one SSE
  decoder, one sign-in path, one place that renews tokens (and takes a token
  another process just renewed), one fake server for the providers' tests.
- Requests share the session's history instead of copying it; tool specs are
  built once a request; screens are built once until something changes.

### Fixed
- A chain moves on when the stream itself says the provider is out.
- Emoji, flags and accents stay whole when wrapping and copying; tabs expand.
- ctrl+shift+letter works without the kitty protocol; the clipboard falls back
  to the next tool, and to `clip.exe` on Windows.

## [0.6.0] - 2026-12-08

### Added
- Windows: Git Bash or PowerShell for commands, `.cmd` launchers, CI.
- Auto mode keeps track of secrets the session read and asks before any call
  that could send them out.

### Fixed
- A no-break space no longer panics the input, and the terminal is restored
  when setup fails.
- Each subagent's approvals are answered alone, and its "always" ends with it.
- A chain moves on when a provider fails before saying anything.

## [0.5.0] - 2026-12-04

### Added
- `/usage`: what each signed-in plan has used, and a year of prompts as a grid.
- Copilot models a plan may use, and Kiro's bonus credits.
- Gemini's own API with an AI Studio key.
- What every answer cost, and on which model.
- Subagents that edit in parallel work in worktrees of their own.
- Language servers tell the model what is wrong in what it wrote.
- `sqwrt acp`: the agent of an editor that speaks the Agent Client Protocol.
- Web search through whichever engine answers, the model's own last.

## [0.4.0] - 2026-12-01

### Added
- Sign in to Kiro, and to the coding subscriptions their own CLIs sign in to.
- A Devin account, through the Devin CLI's agent over ACP.

## [0.3.0] - 2026-11-30

### Added
- Sessions are named after their first prompt.
- MCP tools that would crowd the context are held back.
- Pictures in the prompt are named, and taken off by deleting the name.
- The desktop under Hyprland, with toasts where they are seen.

### Changed
- The TUI is split by concern, with one screen for every list.

## [0.2.0] - 2026-11-29

### Added
- Tools: background commands, `todo_write`, `web_fetch` and `web_search`,
  pictures from tools, a tool that runs another, and `script` (Lua that calls
  the tools).
- The trail: files worked with and dead ends, per folder.
- The side panel, and Sqwrtik showing how the session goes.
- Screenshots in a prompt; `/rewind` to before a prompt: conversation, files
  or both.
- Model chains: when one model cannot answer, the next gets the request.
- Model lists kept fresh and filled in from models.dev; rate limits and the
  cost of a model switch shown.
- Computer use under Hyprland.
- MCP servers run in the sandbox, away from credentials; a project's servers
  wait for trust.
- `sqwrt skill` and `sqwrt mcp`: find and install skills and servers.
- Licence texts and CI.

## [0.1.0] - 2026-11-29

The first version: the agent loop with streaming, tool calls, approvals and
interrupts, and permission modes; providers as data (a URL and a key) over the
OpenAI, Anthropic and Responses protocols; account pools with failover;
sign-ins with ChatGPT and Google Antigravity; the TUI with `/providers`,
sessions and `/resume`, and context compaction; `read_file`, `bash`, `edit`,
`write_file`, `grep` and `glob`; the Landlock sandbox for `bash`; MCP servers,
subagents, skills and hooks, compatible with Claude Code's.

[0.8.1]: https://github.com/npukolno/sqwrt/compare/v0.8.0...v0.8.1
[0.8.0]: https://github.com/npukolno/sqwrt/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/npukolno/sqwrt/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/npukolno/sqwrt/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/npukolno/sqwrt/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/npukolno/sqwrt/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/npukolno/sqwrt/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/npukolno/sqwrt/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/npukolno/sqwrt/releases/tag/v0.1.0
