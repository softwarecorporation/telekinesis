# Harbor × Terminal-Bench 2.1 (telekinesis)

Local CLI harness bench for `tk` / `rx4` via [Harbor](https://www.harborframework.com/).  
**Not** Cloudflare Computer / orbs (those live in tk-cloud only).

See [PLAN.md](./PLAN.md) for phases, adapter design, and model lock.

## Compare `tk exec` with feedback off and on

`feedback.py` runs two local fixtures independently of the Harbor adapter stub.
These are not Terminal-Bench scores. Run from the repository root with Python 3.10+.

```sh
python3 -B -m unittest discover -s bench/harbor -p 'test_feedback*.py'
# Offline Docker smoke: use a trusted, already cached image with python3.
python3 -B bench/harbor/feedback.py --image node:22
```

Smoke runs a fixed Python stand-in for `tk` with networking disabled. Expect
`smoke: true` and eight successful trials. The metrics are synthetic.

### Run a native Apple Silicon pilot

Use a trusted arm64 `tk` binary. Without `--live`, a loopback server scripts
the real read, edit, and write tools, and the parent grades files after exit.
Without `--paired`, the runner performs one transport and grading check per
model and task. It sets neither switch and reports **no treatment effect**.
This works with a release binary that lacks metrics.

```sh
python3 -B bench/harbor/feedback_mac.py /path/to/tk-before
python3 -B bench/harbor/feedback_mac.py /path/to/tk-candidate --paired --repeats 1
```

For live calls, provide only `ZAI_CODING_PLAN_KEY` through your secret manager.
The mediator consumes Coding Plan quota for `glm-5.3` and `glm-5.3-flash`.
It uses the fixed Z.AI coding endpoint without redirects, proxies, or a
pay-as-you-go fallback. Two repeats run 16 trials, each capped at eight
requests and 120 seconds for `tk`. Save stdout to a new file:

```sh
set -C
python3 -B bench/harbor/feedback_mac.py /path/to/tk-candidate --paired --live --repeats 2 > candidate.json
```

`sandbox-exec` denies access by default. It permits the trusted binary, system
loader, temporary files, and one loopback port. The child gets a random local
token instead of the provider credential. The mediator forwards the conversation
with normalized workspace paths, offers only `read`, `edit`, and `write`, and
rebuilds calls using exact fixture filenames and bounded string arguments.
It returns synthetic completion text, never the upstream response verbatim.
Native token totals use the mediator's provider reports, including for old
binaries. Missing usage and USD remain null. Docker and native timings are
not interchangeable.

### Compare matched file edits with FX or OpenCode

With Apple Silicon `tk` and FX 0.0.5 or OpenCode 2.0.25, run both clients on the same port,
inventory and child-scope fixtures. The first command uses scripted calls
to check transport and file operations. It does not measure model accuracy.

```sh
python3 -B bench/harbor/feedback_mac.py /path/to/tk --fx /path/to/fx --repeats 10
python3 -B bench/harbor/feedback_mac.py /path/to/tk --opencode /path/to/opencode --repeats 1
python3 -B bench/harbor/feedback_mac.py /path/to/tk --fx /path/to/fx --task scope --live --repeats 1
```

Live mode first checks both binaries offline. Each selected task costs at most
16 GLM-5.3 Coding Plan requests per repeat (eight per client). The mediator
maps FX gateway calls to the same read/edit/write schemas as tk. The user task
is identical; each client supplies its own system instructions and tool output.
FX can open ancestor directories of the temporary workspace to resolve edits,
but cannot read sibling files. Both clients use fresh homes and workspaces.

OpenCode runs a fresh password-protected loopback service per trial. The timer
includes service startup and teardown. The sandbox permits only the mediator
and service ports. `--auto` lets OpenCode read the synthetic `client.env`.
The mediator only returns validated fixture calls, translating `old_string`
and `new_string` to OpenCode's native edit fields. Offline preflight checks
the read content because a scripted edit can succeed even after a denied read.
`cli_rss_mib` and `service_rss_mib` are separate process peaks. `rss_mib` stays
null for OpenCode: adding non-simultaneous peaks cannot establish total peak RSS.

The runner alternates order across tasks and repeats. It checks exact fixture
bytes, including unchanged files, without executing generated code. In `scope`,
changing both iterator calls would break inspection and fails grading. A
redaction marker in a tool result sets `redacted_tool_output`; no transcript is
saved. `tool_calls` counts calls issued by the mediator, not successful edits.
`rss_mib` is the child process peak from macOS `wait4`. Compare complete pairs
only. A transport failure stops the batch and prints partial results. These
small diagnostic cases do not count as held-out repository scores.

### Verify the candidate before comparing arms

Both runners check each model offline before starting live pairs. The probe
requests the same file twice and inspects the tool results sent back to the
model. It requires two tool starts, both copies with `TK_FEEDBACK=0`, and an
elision notice instead of the second copy with `TK_FEEDBACK=1`. A mismatch
stops the run before any upstream request. This verifies deduplication, not
each individual feedback rule. The candidate must switch both together.

### Run Docker trials

Live calls can cost money. Use a disposable Docker host with no exposed host
services. **Do not supply keys to the runner or put them in the image.**

1. Build a clean Linux image with Python 3, a shell, and the release `tk` binary
   in `/usr/local/bin`. Include its runtime libraries, but no source tree, user
   config, volumes, or credentials. Confirm that the build implements both
   `TK_FEEDBACK=0/1` and `TK_EXEC_METRICS=1`. The runner strips `openai/`
   from model IDs and rejects duplicates before launching containers.
2. Create a dedicated network with `docker network create --internal tk-eval`.
   Attach only a trusted OpenAI-compatible inference gateway as `gateway`
   (`docker network connect --alias gateway tk-eval GATEWAY_CONTAINER`).
   It must serve streaming chat completions at `http://gateway:8000/v1`, ignore
   the dummy bearer token, and keep any upstream credentials outside the trial.
   Restrict requests to the benchmark models and enforce spend limits there.
   Model tools can reach the gateway. Do not expose admin or forwarding APIs.
3. Pin the model revisions and sampling settings at the gateway. Disable response
   caching. Record those settings and the Git revision alongside the report.
   Replace the example image and identifiers below with your own.

```sh
python3 -B bench/harbor/feedback.py --image tk-eval:local --live-network tk-eval \
  --model model-a --model model-b --repeats 4 > feedback.json
```

Each model gets `repeats` pairs per task, alternating off-first and on-first.
Use an even count to balance order within each task. Both arms use the same
image ID, prompt, initial files, low effort, and 12-turn limit. The worker
disables automatic role selection to keep the model fixed. Each trial starts
in a fresh non-root container with a read-only root, temporary home and workspace,
and no host mounts. The worker stops `tk` after 120 seconds.

`runs` records execution order. Success requires a successful JSON result and
exact file hashes for the public port edit or CSV aggregation, including files
that must stay unchanged. Extra files don't count. No model text or raw logs
enter the report. A wrong answer counts as a failure. Execution errors and
timeouts also set a nonzero process exit status.

`models` reports success rates and means by arm. `on_minus_off` averages within-pair
differences, using only pairs with both values. `n` counts observations, and
`null` means unavailable. Latency covers the `tk` process, excluding Docker setup
and grading. `TK_EXEC_METRICS=1` adds `usage.tool_calls` (main-agent tool
execution starts) to `tk exec --json`. The runner sums the released `usage.roles`
across providers and roles, including failed requests. Token totals are unknown
unless `reported_usage` covers all `requests`. Some gateways send usage after
the stream's finish event, which rx4 can miss. `usage.cost_usd` is currently
null. Check actual charges at the gateway.

## Layout

```text
bench/harbor/
  PLAN.md                      # design + phases
  README.md                    # this file
  agents/tk_harbor_agent.py    # TkHarborAgent stub (Phase C)
```

## Prerequisites (Phase A+)

| Need | Notes |
|------|--------|
| Docker | Required to *run* Harbor tasks; **not** required to land this scaffold |
| `pip install harbor` | After Docker is available on box or cp.local |
| `OPENAI_API_KEY` (or provider key) | Codex / OpenAI-backed fixed model |

This PR is **plan + stub only**. Smoke and full sweeps wait on Docker.

## Run commands (once Docker exists)

```bash
pip install harbor
export OPENAI_API_KEY=...   # Codex + any OpenAI-backed model

# Phase A — Codex smoke (3–5 task ids, k=1)
harbor run -d terminal-bench/terminal-bench-2-1 \
  --agent codex \
  -m openai/<FIXED_MODEL> \
  --task-id <id1> --task-id <id2> --task-id <id3> -k 1

# Phase C — custom tk (after adapter is fleshed out)
harbor run -d terminal-bench/terminal-bench-2-1 \
  --agent bench.harbor.agents.tk_harbor_agent:TkHarborAgent \
  -m openai/<FIXED_MODEL> \
  --ak model=openai/<FIXED_MODEL> \
  --task-id hello-world -k 1
```

Exact `--agent` import path depends on Harbor version — validate with `harbor agent list` / installed-agent API.

## Docker gate

- **This PR:** no Docker required (docs + stub only).
- **Phase A/C smoke:** blocked until Docker (or docker.sock) is available on box / cp.local.
- Do not block tk-cloud CF Computer / orbs work on this bench.

## Stub status

`agents/tk_harbor_agent.py` sketches `BaseInstalledAgent` methods (`name`, `install`, `run`, `populate_context_post_run`) without importing harbor at module load so CI stays green without the package.
