# Working on sqwrt

## Checks

CI runs these two; both must pass:

```sh
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

`cargo test -p sqwrt-cli --bin sqwrt` runs the TUI's tests alone.

Releases: `.github/workflows/release.yml` builds and publishes a pushed
`vX.Y.Z` tag (README, "Releasing"); `install.sh` and `install.ps1` at the
root install what it publishes, so asset names stay as they are.

## The TUI's snapshots

`crates/sqwrt-cli/src/tui/tests/snapshots.rs` draws every screen at three
terminal sizes and compares it with the text files in `snapshots/` beside
it. After a change to how something draws:

```sh
SQWRT_SNAPSHOTS=update cargo test -p sqwrt-cli --bin sqwrt snapshots
git diff crates/sqwrt-cli/src/tui/tests/snapshots   # read what changed
```

A new screen gets a scene there. Scenes live under `/tmp/sqwrt-snapshots`
so that the paths on screen are the same on every machine.

## Where things are in the TUI

- `tui/keymap.rs`: every key, in one table. Handlers look keys up there, and
  the hints under popups and `/help` are written from it. A new key is a
  line in that table, not a `KeyCode` match in a handler.
- `tui/screen.rs`: the popup that lists share (tabs, filter, sections,
  details). `tui/tabs.rs` says what each tab lists; `tui/app/screens.rs`
  what its rows do. A new list is a tab, not a new popup.
- `tui/app/`: the state and what changes it, a file per concern (`keys`,
  `mouse`, `events`, `session`, `providers`, `screens`, `discover`,
  `overlays`, `mention`, `aside`, `export`). New behaviour gets a file of
  its own rather than growing `mod.rs` or `keys.rs`.
- `/permissions` and `/sandbox` are the two tabs of one screen: what they
  list is `tui/permissions.rs`, what their keys change (through
  `settings.rs`, then `Saved::reload` and the shared `SandboxSlot`, MCP
  and LSP `reconfine`) is `tui/app/permissions.rs`. The approval panel's
  answers are `tui/app/approval.rs`.
- `tui/view.rs`, `tui/popup.rs`: drawing only.

Tests drive the app with real key and mouse events and read the screen; they
do not reach the network (`cfg!(test)` guards the catalogs and the clipboard).

## Sign-ins

ChatGPT, Antigravity and Kiro each have a module of their own in
`sqwrt-providers` (`chatgpt.rs`, `google.rs`, `kiro.rs`). Every other
subscription that signs in through its vendor's client is an entry in
`SERVICES` in `sqwrt-providers/src/oauth.rs`, with its `Kind` arms there for
the sign-in, renewal, headers and model list, and one `Secret::OAuth` token
for all of them. A new one also gets a `signed_in("<id>")` line in
`catalog.rs`. `tests/oauth_plan.rs` plays every vendor from one fake server
(`oauth::use_server_for_tests`).

What a plan has used of its limits (`/usage`) is a `usage` function beside
each sign-in's model list (`oauth.rs` per `Kind`, `google.rs`, `kiro.rs`),
returning `usage::Usage`; `Pool::usage` asks every account. A vendor that
tells apps nothing answers `None`.

Devin signs in there too, but answers through the Devin CLI: `devin.rs`
runs `devin acp` (the summarizer agent, in a home of its own) per request
and turns `<tool>{…}</tool>` envelopes in its answer into tool calls.
`tests/devin_acp.rs` stands a shell script in for the CLI
(`devin::use_binary_for_tests`).

## Platforms

CI runs the checks on Linux, macOS and Windows. What differs between systems
lives in `sqwrt-tools/src/platform.rs`: the shell (`Shell::get()`, Git
Bash or PowerShell on Windows), `find_program`/`resolve` (PATHEXT, so
`npx.cmd` starts), `kill_tree`, `home()`, and `shown()`, which every path
shown to the model or the user goes through (forward slashes, no `\\?\`).
Run commands through `Shell`, not `Command::new("sh")`; start programs a
user configured through `resolve`. Tests that need a Python use
`platform::PYTHON`; tests that need Unix get `#[cfg(unix)]`.

Line ends are LF everywhere (`.gitattributes`); a checkout with CRLF
breaks the snapshots.

## Auto mode

`sqwrt-core/src/risk.rs` holds the rules. `assess` judges one call;
`observe` (after a call ran) and `leak` (before one) use the session's
`Footprint` in `ToolContext`, shared with subagents: secrets read, and
files the agent wrote. A new tool that can send data out should be
`Risk::Network`, or be covered in `leak`. Every rule gets a line in the
tables of the tests at the bottom of risk.rs.

## Shared pieces

- `sqwrt-cli/src/front.rs`: what every frontend (TUI, line mode, ACP)
  reads from events: whose an event is (`Family`), what a call is about
  (`about`, `brief`, `title`, `question`). A new tool's one-line summary
  goes there, not into one frontend.
- `sqwrt-cli/src/text.rs`: `cut`, `squash`, `now`, `ago`, `age`. The TUI's
  `popup::cut` is different on purpose: it cuts by terminal width.
- `sqwrt-providers/src/signin.rs`: the loopback, random states, percent
  coding and `TokenError` every sign-in uses; `lib.rs` has `events` (the
  SSE decoder), `PartialCall`, `stream_status` (the status an error inside
  a stream means) and `explain`.
- `sqwrt-providers/tests/common`: the one fake HTTP server for the
  providers' integration tests.
- A project's hooks, `.mcp.json` servers and subagents (`.sqwrt/agents`,
  `.claude/agents`) wait for trust (`trust.rs`, `t` in their screen);
  anything new a repository can bring should too.
- Logging is the `log` facade; the file logger is `sqwrt-cli/src/logs.rs`, and
  every vendor request goes through `send`/`text` in `sqwrt-providers/src/lib.rs`.
  Never log a secret: what is logged goes through the redactor (`logs::redact`,
  with its table test), so do not format one in a way it cannot see.
- The sandbox's write list is `TOOL_DIRS` in `sqwrt-cli/src/sandbox.rs`;
  what stays read-only inside it is `KEPT`.
- `sqwrt doctor` is `sqwrt-cli/src/doctor.rs`: a new check is a function
  and a line in its `CHECKS` table. What line mode warns about at the start
  (broken hook and MCP files, what waits for trust) is `notices.rs`, which
  both read.

## Language

What the user reads is English or Russian (`/lang`); `sqwrt-cli/src/i18n/`
has the helpers and `i18n/ru/` the Russian, a table per part of the
harness. English text is its own key: wrap a literal in `t!("…")` (filled
with `t!("wrote {}", path)`), text made in another crate in `tr(&text)`,
counts in `plural(n, "{} file", "{} files")`, and add the Russian to the
table of the part you changed. What reaches the model stays English and is
not wrapped. One English text has one Russian text in all tables (a test
checks); `ru-*` snapshots show the screens in Russian.
