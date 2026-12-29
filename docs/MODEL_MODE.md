# Configure model roles

`model_mode` is a native module for the TUI and `tk exec`. It uses the
existing preferences, configured providers, and tool registry. It is not Pi
JavaScript plugin compatibility or a general plugin loader. ACP and the embed
SDK do not apply these role preferences.

## Defaults and overrides

TK asks the selected provider which models your account can use. It compares
versions numerically within each role, so `6.10` ranks above `6.9`. It keeps
your saved or resumed main model and fills only roles you haven't pinned.

| Provider | Main | Oracle | Subagents |
|---|---|---|---|
| OpenAI and Codex | Sol | Astra | Luna |
| Anthropic | Sonnet | Opus or Fable | Haiku |
| xAI | Grok | Grok | Fast or Mini |
| Z.ai | GLM | GLM | Flash |
| Google | Flash | Pro | Flash Lite |

If a tier is missing, roles can share a listed model. TK skips specialized
variants and uses available models.dev metadata to exclude non-chat and
non-tool models and break ties by output price. These tiers estimate capability,
not parameter counts. Public metadata cannot add a model to an account listing.

TK checks models.dev alongside the provider listing. If the listing finishes
first, TK uses cached metadata when available and otherwise ranks by model ID
and provider capabilities without waiting for the public catalog.
TK caches the three selected IDs for one hour per endpoint and credential.
Discovery has a 1.5-second startup budget. If the listing fails, OpenAI and
Codex fall back to `gpt-6.1-sol`, `gpt-6.3-astra`, and `gpt-6-luna`. Other
providers keep their configured main default and normal child behavior.
To follow new versions, leave roles unset. The example below pins versions.

Configure and authenticate the providers first using the normal Telekinesis
provider setup. To override roles, merge this example into
`~/.telekinesis/prefs.json`, keeping your other preferences. Replace the provider
and model values with ones you use.

```json
{
	"plugins": {
		"model_mode": {
			"enabled": true,
			"main": { "provider": "openai", "model": "gpt-6.1-sol" },
			"oracle": { "provider": "openai", "model": "gpt-6.3-astra" },
			"subagents": { "provider": "openai", "model": "gpt-6-luna" }
		}
	}
}
```

Start `tk` or `tk exec "Explain this project"` after saving the file. The example
uses one provider with distinct models, but each role accepts its own
`provider` and `model` pair, including a different provider.

Omitting `model_mode` uses the defaults above. Set `enabled` to `false` to
disable the role module; disabled role settings do not require credentials.
When supplying a `model_mode` object, set `enabled` to `true` to enable it.
Every supplied role must name a configured provider and a nonempty model.
Invalid roles fail at startup, even if an exec flag overrides `main`.

## Select the main and subagent models

- `main` is the foreground orchestrator. If absent, normal model selection applies.
- `oracle` registers the `oracle` tool with its own provider and model.
- `subagents` sets the worker provider and model.

In `tk exec`, an explicit `--provider` or `--model` bypasses the configured
`main` pair. A nonempty `TK_PROVIDER` also bypasses it. Oracle and subagent
settings still apply. For example:

```sh
tk exec --provider openai --model gpt-6.1-sol "Review this change"
```

In the TUI, use `/model` to select the main model. The host persists the selected
provider and model in `model_mode.main` while the module is enabled. This does
not replace a separately configured `subagents` role or change the oracle role.

The orchestrator handles simple requests directly. When the scope allows it,
the system prompt asks it to start named workers for independent assignments,
collect their results, and verify the combined outcome. Workers get their own
instructions and task, not the parent's conversation. The model decides how
to split the work. Rotary sets no default worker count cap. Provider quotas,
machine resources, permissions and turn budgets still apply. Each worker uses
model requests. In the TUI, use `/subagent list` to check progress or
`/subagent cancel <id>` to stop a worker.

## Consult the oracle

The main agent can call `oracle` when stuck or when it needs a second opinion.
The tool automatically includes the executing agent's current conversation:
user requests, assistant messages, tool calls and tool results. It accepts one
nonempty `question` string for a specific question and any additional evidence:

```json
{ "question": "Review this retry rule: retry only HTTP 429 and 503, at most twice. What failure cases does it miss?" }
```

Each invocation makes one model call with the question and a snapshot of the
current session. The question and evidence have separate fields in one
consultation request. Evidence labels distinguish the caller's requests,
unverified assistant statements and observed tool outputs; they are not replayed
as the consultant's own conversation. System instructions and pending oracle
tool requests are excluded from the evidence. The newest 64 KiB are retained; longer transcripts explicitly report
that older context was truncated. The question is always supplied in full.
Shared tools read the executing agent's history, not a captured parent session.
Workspace files are available only when their contents have entered the
conversation, for example through a read tool. The oracle has only a structured
answer channel and cannot inspect paths or change files. The call times out
after 120 seconds. The host unwraps the answer text, validates cited evidence
IDs against supplied records, rejects claimed actions, and returns `MISSING`
when the oracle reports missing evidence. Invalid responses return tool errors.
This validation does not guarantee factual accuracy or enforce a question's
requested prose format; check relevance and evidence before using the advice.

The process-local usage ledger includes main, oracle, and child calls. Provider
billing still applies; missing price metadata is reported as unknown rather
than free. The ledger does not reconstruct prior-process usage on resume.

## Pi extensions and Markdown skills

Pi session compatibility covers JSONL v3 sessions, tool-name aliases such as
`read_file` → `read` and `run_command` → `bash`, and the Rust embed SDK
`create_agent_session`. The optional JavaScript extension bridge and its
supported API subset are documented in [Pi extensions](PI_EXTENSIONS.md).
It is separate from model-role configuration and Markdown skills.

Markdown skills are separate from `model_mode`. Build the TUI with
`--features skills`, or use `--features full` to include skills with the other
optional capabilities:

```sh
cargo build --manifest-path ui/tui/Cargo.toml --features skills
```

The host loads skills at startup from `~/.agents/skills`, the bundled `skills`
directory, and the workspace's `.telekinesis/skills`. Discovery reads Markdown
files directly in each directory and `<name>/SKILL.md` one directory deep. It
does not recursively search deeper directories.

For example, a workspace skill at `.telekinesis/skills/retry-review/SKILL.md`
can contain the following text. This is a file-content example, not a Pi
extension or an installer command:

```markdown
---
name: retry-review
description: Review retry rules for unsafe repeats.
trigger_patterns: [retry-review]
---
# Instructions
Check whether repeated requests can duplicate writes. State missing evidence.
```

Start the skills-enabled binary from that workspace, then enter
`retry-review: inspect our retry policy`. Prompt matching uses case-insensitive
substring matches against `trigger_patterns`. A stock Pi `description` alone
does not trigger activation. A Markdown `# Triggers` list is also supported.

Implementation references: [role configuration and oracle](../ui/tui/src/model_mode.rs),
[preferences and skill directories](../ui/tui/src/host.rs),
[exec selection](../ui/tui/src/exec.rs),
[TUI startup](../ui/tui/src/tui.rs),
[model selection and persistence](../ui/tui/src/app.rs), and
[Pi compatibility](../ui/tui/src/pi/mod.rs). Skill parsing and matching use
Rotary's `src/skill_engine/engine.rs` and `registry.rs` at the revision pinned in
[`ui/tui/Cargo.toml`](../ui/tui/Cargo.toml).
