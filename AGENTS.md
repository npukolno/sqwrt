# Working on sqwrt

## Checks

CI runs these two; both must pass:

```sh
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

`cargo test -p sqwrt-cli --bin sqwrt` runs the TUI's tests alone.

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
- `tui/view.rs`, `tui/popup.rs`: drawing only.

Tests drive the app with real key and mouse events and read the screen; they
do not reach the network (`cfg!(test)` guards the catalogs and the clipboard).

## Sign-ins

ChatGPT, Antigravity and Kiro each have a module of their own in
`sqwrt-providers` (`chatgpt.rs`, `google.rs`, `kiro.rs`). Every other
subscription that signs in through its vendor's client is an entry in
`SERVICES` in `sqwrt-providers/src/oauth.rs`, with its `Kind` arms there for
the sign-in, renewal, headers and model list, and one `Secret::OAuth` token
for all of them. A new one also gets a `signed_in(&SERVICES[i])` line in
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
