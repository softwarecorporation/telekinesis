# CLI benchmarks

Compare clients only within a model, task set and request budget. The
[Astra evaluation](ASTRA.md) used upstream repository verifiers. The
[HumanEval pilot](../comparison/README.md) tested single Python functions.

## Historical results with GPT-6 Luna

All nine configurations ran the same 16 local exercises five times. Only four
also ran the six terminal and two repository tasks. Each cell counts verifier
passes over attempts. A dash means the client did not run that group.

| CLI | Local | Terminal | DeepSWE | Mean local time¹ | Mean local peak memory² |
| --- | ---: | ---: | ---: | ---: | ---: |
| tk 0.6.31 | 71/80 | 2/30 | 0/10 | 22.89 s | 10.25 MiB |
| [tk 0.6.32 candidate](https://github.com/softwarecorporation/telekinesis/commit/ff7611ee7109a1ec6e5c9dbd9309eda62c783c69) | 76/80 | 3/30 | 0/10 | 10.76 s | 10.44 MiB |
| Pikachu | 74/80 | 4/30 | 0/10 | 10.68 s | 16.61 MiB |
| Crush | 76/80 | 0/30 | 0/10 | 13.98 s | 43.96 MiB |
| Codex | 62/80 | – | – | 7.95 s | 83.86 MiB |
| FX | 75/80 | – | – | 12.46 s | 14.65 MiB |
| Oh My Pi | 73/80 | – | – | 14.21 s | 436.78 MiB |
| OpenCode | 66/80 | – | – | 14.12 s | 315.05 MiB |
| Pi | 53/80 | – | – | 8.72 s | 88.21 MiB |

¹ Time includes inference and tools on the 41 local task and round pairs where
all nine passed and exited cleanly before the deadline. ² Memory covers the
agent container and its children on all 80 local attempts, including failures.

The candidate passed 79 of 120 attempts across all three groups. Nine of its
ten DeepSWE attempts had no committed changes. Both tk builds also submitted
empty patches on ten additional repository tasks each, with no passes.
These Linux ARM64 runs used adapted graders and a 50-request limit. They do
not measure the current release or establish a winner on other models.

Run `python3 -B bench/luna/report.py` from the repository root to inspect the
[900 trial records](results.jsonl) offline. The local results in the full
suite are the same observations as in the nine-client comparison. Count them
only once.

## Per-model GLM held-out repository panels

Use Python 3.11+ with the [pinned hub index](https://huggingface.co/spaces/harness-hub/harness-leaderboard/raw/62314e1806886cf53a2277c5b976911b95e71eef/hlb/data/benchmarks.json)
and [DeepSWE archive](https://codeload.github.com/datacurve-ai/deep-swe/tar.gz/0b9fabbb63b9104d678fe965e1632f2dd9eaa2ea).
Neither command runs a model or downloads anything.

```sh
python3 -B bench/luna/holdout.py hub.json pool.tgz manifest.json
python3 -B bench/luna/holdout_report.py manifest.json runs
```

The initial selection excludes prior tasks and filtered prefixes, chooses one task
per repository in seeded hash order, then deals each language across three panels.
The bridge stopped on multiple calls during `participle-grammar-conflict-analysis`
and on malformed arguments during `opa-rego-rule-profiling`. Neither quartet
produced a score. Each time, the same slot took the next unused task in the same
language and seed order from a repository absent from panel one. Version 3 starts
with `anko-default-function-arguments`. The other 59 slots stay fixed. Panels one
and three use different Anko tasks. Each panel has 20 distinct repositories.
Keep each campaign separate. Each `runs/<task>.<client>/` must contain `generation.json`,
`result.json`, `model.patch` and the accepted DeepSWE replay from `official_grade.grade`.
When checking runs copied from another machine, pass `--tasks-root /path/to/deep-swe/tasks`
to `holdout_report.py`. The report checks the local task files against the frozen
hashes without rewriting the recorded paths on disk.
Use the same protocol throughout, one binary per client and one image per task.
All 60 prompts require branching from `main`. Before timing, each disposable
checkout gets a local `main` at the pinned base if absent. A conflicting `main`
stops the run before inference. The original branch stays checked out.
Each client has 240 seconds and ten responses, including its final answer.
Timeouts, request caps, truncated responses and malformed shell arguments count
as failures with empty patches. These trials still require a verified replay,
but new tests may not compile on the pristine base. Missing trials leave a panel
incomplete. For completed submissions, review missing required tests before scoring.
Only tasks passed by all four clients contribute to time and memory medians.
Each of the three panels must independently lead the best competitor by at least
one pass in 20 and use at most 80% of each competitor's median time and peak memory.

For historical v2 replays only, `opa-rego-rule-profiling` passes even if `HasChanges` ignores
changed rules when no rule was added or removed. After official grading, run this
separate check for every official pass, with `trial` set to its run directory:

```sh
bash bench/luna/independent/check-opa.sh "$trial/model.patch" > "$trial/changed_only.log"
```

The check uses the cached, pinned amd64 image without networking. Exit 10 means
the assertion failed. Other nonzero exits require investigation. The report
checks the patch and test hashes, keeps official counts and medians unchanged,
and withholds qualification if any official pass lacks a passing audit.

### Separate SWE-bench Pro V2 selection

Run `python3 -B bench/luna/pro_holdout.py pro.tar.gz pro.json` with the
[pinned Pro archive](https://codeload.github.com/scaleapi/SWE-bench_Pro-os/tar.gz/66f92766bba642462d4bbe5479e83f91f9211862).
This offline command selects tasks only. It does not run clients or produce scores.

Each panel has 20 distinct issues, four each from Element Web, Ansible, OpenLibrary,
NodeBB and qutebrowser. The selector excludes the 12 prior Astra issues and
OpenLibrary calibration, filters sensitive topics by keyword, and requires both
tests that the fix must turn green and separate tests that must stay green. It deals
each repository's seeded order across the three panels without replacement.
The frozen digest covers the prompts, task configuration, verifier files and
[Linux amd64 image digests](pro_images.json). Pull the full `image` reference
including `@sha256:…`. Before inference, verify offline that the pristine checkout
fails and the reference passes. Keep these panels separate from DeepSWE and Astra.

Use `python3 -B bench/luna/pro_holdout.py pro.tar.gz pro-checked.json --panel-one`
to reproduce the first panel after offline checks. Element `72a8f8f0` and OpenLibrary
`0a90f9f0` omitted 2 and 14 required tests on the pristine checkout because imports
failed. Before inference, each took the next eligible issue in its repository's
seeded order after the original 12: `ecfd1736` and `fad4a40a`, respectively.
Each replacement records the original ID in `replaces`. The other 58 slots stay
unchanged. Never replace a task based on a model result.

Use `--panel-two` instead to keep those replacements and apply three more.
Pristine Element `fe14847b` and NodeBB `04998908` omitted 25 and 6 required
tests respectively. NodeBB `76c6e302` failed a preservation test. In that order,
their replacements are `8f3c8b35`, `84dfda59` and `70b4a0e2`. The selector skips
Element reserve `27139ca6` because its pristine report omitted three tests.

Use `--panel-three` to apply all control substitutions. Four pristine reports
omitted required tests or returned setup errors. OpenLibrary `92db3454` also
had an unexpected untracked configuration file. The replacements for slots
42, 47, 49, 57 and 59 (zero-based across panels) are `dae13ac8`, `77658704`,
`7c8dc180`, `35168ade` and `e34dfc68`. The selector skips qutebrowser reserve
`473a15f7` because all 364 intended failures were setup errors.

Use `--corrected-relay` for the MiMo run. The original relay stopped serving
OpenCode after an internal summary. Slots 0 and 1 were exposed before the fix,
so keep those attempts as diagnostics only. The next two verified Element
reserves, `f63160f3` and `aeabf3b1`, take their slots and client order. Keep
slots 2 through 59 unchanged. Do not rerun a client on an exposed task.

Use `--rate-limit-reserves` to keep those substitutions and replace panel two's
zero-based slots 3 and 5 after GLM returned HTTP 429. Exclude the entire
interrupted quartet in each slot, including any completed edits. Element
`18c03daa` and Ansible `bec27fb4` inherit the original client rotations. The
selector skips `6205c704` because its pristine report omitted eight required tests.

Use `--glm-overlap-reserves` to also replace panel two's slots 12 and 14. A copied
driver started Codex on 14 while OpenCode was running on 12. Exclude both
quartets. The next NodeBB tasks `4327a09d` and `8168c6c4` inherit those slots
and rotations. Slot 12 replaces `84dfda59`, itself a control substitution.

Use `--overlap-reserves` to keep those replacements and substitute `be43cd25`
for panel one's slot 13. An offline benchmark ran on the same host during FX's
MiMo attempt. Exclude all four attempts from that slot.

Use `--fresh-queue` with the same archive to prepare separate offline controls
for a new candidate. In seeded order, reject a task if its prompt, test patch
or set of tests to fix matches any of 93 prior tasks or a task already selected.
That leaves 69 of the [74 pinned candidates](pro_fresh_images.json): 37 qutebrowser,
20 Ansible and 12 OpenLibrary. This queue has no scores. Verify both controls
and freeze the actual panels before sending any prompts to clients.

Use `--disjoint-queue` for stricter controls. Ten of those 69 candidates share
at least one test to fix with a prior task or an earlier selection, even though
their full sets differ. Exclude those ten and include the [20 pinned WebClients
tasks](pro_web_images.json). The resulting 79 candidates have no overlapping
tests to fix. Preservation tests may repeat. A pinned image alone does not
establish that its pristine and reference runs meet the control requirements.

Use `--reserve-queue` to reproduce [six additional controls](pro_reserve_images.json),
two each from Ansible, Flipt and qutebrowser. Their 41 tests to fix are disjoint
from one another and from all previously pinned candidates, including those
excluded from the earlier queues. This leaves the original queue order intact.

Use `--matched-panels` to reproduce three new panels of 20 tasks. Each has one
Element Web, seven Ansible, four OpenLibrary and eight qutebrowser tasks. The
selector deals each repository in seeded order across panels. All 60 bases are
distinct and the 472 fail-to-pass names do not overlap. On pristine checkouts,
358 failed (144, 78 and 136 by panel). The other 114 already passed on two
Element Web tasks. Every task had at least one required failure and each
reference passed all required checks.

The pool includes unused tasks from the original third panel, along with the
disjoint and reserve queues. Retire the original third panel if you use this
selection. Never run both. Exclude interrupted controls, incomplete reports,
setup errors, dirty baselines and repeated fixes. Neither Flipt reference passed,
and only two clean NodeBB tasks remained for three panels. WebClients parser
diagnostics do not qualify. These controls establish eligibility, not scores.

Save each verifier's raw `output.json`. A name on the verifier's “Missing tests”
line can mean either a failure or a test that never ran. Check the actual rows
against the manifest used for that run. For the panel-one replacements, use:

```sh
python3 -B bench/luna/pro_control.py pro-checked.json "$task" pristine/output.json reference/output.json
```

For offline controls, replace `pro-checked.json` with the file produced by
`--fresh-queue`, `--disjoint-queue` or `--reserve-queue`. The checker accepts
only pristine and reference reports for these queues. Candidate patches and
client rotations require a frozen panel manifest.

The check requires at least one observed failure on the pristine checkout,
all preservation tests passing on both checkouts and every required test passing
on the reference. It counts repeated display names once when all rows agree.
Conflicting, missing, skipped or errored required tests need review. This checks the test
reports only; verify the image digest and clean starting commit separately.

For WebClients, both pinned Jest parsers omit failures marked `✕`. Keep the
pristine `run-script-stdout.txt` and `run-script-stderr.txt` beside `output.json`.
To diagnose an omission, run:

```sh
python3 -B bench/luna/pro_jest.py "$archive" "$task_id" pristine reference/output.json
```

This replays the pinned parser twice in a temporary directory. The first run
must reproduce the original report. Replacing only leading `✕` markers with
`✗` must preserve every row and add only required failures matching the Jest
failure count. The diagnostic neither changes the reward nor admits a task
to a panel.

For a completed patch, append `--candidate client/output.json` to the same
`pro_control.py` command. For matched panels, also pass `--frozen-pristine selection/output.json`
from the original control run. The fresh pristine run must reproduce each required
test's status, even when the total number of failures matches.
The `candidate` section lists fixes, regressions and remaining failures
relative to the pristine run. A required test that passed before the edit and
fails afterward counts as a regression even if the fixture labels it fail-to-pass.
These diagnostics do not change the official reward.

For a native run, also pass `--generation run/generation.json`. Keep `model.patch`
beside that file and each `grade.json` beside its pristine or candidate `output.json`.
The checker matches both reports to the pinned image, task and starting commit,
checks the submitted patch and output hashes, and compares the official rewards
and exit codes with the required tests. `verified_replay` names the client only
after these checks pass.

For two-turn native runs, add `--metrics` and keep `result.json` and
`usage.jsonl` beside `generation.json`. The checker compares the recorded calls
with the client ledger, requires both turns to finish within 600 seconds each
without retries, and checks elapsed time and peak memory for consistency.
`metrics.turns` lists the edit and review in order. Each entry reports elapsed
seconds, request count and `provider_wall_s`, the sum of request durations
including network time. That time is already part of `wall_s`.
Compare the edit’s `last_cached_tokens` with the review’s `first_cached_tokens`
to spot a drop in prompt reuse. These are provider counts for individual
requests. A missing count is `null`, not zero. Neither count affects scoring.
The checker cannot independently measure the original process or authenticate the logs.
Only compare time and memory on tasks all four clients passed. A failed patch
can have valid measurements without contributing to either median.

Use `--summaries first/summary.json continuation/summary.json` to check the
native client rotation for one task. Supply every summary in order, including
the original attempt. Only a length cutoff can split the rotation. The next
summary must start with the first untried client on the same commit. A complete
rotation accounts for four attempts, not four passing patches. Keep each
stopped client's `result.json`, `usage.jsonl` and `incomplete.patch` in its
client directory beside the summary. The checker matches the partial patch
and stop reason to the logs, including the final HTTP 200 for a length cutoff.
With `--generation`, the submitted patch record must also match its row in
the rotation.

## Reproduce the Luna comparison

The task selection follows the [upstream GLM-5.3-Flash benchmark](https://github.com/govijr/Pikachu/blob/4cc377dda40fdeae0a2eab71c732ecef7777f8ba/benchmarks/glm-5.3-flash/README.md).
This comparison uses `gpt-6-luna` through OpenAI, with reasoning effort forced to
`none`. Do not compare its measurements directly with upstream's GLM model,
`max` effort request, older clients, or execution schedule.

## Check native repository edits offline

Run `python3 -B bench/luna/repo_preflight.py /path/to/clients` with the local
`tk-luna-base` image and regular Linux ARM64 binaries named `tk`, `fx`,
`opencode`, `codex` and `codex-code-mode-host` in that directory. Use the
release builds from `clients.py` and the `tk` build under test. The command
does not pull images, read provider keys or send inference requests.

Each client gets a fresh Git repository without external networking. The
scripted provider checks the random word returned by a native shell read
before issuing a second command to write and commit it. It checks the tool
result, final exit, committed files and clean worktree. `glm-5.3` selects
client behavior only. These rows are transport checks, never model scores.
`wall_s` covers CLI invocation through exit. `peak_bytes` is the client
container's cgroup peak, including setup, child processes and page cache.
The loopback bridge runs in a separate cgroup.

## Calibrate the Coding Plan bridge

`python3 -B bench/luna/repo_calibration.py /path/to/clients --live` first
runs all four offline checks. Omit `--live` to stop there. Live mode requires
`ZAI_CODING_PLAN_KEY` on the host and uses only the Z.AI Coding Plan endpoint
with GLM-5.3. Each client gets ten requests including its final answer, at most
40 per invocation. Provider or transport errors abort the run. Keep partial
output separate. Never restart a partial run without accounting for its usage.

The calibration asks each client to fix configuration precedence in a fresh
two-file Git repository. Each keeps its own instructions and native shell
executor. The model sees one common `shell(command)` schema and one call per
turn. Commands execute inside a networkless container with a read-only root,
temporary workspace and home, and only that client's binaries mounted read-only.
The grader checks the committed bytes of both files and a clean worktree.
`usage` lists input and output tokens per request. A request-limit exit is a
failure. These calibration rows are separate from held-out repository results.

## Prepare the host and clients

Use Python 3.12 or newer, Git, curl, tar, and Docker with Linux ARM64 support and
cgroup v2 memory accounting. `deep.py` uses `tarfile`'s `filter='data'` API.
Cross-compilation also requires Rust, the Linux ARM64 target, Zig, and
`cargo-zigbuild`. The Python scripts otherwise use the standard library.

Setup and task preparation need public network access for releases, repositories,
container images, and packages. They do not make inference requests. Do not run
them as part of an offline dry-run check.

1. Protect the private directory before setup. Preserve the other exclude rules.

   ```sh
   exclude=$(git rev-parse --git-path info/exclude)
   grep -qxF '/.amp/in/' "$exclude" || printf '\n/.amp/in/\n' >> "$exclude"
   git check-ignore .amp/in/luna/bin/candidate
   umask 077
   ```

2. Install the base image, released telekinesis, and comparison clients.

   ```sh
   python3 -B bench/luna/setup.py
   ```

   `setup.py` builds `tk-luna-base:latest` from a digest-pinned Ubuntu 24.04
   image and installs Python, Git, ripgrep, curl, and CA certificates. It checks
   the platform and Ubuntu version of an existing tag, but does not rebuild it.
   Release archives have SHA-256 checks in `setup.py` and `clients.py`.
   `clients.py` installs all comparison clients, including Codex's companion
   `codex-code-mode-host` and Pi's sibling assets.

3. Build and install the candidate after setup has created `bin`.

   ```sh
   rustup target add aarch64-unknown-linux-gnu
   git fetch https://github.com/softwarecorporation/telekinesis.git refs/pull/66/head
   git worktree add --detach .amp/in/luna/source ff7611ee7109a1ec6e5c9dbd9309eda62c783c69
   (cd .amp/in/luna/source/ui/tui && cargo zigbuild --locked --release --target aarch64-unknown-linux-gnu.2.36)
   install -m 755 .amp/in/luna/source/ui/tui/target/aarch64-unknown-linux-gnu/release/tk .amp/in/luna/bin/candidate
   shasum -a 256 .amp/in/luna/bin/candidate .amp/in/luna/source/ui/tui/Cargo.lock
   rustc --version
   cargo-zigbuild --version
   zig version
   ```

   The copy command assumes Cargo's default target directory. Adjust it if
   `CARGO_TARGET_DIR` is set. The measured build used rustc 1.98.1,
   cargo-zigbuild 0.23.0 and Zig 0.17.0, with default features, not release PGO.
   Binary SHA-256: `0397cee57f6ff1595891668efdfe963b2e901f7ddf65291df64b0b9b99ddd1db`.
   Lockfile SHA-256: `f57eef3634e98812a1469d2eb22ebb824d6c8dc81d1f87e64fe56cbce555178f`.

The installed versions are defined in the scripts.

| Client identifier | Version or source |
|---|---|
| `tk` | telekinesis release `v0.6.31`, Linux ARM64 |
| `candidate` | Local telekinesis build above, package `0.6.32` at documentation time |
| `pikachu` | `govijr/Pikachu` `v1.0.1` |
| `crush` | `charmbracelet/crush` `v1.2.0` |
| `codex` | `openai/codex` `rust-v0.180.0` |
| `fx` | `vercel-labs/fx` `v0.0.21` |
| `omp` | `can1357/oh-my-pi` `v19.8.14` |
| `opencode` | `anomalyco/opencode` `v2.6.7` |
| `pi` | `earendil-works/pi` `v1.11.0` |

Upstream tested Pikachu `0.2.1`. Here Pikachu ran with `--no-save --no-undo`
and each client started with a fresh home. See [client settings](clients.py).
For Debian `/app` fixtures, `run.py` invokes both telekinesis binaries through
the checksum-pinned Ubuntu loader and libraries in `bin`. The published `tk`
needs glibc 2.39. The candidate targets glibc 2.36, but follows the same wrapper.

## Prepare the tasks before a live batch

`run.py` calls the appropriate adapter's `prepare` action for each job. To move
downloads and image creation out of the measurement session, prepare each task
before starting a batch. These are setup commands, not dry runs.

```sh
python3 -B bench/luna/local.py prepare config_fix
python3 -B bench/luna/terminal.py prepare ontology-kg-querying
python3 -B bench/luna/deep.py prepare cattrs-partial-structuring-recovery
```

Repeat with the task names in `run.py`'s `LOCAL`, `TERMINAL`, and `DEEP` lists.
Each command emits a JSON object with `image`, `cwd`, and `prompt`. Preserve image
IDs and adapter revisions. Do not replace cached image tags during a batch.

The default suite contains the same task groups as upstream.

| Group | Tasks | Pinned task source |
|---|---|---|
| Local starter and hard | The 16 identifiers in `LOCAL` | Pikachu `4cc377dda40fdeae0a2eab71c732ecef7777f8ba` |
| Terminal-Bench 4.1 | `ontology-kg-querying`, `session-window-debug`, `sound-change-cascade`, `wal-recovery-ordering` | `4070d6cef56a7d20cb5dc98d5e10ada88a6b9440` |
| Terminal-Bench 2.1 | `cancel-async-tasks`, `constraints-scheduling` | `12b7565679ce5006230b820666353673a133db93` |
| DeepSWE 1.1 | `cattrs-partial-structuring-recovery`, `tomlkit-toml-table-converters` | `0b9fabbb63b9104d678fe965e1632f2dd9eaa2ea` |

`deep.py list` also selects ten additional Python tasks by sorting the SHA-256
of `luna:` plus each eligible task identifier. The pool comes from Harness Hub
revision `62314e1806886cf53a2277c5b976911b95e71eef`. It excludes the original
pair and `bandit-`, `pwntools-`, and `ipython-` prefixes. Listing can download
metadata on a cold cache. The additional tasks are not in the default suite.
For a separate matched sample, run `python3 -B bench/luna/deep.py list` and
pass the last ten identifiers to `--tasks` with `--clients tk candidate --repeats 1`.

### Account for the environment adaptations

- `local.py` reads task files from pinned Git objects. The task image excludes
  `verify.sh`. Grading injects the trusted verifier only after the agent exits.
  `todo_feature` also needs the verifier's `todo-old.json` reset fixture.
  This scores verifier acceptance. In particular, `csv2json`, `logparse` and
  `dedupe_emails` can accept correct files without checking that the agent
  also supplied a reusable Python script. Run setup first to use Ubuntu.
- `terminal.py` uses digest-pinned Python 3.12 or 3.13 images, with Git,
  ripgrep, tmux, and procps. Verifier packages are installed during preparation.
  The two older tasks use preinstalled pytest instead of online bootstrap.
  The ontology verifier uses cached wheels checked against upstream lockfile
  hashes and an offline pip install. The WAL verifier publishes its readiness
  socket after `listen()` to avoid a startup race.
- `deep.py` builds from a digest-pinned Python 3.12 Bookworm image and the task's
  repository base commit. It changes the tomlkit dependency setup and fetches
  its test submodule. It pins pytest for the sqlfmt and sqlite-utils extra tasks
  to preserve frozen test identifiers. The sqlite-utils verifier uses a `/tmp`
  tmpfs to avoid Docker Desktop overlay fsync overhead.

These are local adaptations, not official Terminal-Bench, DeepSWE, or Harness
Hub leaderboard runs. Task definitions are fetched into the private cache,
not vendored here.

## Inspect the job plan without making requests

Without `--live`, `run.py` only prints a JSON job list. It does not prepare tasks,
start containers, validate installed clients, or call the provider. Remove the
dedicated key from the dry-run environment as an extra precaution.

```sh
env -u TK_BENCH_OPENAI_API_KEY python3 -B bench/luna/run.py docs_calibration \
	--clients tk candidate pikachu crush codex fx omp opencode pi \
	--tasks calibration --repeats 1 --workers 1

env -u TK_BENCH_OPENAI_API_KEY python3 -B bench/luna/run.py docs_core \
	--clients tk candidate pikachu crush --repeats 5 --workers 2

env -u TK_BENCH_OPENAI_API_KEY python3 -B bench/luna/run.py docs_local \
	--clients codex fx omp opencode pi \
	--tasks config_fix csv2json dedupe_emails fizzbuzz logparse median_fix \
	rename_refactor wordfreq diffu expr_eval formula lru_ttl mdtable rate_fix \
	refactor_statsapp todo_feature --repeats 5 --workers 2
```

The plans contain 9 calibration jobs, 480 core jobs, and 400 additional local
jobs respectively. These are planned job counts, not completed observations.
The planner uses seed `20261224`, randomizes task and client order within each
repeat, and defaults to five repeats and two workers. A dry run accepts unknown
task or client names, so inspect the identifiers as well as the count.

## Run live jobs only after approving spend

The following commands make paid requests.
Provide a dedicated `TK_BENCH_OPENAI_API_KEY` through your secret manager or a
non-echoing shell prompt. Do not put the key in commands, logs, or tracked files.

First, copy the calibration dry-run command, choose a fresh batch identifier,
and add `--live`. Calibration asks each client to write `answer.txt` containing
`42`; it is a transport check, not a benchmark task. Then run the core and
additional-local commands with fresh identifiers and `--live`. Keep calibration
out of benchmark exports. Do not start the full plan until the remaining budget
and calibration records have been reviewed.

```sh
python3 -B bench/luna/run.py luna_core_v1 \
	--clients tk candidate pikachu crush --repeats 5 --workers 2 --live

python3 -B bench/luna/run.py luna_local_v1 \
	--clients codex fx omp opencode pi \
	--tasks config_fix csv2json dedupe_emails fizzbuzz logparse median_fix \
	rename_refactor wordfreq diffu expr_eval formula lru_ttl mdtable rate_fix \
	refactor_statsapp todo_feature --repeats 5 --workers 2 --live
```

The meter reserves $0.50 before forwarding each request and enforces a shared
$25 ceiling across all rows in `.amp/in/luna/usage.db`, including other batches.
Unknown charges retain their reservation. The ceiling is a local estimate,
not a provider billing guarantee. Review the rate constants and actual account
limits before use. Do not delete the ledger to bypass the cap. A full plan is
not guaranteed to fit within the remaining budget.

Each trial forwards at most 50 requests. Further attempts receive a local error.
The meter accepts only the configured model and the Chat Completions or Responses
endpoint, forces `store=false` and reasoning `none`, and caps output at 8,192
tokens per request. Codex uses Responses. Other configured clients use Chat
Completions. The meter buffers provider responses, including streams, before
returning them, so streaming latency is not native client latency.

Completed trials are skipped only when their manifest still matches the binary,
prompt, agent image ID, and relevant scripts. An incomplete trial directory
blocks reuse of that trial name. Inspect failures and choose a new batch rather
than overwriting records. Do not combine overlapping client/task/repeat keys
in one report. The manifest does not capture every dependency or verifier image.

## Keep credentials and raw records private

Agent containers use `--network none`. A sidecar shares the agent's network
namespace and exposes only a loopback model endpoint. It relays requests over
Docker stdio to `meter.py` on the host. Only the host meter receives the real
provider key; clients receive a generated local placeholder token.

Clients have a fresh `/tmp/agent` home. The host checkout, credential stores, and
Docker socket are not mounted. The `bin` and `clients` directories are mounted
read-only. `clients.py` disables supported updates, telemetry, model fetching,
web search, and saved sessions through client-specific settings. The network
isolation remains the main control when a client ignores a setting. Client
permission prompts are disabled so the jobs can run unattended inside Docker.

Keep all of `.amp/in/luna` private, especially these files:

- `runs/<batch>.<client>.<task>.<repeat>/cli.log` contains native client output.
- `private.jsonl` in each trial directory contains request bodies and provider
  response bodies, including prompts, source text, and tool output.
- `grade.log`, `manifest.json`, and `result.json` contain verifier details,
  identities, and measurements. Review even these before sharing.
- `usage.db` contains the shared request ledger and budget reservations.

`run.py` sets umask `077` for new live records. This does not repair permissions
on older files. Git exclusion is not encryption or access control. Do not publish
raw logs, cache contents, or sessions. Inspect sanitized exports before sharing.

## Grade and export completed observations

Live jobs grade automatically after agent execution. Local tasks run a trusted
verifier in the submitted container, with a 120-second verifier timeout, then
discard the container. Terminal tasks copy `/app` into a fresh offline verifier
container. DeepSWE transfers only `git diff --binary BASE HEAD` into a fresh
verifier. Uncommitted DeepSWE edits do not count, as in upstream's task contract.

Verifier failures and infrastructure failures are different. Adapter exceptions,
missing telemetry, and provider errors can leave a trial without `result.json`.
Do not count missing observations as measured losses or silently exclude them
from coverage. A verifier pass can coexist with a nonzero agent exit or timeout.

After an approved live batch, export through `report.py`. This command reads the
local ledger and completed records; it makes no inference requests or verifier
runs.

```sh
python3 -B bench/luna/report.py --batches luna_core_v1 luna_local_v1 \
	--write .amp/in/luna/sanitized.jsonl
```

The exporter cross-checks each trial's call count, token totals, and successful
provider statuses against the read-only ledger. It rejects duplicate observation
keys and checks repeat numbers, request counts and token ranges. `--write`
creates a new file and refuses to overwrite one. For DeepSWE, `empty_patch`
means the committed diff was empty. One early grade lacked a patch hash.
It exports selected measurement fields, not transcripts. With no `--batches`,
the reporter reads `bench/luna/results.jsonl`.

The first four batches (`main`, `refs`, `terminal`, `pair`) predate per-run
manifests. They require `--legacy main refs terminal pair` on live export.
Their rows lack binary, image and prompt hashes. The exporter rejects differences
in those identities where recorded, but cannot verify them retroactively.
The early runners also lacked attempted-request counts. The proxy stopped
serving after 50 requests in the first local batches; later batches returned
a local HTTP 400 for further requests. No trial got more than 50 upstream calls.
Two ontology runs with unavailable verifier dependencies were excluded and
repeated after provisioning offline wheels. Calibration and initial DeepSWE
setup runs without `procps` were excluded.

## Interpret timing and limits

`wall_s` starts after the sidecar is ready and ends when the agent command exits.
It includes Docker exec overhead, inference, and tools. It excludes preparation,
grading, and container teardown. The agent deadline is 300 seconds for local
tasks, 900 seconds for `cancel-async-tasks`, and 1,200 seconds for other public
tasks. The local limit is shorter than upstream's 1,200 seconds on hard tasks.
The earlier Terminal-Bench batch allowed 1,200 seconds for all six task types,
including cancellation, which later runs cap at 900 seconds. A timeout can
still pass if the submitted work passes verification.

For each report table, shared timing uses only the same task/repeat pairs where
every listed client passes and exits zero within its deadline. The table reports
arithmetic means and ranges for shared times and for all attempts, including
failures. Accuracy averages the per-round verifier pass percentages and shows
their range. Missing attempts suppress that client's accuracy. The four-client full-suite
table and nine-client local table therefore have different timing populations.
Extra tasks use a separate `tk` versus `candidate` table. An empty intersection
prints `n/a`. Shared timing is not typical latency across all attempts.

Agent containers have a 1.25 CPU quota, 4 GiB RAM, no extra swap, a 512-process
limit, and `no-new-privileges`. There is no fixed CPU affinity. The sidecar and
host meter are outside that cgroup. Terminal verifiers use 1.25 CPUs and 4 GiB;
DeepSWE verifiers use 2 CPUs and 8 GiB. `peak_bytes` reads the agent container's
`memory.peak` before grading and excludes sidecar and host memory. Our batches
ran concurrently with two to four workers each, including other build activity.
The candidate ran later than most baseline trials. Host contention, cache state
and provider load can change timing, so these are descriptive measurements.

Calls and tokens come from the host meter, not equivalent native tool-call
events. The reporter's `At 50 calls` column counts forwarded requests, not all
rejected attempts. It does not publish a cost ranking. Native tools, prompts,
client APIs, context handling, and caching behavior differ between clients.

Pinned base digests and release checksums do not pin apt repositories or every
transitive package. Several prepared images reuse mutable local tags, and the
DeepSWE cache trusts previously downloaded metadata and archives. Record image
IDs and preserve caches for audit. Dry-run success proves only job construction;
it does not prove binary compatibility, offline verifier readiness, available
model access, grading correctness, or live budget sufficiency.

### Coding Plan runs in DeepSWE images

With the task image and `tk-luna-base` already cached, run the offline transport
check in a disposable task. Supply the four clients (including `codex-code-mode-host`)
in `CLIENTS`. Use an empty `LIB` directory for native Linux amd64 clients or
put the ARM64 runtime libraries there for ARM64 clients.

Pass the same `--model` (default `glm-5.3`) to preflight, calibration, generation,
grading and `holdout_report.py`. Use a separate run directory for each model,
architecture and set of builds. The model list reflects the Coding Plan catalog,
not guaranteed access. Never pool models or compare these shell-only scores
with runs that expose native editing tools.

```sh
python3 -B bench/luna/repo_generation.py TASK CLIENTS LIB PROBES
```

For a scored task, install Pier and use a separate output directory. This requires
the frozen selection from `holdout.py`, `ZAI_CODING_PLAN_KEY`, and verified
empty and reference controls. Never use the probe directory for scores.

```sh
python3 -B bench/luna/repo_generation.py TASK CLIENTS LIB RUNS --live-manifest manifest.json
```

One invocation rotates the starting client by task and allows up to ten model
responses and 240 seconds per client. These are constrained shell-only runs.
The bridge forwards only the first shell call per response for every client.
It counts all response tokens and records discarded calls as `extra_calls` in
the turn log. It never retries the response or combines shell commands.
Wall time includes client startup and model calls, excluding container setup and
verification. Memory is the whole agent container's cgroup peak, including setup
and filesystem cache. Only committed changes count. Capped trials submit an empty
patch. All four clients finish before any verifier starts. To defer verification,
add `--phase generate`, then rerun with `--phase grade` and the same paths.
Grading needs no plan key and refuses incomplete quartets or changed task images.
Resume verifier failures with `--phase grade`. An interrupted generation
leaves a `started` marker and requires investigation before any further inference.

Live `generation.json` records `turns` in response order. `plan_s` includes the
HTTP round trip and response decoding. Subtract its sum from `wall_s` to see
time outside the provider calls, including startup, bridge work and tools.
Equal `command_id` values identify identical requested commands within a trial
without recording their text. A repeat alone does not imply unchanged output
or even execution: a late command can be dropped at the deadline.
