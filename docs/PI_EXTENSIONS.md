# Optional Pi JavaScript extensions

`pi::extensions` runs a **limited ExtensionAPI compatibility bridge**, not a Pi
agent or a universal API shim. Rotary keeps its conversation loop, native tools,
scope checks, approvals, and policy. No JavaScript runs unless the host supplies
explicit extension paths and a Bun runtime configuration.

The API reference used here is Pi revision
`d4d188646c6bbd5d103238cbd05f1e5c01feb9e4`, especially
`packages/coding-agent/src/core/extensions/types.ts` and the unmodified
`examples/extensions/hello.ts`, `permission-gate.ts`, `session-name.ts`, and
`send-user-message.ts`. These four fixtures run unmodified from that checkout.
That revision has no `examples/extensions/custom-tool.ts`; `hello.ts` is its
minimal custom-tool example.

The same four files are byte-for-byte unchanged and tested at current upstream
revision `e7806c3c6190719e131b5060b9ee33f5747090c5`:
[`hello.ts`](https://github.com/earendil-works/pi/blob/e7806c3c6190719e131b5060b9ee33f5747090c5/packages/coding-agent/examples/extensions/hello.ts),
[`permission-gate.ts`](https://github.com/earendil-works/pi/blob/e7806c3c6190719e131b5060b9ee33f5747090c5/packages/coding-agent/examples/extensions/permission-gate.ts),
[`session-name.ts`](https://github.com/earendil-works/pi/blob/e7806c3c6190719e131b5060b9ee33f5747090c5/packages/coding-agent/examples/extensions/session-name.ts), and
[`send-user-message.ts`](https://github.com/earendil-works/pi/blob/e7806c3c6190719e131b5060b9ee33f5747090c5/packages/coding-agent/examples/extensions/send-user-message.ts).
New upstream APIs such as usage recording and pending namespaces remain unsupported.

## Host preferences

The TUI and `tk exec` read `plugins.pi_extensions` from
`~/.telekinesis/prefs.json`. This setting is independent of `plugins.model_mode`.
Merge the following object into your existing preferences, keeping other settings:

```json
{
	"plugins": {
		"pi_extensions": {
			"enabled": true,
			"paths": [
				"/absolute/path/to/pi/packages/coding-agent/examples/extensions/hello.ts",
				"/absolute/path/to/pi/packages/coding-agent/examples/extensions/permission-gate.ts",
				"/absolute/path/to/pi/packages/coding-agent/examples/extensions/session-name.ts",
				"/absolute/path/to/pi/packages/coding-agent/examples/extensions/send-user-message.ts"
			],
			"bun": "/absolute/path/to/bun",
			"typebox_module": "/absolute/path/to/telekinesis/ui/tui/pi-extensions/typebox.mjs"
		}
	}
}
```

The paths above are placeholders for operator-selected files, not downloaded
packages. Bun and the optional TypeBox dependency must already be installed.
Use absolute paths: extension and TypeBox paths otherwise resolve against the
process working directory, not the preferences directory. The host does not
expand `~` in these fields.

The configuration fields are:

| Field | Default and behavior |
| --- | --- |
| `enabled` | `false`; omitting the entire `pi_extensions` object also disables the bridge |
| `paths` | Empty list; enabled installation requires at least one explicit extension path |
| `bun` | Optional; absent or `null` uses `bun` from `PATH` |
| `typebox_module` | Optional; absent or `null` supports hook-only extensions without schema imports |

Disabled configuration does not start Bun or load extension paths. Enabled
configuration requires a binary built with `pi-compat`, which is a default feature.
The preferences loader uses a fixed 30-second request timeout. It does not expose
a timeout preference.

TUI startup installs extensions after session restoration, so `session_start`
can read the restored conversation. `tk exec` installs them before its prompt.
Both surfaces retain the runtime owner and call `shutdown` on normal exit.
Startup failures are returned rather than ignored. ACP and direct embed SDK use
do not automatically apply this preferences object.

The host adds registered custom tools to its extra-tool allowance, but its scope
hook admits those tools only in Coding scope. Other scopes do not gain blanket
custom-tool exemptions. Custom tools remain Process-effect tools and still pass
native policy and approvals. The named host-hook replacement preserves the bridge
hook across scope changes; the current TUI and exec integration does not need to
reattach it. After startup the TUI presents `hasUI: true` for commands, permission
hooks and tool contexts, with the bounded dialogs described below. Initialization,
headless execution and direct embed callers without a UI retain `hasUI: false`.

## Host contract

```rust,ignore
pub fn install(
	agent: &mut rx4::Agent,
	paths: &[std::path::PathBuf],
	config: RuntimeConfig,
) -> anyhow::Result<ExtensionRuntime>;

pub struct RuntimeConfig {
	pub bun: std::path::PathBuf,
	pub typebox_module: Option<std::path::PathBuf>,
	pub request_timeout: std::time::Duration,
}
```

`install` loads the paths in order, awaits each default export, checks native tool
name conflicts, and awaits `session_start`. It then registers tools in the existing
Rotary registry and appends a `BeforeTool` hook. A startup error returns before
native tools or hooks change. Arbitrary JavaScript startup side effects cannot be
rolled back.

`install` does **not** grant tool scope exceptions or change approval policy. The
host decides which names returned by `runtime.tool_names()` belong in its explicit
extra-tool allowance. Existing host hooks still run first and can deny a call.

The returned owner must remain alive while the Agent uses its tools. Its methods
are:

- `tool_names() -> &[String]`: registered extension tools in registration order.
- `commands() -> &[RegisteredCommand]`: registered command names and descriptions,
  separate from model-visible tools.
- `enable_ui() -> Receiver<UiRequest>`: explicitly attach a UI host. Respond to each
  select/confirm/input request; notifications do not require a reply.
- `start_command(&self, &Agent, name, args)`: snapshot an idle attached Agent and
  execute on a worker, returning a receiver for effects. The TUI polls that receiver
  and commits effects on its UI thread; it does not block terminal input on Bun.
- `cancel_command()`: stop and reap Bun. The TUI discards pending command effects;
  restart to reload extensions. Existing bridge hooks remain fail-closed.
- `invoke_command(&self, &Agent, name, args) -> Result<CommandEffects>`: invoke an
  idle host command against the executing Agent's session. The Agent must have
  bridge hooks attached. The caller must hold its Agent lock, then submit any
  returned `prompt` through the ordinary host prompt path after releasing the lock.
  Successful session-name changes are applied in memory before this method returns.
  The embedding host owns durable metadata persistence.
- `attach_hooks(&self, &mut rx4::Agent)`: append the bridge hook after host hooks.
  The initial install already does this. An embedding host that replaces the
  entire hook registry must reattach the bridge. The current host replaces only
  its named hook, so scope changes preserve the bridge. Repeated attachment to an
  unchanged registry dispatches handlers more than once.
- `shutdown(&self) -> anyhow::Result<()>`: await `session_shutdown`, then kill and
  reap Bun even if a handler fails. Drop kills and reaps without running JavaScript
  shutdown handlers. Shutdown is terminal, not a reload mechanism.

The install and lifecycle calls are synchronous and bounded by `request_timeout`.
Rotary's synchronous `BeforeTool` hook waits for each JavaScript promise to settle.
Tool execution uses `spawn_blocking` for IPC. The host must not hold a session write
lock while it calls these methods.

Tools read `ToolContext.session_messages` from the **executing Agent**, never a
captured parent transcript. Registry reuse therefore does not expose the parent's
messages through tool context. Custom tools refuse execution in another Agent
until the host explicitly attaches permission hooks to that Agent. The bridge
checks the executing session's identity without reading a captured transcript.
Foreground native-tool permission hooks are not automatically propagated to child
agents. The host must attach them explicitly. JavaScript module state remains
shared within one runtime. Separate runtime owners are required for separate trust
domains. Removing hooks after attachment violates this contract.

## Supported JavaScript contract

| Surface | Supported behavior |
| --- | --- |
| Default export | Function receiving `pi`; synchronous or async initialization |
| `pi.registerTool` | Startup-only registration of `name`, `label`, `description`, `parameters`, and `execute` |
| `pi.registerCommand` | Startup-only `name`, optional `description`, and async `handler(args, ctx)`; duplicate and native-reserved names reject installation |
| `pi.on` | `session_start`, `session_shutdown`, and `tool_call`; returns an unsubscribe function |
| Permission handler | Ordered, awaited handlers; `{ block: true, reason }` denies before the native executor; input mutations become native `ModifyArgs` |
| Tool execution | Ordered Process-effect tools; TypeBox validation before JavaScript `execute`; native policy and approvals still run |
| Tool result | Text content blocks, JSON-serializable `details`, optional `isError`; preserved together as JSON in Rotary's text result |
| Context | `cwd`, `mode: "rpc"`, `hasUI` reflects an attached interactive host, read-only session projection |
| UI | bounded `select(title, string[])`, `confirm(title, message)`, `input(title, placeholder?)`, `notify(message, level?)` |
| Session methods | `getEntries`, `getBranch`, `getEntry`, `getLeafId`; `getSessionId` and `getSessionName` in lifecycle hooks, permission hooks, and commands, not custom tool execution |

### Bounded interactive dialogs

The native inline TUI renders one dialog at a time. Select uses Up/Down and Enter;
confirm uses y/n; input accepts a single line (Backspace edits, Enter submits).
Escape cancels a dialog: select/input return `undefined`, confirm returns false.
Ctrl+C cancels a pending extension command, kills/reaps its runtime and discards
uncommitted host effects. Arbitrary extension-side filesystem or network effects
cannot be rolled back. While a command is pending, prompt submission and other
commands are disabled, but terminal resize and cancellation remain responsive.

Titles and confirmation messages are limited to 4,000 characters, selectors to
1–100 strings of at most 1,000 characters each, and input to 4,000 characters.
The current renderer shows one selected option and a bounded, single-line title;
it is not an arbitrary Pi component host. All dialogs share the configured bridge
request deadline (30 seconds in preferences), including user decision time. A
timeout stops the runtime and fails closed. Pi `timeout`/`signal` dialog options,
`ui.custom`, editors, widgets, overlays and custom renderers remain unsupported
and fail explicitly. `rpc-demo.ts` therefore does not load as a whole; its extra
lifecycle events/widgets are not claimed as compatible. The unmodified upstream
`permission-gate.ts` uses the supported selector on real tool-call hooks.

Command notifications are committed after successful command completion and
metadata persistence; hook notifications appear as host transcript messages.
Headless callers cannot display dialogs and retain the upstream permission
gate's explicit no-UI denial behavior.

### Commands are host actions, not tools

The host command dispatcher recognizes registered commands before reporting an
unknown slash command. `/commands` lists extension descriptions, and
`/commands <name>` describes one extension command. Native commands and aliases,
including `/sessions` and `/resume`, are reserved even when a native feature is
disabled. A conflict fails installation before native tools or hooks change.

The unmodified upstream `session-name.ts` supplies `/session-name [name]`.
The bridge implements command-scoped `pi.getSessionName()`,
`pi.setSessionName(name)`, and `ctx.ui.notify(text, level)`. Notifications appear
as host system messages. The slash dispatcher
also appends a `session_info` entry with `key: "name"` to the host Pi JSONL session
and forces a save before displaying the extension's success notification.
The latest name wins, and an empty name explicitly clears an earlier name.
Control characters become spaces, and leading and trailing whitespace is removed.
`/sessions` displays and searches the current name; `/resume` restores it and clears
the previous session's name when the selected session has no name.
The filename and original header remain unchanged. This host metadata shape is
not upstream Pi's `{name}` session-info representation.

If saving fails or no host JSONL session is available, the dispatcher reports that
the name changed in memory but was not saved. It suppresses the command's queued
success notifications and prompt. Failed writes leave metadata buffered for a later
host save; they do not erase or overwrite another session. Direct embed callers of
`invoke_command` must persist `CommandEffects.session_name` themselves.

The unmodified upstream `send-user-message.ts` supplies `/ask`, `/askwith`,
`/steer`, and `/followup`. Command context exposes `isIdle()` and `waitForIdle()`.
The host admits commands only while idle, so these return true and an already
resolved promise respectively. `pi.sendUserMessage` accepts one nonempty string
or a text-only content array per command. Text blocks are joined with newlines.
The host submits the result through its normal prompt path. Native scope,
permission hooks, policy, and approvals still gate every model-requested tool.
There is no direct tool executor or `pi.exec` convenience API.

Commands do not run while the host is busy or connecting providers. `/steer`
and `/followup` therefore support upstream's idle branch, not mid-turn delivery.
The `deliverAs` options `steer` and `followUp` are accepted only in this idle
context. Multiple messages, images, command argument completion, session
navigation, and other unsupported command-context methods fail explicitly.
`pi.getSessionName`, `pi.setSessionName`, and `pi.sendUserMessage` require a
command request. Outside commands, `ui.notify` requires an attached interactive
host. A failed command does not commit its
queued notifications, session name, or prompt. Arbitrary JavaScript side effects
remain outside this guarantee. Command failures stop the runtime like tool errors.

`label` is accepted metadata, not a custom TUI renderer. The bridge supplies
`undefined` for `signal` and `onUpdate`, as permitted by the upstream tool
signature. Native cancellation kills the runtime during an active custom-tool
request rather than delivering a JavaScript `AbortSignal`. The native call ID
remains intact in `tool_call` events and provider results. `execute` currently
receives a fresh bridge execution UUID because Rotary's executor context does not
carry the originating call ID. Extensions that correlate those two IDs are outside
this subset.

Session entries are a linear snapshot of current messages, with `type: "message"`,
snapshot-local string IDs, parent IDs, text content blocks, and assistant tool-call
blocks. `getEntries()` and `getBranch()` return the same projection. They are not
Pi's persisted JSONL tree: custom entries, original timestamps, usage metadata,
branch navigation, and stable entry IDs are unavailable. Mutating the snapshot
does not change the native session. Tool context cannot supply a native session
ID or name, so those methods throw there rather than reuse the parent's identity.

Unknown ExtensionAPI, context, UI, event, and ToolDefinition members throw
`Pi capability unavailable: ...`. Providers, arbitrary custom UI and renderers,
`pi.exec`, custom message injection (`pi.sendMessage`), resource discovery, model mutation, nested tool calls,
dynamic registration, streaming updates, and additional lifecycle events are not
implemented. Tool results with images or unsupported fields fail explicitly.

## Imports and optional dependencies

Bun `1.4.0` is the tested external runtime. The bridge does not install or update it.

Bun parses TypeScript and bundles each explicit entrypoint with its local imports.
The bridge clears TypeScript path aliases during that build so an upstream
checkout's monorepo aliases cannot redirect the supported package imports to a
complete Pi agent.

The supported virtual module exports are deliberately small:

- `@earendil-works/pi-coding-agent` and `@mariozechner/pi-coding-agent`:
  `defineTool`, the upstream identity helper. Type-only imports are erased by Bun.
- `@earendil-works/pi-ai`, `@mariozechner/pi-ai`, and `@sinclair/typebox`:
  `Type`, re-exported from the operator's real TypeBox module.

Other package exports are not emulated. Unavailable imports fail at startup.
Ordinary local imports and installed dependencies use Bun's resolver. Dynamic
package loaders, extension-relative asset lookup through `import.meta.url`, and
native package addons are not compatibility guarantees of this bundled subset.

`ui/tui/pi-extensions/package.json` pins the optional MIT-licensed `typebox` package
to `1.3.7`. `typebox.mjs` exports its real builders and `Value.Check` validator.
This dependency is separate from Cargo and native defaults. The bridge never runs
an installer and starts Bun with `--no-install`. An operator-managed installation
can use `bun install --ignore-scripts` in that isolated directory, then pass the
absolute path to `typebox.mjs`. An already installed equivalent module may also be
supplied explicitly. `None` supports hook-only extensions without schema imports;
custom-tool registration requires the validator.

Bun receives an empty explicit configuration and `--no-env-file`. Project
`bunfig.toml` preloads and automatic dotenv files therefore do not run before the
explicit extension list. The process still inherits the operator's environment.

## Trust, IPC, and failures

**Extensions are trusted user code, not sandboxed code.** Bun has the user's
filesystem, environment, network, and process access. Rotary policy gates
model-requested tools; it cannot restrict arbitrary JavaScript inside an extension.
The bridge adds no telemetry and sets `DO_NOT_TRACK=1`. That does not constrain
telemetry in operator-selected extensions or dependencies.

IPC uses JSON lines: a request may produce bounded intermediate UI frames before
its final response; dialog replies return on stdin while the JavaScript promise
is pending. Each direction has a 1 MiB frame limit. A dedicated worker serializes IO through a bounded request queue
of capacity one, with a separate reply channel per request. The response deadline
covers blocked stdin writes as well as reads. Console log, info, and debug output
go to stderr; stderr is inherited, not accumulated in native memory. Raw plugin
writes to stdout corrupt the protocol and fail closed.

Startup import errors, unsupported capabilities, invalid tool arguments, plugin
exceptions, malformed responses, and response timeouts are visible errors. A failed
response terminates the runtime; subsequent hooks deny instead of bypassing it.
An oversized native request is rejected before writing it. Drop, cancellation,
and shutdown kill and reap the direct Bun child. Descendant processes deliberately
spawned by trusted extensions are not managed by this bridge. There is no embedded
VM memory limit, process sandbox, restart loop, package discovery, or orchestration.

## Runtime choice

The removed QuickJS implementation at Telekinesis commit `f931c25` used `rquickjs`
with per-extension memory and stack limits. It removed TypeScript annotations with
regular expressions and expected global `__hostcall` and `__execute_tool` functions.
Its tests exercised handwritten globals rather than upstream ExtensionAPI modules.
It did not implement normal package imports or an awaitable extension event loop.

The external Bun process adds a runtime requirement and process overhead, and loses
QuickJS's in-process heap limit. In return, it provides real TypeScript parsing,
ES modules, local dependencies, and JavaScript promises without adding a VM or a
TypeScript parser to native defaults. Process termination gives the native host a
deadline even when JavaScript loops forever. This is an execution boundary, not a
security boundary. Neither runtime supplies a universal Pi API shim.

## Verification commands

The ordinary locked offline gate runs the missing-runtime test and marks Bun tests
as explicitly ignored:

```sh
cargo test --manifest-path ui/tui/Cargo.toml --locked --offline --all-features
```

The real-runtime tests require an explicitly installed Bun and TypeBox plus the
pinned upstream checkout:

```sh
TK_PI_TEST_BUN="$(command -v bun)" \
TK_PI_TEST_TYPEBOX="$PWD/ui/tui/pi-extensions/typebox.mjs" \
TK_PI_TEST_UPSTREAM="$PWD/../pi" \
cargo test --manifest-path ui/tui/Cargo.toml --locked --offline --all-features \
	pi::extensions::tests -- --include-ignored --nocapture --test-threads=1
```

The tests run unmodified upstream `hello.ts` and `permission-gate.ts` through a real
Rotary Agent with a recording provider. They check the greeting and details,
current session reads, a denied bash call whose native executor never runs,
TypeBox rejection, native approval denial, historical imports, child-session
isolation, plugin errors, console separation, frame bounds, timeout, and process
reaping. No provider credentials or network calls are required.

Command tests also load unmodified upstream `session-name.ts` and
`send-user-message.ts` without TypeBox. They dispatch naming, description lookup,
and usage notifications through the host slash surface. They verify idle text
submission, native approval denial, executing-session isolation, every reserved
native name, duplicate registration, unsupported APIs, and uncommitted effects on
failure. Naming regressions check immediate save and reload, latest-name selection,
explicit clearing, control-character sanitization, unrelated-session isolation,
session listing and resume, and visible save failures without success notifications.
Serial execution avoids contention with the existing 500 ms timeout
fixture's Bun startup deadline.
