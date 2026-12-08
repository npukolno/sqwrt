# sqwrt

A coding agent harness in Rust.

*Physarum polycephalum* is a slime mold with no brain. Put it in a maze and it
spreads into every corridor, thickens the tubes that lead to food and lets the
dead ends wither. Put oat flakes where Tokyo's suburbs are and it grows a
network close to the real rail map.

That is the idea of sqwrt: explore wide, reinforce what works, prune the rest.
The same goes for where it gets its intelligence: any endpoint, any number of
accounts, routed around rate limits.

## Install

Linux (x86_64, aarch64) and macOS (Intel, Apple silicon):

```sh
curl -fsSL https://raw.githubusercontent.com/npukolno/sqwrt/sqwrt/install.sh | sh
```

Windows (x64; Windows on Arm runs it too), in PowerShell:

```powershell
irm https://raw.githubusercontent.com/npukolno/sqwrt/sqwrt/install.ps1 | iex
```

Each downloads the latest [release](https://github.com/npukolno/sqwrt/releases),
checks it against its SHA-256 and puts `sqwrt` in `~/.local/bin`, or
`%LOCALAPPDATA%\Programs\sqwrt` on Windows, which goes on the user's Path.
Run again, it upgrades in place. `SQWRT_VERSION=v0.8.1` installs that
release instead, `SQWRT_INSTALL_DIR` another folder. The Linux builds are
static (musl) and run on any distribution.

The archives can also be downloaded by hand: `sqwrt-<target>.tar.gz`
(`sqwrt-x86_64-pc-windows-msvc.zip` for Windows) with a `.sha256` beside
each, under `https://github.com/npukolno/sqwrt/releases/latest/download/`.

From source, with Rust 1.89 or newer and a C compiler:

```sh
cargo install --locked --git https://github.com/npukolno/sqwrt sqwrt-cli
```

## Sqwrtik

Sqwrtik is a pixel-art drop drawn with half blocks: every terminal cell holds
two pixels. He lives in the header next to the SQWRT wordmark and is the
progress indicator: he blinks and looks around when idle, glances side to side
while the model thinks, waddles while a tool runs, bounces wide-eyed when he
needs your approval, hops when a turn succeeds and melts into a puddle when it
fails. Click him and he squishes. He and the wordmark share one blue-to-cyan
gradient on truecolor terminals and fall back to your terminal's light blue.

He also shows how the session is doing:

- He gets rounder as the context fills: slim below 40 %, plump to 65 %,
  round to 80 %, and stuffed from 80 %, where compaction starts. After
  compaction he is slim again.
- At xhigh and max effort he glances and waddles faster and sweats; at low
  effort he takes his time.
- Each running subagent is a small drop at his feet, three at most and
  `+n` for the rest.

When the header scrolls out of view he follows you: to the foot of the side
panel when it shows, otherwise as one row (his eyes) at the start of the
status line.

## Side panel

Terminals 120 columns wide or more get a panel right of the transcript, as in
opencode: the session's title (the model names it after the first prompt,
which stands in until then), the context used against
the window (the model, effort and plan are on the status line), the MCP
servers with their state (click one to open it in `/mcp`, click the header
to fold the list), and the
todo list and tokens spent when there are any, with the share of the
account's rate limit that is left where the provider's responses say
(OpenAI's and Anthropic's headers). ctrl+b hides or shows it for the rest
of the run, down to 80 columns (in tmux, press ctrl+b twice).

Switching models in the middle of a conversation leaves a note of what it
costs: the new model reads everything so far anew and uncached, the
earlier model's reasoning is not passed on, and a conversation larger than
the new window is compacted first.

## Platforms

sqwrt is built and tested on Linux, macOS and Windows; macOS works like
Linux without the sandbox.

- **Linux** has everything: the Landlock [sandbox](#sandbox), `sqwrt stop`
  and, under Hyprland, [computer use](#computer-use).
- **Windows** runs commands, hooks and `!command` with Git Bash when Git for
  Windows is installed (found beside `git`, never WSL's `bash.exe`), else
  with PowerShell, and the model is told which. `SQWRT_SHELL` names
  another. There is no sandbox, so the permission modes are all that stands
  between the model and the machine, and in auto mode every PowerShell
  command is asked about: the rules read the shell's language only.
  `npx`, `uvx` and other `.cmd` launchers of MCP and language servers are
  found through `PATHEXT`; paths are shown to the model with forward
  slashes; `sqwrt stop` is not there (no signals), esc in sqwrt is.

## Usage

`sqwrt` opens the TUI. Add a provider with `/providers` (URL + key), pick a
model, and you are in. Dialogs are popups; everything can be clicked, rows
follow the mouse and the wheel scrolls.

Things that come as lists share three screens with tabs: **extensions**
(servers, skills, subagents, hooks, and Discover to find and install more),
**resume** (History: this session's prompts to go back to and the folder's
other sessions; Memory: instructions, remembered facts and the trail) and
**tasks** (subagents at work, commands in the background) and **usage**
(Limits and Activity, below). Every list works
the same: ↑↓, pgup/pgdn and home/end move, ← → (or a digit) change the tab,
`f` filters, enter does what the row is for, esc takes back one step at a
time. The line under a list tells the keys of the selected row; all of them
are in `/help`, written from the table the keys are looked up in.

Keys are bound by where they are on the keyboard, so they work with the
Russian layout on: ctrl+л is ctrl+k, `а` in a list is `f`, `н` answers yes.

| key                  | does                         |
|----------------------|------------------------------|
| enter                | send                         |
| ↑ · ↓                | past prompts and commands, from every session |
| shift+enter · ctrl+j | newline                      |
| esc · ctrl+c         | interrupt the agent          |
| ctrl+k               | find anything by a few letters: a command, a skill, a model, a session |
| `@`                  | name a file of the folder, found by its letters |
| `!command`           | run a command yourself; the model reads its output with your next prompt |
| ctrl+g               | write the prompt in `$VISUAL` or `$EDITOR` |
| ctrl+p · `/model`    | pick model (keeps history)   |
| ctrl+t · `/effort`   | how hard the model thinks, kept per model |
| `/providers`         | add providers, manage keys, strategy, models |
| `/new`               | start a fresh session        |
| `/resume`            | pick up a past session from this folder; → for memory |
| `/compact [focus]`   | summarize the conversation to free context |
| `/rewind`            | go back to before a prompt: conversation, files or both |
| `/diff`              | what changed in the files since the session began (`d` in `/rewind`: since that prompt) |
| `/memory` · `# fact` | instructions and remembered facts |
| `/trail`             | files the agent worked with, what failed |
| `/skills` · `/name`  | list skills, run one             |
| `/agents`            | subagents the model can start |
| `/mcp`               | MCP servers, their tools, reconnect |
| `/hooks`             | hooks and whether they are on |
| `/discover`          | search skills.sh and the MCP registry, look at a find, install it |
| `/tasks`             | subagents at work and background commands; `k` kills one |
| `/usage`             | what each signed-in plan has used of its limits; `r` asks again |
| `/stats`             | the prompts of the last year as a grid of days, over every folder |
| `/copy` · `/export [file]` | the last reply to the clipboard · the conversation to a Markdown file |
| alt+↑ · alt+↓        | from prompt to prompt in the transcript |
| ctrl+f               | search the transcript        |
| pgup · pgdn          | scroll; the prompt being answered stays pinned to the top |
| ctrl+o · click       | expand tool output, what the model thought, and errors that came as a page of JSON |
| ctrl+b               | side panel                   |
| drag                 | select transcript text; it goes to the clipboard at once |
| ctrl+v · drop a file | attach a screenshot or image  |
| y · a · s · n        | allow / always / this session only / deny a tool; e edits the rules "always" keeps |
| `/permissions` · `/sandbox` | the saved rules, and the sandbox's settings |
| shift+tab            | cycle the permission mode    |

`sqwrt acp` is the agent of an editor that speaks the [Agent Client
Protocol](https://agentclientprotocol.com) (Zed and others), on stdin and
stdout: each of the editor's sessions is a sqwrt session in the folder it
names, with the providers, pools, tools, MCP servers, hooks and sandbox of
the TUI, saved so that the editor can load it again. The answer and the
thinking stream as they come, each tool call shows with its state (an edit
as a diff, the todo list as the plan), a call that needs a yes is asked
with the editor's permission prompt, and the permission modes are the
session's modes (bypass only with `--yolo`). In Zed:

```json
{ "agent_servers": { "sqwrt": { "command": "sqwrt", "args": ["acp"] } } }
```

A new session starts by saying where things stand: the branch, what is
connected, and the last sessions of the folder, each a click away. The
terminal's title tells whether sqwrt is at work or waits for you, and when
the terminal is out of focus a notice goes to the desktop (OSC 9 and the
bell) once it needs an answer or is done.

### Language

sqwrt speaks English or Russian. `/lang` picks one and saves it as
`"lang"` in `$SQWRT_HOME/settings.json`; `SQWRT_LANG=ru` overrides it for
one run, and with neither sqwrt follows `LC_ALL`, `LC_MESSAGES` or `LANG`.
The TUI, line mode, ACP, `--help` and the errors sqwrt shows follow it.
What the model reads (prompts, tool descriptions and results) stays
English.

### Line mode

`sqwrt "prompt"` runs once with plain output, for scripts and pipes: the
answer alone on stdout, what happens on the way (calls, retries, an account
taking over) on stderr. Without a prompt, and with stdin or stdout not a
terminal, it reads one prompt per line from stdin. It starts by telling
the session's id on stderr (`session 01a2…`); `--resume <id>` (the whole
id or its start) carries that session on, `-c`/`--continue` the latest one
of the folder:

```sh
sqwrt "find the flaky test"
sqwrt -c "now fix it"
```

A call that needs a yes asks on stderr and reads the answer from stdin; with
stdin closed it is denied (`--yolo` asks nothing).

`--json` makes stdout JSON Lines, also on a terminal: every event as the
core sends it (subagents' too, each with its own `session`), and when a turn
of the main session ends a `result`:

```json
{"session":"01a255ce-…","type":"session_started","parent":null}
{"session":"01a255ce-…","type":"text_delta","text":"Let me look. "}
{"session":"01a255ce-…","type":"tool_call_begin","call_id":"c1","tool":"read_file","input":{"path":"a.txt"}}
{"session":"01a255ce-…","type":"tool_call_end","call_id":"c1","output":"hello","is_error":false}
{"session":"01a255ce-…","type":"tokens","input":1000,"output":10,"cache_read":0,"cache_write":0}
{"session":"01a255ce-…","type":"text_delta","text":"done"}
{"session":"01a255ce-…","type":"turn_complete"}
{"type":"result","session":"01a255ce-…","finished":true,"text":"done","usage":{"input":2000,"output":20,"cache_read":0,"cache_write":0,"cost_usd":0.00202},"duration_ms":1830}
```

`text` is what the main session said after its last tool call; `usage`
counts every response of the turn, subagents' included, and has `cost_usd`
when the model has a price; a turn cut short has `finished: false` and its
`reason`. Nothing else goes to stdout. stderr keeps what is for a person
(broken hooks or servers, the approval question) and leaves out what the
lines already tell. Reading prompts from stdin, there is a `result` after
every turn.

The exit status: 0 when the turn finished, 1 when it was cut short (an
error, an interrupt, a signal) or sqwrt failed, 2 when its settings do not
parse.

### Logs

Nothing is logged unless asked for. `--debug` writes a log at the `debug`
level and says where it is; `SQWRT_LOG=error|warn|info|debug|trace` picks
the level instead (the more talkative of the two holds). The log is a file
a day, `$SQWRT_HOME/logs/sqwrt-YYYY-MM-DD.log`, one entry a line:

```
2026-12-08T14:03:05.123Z DEBUG sqwrt_providers: POST https://api.openai.com/v1/chat/completions · model gpt-5 · openai-compatible · account openai/default
2026-12-08T14:03:05.912Z DEBUG sqwrt_providers: 200 OK from POST https://api.openai.com/v1/chat/completions in 789 ms
```

`info` has sessions starting and ending, MCP servers starting, connecting
and exiting, and the sandbox; `debug` adds every request to a vendor (its
model, protocol and account, the status and the time it took), retries,
failovers and cooling accounts, sign-in renewals, broken streams, hook runs
with their exit codes and times, and what MCP servers print on stderr;
`trace` adds the headers and bodies sent and the bodies and server-sent
events received, each cut at 64 KB. Other libraries' messages are kept
from `warn` up. Files older than a week are removed at every start.

Every line is redacted before it is written: the values of headers,
JSON fields, query and form parameters and command options whose names
hold `key`, `token`, `secret`, `auth`, `cookie`, `password` or `credential`
(`Authorization`, `x-api-key`, `api_key`, `access_token`, `refresh_token`,
`id_token`, `client_secret`, `?key=`…), what follows `Bearer` or `Basic`,
and anything shaped like a key sqwrt knows (`sk-ant-…`, `ghp_…`, private
keys) become `«redacted»`. The environment MCP servers get is never logged.

### Doctor

`sqwrt doctor` tells whether sqwrt can work here, a line a finding: ✓ is
fine, ! works but is worth a look, ✗ is broken, and under each ! and ✗
what to do about it. It looks at the version and the system, the shell
commands run in (PowerShell on Windows is a !: auto mode cannot read it,
and Git for Windows brings a bash), `$SQWRT_HOME` and its `settings.json`,
`config.toml` and `credentials.toml` (on Unix, whether others can read
the secrets), the providers and whether each has an account with
credentials, a model list and no sign-in that expired for good, the
default model as a session would resolve it, the sandbox (Landlock and its
ABI on Linux, the network setting), git, the language servers installed
and those the project would want, MCP files, hooks and subagents (broken
ones, and the project's waiting for trust), the logs and the language and
where it came from. It runs when `settings.json` is broken too: that is one
of the things it tells.

```
✓ version           sqwrt 0.8.1 · linux x86_64
✓ shell             commands run in /usr/bin/bash
✓ settings.json     reads
✗ providers         none configured
                    → add one: `sqwrt provider add --url URL` with a key, `sqwrt provider login NAME` with a subscription, or /providers in the TUI
! model             no default model
                    → set one with `sqwrt use provider/model`, or pick one with ctrl+p in the TUI
…

1 problem, 1 warning
```

It starts nothing and asks nobody; `--online` also asks every provider for
its models, at most 15 seconds each, to see that it answers and takes its
key (keys are never shown). The exit status is 1 when something is ✗,
0 otherwise.

### Shell completions

`sqwrt completions bash|zsh|fish|powershell|elvish` prints the completion
script for that shell; `sqwrt completions --help` says where each shell
looks for it:

```sh
sqwrt completions bash > ~/.local/share/bash-completion/completions/sqwrt
sqwrt completions zsh > ~/.zfunc/_sqwrt        # with fpath=(~/.zfunc $fpath) before compinit
sqwrt completions fish > ~/.config/fish/completions/sqwrt.fish
```

In PowerShell, a line in `$PROFILE`:
`sqwrt completions powershell | Out-String | Invoke-Expression`. The script
is written from the English command, so it stays right whatever language
sqwrt speaks.

### Tools

The model reads with `read_file`, `glob` and `grep`, changes files with
`edit` and `write_file`, runs commands with `bash`, and has a few more:

- After `edit` and `write_file` the file goes to the language server an
  editor would run for it, when it is installed (rust-analyzer,
  typescript-language-server, basedpyright or pyright or pylsp, gopls,
  clangd), and the errors it reports come back with the result, so the
  model fixes them before it moves on. A server starts the first time a
  file of its language and project is read or written, runs confined like
  an MCP server (it builds the project) and lives as long as the folder's
  sessions; one that has said nothing within four seconds holds nothing
  up. `{"lsp": {"enabled": false}}` in settings.json turns them off.

- `bash` with `"background": true` starts a dev server, a watcher or a long
  build and returns an id such as `shell_1` at once. `bash_output` reads
  what it printed since the last look, and its exit code once it ends;
  `kill_shell` stops it and everything it started. Up to 30 kB of unread
  output is kept, the latest. Background commands go through the same
  sandbox and approval as any other and are killed when the session ends.
  A command run the usual way is stopped with everything it started when
  it times out or you interrupt it, and does not wait for a child it left
  printing behind: that child is stopped too, so a server belongs in
  `background`.
- `script` runs a Lua 5.4 program the model writes that calls its other
  tools: `tools.grep{ pattern = "TODO" }` and so on, each returning the
  tool's text, or `nil` and the reason when it fails or is refused. It is
  for work of many calls whose results the model need not read one by one,
  such as a loop over files: only what the script prints and returns
  enters the conversation. Every call goes through the same hooks,
  permission mode and approvals as a call of the model's own, so a script
  can do no more than the model could. It has no `io`, `os` or `require`,
  and is stopped after 200 calls, 10 minutes or 64 MB.
- `web_fetch` reads a public http(s) page as Markdown, and text or JSON as
  it is: 20,000 characters by default, up to 100,000 with `max_chars`. It
  follows up to 5 redirects, gives up after 30 s and reads at most 5 MB.
  Localhost, private networks and link-local addresses (cloud metadata) are
  refused, also behind a redirect or a DNS name, and proxy variables are
  ignored so a proxy cannot reach them instead.
- `web_search` returns the top 8 results (title, URL, snippet) from the
  first of these that finds something: Brave Search when
  `BRAVE_SEARCH_API_KEY` is set; a SearXNG instance when
  `SQWRT_SEARXNG_URL` names one (its root URL; it may be on localhost, and
  `json` must be in `search.formats` of its `settings.yml`); DuckDuckGo's
  HTML page, which needs nothing but answers an address that searched
  often with a bot check for a while; and last the session's model with
  its provider's own search, when it has one: Anthropic and Claude plans,
  the Responses API (OpenAI, ChatGPT plans, xAI) and Gemini models (AI
  Studio keys, Antigravity). That last one is a request to the model like
  any other and counts against its plan; its results are the pages the
  model cited, with what it made of them. When none answers, each one's
  error is shown.
- `todo_write` keeps the model's task list for multi-step work. Each call
  sends the whole list, and its card shows as a checklist: ☐ pending,
  ▸ in progress, ☑ done.

Pages and results start with a line telling the model they are untrusted
data, not instructions. `web_fetch` and `web_search` ask in default mode,
since a URL or a query can carry data out, and run without asking in auto
and plan mode until the session has read a secret (see
[Permission modes](#permission-modes)). `bash_output`, `kill_shell` and `todo_write` never ask.

### Context

The status line shows how full the model's context is. At 80 %, or sooner
when the reply's own limit needs the room (the high efforts), sqwrt has
the model summarize the conversation (request, decisions, files, errors,
where it stopped, next steps) and carries on from the summary, mid-task if
need be; a prompt the API rejects as too long is compacted and retried once.
`/compact` does it on demand, `/compact keep the API notes` says what to
keep. The summary shows as a card you can open. Windows come from the
providers' model lists, else from what models.dev says of the same model at
the providers that serve it (most of them; a local server gets nothing);
128k is assumed when neither says. When the system prompt and the tools
fill most of the context themselves, nothing is compacted: a summary could
free nothing and would only lose the conversation.

### Rewind

`/rewind` lists this session's prompts, newest first. Enter goes back to
before the selected one: the conversation from it on is forgotten, the
project's files return to how they were then, and the prompt is back in the
input to be asked differently. `c` takes back the conversation only, `r`
the files only; the model is then told that the files changed under it.

Files are saved at every prompt, whatever changes them afterwards: the
file tools, a shell command, a subagent or you. So a rewind also undoes
your own edits made since; what the files were just before it stays in the
list, and going back to that undoes the rewind. The snapshots live in a
git repository of sqwrt's own under `$SQWRT_HOME/projects`, with your
project as its work tree: your repository, its index and its history are
not touched, and a commit the agent made stays in your history. Ignored
files (build output) are neither saved nor restored, and outside a git
repository only the conversation can be rewound. A compaction keeps the
files of earlier prompts but not their conversation, and a resumed session
can go back only to prompts typed since the resume.

### Images

Paste a screenshot with ctrl+v (sqwrt reads the clipboard through
`wl-paste` or `xclip`, on Windows through PowerShell), or drop image files on the terminal: their paths
arrive as a paste and are attached instead of typed. An attached picture's
name, `[Image #1]`, `[Image #2]` and so on, is typed into the prompt where
the cursor is, and its thumbnail shows above it. The name is one piece:
the cursor steps over it, and backspace or delete takes it out whole, which
takes the picture off. What is sent is numbered anew in the order the
prompt names the pictures. PNG, JPEG, GIF and WebP up to 5 MB, sent inline
in every protocol.

Pictures are drawn with the terminal's own graphics where it has them
(kitty, sixel, iTerm2) and with half blocks elsewhere. What a tool handed
over, a screenshot or an image it read, shows in its card, so you see what
the agent sees; a click on any picture shows it as big as fits.

Tools hand pictures over too: `read_file` on an image file shows it to the
model, and so does an MCP tool that answers with one. A model whose list
says it takes no pictures (OpenRouter says) gets a line in their place
instead of an API error; where the list does not say, they are sent.
Saved sessions keep pictures as files in `images/` beside them.

### Computer use

Under Hyprland the agent has two more tools: `screenshot` to look at
your desktop and `desktop` to use the pointer and keyboard on it (click,
type, keys, scroll, focus a window). It sees a picture scaled to 1280
pixels on its longer side, with the pointer and the windows listed, and
every action answers with a new picture. Subagents do not get these tools.
`sqwrt --computer` refuses to start where they cannot be had.

Looking asks once in default mode and is free in auto and plan mode;
acting asks in every mode until you allow it for the session, and never
runs in plan mode. `sqwrt stop` interrupts every running sqwrt, as esc
does: bind it to a key in the compositor, since the terminal sqwrt runs
in will not have the focus while the agent works elsewhere.

```
bind = SUPER, Escape, exec, sqwrt stop
```

Hyprland only for now, through `hyprctl`, `grim`, `wtype` and `ydotool`
with its daemon. There is no isolation: the agent acts on your real
session, with whatever is open in it. The pointer and the focus are the
ones you use, so keep your hands off the mouse and keyboard while it
acts: move the mouse and its click lands elsewhere, change the focus and
what it types goes to the window you chose.

### Thinking

What a model shows of its thinking is in the conversation where it
happened: `Thinking` with the seconds while it goes on, `Thought · 3.3s`
once the answer or a tool call follows. A click opens it, ctrl+o opens all
of them. Anthropic's thinking, `reasoning_content` of OpenAI-compatible
servers and the summaries of the ChatGPT plan are shown; a model that keeps
its reasoning to itself shows nothing.

### Effort

`/effort` (or ctrl+t, or a click on the status line) sets how hard the
model works: `low`, `medium`, `high`, `xhigh` or `max`, or `auto`, which
sends nothing and leaves it to the model's own default. Each model keeps
its own setting in `config.toml`, so switching models switches efforts;
subagents on the same model share it. `/effort high` sets it by name.
sqwrt sends it as `output_config.effort` to Anthropic, `reasoning.effort`
to the Responses API and ChatGPT plans, `reasoning_effort` to
OpenAI-compatible servers, and as a thinking level (Gemini 3 and later) or
budget (Gemini 2) to Google. `xhigh` and `max` raise the output limit to
32k and 64k tokens, since thinking counts toward it. The levels shown are
the ones the model list declares (Anthropic and OpenRouter say, refreshed
in `/providers`); where it does not, all five are offered and a level the
model refuses comes back as the API's error.

### Instructions and memory

sqwrt reads `AGENTS.md`, `SQWRT.md` or `CLAUDE.md` from the launch directory
and every parent up to the repository root, plus `$SQWRT_HOME/SQWRT.md` for
all projects, into the system prompt. Memory is sqwrt's own and stays out of
the repository: the agent saves facts with its `remember` tool, you add one
with `# fact` (this folder) or `## fact` (everywhere) in the prompt, and
`/memory` shows what is loaded and forgets what is stale.

### Trail

The mold leaves slime where it has searched and does not search there
again. sqwrt does the same from what the agent does, not from what it
chooses to remember: every file read, edited or found by a search, every
command that exited non-zero with its first error lines, every failed tool
call and turn that ended early goes on the folder's trail
(`$SQWRT_HOME/projects/<folder>/trail.json`). Use thickens an entry (a read
adds 1, an edit 3, a search hit ¼) and time thins it: files lose half their
weight in two weeks, failures in a month, and what falls below the floor is
dropped. A command that fails and later succeeds was a step, not a dead
end, and comes off. The model adds what no exit code shows with
`mark_dead_end` (what was tried, why it did not work). Each session starts
with the strongest files and open dead ends in its system prompt; `/trail`
shows them with their weight and forgets one with `d`.

### Skills

Skills are folders with a `SKILL.md` (frontmatter `name` and `description`,
then instructions), the same format Claude uses. sqwrt looks in
`.sqwrt/skills` of the project, `$SQWRT_HOME/skills`, and for compatibility
`.claude/skills` and `~/.claude/skills`. The model sees the list and loads
one with its `skill` tool when it fits; you run one with `/name what for`,
and `/skills` lists them.

Skills others have written install from the git repository they live in:

```sh
sqwrt skill find rust                 # searches skills.sh
sqwrt skill add apollographql/skills rust-best-practices
sqwrt skill add ./their-skills --all  # or a folder, or any git URL
sqwrt skill list                      # what is in use, and where from
sqwrt skill update                    # fetch them again, take what changed
sqwrt skill remove rust-best-practices
```

`add` shows each skill, how many files and scripts it brings and where it
will go, and asks: a skill is instructions the model follows. They go to
`$SQWRT_HOME/skills`, or the project's `.sqwrt/skills` with `--project`;
`--ref` takes a branch, tag or commit. Links in a skill are not brought
along. Each installed skill keeps a `.sqwrt-source.json` with its
repository, commit and a hash of its files, so `list` says when one was
changed here and `update` says before it overwrites that. Skills you made
yourself are never replaced or removed by these commands.

### Subagents

The model hands self-contained work to a subagent with its `task` tool: a
session of its own with a fresh context that returns one report, so the
main context stays small. Several `task` calls in one response run in
parallel (so do reads and searches). A subagent's tool calls show under its
task's card while it works and fold into it when done; its approvals come
to you as usual, and the permission mode, interrupts and "always allow"
carry over. Subagents cannot start subagents.

Subagents that change files at the same time get `isolation: "worktree"`:
each works in a git worktree of its own under `.sqwrt/worktrees/` (kept out
of the project's status), made from the files as they are, uncommitted
changes to tracked files included. One that changed nothing leaves no
trace; one that did leaves its worktree and branch, and its report ends in
a diffstat and the command that applies its changes to the folder.

Two are built in: `general-purpose` and the read-only `explore`. Define
more as Markdown files in `.sqwrt/agents/` or `$SQWRT_HOME/agents/` (Claude
Code's `.claude/agents/` work too): frontmatter `name`, `description`,
optional `tools` (sqwrt's or Claude's names) and `model`
(`provider/model`), then the instructions. `/agents` lists them.

The project's definitions come with the repository and could replace a
built-in, pick a model or use what you always allowed, so like its hooks
the model is not offered them until you press `t` in `/agents`; changing
them asks again. A session keeps the agents it started with, so trusted
ones join from the next (`/new`).

A subagent runs on the session's model unless its definition names
another. Say which model you want for a piece of work ("search with
`or/small`") and the model passes that on with the task; it does not pick
models by itself, and only one of a connected provider's is accepted.

### MCP servers

Servers come from the project's `.mcp.json` (at the repository root) and
`$SQWRT_HOME/mcp.json`, in the format Claude Code uses; a project server
replaces a user one of the same name. `${VAR}` and `${VAR:-default}` expand
from the environment.

Servers you gave your other tools work here too: sqwrt reads the lists of
Claude Code (`~/.claude.json`, with what it keeps for this project alone),
Claude Desktop, Codex (`~/.codex/config.toml`), Cursor, opencode, Gemini
CLI, Antigravity, Kiro, Windsurf, VS Code and Zed from your home folder.
They are yours, so they start at once like sqwrt's own, and `/mcp` says
which tool each is from. A server of sqwrt's own keeps its name over
another tool's. Space on a server in `/mcp` turns it off, or on again,
whichever list it is from: sqwrt writes that down in its own `mcp.json`
(`"disabled": true` under the server's name), so it stays off the next
time. `"others": false` beside `mcpServers` turns all of the other tools'
off. What a repository brings for those tools
(`.cursor/mcp.json` and the like) is not read.

```json
{ "mcpServers": {
    "files": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "."] },
    "docs":  { "type": "http", "url": "https://example.com/mcp", "headers": { "Authorization": "Bearer ${TOKEN}" } }
} }
```

stdio and streamable HTTP servers work; OAuth logins and the old SSE
transport do not yet. Servers connect in the background and their tools join
the agent as `mcp__server__tool` once ready. A tool the server marks
read-only runs like `read_file`; every other one asks unless you approved it
or bypass is on. `/mcp` shows each server's state, tools or error, and
reconnects one with enter.

Some servers bring hundreds of tools with long definitions, and every
request carries the tools it offers. When the servers' tools would take
more than a tenth of the model's window, or 25k tokens, they are held back:
`tool_search` lists their names by server, and the model loads the ones it
needs by name (`select:mcp__server__tool`) or by a few words. A loaded
tool goes with every request from then on, and stays loaded when the
session is resumed. A one-shot `sqwrt "prompt"` waits up to 30 s for
servers before it starts.

A project's `.mcp.json` is code from the repository, so its servers stay
off, and its `${VAR}`s unread, until you press `t` in `/mcp`; changing the
file asks again.

On Linux a server that is a command runs sandboxed: see [Sandbox](#sandbox).

Servers can be found in the [MCP registry](https://registry.modelcontextprotocol.io)
and added from it:

```sh
sqwrt mcp find postgres               # by name
sqwrt mcp add io.github.acme/postgres # into $SQWRT_HOME/mcp.json
sqwrt mcp add io.github.acme/files -- /srv/data   # with arguments of its own
sqwrt mcp list
sqwrt mcp remove postgres
```

`add` writes the entry for you, pinned to the version the registry lists:
`npx -y pkg@1.2.0` for npm, `uvx pkg==1.2.0` for PyPI, `docker run` for an
image, or the URL of a server its makers run (`--remote` prefers that).
It shows the entry, the source repository and the environment variables
the server wants, warns when the version is less than a week old, and
asks. Secrets a remote server needs are written as `${VAR}`, to be read
from the environment. `--project` writes the project's `.mcp.json`, `--as`
picks the name. The registry lists what anyone publishes; it is not a
review. `SQWRT_MCP_REGISTRY` points at another registry with the same API.

The same from inside: `/discover` asks skills.sh and the registry for what
you type, enter on a find shows what `add` would show, and enter there
installs it for you (not for the project). A skill can be used at once; a
server starts with the next sqwrt.

### Hooks

Hooks are shell commands run at points of the agent loop, configured as in
Claude Code, so its hook scripts work here: `SessionStart`,
`UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `Stop`, `SubagentStop` and
`PreCompact`. They live in `$SQWRT_HOME/settings.json` and the project's
`.sqwrt/settings.json` / `.sqwrt/settings.local.json`.

```json
{ "hooks": { "PreToolUse": [
    { "matcher": "Bash|Edit", "hooks": [{ "type": "command", "command": "./scripts/guard.sh", "timeout": 30 }] }
] } }
```

A hook gets the event as JSON on stdin (`tool_name`, `tool_input`,
`prompt`, …; tools go by Claude's names, `Bash`, `Edit`, `Write`, and
matchers accept either). Exit 2 blocks with stderr as the reason, exit 0
may print JSON: `permissionDecision` allow / ask / deny, `updatedInput`,
`additionalContext`, `decision: "block"`, `continue: false`,
`systemMessage`. Plain stdout of `UserPromptSubmit` and `SessionStart`
joins the prompt. Matching hooks run in parallel, 60 s each by default.

Project hooks are code from the repository, so they stay off until you
press `t` in `/hooks`; changing them asks again.

### Sandbox

On Linux, `bash` commands run confined by Landlock: they read anything but
write only to the project and the git folder it commits into (elsewhere
for a linked worktree or a submodule), temp folders, `/dev`,
`$XDG_RUNTIME_DIR`, and what the user's tools keep at home: `~/.cache`,
`~/.config`, `~/.local/share`, `~/.local/state`, `~/.ssh/known_hosts`,
`~/.docker`, and the folders of cargo, npm, pnpm, bun, yarn, deno, uv,
pipx, poetry, mise, nvm, volta, pyenv, rbenv, gem, go, gradle, maven,
sbt, dotnet, cabal, stack, julia, mix and terraform. A tool's folder that
is not there yet is made when the tool is installed, so its first run can
write there. What a write would run later stays as it is, even inside
those folders: autostart, user services, `environment.d`, git's and
fish's config, the folders of logins, and sqwrt's own, whose settings
could loosen the sandbox; so do shell rc files and the rest of `~/.ssh`.
New folders right in `~/.config` or `~/.local/share` cannot be made, only
written in the ones there. sqwrt starts itself as a small helper
that restricts itself and then becomes the command, so nothing needs
installing; the welcome line says `sandboxed` when the kernel enforces it.
When a command needs more, the model can rerun it with `"sandbox": false`,
which is asked about every time, even for an "always allowed" `bash`,
unless bypass is on, and neither an earlier "always" nor a hook's yes
lifts that. File tools and hooks are not confined; permission modes cover
the file tools.

macOS and Windows have no sandbox yet: the welcome line says so, and
`bash` runs with the user's rights.

MCP servers that are commands (`npx …`, `uvx …`) run in the same sandbox
and, being other people's code, are also kept from reading where logins
live: sqwrt's own folder, `~/.ssh`, `~/.gnupg`, cloud and `gh` logins,
browser profiles, shell history and the like. `/mcp` marks such a server
`sandboxed`. They keep the network, whatever `"network"` says: most need
it. A server that has to write elsewhere or read one of those folders
fails with "Permission denied"; add the folder to `"writable"`, or name
the server in `"unconfined"` to run it as before. This narrows what a
server can reach; it is not a jail. A server still has the environment
sqwrt was started with and can talk to local sockets such as the ssh
agent, and the folders around a hidden one (`~`, `~/.config`) can be
passed through but not listed.

Settings live in `$SQWRT_HOME/settings.json` only, so a repository cannot
loosen its own sandbox:

```json
{ "sandbox": { "enabled": true, "network": true, "writable": ["~/notes"],
               "mcp": { "enabled": true, "hidden": ["~/keys"], "unconfined": ["browser"] } } }
```

`"network": false` also blocks outgoing TCP connections for `bash`
(Landlock ABI 4, Linux 6.7+). A server can still start, but Landlock
cannot tell localhost apart, so connecting to it fails too: a test suite
that talks to its own servers needs the network. `"hidden"` adds to what servers may not read.

`/sandbox` (the Sandbox tab of `/permissions`) changes all of this without
opening the file: space turns `enabled`, `network`, `mcp.enabled` and
`lsp.enabled` off and on, `a` or the `+` row adds a folder or a server to
a list, `d` twice takes one out. A change applies at once: the next command
of every running session runs in the new sandbox, and the model is told
of it with its next request; MCP servers and language servers whose
confinement changed start again in it. On macOS and Windows the tab says
there is no sandbox there, and still keeps the settings for Linux.

### Permission modes

shift+tab cycles how tool calls get permission; the mode shows at the start
of the status line (click it to cycle) and colours the prompt's border.

| mode     | does                                                              |
|----------|-------------------------------------------------------------------|
| default  | reading is free; writing, running commands and the web ask        |
| auto     | runs what looks safe, asks before risky commands and says why     |
| plan     | read-only: the agent investigates (web too) and proposes a plan   |
| bypass   | everything runs without asking — only with `--yolo`, which starts in it |

Auto mode's rules ask about `sudo`, `rm -r`, piping into a shell, `git push`,
`git reset --hard` and other history rewrites, system tools (`chmod`, `dd`,
`systemctl`, package managers, `ssh`/`scp`…), global installs, code handed
to an interpreter (`python -c`), `curl` sending a local file and anything
that writes outside the project. They read a command the way a shell does:
quotes, `$(…)`, here-documents, and the script of `sh -c '…'` like the
command itself, and follow `cd`: `cd ~ && rm .bashrc` is a write outside
the project. `sed -i` and `perl -i` count as writes to the files they name,
and putting a command's output into a request (`curl -d "$(cat …)"`) asks
like sending a file. Running a file the agent itself wrote in this session
(`python3 gen.py`, `./run.sh`) asks too: its code was never shown for a
yes. They are plain rules, not a sandbox.

Reading is free and the web is free in auto and plan mode, which is safe
only while nothing secret has been read. So sqwrt keeps track: once the
session (or one of its subagents) reads a `.env`, a key or a login file
(`~/.ssh`, `~/.aws`, `credentials.json`, `*.pem`…), dumps the environment
(`env`, `printenv`, `echo $API_KEY`) or gets back what looks like a token
(`ghp_…`, `sk-ant-…`, `AKIA…`, a private key), every call that could send
it out asks, in every mode but bypass and whatever was always allowed
before: `web_fetch`, `web_search`, MCP tools, and commands that talk to the
network, name a URL or hand code to an interpreter. The question says what
was read; "always" lets such calls go for the rest of the session.

**Rules** say what runs, what asks and what never runs, whatever the mode
would do. They live in your `$SQWRT_HOME/settings.json` only, for every
project or for one (by its repository's root), so a repository cannot
allow its own commands:

```json
{ "permissions": {
    "allow": ["bash(npm test *)", "web_fetch(domain:docs.rs)", "mcp__github__*"],
    "ask":   ["bash(git push *)"],
    "deny":  ["bash(rm -rf *)", "read_file(.env)"],
    "projects": { "/home/me/app": { "allow": ["edit(src/**)", "bash(cargo *)"] } } } }
```

A rule is a tool's name (`*` matches any run of characters:
`mcp__github__*`), or a tool with a pattern. `bash(…)` is a glob over one
simple command, where a trailing ` *` also matches the command alone
(`npm test *` covers `npm test`). `edit(…)`, `write_file(…)` and
`read_file(…)` take a glob over the path from the project's root
(`src/**`), or absolute, or from `~/`. `web_fetch(domain:docs.rs)` is the
host and its subdomains, `web_fetch(https://docs.rs/*)` a glob over the
URL. Claude Code's spelling works too: `Bash(npm test:*)`, `Edit(src/**)`,
`WebFetch(domain:docs.rs)`. A rule that does not read stops sqwrt at the
start, naming it.

A command line is matched one simple command at a time: an allow rule must
cover every command of `a && b | c`, none of them may write outside the
project, and nothing may be run to fill in its words (`$(…)`, backticks);
a deny or an ask rule needs only one, also past `env`, `timeout` or `sudo`
and inside `sh -c '…'`. Under PowerShell an allow rule covers only a line
that is a single command. Deny beats ask, ask beats allow, allow beats the
mode. Deny holds in every mode, bypass too; ask in every mode but bypass;
allow in default and auto, while plan mode still runs nothing that changes
anything. Leaving the sandbox and a call that could send out a secret ask
whatever the rules allow.

A question offers four answers: **Allow** (y) this call; **Always** (a),
which saves the rules that cover the call and calls like it for the
project, and applies them at once to every session: `bash(npm test *)` for
`npm test --watch`, the exact command for shells, interpreters and programs
that can do anything (`rm`, `curl`, `python`), the file's folder
(`edit(src/tui/**)`), the host of a fetch, the tool for one without a
pattern (`web_search`); **This session** (s), the same rules for this
session only, or the whole tool when none could be suggested; and
**Deny** (n). `e` writes the rules before "always" keeps them. "Always" is
not offered when no rule can cover the call (`$(…)`, a write outside the
project), and a question no rule lifts (leaving the sandbox, a subagent's
call that could send out a secret) offers only allow and deny. Line mode
asks the same (`[y]es / [a]lways: … / [s]ession / [N]o`), and ACP offers
allow once, always and deny.

`/permissions` lists the saved rules by where they hold (this project, all
projects) with this session's own, and says what the selected one matches
in words. `a` adds one (tab picks allow, ask or deny, shift+tab this
project or all), `m` moves it to the next list, `p` between this project
and all projects, `d` twice deletes it; every change is written to
settings.json and reaches running sessions at their next call. A broken
settings.json is shown there and nothing is changed until it is fixed.

## Providers

No per-vendor code and no config files to hand-edit. In the TUI, `/providers` →
`+ add provider` lists the popular ones — OpenAI, Anthropic, Google Gemini,
xAI Grok, OpenRouter, DeepSeek, Mistral, Groq, Moonshot, Z.ai, Qwen, MiniMax,
Cerebras, Together, Fireworks, Ollama, LM Studio — with their URL and protocol
filled in and a link to get a key. Anything else: give sqwrt a URL and a key;
it finds the API base, detects the protocol and pulls the model list.
Google Gemini is spoken natively (`gemini`: an AI Studio key in
`x-goog-api-key`, Gemini's own `contents`/`parts`), so its thinking streams
and its thought signatures go back with tool calls; a provider added
before keeps the OpenAI-compatible endpoint it was added with.
Lists older than a day are fetched anew in the background when the TUI
starts; models that cannot hold a conversation (embeddings, speech, image
generation, moderation) are left out of them. Most lists are ids and little
else, so what they leave out (context window, vision, efforts, price per
token) is filled in from the [models.dev](https://models.dev) catalogue,
a copy of which is kept in `$SQWRT_HOME` and renewed weekly; what a
provider's own list says is never overruled.

```sh
sqwrt provider add --url https://openrouter.ai/api      # prompts for the key
sqwrt provider add --url http://localhost:11434          # ollama, no key
sqwrt provider account add openrouter                    # second key → pool
sqwrt provider strategy openrouter round-robin
sqwrt models openrouter
sqwrt use openrouter/anthropic/claude-sonnet-4.5
sqwrt "explain this repo"
```

A provider holds a **pool** of accounts. A rate-limited account (429) cools
down for `retry-after`; a rejected one (401/403/402) is set aside; the request
moves to the next account before any output is streamed. Strategies:
`fill-first` (default) and `round-robin`.

A **chain** does the same one level up, across models and providers:

```sh
sqwrt combo set main anthropic/claude-sonnet-4-6 openrouter/anthropic/claude-sonnet-4.6
sqwrt use combo/main
```

`combo/main` is then a model like any other, in `/model` too. Its first
model answers; when that provider is out of reach, out of quota or failing
after all its accounts were tried, the next model gets the same request,
and the status line says which answered. A request the provider calls
wrong is not passed on, and neither is an answer that broke off halfway.
The chain's context window is the smallest of its models'.

### Subscriptions

**ChatGPT plans** (Plus, Pro, Business) sign in with OpenAI's official Sign
in with ChatGPT for open-source tools: `/providers` → `ChatGPT plan`
(Continue with ChatGPT), or `sqwrt provider login chatgpt`. The browser opens,
you allow sqwrt to use your plan, and the `chatgpt` provider appears with the
models your account may use; while it pays, the status line names the plan
and the account that answered, e.g. `ChatGPT Plus (me@home.dev)` or
`Google AI Pro (me@gmail.com)`. On a remote machine, open the link anywhere and paste back the address
the browser ends up on. Sign in again to add more accounts or workspaces;
the first one is used, enter (or `sqwrt provider account use chatgpt EMAIL`)
switches. Tokens renew by themselves, also across several sqwrt processes.
`/usage` shows a bar for each limit of every signed-in account, with its
share used and when it starts over, read the way the vendor's own client
reads it: Claude Code's `/usage` (the 5-hour session and the weekly limits),
Copilot's premium requests, Antigravity's model quotas (models that share
one are one bar), Kiro's credits with its trial and bonus credits until
they end, and Kimi Code's windows. ChatGPT gives apps
that use a plan no figures, so its row only opens
[ChatGPT usage settings](https://chatgpt.com/settings/usage), and shows the
rate limit the last answer's headers told when they did. `/stats` (→ in the
same screen) draws the last year's prompts as a grid of days, like a
contributions graph, with the streak, the busiest day and the folders they
were typed in, counted from every folder's saved sessions. Every answer's
tokens go into its session's file with the model that gave them (titles,
summaries and subagents included), so `/stats` also tells the tokens and
dollars spent per folder and per model, and `/resume` each session's
tokens; a plan has no price per token, so dollars count what was priced.

When a plan's usage limit is reached the request moves to the next account
in the pool, and only the last one's limit is reported (with a link to
[ChatGPT usage settings](https://chatgpt.com/settings/usage)); outages and
dead sign-ins move on the same way. `s` signs an account in again, `d` (or
`sqwrt provider logout chatgpt EMAIL`) signs it out at OpenAI too.

**Google Antigravity** (`antigravity`) signs in with a Google account through
the Antigravity app's OAuth client and the Cloud Code Assist backend — the
route Antigravity itself takes, so the account's plan pays instead
of an API key: `/providers` → `Google Antigravity`, or `sqwrt provider login
antigravity`. The first sign-in also finds (or creates) the Cloud Code
Assistant project the account bills against; it is stored with the token and
renewed along with it. Same pool rules as ChatGPT: sign in again for more
accounts, they rotate when one runs into Google's quota, and the account's
limits and terms apply. Antigravity's IDE is not needed; the request shape is
Gemini's `contents`/`parts`, wrapped for Cloud Code Assist. The Antigravity
app's OAuth client secret is not shipped with sqwrt: set
`SQWRT_GOOGLE_CLIENT_SECRET` to it before signing in.

**Coding plans** that hand out keys for third-party tools are in the list
too: Z.ai GLM Coding Plan, Kimi Code membership and MiniMax M Plan keys.

**Plans of other vendors' own clients** sign in through those clients'
OAuth apps and send their headers, because the vendors offer no sign-in for
other tools: Claude Pro / Max (as Claude Code), GitHub Copilot (as the
Copilot CLI), Grok Build / SuperGrok and the xAI API (as the Grok CLI),
Kimi Code, Cline, Kilo Code, MegaBrain, Muse Code (Meta), CodeBuddy and
CodeBuddy CN, besides Antigravity and Kiro above. Their terms do not allow
this, and some vendors look for it: Anthropic has refused, limited and
banned accounts for it, paid plans included, and GitHub has suspended
Copilot for accounts that used other clients heavily. `/providers` says
what each one risks before the first sign-in, and asks; going ahead is at
your own risk, so use an account you can afford to lose. Their API keys
work as usual and risk nothing of the sort.

A **Devin** account answers through the Devin CLI's own agent (`devin
acp`), which sqwrt runs as its model; requests count against the
account's plan.

State lives in `$SQWRT_HOME` (default `~/.config/sqwrt`): `config.toml` and
`credentials.toml` (mode 0600). Sessions are saved like Claude Code does it:
one JSONL file per session in `projects/<launch dir>/`, a line per message as
it happens, so `/resume` lists the sessions of the folder you started in.
A session is listed by the title the model gave it: the first prompt goes
out a second time beside the turn, in a small request that asks only for a
name, and the answer is a line of the same file. When that request fails the
session goes by its first prompt.

## Glossary

| sqwrt           | means                                                    |
|----------------|----------------------------------------------------------|
| plasmodium     | the main agent session                                   |
| hyphae         | subagents: child sessions with their own context and policy |
| spores         | skills: small, portable bundles of instructions          |
| roots          | MCP servers: how the organism reaches the outside world  |
| substrate      | the sandbox the agent grows in                           |
| trail          | the slime left behind: files worked with, dead ends      |

## Architecture

```
crates/
  sqwrt-protocol   Op (client → core) / Event (core → client), tagged by SessionId
  sqwrt-llm        Provider trait and provider-agnostic message types
  sqwrt-tools      Tool trait, registry, built-in tools
  sqwrt-providers  wire adapters, discovery, account pools, store
  sqwrt-core       agent loop, sessions, approval policy
  sqwrt-mcp        MCP client: `.mcp.json`, stdio and HTTP servers as tools
  sqwrt-desktop    screenshots, windows, pointer and keyboard (Hyprland)
  sqwrt-cli        the `sqwrt` binary
```

The core never talks to a terminal. It takes `Op`s and emits `Event`s, so the
TUI, a headless runner, an IDE plugin and subagents are all just clients of the
same protocol. Every event carries a session id, and subagent sessions publish
to the same bus as their parent.

## Roadmap

- [x] agent loop: streaming, tool calls, approvals, interrupt
- [x] approval policy: allow / ask / deny per risk class, and saved rules (`bash(npm test *)`) in `/permissions`
- [x] built-in tools: `read_file`, `bash`
- [x] wire protocols: OpenAI-compatible, Anthropic
- [x] providers as data: URL + key, protocol and models auto-detected
- [x] account pools with failover (fill-first / round-robin)
- [x] subscription logins: Sign in with ChatGPT and Google Antigravity, several accounts that rotate past limits
- [x] cross-provider fallback chains (`combo`: model A → model B → …)
- [x] wire protocol: OpenAI Responses
- [x] wire protocol: Gemini
- [x] `/providers` dialog inside the TUI (add, keys, strategy, refresh, remove)
- [x] built-in tools: `edit` (str_replace), `write_file`, `grep`, `glob`
- [x] built-in tools: `web_fetch`, `web_search`, `todo_write`, background `bash`
- [x] TUI (ratatui): streaming, tool cards, approvals, model picker
- [x] session persistence (JSONL per launch dir), `/resume`
- [x] context compaction (auto at 80 %, `/compact`, retry on overflow)
- [x] checkpoints: `/rewind` to before a prompt, conversation and files
- [x] substrate: Landlock sandbox for `bash` (writes, optional TCP block)
- [x] MCP servers run in the sandbox, kept from credentials
- [x] roots: MCP client (stdio, streamable HTTP, `.mcp.json`)
- [x] hyphae: subagents (`task`, parallel, `.sqwrt/agents`, Claude-compatible)
- [x] spores: skills (`SKILL.md`, Claude-compatible)
- [x] hooks (Claude-compatible, project hooks need trust)
- [x] trail: files and dead ends per folder, reinforced by use, fading with time
- [x] computer use on Hyprland (`sqwrt stop`)
- [x] code mode: `script`, Lua that calls the tools
- [x] `sqwrt skill` and `sqwrt mcp`: find and install skills (git, skills.sh) and servers (the MCP registry)
- [ ] computer use elsewhere: X11, other Wayland compositors, accessibility tree
- [x] Windows: Git Bash or PowerShell, `.cmd` launchers, CI
- [ ] sandbox on macOS (Seatbelt) and Windows
- [x] auto mode keeps track of secrets read and asks before anything could send them out
- [x] headless mode: `sqwrt acp`, the Agent Client Protocol on stdio
- [x] line mode for scripts: `--json`, `--resume`/`--continue`, exit codes
- [x] logs with `--debug`, secrets redacted
- [x] English and Russian (`/lang`)
- [x] releases: prebuilt binaries and install scripts
- [ ] package managers (Homebrew, Scoop, crates.io)

## Development

```sh
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

CI runs both on Linux, macOS and Windows. The tests start fake MCP and language
servers with Python 3 and use git, so both need to be on the PATH (Git for
Windows brings bash for the shell tests). On Windows the TUI snapshots that
show a fake server's interpreter or a looked-up folder are not compared;
the rest are. `AGENTS.md` has the rest of what to know when changing sqwrt.

### Releasing

1. Set the new `version` in `[workspace.package]` of `Cargo.toml` and run
   `cargo check` so that `Cargo.lock` follows.
2. Say what changed under a `## X.Y.Z` heading in `CHANGELOG.md`; that
   section becomes the release notes (without one, GitHub writes them from
   the commits).
3. Commit, then tag and push the tag: `git tag vX.Y.Z && git push origin vX.Y.Z`.

`.github/workflows/release.yml` checks that the tag is the version in
`Cargo.toml`, builds the five archives and publishes them as the tag's
release; a tag with a `-` in it (`v0.2.0-rc.1`) is a pre-release. Run by
hand from the Actions tab, it only builds, and keeps the archives with
the run.
