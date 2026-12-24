# telekinesis (tk)

[![license](https://img.shields.io/badge/license-MPL--2.0-blue.svg)](LICENSE)
[![crates.io](https://img.shields.io/crates/v/telekinesis.svg)](https://crates.io/crates/telekinesis)

**AI coding agent in your terminal**

telekinesis is the CLI + TUI host for the [rotary](https://github.com/softwarecorporation/rotary)
(rx4) agent harness. rx4 runs in-process; telekinesis adds the terminal UX,
OAuth login, pi-compatible JSONL v3 sessions, and an ACP JSON-RPC server over
stdio.

## Speed, memory and accuracy

tk passed **5 of 5** HumanEval tasks on GLM-5.3 in all three runs. Each CLI got
one attempt at the same five Python functions. Times include the model call.
Peak memory is the median peak RSS of the launched process, not its whole
process tree. These small, separately timed batches don't establish a winner.

| CLI | Median wall | Median CPU | Peak memory | Tests passed |
| --- | ---: | ---: | ---: | ---: |
| tk 0.6.31 after review | 1.47 s | 16 ms | 6.08 MiB | 5/5 |
| tk 0.6.31 first candidate | 1.35 s | 12 ms | 5.98 MiB | 5/5 |
| tk 0.6.30 | 1.79 s | 15 ms | 5.88 MiB | 5/5 |
| [FX](https://github.com/vercel-labs/fx) | 1.90 s | 38 ms | 6.45 MiB | 5/5 |
| [Pikachu](https://github.com/govijr/Pikachu) | 2.11 s | 28 ms | 9.73 MiB | 0/5 |
| [Codex](https://github.com/openai/codex) | 4.18 s | 422 ms | 87.34 MiB | 5/5 |
| [Pi](https://github.com/earendil-works/pi) | 6.35 s | 1,357 ms | 171.94 MiB | 4/5 |
| [OpenCode](https://github.com/anomalyco/opencode) | 6.81 s | 2,196 ms | 397.11 MiB | 1/5 |
| [Oh My Pi](https://github.com/can1357/oh-my-pi) | 7.69 s | 2,199 ms | 630.81 MiB | 5/5 |
| [Crush](https://github.com/charmbracelet/crush) | 7.81 s | 270 ms | 81.78 MiB | 4/5 |

The primary score grades CLI output as Python after normalizing fences and
indentation. Removing Pikachu's usage footer alone raised its score to 5/5.
An extra indentation repair brought Crush and OpenCode to 5/5. Pikachu ran
without save or undo because its default snapshot timed out in the sandbox.

In a separate [paired editing pilot](bench/comparison/paired.json), tk passed
8/8 with feedback on and 8/8 with it off. Two models each tried two fixtures
twice. This pilot found no accuracy gain. See the [raw trials, versions,
other references and reproduction steps](bench/comparison/README.md).

## Terminal UI

The native inline TUI keeps completed output in your terminal's scrollback.
Long drafts keep the edit cursor visible; narrow terminals use a compact status
line. `PgUp` / `PgDn` page the live response, `Ctrl+End` follows new output again,
and `Ctrl+L` redraws the screen.

![Default inline TUI](docs/screenshots/tui-default.png)

Safe-demo screenshots of actual TK renderer output, using fixture data and
Crepuscularity TUI 0.4.24 at revision `e3ac4b1`. They are not live AI execution
evidence: the displayed tool results and success text are fixture content.
Colors use an xterm-style palette; your terminal's palette may differ.

<details>
<summary>Compact input, tool output and a longer session</summary>

At 40 columns, long drafts show a horizontal window around the cursor without
changing the submitted text:

![Compact TUI with a long draft](docs/screenshots/tui-compact.png)

Tool output stays visually distinct from the assistant's response:

![Tool output and assistant response](docs/screenshots/tui-tool-role.png)

Completed turns move into native terminal history above the inline prompt:

![Long session with native scrollback](docs/screenshots/tui-long-session.png)

</details>

## Quick Start

### 1. Install

macOS and Linux (installs `tk` to `~/.local/bin`):

```bash
curl -fsSL https://raw.githubusercontent.com/softwarecorporation/telekinesis/main/install.sh | bash
```

Any platform with a Rust toolchain:

```bash
cargo install telekinesis
```

### 2. Log in

```bash
tk login grok
```

Also: `openai`, `claude`, `gemini`, `copilot`, `kimi`. (`antigravity` logins are saved but not supported for chat yet.)

### 3. Run

```bash
tk                                # interactive TUI
tk find the largest file          # automatic presentation; quotes optional
tk help me debug this project     # automatic presentation for a longer session
tk exec "summarize this repo"     # one headless turn; final text on stdout
```

On a terminal, `tk <prompt...>` uses the selected main model to choose a short
run or an interactive session. Short runs use the existing Rotary loop with
quiet output and optional native Yes/No questions. Interactive sessions submit
your prompt once and stay open. The choice uses one provider classification
call with a 15-second timeout, not keyword heuristics. Invalid responses,
provider errors, and timeouts open the TUI instead.

Classification adds latency and provider token cost before the task runs.
Routing tokens are not included in role usage totals; semantic routing accuracy
has not been measured. `tk exec`, `--json`, and piped or redirected input or
output bypass classification. See [automatic presentation](docs/USAGE.md#automatic-presentation)
for controls and limits.

## Usage

```bash
printf '%s\n' "review the diff" | tk exec -
printf '%s\n' "review the diff" | tk --no-yolo
tk -c                             # continue newest session for this project
tk exec --json --cwd /workspace "list the rust crates"
tk exec --model grok-4.5 "summarize this repo"
tk acp                            # ACP JSON-RPC server on stdin/stdout
```

Default non-TTY / `tk exec` is yolo (`AlwaysAllow`); `--no-yolo` denies
Ask-class tools. `tk exec` flags: `--json`, `--cwd <dir>`, `--provider <id>`,
`--model <name>`, `--effort|--thinking <low|medium|high|xhigh>`, `--mcp`,
`--prewalk`, `--smol-model <name>`, `--investigate-model <name>`.

`tk acp` speaks ACP JSON-RPC 2.0 (one request per stdin line, one response per
stdout line) with `initialize`, `session/new`, `session/list`, `session/prompt`,
and `session/cancel`. It accepts the same `--cwd` / `--provider` / `--model` /
`--mcp` / `--no-yolo` flags.

## Features

Default `tk` is the lightest useful coding CLI: `pi-compat` (JSONL v3 sessions +
embed SDK) + `acp` (enabled by default) over rx4 `providers` / `builtin-tools`.
Everything else is opt-in:

Optional preferences enable [separate main/oracle/subagent models](docs/MODEL_MODE.md)
and a [Pi JavaScript extension bridge](docs/PI_EXTENSIONS.md). The main agent's
`oracle` tool includes current-session context. The extension bridge runs supported
real Pi tools, permission hooks and supported slash commands in a separately installed Bun runtime; it is
not universal Pi compatibility. JavaScript starts only when the bridge is explicitly
enabled; dependencies are never installed automatically. Extensions are trusted,
unsandboxed code.

| feature | what it adds |
|---|---|
| `mcp` | rx4 MCP + `~/.telekinesis/mcp.json` discover/register |
| `search` | darash `web_search` tool |
| `computer-use` | `cu_*` tools (Praefectus) |
| `skills` | rx4 skill engine |
| `graph-memory` | rx4 graph memory / dream |
| `full` | all of the above |

```bash
cargo install telekinesis --features full
```

TUI, CLI, and GUI forward rotary host events (`RetryReason`, `ProcessStdin`,
`ProcessStart`, `ProcessEnd`, `RequestPermissions`, `PatchHunk`, `Recovery`,
`ToolSpill`) the same way as tool execution and approvals.

## Examples

See [examples/README.md](examples/README.md) for TUI, headless exec, sessions,
MCP, and ACP flows.

## Documentation

- [Docs index](docs/README.md)
- [Usage](docs/USAGE.md) — install features, CLI, OAuth, TUI keys and slash commands.
- [Architecture](docs/ARCHITECTURE.md) — product layers and the in-process event path.
- [Rotary integration](docs/ROTARY.md) — host/engine boundary and the rx4 API.
- [AVO loop](docs/AVO.md) — NVIDIA agentic variation loop via `scripts/avo` + `tk exec`.
- [PGO / PGSO](docs/PGO.md) — `panic = "abort"` and the rustc PGO + LLVM PGSO release lane.

Build from source:

```bash
cd ui/tui && cargo build --release
# binary: ui/tui/target/release/tk
```

For a local build that runs only on macOS 27 or later, use Xcode 27 or
newer and run this from `ui/tui`. The same `tk` includes all features and
loads the native search and computer-use frameworks on first use. Omit the
deployment target when building for older Macs.

```bash
MACOSX_DEPLOYMENT_TARGET=27.0 cargo build --locked --release --features full --bin tk
```

## UI surfaces

- **TUI** (`ui/tui`) — primary
- **GPUI companion** (`ui/gui`) — experimental native window
- **ADE desktop** (`apps/desktop`) — experimental Tauri ADE shell (Local | Cloud); scaffold only
- **Web** (`apps/web`) — experimental control plane (shared `--tk-*` tokens)

Cloud backend remains private `softwarecorporation/tk-cloud`. Archived sibling `softwarecorporation/tk-desktop` is not the desktop home.

Mobile companion (Expo M0 scaffold): [`apps/mobile`](apps/mobile).

## License

MPL-2.0
