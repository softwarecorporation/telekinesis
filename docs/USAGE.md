# Usage

Product docs for `tk`. Architecture and the rotary contract live in
[ARCHITECTURE.md](ARCHITECTURE.md) and [ROTARY.md](ROTARY.md).

## Install / build

```bash
curl -fsSL https://raw.githubusercontent.com/softwarecorporation/telekinesis/main/install.sh | bash
```

```bash
cargo install telekinesis
cargo install telekinesis --features full
```

```bash
cd ui/tui && cargo build --release
# binary: ui/tui/target/release/tk
```

Release profile uses `panic = "abort"`, LTO, and strip. GitHub Release artifacts
also run the PGO + LLVM PGSO lane (`scripts/pgo/pgo.sh`). See [PGO.md](PGO.md).

Default `tk` is the lightest useful coding CLI (`pi-compat` + rx4
`providers` / `builtin-tools`). Everything else is opt-in:

| feature | default | what it adds |
|---|---|---|
| `pi-compat` | yes | JSONL v3 sessions + embed SDK |
| `acp` | yes | `tk acp` JSON-RPC stdio host (no extra deps) |
| `mcp` | no | `rx4/mcp` + `~/.telekinesis/mcp.json` discover/register |
| `search` | no | darash `web_search` tool |
| `computer-use` | no | `cu_*` tools (Praefectus) |
| `skills` | no | rx4 skill engine |
| `graph-memory` | no | rx4 graph memory / dream |
| `full` | no | `mcp` + `search` + `computer-use` + `skills` + `graph-memory` |

## CLI

```bash
tk login grok
tk login openai
tk

tk exec "summarize this repo"
tk exec --json --cwd /workspace "list the rust crates"
tk exec --model grok-4.5 "summarize this repo"
printf '%s\n' "review the diff" | tk exec -
printf '%s\n' "review the diff" | tk --no-yolo
tk acp

XAI_API_KEY=... tk
```

Default non-TTY / `tk exec` is yolo (`AlwaysAllow`); `--no-yolo` denies
Ask-class tools. `--model` overrides the first configured provider's default
model (used by the AVO loop in [AVO.md](AVO.md)).

Before returning, `tk exec` stops any programs it still manages through the
`exec` tool, even if the turn failed. It reports an error if it cannot confirm
cleanup. Use a service manager for programs that must outlive the CLI.

`tk acp` is the Agent Client Protocol host: JSON-RPC 2.0, one request per
stdin line, one response per stdout line. Methods: `initialize`,
`session/new`, `session/list`, `session/prompt`, `session/cancel`. Same
`--cwd` / `--provider` / `--model` / `--mcp` / `--no-yolo` flags as exec
(except `--json` / effort / prewalk). `session/cancel` signals rx4 to stop
the active prompt. A cancel notification without an `id` gets no reply.
The interrupted prompt and later prompts on that session return error
`-32002`. Start a new session to continue.

`tk acp-client <prompt> -- <program> [args...]` streams one turn from a
trusted agent. Ctrl+C sends `session/cancel` if a session exists, then
allows up to one second for the agent to finish cleanup and exit. During
that time the client discards late output, even if its stdout pipe is full.
On Unix, forced cleanup targets the agent’s process group only. Tools that
detach or start a separate process group may survive unless the agent stops
them. On other platforms the client can forcibly stop only the direct child.

Builtin `read` accepts `"hashline": true`; `hashline_edit` applies the
engine script. Set `RX4_PREWALK=1` and `RX4_SMOL_MODEL` to investigate on the
current (or `RX4_INVESTIGATE_MODEL`) model and switch one-way after the first
write. AVO helpers are `rx4::avo` — see [AVO.md](AVO.md).

### Automatic presentation

Bare `tk <prompt...>` selects a short run or an interactive session only when
both stdin and stdout are TTYs. Multiword prompts do not require quotes.
Shell quoting still applies to metacharacters. Exec flags such as `--provider`,
`--model`, and `--cwd` are accepted; `--` ends option parsing for flag-like text.
Explicit `tk exec` still requires a quoted multiword prompt.

See [terminal prompts](../examples/README.md#terminal-prompts) for model
selection, literal flags, JSON output and redirection.

The selected main model can answer a self-contained factual question in the
routing call itself. On Unix, it can also select a local demonstration of `ls`
or `pwd`. For example, `tk how do I list files` asks the model to explain `ls`
in one sentence, then prints the current directory listing locally. TK sends
no output back to the model. These demonstrations accept no model-supplied
arguments or shell text. Tasks needing other tools or context continue through
Rotary. Explicit provider and model
options override the saved main selection.
The classifier selects presentation from the intended workflow, not keyword
heuristics or prompt length. The host bounds the call with a 15-second timeout.
An invalid response, provider error, or timeout prints a notice and opens the
interactive TUI with the original prompt.

While TK works, one terminal line shows the current activity, elapsed time and
model. The timer pauses while you choose Yes or No. Your answer replaces the
buttons beneath each question, so you can review earlier choices in scrollback.
Redirected output and JSON runs do not include this live status.

After a direct or short answer, start typing at `>` within one second to keep
talking. TK opens the editor with your first character and remembers the request
and answer without repeating the action or uploading the local demonstration.
Press Enter on an empty prompt or wait to return to the shell. `tk exec` and
pipes skip this pause.

In the TUI, press Enter during a turn to queue your follow-up. Edit it before
the turn ends to keep it as a draft instead. Cancelling the turn also leaves
the draft unsent.

| presentation | behavior |
|---|---|
| Direct | Prints a short answer and any local demonstration, then exits without a second inference. |
| Short | Uses the existing Rotary loop, shows activity in place, prints the final result, and exits. Errors remain visible. |
| Interactive | Opens the existing TUI, submits the initial prompt exactly once, and stays open for follow-up work. |

Short runs can use `ask_user` for an optional follow-up action. Its native
Yes/No control defaults to **No**. `y` or `n` answers directly; left/right
arrows or Tab change the selection, and Enter accepts it. Mouse clicks select
an answer. Esc or Ctrl+C answers No. This question is separate from tool
approval: short runs use exec's automatic approval by default, while
`--no-yolo` denies Ask-class tool calls rather than opening TUI approval dialogs.
Interactive sessions use the [TUI approval settings](#tui).

Classification adds a provider request, token cost, and latency before execution.
The 15-second limit applies to classification, not the task. Routing tokens are
currently excluded from role usage totals, so those totals do not include all
provider usage. Semantic routing accuracy has not been measured.

Plain `tk` opens the TUI without classification. A terminal prompt also opens
the TUI directly when tool or plan confirmation is requested, or when both
`TK_CLOUD_URL` and `TK_WORKSPACE_ID` are configured. A headless run with
cloud posting enabled sends only its own redacted prompt and final answer.
It never reads another session's file.

Explicit `tk exec`, `--json`,
and any non-TTY stdin or stdout bypass classification and use headless execution.
Piped input therefore does not trigger native questions or open a TUI.

## OAuth providers

| provider | flag |
|---|---|
| grok (xai) | `tk login grok` |
| openai (chatgpt) | `tk login openai` |
| claude (anthropic) | `tk login claude` |
| gemini (google) | `tk login gemini` |
| copilot (github) | `tk login copilot` |
| kimi (moonshot) | `tk login kimi` |
| antigravity | `tk login antigravity` |

## API-key providers (first-class)

| provider id | env | default model | notes |
|---|---|---|---|
| `zai` | `ZAI_API_KEY` | `glm-5.3` | Z.ai GLM Coding Plan, OpenAI Chat Completions at `https://api.z.ai/api/coding/paas/v4` (coding-plan quota, not `paas/v4`). Also `glm-5.3-flash`. |
| `opencode-go` | `OPENCODE_GO_API_KEY` (`OPENCODE_API_KEY` fallback) | `deepseek-v4.1-flash` | OpenCode Go. Only `deepseek-v4.1-flash` (chat/completions) and `muse-spark-1.3-contributor` (Responses API, routed by model) are wired. Sends `x-opencode-session` per process. |

```bash
tk exec --provider zai --model glm-5.3 "reply with the single word pong"
tk exec --provider opencode-go --model deepseek-v4.1-flash "reply with the single word pong"
tk exec --provider opencode-go --model muse-spark-1.3-contributor "reply with the single word pong"
```

## TUI

| feature | description |
|---|---|
| sidebar (ctrl+b) | session list, tool list, plugin list |
| slash autocomplete | filtered command list as you type `/` |
| input history | up/down arrows, persisted to `~/.telekinesis/input_history.json` |
| permission prompts | automatic approval by default; in Ask mode, changing tool calls wait for y (allow) / n (deny) and show tool name **and arguments** |
| plan approval | opt-in (`TK_PLAN_APPROVAL=ask`) whole-turn rx4 preview before tool execution; y/n in the TUI |
| context usage bar | green/amber/red percentage of context window |
| cost tracking | running cost in status bar, `/cost` for breakdown |
| usage totals | local request/token counts per provider, `/usage` and status line |
| themes | auto, dark, light, dracula, nord, gruvbox, tokyo-night, catppuccin |
| streaming cursor | blinking cursor at end of streaming content |
| role colors | user=blue, assistant=green, tool=amber, system=zinc |
| tool call blocks | bordered blocks with tool name and args |
| diff blocks | green/red line coloring for file edits |

Tool approval defaults to **automatic**: plain `tk` approves ordinarily approvable
tool calls without y/n prompts. Policy denials, scope checks and extension vetoes
still apply. `tk --yolo` is an explicit alias for this default.
Choose Ask with `tk --no-yolo`, `TK_TOOL_APPROVAL=ask`, or `/approvals ask`.
In Ask mode, calls that can change something (writes, edits, shell commands, MCP
and other tools) wait for `y` or `n`. Read-only tools and in-memory todos remain
unattended. `/approvals bypass` or `TK_TOOL_APPROVAL=bypass` selects automatic mode.
The footer is silent in automatic mode. Ask mode shows only `ask`, after the
context-window indicator. Switching back removes the label without an announcement.
At an empty idle prompt, Shift+backtick (`~`) toggles Ask; completion and menus retain
priority. In a nonempty draft, `~` is typed normally.
`tk --no-yolo` forces ask even when the environment requests bypass. Supplying both
flags is an error. Approval mode is process-local: neither the shortcut nor the slash command
saves it, and resume restores conversation history, not the previous approval mode.
Bypass never weakens policy Deny or scope checks. Only an explicit flag overrides
`TK_TOOL_APPROVAL`; otherwise that variable is honored, with automatic approval
when unset. Invalid environment values fail safely to Ask.

The empty inline prompt occupies two rows immediately after launch. The viewport
grows for live responses, menus and approval dialogs (up to 12 rows or the terminal
height), then shrinks again as completed content enters native terminal history.

Subagents use the same gate: each subagent tool call that can change
something shows as `subagent <tool>` and waits for `y`/`n`. Shell and other
calls that rx4 marks Ask-class fail closed inside subagents.

Whole-turn plan approval is separate and opt-in: set `TK_PLAN_APPROVAL=ask`
to review each tool-calling turn's plan, or `off` to disable plan handling;
`/plan-approval` changes the setting for the current session.

Tool exposure can be narrowed at startup with `TK_TOOL_PROFILE=minimal|coding|full`;
the default remains the host registry compiled into the binary. `minimal` keeps
built-ins (and MCP tools when built with `--features mcp`), while `coding` also
enables subagents. `cu_*` needs `--features computer-use` (or `full`);
`web_search` needs `--features search` (or `full`); MCP discover/register needs
`--features mcp` (or `full`). `TK_TOOL_PROFILE` cannot add compiled-out tools.

`/budget time` accepts up to 24 hours in seconds. `/budget turns` accepts up
to 1,000 tool iterations. Both commands report when they lower a larger value.
`/budget cost` checks estimated spend after each model response. A request can
cross the limit. If the active model has no price, `/budget` warns that its
requests do not count. A worker that the model launches with `spawn_agent`
starts with the parent's remaining budget and tracks its own spend. Workers
do not share a spending cap.

For `gpt-6.3-astra`, `/cost` and `/budget cost` use [OpenAI's standard
rates](https://developers.openai.com/api/docs/pricing/) with 30-minute cache
writes. If a prompt exceeds 272,000 tokens, including cached input, the
long-context rates apply to the whole request. `/cost` estimates main-agent
spend only. Other service tiers and cache lifetimes can change the bill.

Model, scope, and effort are persisted to `~/.telekinesis/prefs.json`.

## Slash commands

| command | action |
|---|---|
| `/model [name]` | show / set model (persisted across sessions) |
| `/config` | interactive config menu (model · scope · effort · login) |
| `/config show` | print runtime configuration + auth status |
| `/scope <name>` | coding · research · plan · ask · computer_use (persisted; computer_use needs `--features full`) |
| `/plan <task>` | read-only implementation plan with files, risks, and checks |
| `/review [target]` | read-only findings-only review of a target or workspace |
| `/budget [<cost>\|cost <usd>\|time <seconds>\|turns <count>\|clear]` | bound cost, duration, or tool iterations |
| `/approvals ask\|bypass` | prompt before changing tool calls, or automatic approval (default); policy and scope still apply |
| `/plan-approval ask\|bypass\|off` | review, automatically allow, or disable whole-turn plan gates |
| `/mcp` | list connected MCP tools + `~/.telekinesis/mcp.json` help (`--features mcp` or `full`; otherwise tells you to rebuild) |
| `/search` | darash `web_search` status (`--features search` or `full`; otherwise tells you to rebuild) |
| `/todo [item]` | read or append `.tasks/TODO.md` |
| `/todos` | show the agent's todo list (rx4 `todo` tool; also in the status block) |
| `/memory [query]` | show MEMORY.md one-pager, or keyword-search MEMORY.md / `memory/*.md` |
| `/sessions` | list JSONL sessions for this project (newest first) |
| `/resume <n>` | switch to a session listed by `/sessions` |
| `/clear` | clear messages + reset cost |
| `/cost` | show cost breakdown |
| `/help` | list commands |
| `/commands [name]` | list commands / show usage for one (alias of `/help`) |
| `/quit` `/exit` | quit |

Slash suggestions show each command's description; typing `/model <partial>`
fuzzy-completes model names across configured providers.

## Keyboard shortcuts

| key | action |
|---|---|
| `Enter` | submit prompt |
| `Shift+Enter` | new line |
| `Esc` | cancel task / close menus / clear input |
| `Ctrl+C` | interrupt / clear draft (press again with empty input to exit) |
| `Ctrl+L` | clear and redraw screen |
| `Ctrl+B` | toggle header |
| `←` / `→` | move input cursor |
| `Ctrl+←` / `Ctrl+→` (or `Alt+←/→`) | move by word |
| `Home` / `End` | cursor to start / end of input |
| `Ctrl+Home` / `Ctrl+End` | jump to start of live response / resume following output |
| `Ctrl+A` / `Ctrl+E` | cursor to start / end of input |
| `Ctrl+K` / `Ctrl+U` | delete to end / start of input |
| `Ctrl+W`, `Ctrl+Backspace`, `Alt+Backspace` | delete word backwards |
| `Ctrl+Z` | undo last edit |
| `Delete` | delete character after cursor |
| `Up` / `Down` | input history |
| `Shift+Tab` | cycle reasoning effort |
| Shift+backtick (`~`) at an empty idle prompt | toggle Ask (session-local) |
| `Alt+Shift+←/→` | cycle agent scope (coding → research → plan → ask → computer_use) |
| `PgUp` / `PgDn` | page live response or plan approval preview |

Completed output lives in your terminal's native scrollback. Paging pauses
following while a response streams and keeps the paused view when it finishes;
`Ctrl+End` returns to follow mode. Long drafts show a horizontal window around
the edit cursor without truncating submitted text. Pasted tabs become four
spaces, and narrow terminals use a compact status line.

Model selector: type to search **across all configured providers** with
fuzzy ranking (`provider`, `provider/id`, and bare id all match — e.g. `codex 55`
finds `gpt-5.5`); the provider rails collapse while a query is active.
`←/→` provider, `↑/↓` model, `Enter` apply, `Esc` cancel.

The picker starts from the offline catalog and then merges each configured
provider's live `/models` listing (OAuth plans and OpenRouter included) on
startup and every time the selector opens, so a model the provider ships today
is selectable today. A provider that answered replaces its own offline entries —
the catalog cannot know what an account can actually reach — and if the model in
use is no longer offered, tk switches to one that is and says so in the
transcript. A provider that is down leaves the offline entries in place;
`refreshing provider models…` marks a fetch still in flight.

Metadata comes from [models.dev](https://models.dev) after the provider
listings: context and output windows, plus tool, reasoning, and vision support,
for every model already in the picker (matched by id, then by last path
segment for vendor-namespaced ids like `z-ai/glm-5.3-flash`). A model whose
provider does not publish a window therefore shows its real window rather than
a family guess.

The agent's todo list (`/todo`) is the engine's own state; tk mirrors it into
the session file, so it survives `/resume` and restarts.
