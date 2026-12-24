# telekinesis (tk)

[![license](https://img.shields.io/badge/license-MPL--2.0-blue.svg)](LICENSE)
[![crates.io](https://img.shields.io/crates/v/telekinesis.svg)](https://crates.io/crates/telekinesis)

**AI coding agent in your terminal**

telekinesis is the CLI + TUI host for the [rotary](https://github.com/softwarecorporation/rotary)
(rx4) agent harness. rx4 runs in-process; telekinesis adds the terminal UX,
OAuth login, pi-compatible JSONL v3 sessions, and an ACP JSON-RPC server over
stdio.

## Speed, memory and accuracy

The [tk 0.6.32 candidate](https://github.com/softwarecorporation/telekinesis/commit/ff7611ee7109a1ec6e5c9dbd9309eda62c783c69) passed **79/120 attempts**, up from 73/120 for
0.6.31. We ran [Pikachu’s 24 tasks](https://github.com/govijr/Pikachu/tree/4cc377dda40fdeae0a2eab71c732ecef7777f8ba/benchmarks/glm-5.3-flash)
five times per CLI with GPT-6 Luna, reasoning off and a 50-request limit.
These are our Linux ARM64 runs with adapted offline graders. Pikachu’s
original report used a different model and setup.

| CLI | Verifier passes | Tasks passed 5/5 | Median wall | Median peak memory | Median requests |
| --- | ---: | ---: | ---: | ---: | ---: |
| tk 0.6.31 | 73/120 | 11/24 | 19.01 s | 11.86 MiB | 14 |
| tk 0.6.32 candidate | 79/120 | 14/24 | 9.37 s | 12.29 MiB | 6 |
| [Pikachu](https://github.com/govijr/Pikachu) | 78/120 | 10/24 | 9.06 s | 18.64 MiB | 6 |
| [Crush](https://github.com/charmbracelet/crush) | 76/120 | 14/24 | 11.52 s | 41.92 MiB | 7 |

Wall time includes inference and tools on the 65 task/repeat pairs where
all four passed and exited cleanly in time. **All 65 were local tasks.**
Memory covers the agent container
and its children. Memory and requests include failures. The candidate ran
later, without release PGO. Host load and caching varied. Five repeats on
the same tasks cannot establish a winner from a one-pass gap.

Five of tk’s six net additional passes came from `csv2json`, `dedupe_emails`
and `logparse`. Their graders can accept correct output without checking for
a reusable script. On the six Terminal-Bench tasks, tk went from 2/30 to
3/30, all on constraint scheduling. Both versions scored 0/10 on the two
DeepSWE tasks. The candidate submitted an empty committed diff in nine of
those ten attempts. DeepSWE ignores uncommitted edits.

On **ten other DeepSWE tasks**, each version got one attempt per task.
Both scored **0/10**. All 20 committed diffs were empty. The candidate used
all 50 requests every time, compared with nine times for 0.6.31. We saw no
improvement on this separate sample and have no successful times to compare.

### Nine CLIs on the same 16 local tasks

These results include the local attempts above. Wall time uses the 41 pairs
all nine CLIs passed cleanly. The five additional CLIs ran only this subset.

| CLI | Verifier passes | Tasks passed 5/5 | Median wall | Median peak memory |
| --- | ---: | ---: | ---: | ---: |
| tk 0.6.31 | 71/80 | 11/16 | 18.85 s | 9.18 MiB |
| tk 0.6.32 candidate | 76/80 | 14/16 | 8.44 s | 9.00 MiB |
| Pikachu | 74/80 | 10/16 | 8.65 s | 15.66 MiB |
| Crush | 76/80 | 14/16 | 10.99 s | 36.74 MiB |
| [Codex](https://github.com/openai/codex) | 62/80 | 10/16 | 7.09 s | 44.98 MiB |
| [FX](https://github.com/vercel-labs/fx) | 75/80 | 11/16 | 9.24 s | 12.73 MiB |
| [Oh My Pi](https://github.com/can1357/oh-my-pi) | 73/80 | 13/16 | 11.66 s | 408.37 MiB |
| [OpenCode](https://github.com/anomalyco/opencode) | 66/80 | 10/16 | 12.72 s | 302.11 MiB |
| [Pi](https://github.com/earendil-works/pi) | 53/80 | 9/16 | 8.06 s | 82.10 MiB |

[Reproduce the tables and inspect the setup](bench/luna/README.md) ·
[Trial data](bench/luna/results.jsonl) · [Earlier HumanEval pilot](bench/comparison/README.md)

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

Run `tk` to open the TUI, or pass a prompt on the command line. See the
[prompt examples](examples/README.md#terminal-prompts) for interactive and headless use.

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

For a [local build targeting macOS 27](examples/README.md#install), use Xcode
27 or newer. The same `tk` includes all features and
loads the native search and computer-use frameworks on first use. Omit the
deployment target when building for older Macs.

## UI surfaces

- **TUI** (`ui/tui`) — primary
- **GPUI companion** (`ui/gui`) — experimental native window
- **ADE desktop** (`apps/desktop`) — experimental Tauri ADE shell (Local | Cloud); scaffold only
- **Web** (`apps/web`) — experimental control plane (shared `--tk-*` tokens)

Cloud backend remains private `softwarecorporation/tk-cloud`. Archived sibling `softwarecorporation/tk-desktop` is not the desktop home.

Mobile companion (Expo M0 scaffold): [`apps/mobile`](apps/mobile).

## License

MPL-2.0
