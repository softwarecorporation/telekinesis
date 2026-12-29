# Astra evaluation protocol

This is a local comparison on a fixed sample, not a leaderboard submission.
[panel.py](panel.py) lists 12 [DeepSWE](https://github.com/datacurve-ai/deep-swe/tree/0b9fabbb63b9104d678fe965e1632f2dd9eaa2ea) tasks and 12 [SWE-bench Pro V2](https://github.com/scaleapi/SWE-bench_Pro-os/tree/66f92766bba642462d4bbe5479e83f91f9211862/v2) tasks.
The sample excludes the Adaptix and OpenLibrary calibration issues. Repositories
repeat, especially in Pro. Five fresh attempts on one issue still represent one
issue. The sample does not estimate performance on the full datasets.

## What counts

Each task gets five rounds of nine configurations, with a seeded order per
round. Each attempt starts in a new networkless task container. All clients use
`gpt-6.3-astra`, medium reasoning, default service tier, at most 8,192 output
tokens per request and no harness-wide request count limit. Generation uses
the task's time, CPU and memory limits. The host forwards native Responses
requests and converts text Chat Completions and function calls to Responses.
It buffers replies before delivering them. Clients retain their own tool sets,
prompts and orchestration. The bridge handles one inference request at a time
per attempt, so workers share that queue. Pikachu, Pi, OMP and Crush receive
128,000-token context metadata. The host enforces medium reasoning upstream.
The `tk` build uses `ff7611e` and `candidate` uses `9b203b2`, both with default
features and no PGO. Neither includes the later `89e6f5c` delegation retest.
Both retain Rotary's default of 50 iterations per agent, including the final
answer. This is separate from the removed shared request cap: one attempt can
use more than 50 requests across the lead agent and its workers.

* DeepSWE: only committed changes count. Pier 0.3.1 replays the patch as a
  commit, then the task collects it for a separate verifier. The captured and
  collected patches must match byte for byte.
* Pro: capture the working tree including nonignored new files. Harbor 0.22.0
  runs upstream `PatchReplayAgent` in a fresh environment. This measures fresh
  replay only, not the in-place score. The verifier uses upstream network policy.

The upstream binary reward determines success, including for empty patches and
nonzero CLI exits. An infrastructure error is not a zero. Inspect failed jobs
and replay the saved patch without regenerating it. Never substitute additional
attempts for a failed solution. Do not combine different binaries in one batch.

The report counts empty diffs separately. An empty DeepSWE submission means
that the final commit tree matched the starting tree. It says nothing about
uncommitted edits. For example, tk timed out on its first aiomonitor attempt
and Pikachu exited 0 on its first Scriggo attempt. Both last reported local
changes, but neither submitted a committed diff. Both received zero. On Pro
the corresponding count covers empty working-tree diffs.

The report rejects a grade if the trial reward differs from the verifier's
reward file. A pass also requires a passing result for every test in the
task's fail-to-pass and pass-to-pass lists. Pro can report failures outside
those lists without changing the score.

For a zero in either suite, the private report flags required tests with no
observed result. DeepSWE marks them as failed with `missing from report`.
An assertion failure counts as observed. A patch that failed to apply never
reached the tests, so the report skips this check for that case.

Check the raw events before attributing missing results to the patch. If a
test process dies before its first test without a build or assertion error,
replay the saved patch once and the unchanged base once in fresh verifiers.
Keep both diagnostics separate for every client. A different replay result
shows instability. It does not identify the cause or replace the original grade.

`official_report.py` counts timeouts across all graded attempts when the CLI
exits with status 124 or 137 at or after the task deadline. For example,
`2 (1)` means two commands timed out and one of their patches passed. That
pass also counts in the official score. A note below each table lists other
nonzero exits, including early exits with status 124 or 137, when present.
For example, OpenCode logged `ECONNRESET` and exited 1 after 440.49 seconds
on its fifth Navidrome `27875ba` attempt. Harbor passed both required tests.
The logs do not show whether the client received the final model response.

The panel report counts every grade, but computes means only on tasks with
all 45 results. Each suite shows the mean and range of five round accuracies.
The combined table gives each matched task equal weight, even when the suites
have different numbers of matched tasks. Mean time, peak memory and estimated
cost include failures and timeouts.

The **shared mean wall time** answers a narrower question: how long did each
client take when all nine succeeded? It includes a matched task and round only
if every client passed, exited with code 0 and finished within the deadline.
The report gives the number of qualifying pairs and shows `n/a` if none qualify.

Wall time spans CLI invocation through exit, including tools and inference but
excluding setup and grading. Peak MiB measures the generation container's
cgroup `memory.peak` from setup through CLI exit. It includes child processes
and page cache, so it cannot tell us the CLI's resident memory alone.

ARM64 clients run in amd64 task images on an ARM64 Docker host. The panel stages
one issue at a time, with up to two DeepSWE or three Pro attempts in flight,
including grading. Early runs sometimes left slots idle behind a slow attempt.
The scheduler now starts the next seeded attempt when any slot opens.

Each issue uses the same five queue orders. Candidate tk precedes baseline tk
in rounds 1, 2, 4 and 5. On the first nine fully matched issues, the candidate
made the first Astra request of the pair in 36 of 45 rounds. We cannot separate
the effect of the build on timing from order, concurrent jobs, emulation, host
load or provider caching.

## NodeBB ships three untracked Redis files

The official NodeBB `7679737` image contains three files in `appendonlydir/`.
Without a checkout change, `git add -A` would include all three in an empty
submission. The first three setup attempts stopped before any model call.

For this image only, [the runner](official.py) checks the base commit, the
exact list of untracked paths and their SHA-256 hashes. It adds just those
paths to the disposable checkout's `.git/info/exclude`. The files stay in
place. Other changes still fail the clean-tree check. A new file in the same
directory still enters the patch. Harbor replays it in the unmodified image.

All nine clients use the same setup for all five rounds. The first five
DeepSWE and first four Pro tasks used the original runner. From NodeBB on,
[the report](official_report.py) permits only the recorded change to
`official.py`. All other generation scripts must match across both groups.

In a separate unchanged control, Harbor reported 284 test results for 275
distinct required names. The repeated names had consistent outcomes. All 268
existing tests passed and all seven new tests failed.

## All 45 qutebrowser patches passed the required tests

For qutebrowser `6b320dc`, the [Pro V2 verifier](https://github.com/scaleapi/SWE-bench_Pro-os/blob/66f92766bba642462d4bbe5479e83f91f9211862/v2/tasks/instance_qutebrowser__qutebrowser-6b320dc18662580e1313d2548fdd6231d2a97e6d-v363c8a7e5ccdf6968fc7ab84a2053ac78036691d/tests/test.sh#L203-L214)
scored 985 of the 1,046 tests it ran. All 45 patches passed all 985.
Both unchanged controls failed the two fail-to-pass tests and passed
the other 983 required tests.

Outside the score, the same 59 tests failed in all 47 runs, including 57
Hypothesis fixture checks. Two more tests sometimes failed with Qt event
loop warnings. One failed in 44 patched runs and one control. The other
failed in 33 patched runs and neither control. These runs do not establish
whether the patches caused either warning.

## ArkType patches crashed while building recursive validators

Candidate tk submitted five distinct patches. All five passed every one
of the 1,704 required checks. Baseline tk passed in rounds one, two and
five. The two builds took about the same time on this issue: 913.57 s per
attempt for the candidate and 909.77 s for the baseline.

In round three, baseline tk passed 1,701 checks and Pikachu passed 1,702.
Both failed two recursive cases. Pi failed the same cases in round two.
In round four, baseline tk, Pikachu, FX and OpenCode each passed 1,702
and failed those two cases. Pikachu's fifth patch failed the same two
checks with the same initialization error as its previous two.

In offline replays, all seven failing recursive patches from rounds two
through four tested `null` against an unfinished validator and crashed
before the first assertion. Each client's first-round patch passed all
six assertions. The four round-four patches passed their own recursive
examples. We tried an object with a required `next` field
that accepts another such object or `null`. Starting at the nullable
definition worked. Changing only the starting reference to the object
caused all four patches to throw. The candidate handled both starts.

Baseline tk and Pi also failed an existing test that compares the exact
TypeScript error for a numeric `propertyNames` schema. This was the only
failure for Crush in round two and FX in round three. With TypeScript 5.9.3,
allowing references changed the error text in all four patches. Each still
rejected the number and accepted a string schema. Baseline tk's local Mocha
run passed 67 tests with `--skipTypes`, so it never checked that error.

In round five, FX passed its own eight assertions but rejected valid
objects in two official cases. For example, a schema declared string
properties `a` and `b` and required `b` when `a` was present. The patch
rejected an object with both strings. Changing only the array-form
`dependencies` keyword to the equivalent `dependentRequired` made all
13 assertions in the two cases pass. These replays do not replace any
official grade.

## Pikachu finished three Scriggo attempts without a commit

In rounds one, three and five, `git status` showed local changes. Pikachu
exited 0 without requesting `git commit`. DeepSWE collected an empty diff
each time. All 1,049 existing tests passed and all 48 new tests failed
in each round. The verifier never saw the uncommitted changes.

In all three attempts, Astra answered immediately after Pikachu
[summarized the older messages](https://github.com/govijr/Pikachu/blob/4cc377dda40fdeae0a2eab71c732ecef7777f8ba/src/agent_context.cpp#L224-L275).
Each summary mentioned the commit requirement and the outstanding work.
Only the summary request disabled tools. The next request offered all ten
tools again. In round four, Astra made 16 more tool calls after the summary,
including a commit, and the patch passed. We cannot tell why it stopped in
the other three rounds.

## One Scriggo package crashed before its tests ran

In round two, Pikachu's Scriggo patch passed all 48 new tests and 871 of
1,049 existing tests. The `cmd/scriggo` process received `SIGSEGV` during
initialization. It started none of its 178 tests. DeepSWE filled in 178
missing results and returned zero. That zero stays in the comparison.

In one separate replay, the same patch passed all 1,097 tests. The unchanged
base passed all 1,049 existing tests and failed all 48 new ones. Both used
the same task checksum and cached image, without model calls. Neither replay
explains the crash or contributes a grade.

## One Element Web attempt lost its CLI measurements

The host runner restarted during round five of Element Web `cf3c899`.
Harbor passed all 92 required tests on the recovered Crush checkout. The
runner had not saved the CLI exit code, elapsed time or peak memory. We kept
the 17 requests ($0.575201) in the ledger and did not rerun generation.
The replay counts only as a diagnostic. The other 44 slots on this issue
can contribute to graded coverage, but the issue cannot enter matched means.
The standard export still requires all 1,080 measurements.

After an interruption, replay saved generations through the official grader.
If a paid attempt has no generation record, reconcile its manifest and charges
before resuming. A private `interrupted` file in the trial directory contains
the SHA-256 of the original `manifest.json`. The scheduler skips that slot
and the report lists it separately. Both reject a mismatched manifest or
a marker alongside `generation.json` or `result.json`.

## Calibration and capped attempts stay separate from the comparison

On the Adaptix and OpenLibrary calibration issues, both official verifiers
rejected an unchanged checkout and accepted the reference fix. Those checks
used no model attempts. The Astra calibration (`astra3`) and the first run
(`panel1`) shared a 50-request limit across each client and its workers.
Neither batch contributes to `panel2`.

Each row below averages all graded attempts on one issue, including failures.
Five rounds across nine configurations give 45 possible grades per issue.
The two incomplete rows have uneven coverage across clients.

| Batch | Suite and issue | Graded | Passed | Mean accuracy | Mean wall s | Mean peak MiB | Mean est. USD |
|---|---|---:|---:|---:|---:|---:|---:|
| Calibration | DeepSWE Adaptix | 45/45 | 34/45 | 75.56% | 278.31 | 307.79 | 1.550 |
| Calibration | Pro OpenLibrary `00bec1e` | 45/45 | 45/45 | 100.00% | 51.41 | 251.21 | 0.257 |
| `panel1` | DeepSWE aiomonitor | 34/45 | 20/34 | 58.82% | 282.55 | 504.64 | 1.773 |
| `panel1` | DeepSWE SQL formatter | 45/45 | 41/45 | 91.11% | 223.04 | 1699.78 | 1.900 |
| `panel1` | Pro OpenLibrary `6e889f4` | 45/45 | 44/45 | 97.78% | 83.22 | 230.29 | 0.760 |
| `panel1` | Pro qutebrowser `6b320dc` | 44/45 | 44/44 | 100.00% | 100.17 | 369.35 | 0.263 |

`panel1` ended with **149 passes in 168 grades**. In 18 of the 19 failures,
the client requested more calls after the limit and submitted no committed
patch. We stopped before the remaining 11 aiomonitor attempts. `panel2`
requires fresh attempts on all 24 issues, including the earlier successes.

One additional `panel1` attempt incurred charges but has no grade. DNS
resolution failed during OpenCode's fifth qutebrowser attempt. The runner
removed the container before it saved wall time, peak memory or the final patch.
We kept the charges and the unresolved request reservation in the ledger.
Harbor accepted a reconstruction of the logged edit. That diagnostic replay
supplies neither a score nor timing for the missing attempt.

## Aiomonitor delegation retest

We selected `aiomonitor-task-snapshots-diff` after observing a failure. These
ten diagnostic attempts are excluded from the nine-configuration comparison.
Both builds used the same DeepSWE fixture, Rotary revision and 50-request limit.
The only change under `ui/tui` was the delegation guidance in `SYSTEM_PROMPT.md`.

| tk build | Passed | Mean requests | Mean wall s | Mean peak MiB | Mean est. USD |
|---|---:|---:|---:|---:|---:|
| [Previous](https://github.com/softwarecorporation/telekinesis/commit/dadd8b8e4dda9f4298f2d8c1f5a74b212824a634) | 0/5 | 50.0 | 253.82 | 365.24 | 1.598 |
| [Revised](https://github.com/softwarecorporation/telekinesis/commit/89e6f5cc9dcfdc1e660cd93a4371d7aa000575cd) | 5/5 | 31.2 | 309.00 | 422.80 | 1.255 |

The previous build launched two workers per attempt and exhausted the shared
budget without committing. The revised build kept the API, callers and tests
together. It launched no workers and committed a passing patch in 29–34 requests
each time. The longer mean time compares completed work with failed attempts.
This test cannot establish a speedup or predict accuracy on other issues.

## Aiomonitor retest without a shared request cap

On the same issue, [tk 8f5a6a8](https://github.com/softwarecorporation/telekinesis/commit/8f5a6a845ccfef45dc9e2ccef89a641517f5670a)
with [Rotary d5d1528](https://github.com/softwarecorporation/rotary/commit/d5d152821889ddbab38e01da9c1699775e9d4607)
passed five fresh DeepSWE attempts under the three-hour task timeout. These
serial retests (`recovery1`) are separate from both the capped diagnostics
above and the frozen comparison. Each row represents a different committed patch.

| Attempt | Passed | Requests | Wall s | Peak MiB | Est. USD |
|---|---:|---:|---:|---:|---:|
| 1 | 1/1 | 30 | 306.43 | 446.01 | 1.744 |
| 2 | 1/1 | 22 | 235.28 | 436.14 | 0.885 |
| 3 | 1/1 | 28 | 296.52 | 413.59 | 1.095 |
| 4 | 1/1 | 28 | 290.35 | 452.84 | 1.107 |
| 5 | 1/1 | 27 | 260.08 | 455.78 | 1.055 |
| Arithmetic mean | 100% | 27 | 277.73 | 440.87 | 1.177 |

No attempt reported a persistent process inspection failure. These passes
do not show whether a retry occurred or explain the baseline stall. In a
separate offline Linux test, forcing the first process inspection to fail
left the baseline waiting. The revised build retried inspection and completed
without running the shell command twice.

## Awilix retests cost less but did not improve accuracy

On `awilix-async-container-initialization`, 6 of 45 official attempts passed.
The other 39 passed all 162 existing tests and 23 of 24 new tests. In the
remaining test, initializing a child scope also started an unrelated singleton
in the parent. All 45 passed when the parent initialized first.

The task says parent singletons must not be *reinitialized*. The child-first
test also requires the first initialization to wait for the parent. All 45
submissions included scope tests. None explicitly checked that the unrelated
singleton stayed untouched. We kept the official scores.

We selected this issue after grading. Only the frozen candidate row below
counts toward the comparison. Each row includes five attempts on the same
fixture, including failures. Cache share is cached input tokens divided by
all input tokens across the five attempts.

| tk build | Passed | Mean requests | Cache share | Mean wall s | Mean peak MiB | Mean est. USD |
|---|---:|---:|---:|---:|---:|---:|
| Frozen candidate (`panel2`) | 2/5 | 72.0 | 27.7% | 355.69 | 880.27 | 11.123 |
| Same build as the uncapped aiomonitor retest (`awilixfix1`) | 1/5 | 36.8 | 93.0% | 308.46 | 629.15 | 1.481 |
| Added guidance to check fresh state (`isolation1`) | 0/5 | 40.8 | 91.2% | 319.59 | 643.07 | 1.943 |

We dropped the extra guidance. The revised build made fewer requests and
reused more input, but these five attempts per build cannot establish whether
the changes affected accuracy. The retests ran separately from the panel,
so the wall times also reflect differences in host load.

## All ten Navidrome retest patches passed, but two commands timed out

On SWE-bench Pro V2 Navidrome `27875ba`, each frozen tk build reached the
3,000-second deadline in four of five attempts. Harbor accepted all ten
patches, including the eight from timed-out commands.
The [Rotary change](https://github.com/softwarecorporation/rotary/commit/07ad9bd3f916a384d4bea1d78c0f2c10503e6593)
lets Linux check `/proc` when the inspection command times out.

After observing the stall, we ran each diagnostic build five times on the
same fixture. Harbor passed `TestMime` and `TestServer` on all ten distinct
patches. Neither diagnostic batch counts toward the panel.

| tk build | Passed | Timeouts | Mean requests | Mean wall s (range) | Mean peak MiB | Mean est. USD |
|---|---:|---:|---:|---:|---:|---:|
| [Retry only](https://github.com/softwarecorporation/telekinesis/commit/8f5a6a845ccfef45dc9e2ccef89a641517f5670a) (`navrecovery1`) | 5/5 | 2/5 | 12.4 | 1511.67 (479.19–3000.08) | 986.78 | 0.235 |
| [Linux fallback](https://github.com/softwarecorporation/telekinesis/commit/d2e24a7b124fdf746af60262b7a5cd64ede3dc96) (`navprocfs1`) | 5/5 | 0/5 | 15.4 | 596.34 (435.99–739.32) | 1007.52 | 0.278 |

Both timed-out commands logged a process inspection timeout after retrying.
The logs do not show whether the fallback ran. These results cannot establish
what caused the frozen builds to stall or how much time the change saved.

## Search guidance avoided missing-command errors in five Navidrome retests

[tk](https://github.com/softwarecorporation/telekinesis/commit/2451e49e2375d35e0389db5570ef477c849b8a32)
stopped recommending `rg` unconditionally. [Rotary](https://github.com/softwarecorporation/rotary/commit/79f8de0dc3cab2f4b2384ddfddba6b525e1f00a1)
now recommends built-in search tools when the agent does not know whether
`rg` is installed. We counted attempts with `rg: command not found` in tool
output. Checking availability alone does not count as a failed search.

| Diagnostic | Passed | Missing `rg` error | Mean requests | Mean wall s (range) | Mean peak MiB | Mean est. USD |
|---|---:|---:|---:|---:|---:|---:|
| Linux fallback (`navprocfs1`, same five runs as above) | 5/5 | 5/5 | 15.4 | 596.34 (435.99–739.32) | 1007.52 | 0.278 |
| Revised search guidance (`navsearch1`) | 5/5 | 0/5 | 18.4 | 625.20 (512.09–740.47) | 1012.71 | 0.301 |

Harbor passed both tests on all ten patches. No run timed out or spawned a
worker, so these retests do not measure delegated search. Mean cost and wall
time were higher with the revised guidance. The batches ran separately on
one issue under varying host load. Neither counts toward the matched panel.

We also checked the built-in `grep` tool offline. A search for one file
returned matches from a sibling file, and a missing path looked like a
valid search with no matches. [Rotary now searches only the named file](https://github.com/softwarecorporation/rotary/commit/7fb8250a3ef240cf8ed81c4452a41f7b992efb1c).
In five alternating CLI pairs on macOS and five on Linux ARM64, only the
revised build handled all ten file searches, all ten sibling-only misses,
and all ten missing paths correctly. Both builds found both files when
asked to search the directory. This check adds no benchmark grades.

## A broad search skipped every NodeBB source file

In five fresh read-only copies of the NodeBB image, the default directory
walk found 4,561 eligible files. The first of 630 files under `src` came
at position 3,851. The built-in `grep` and `find` stop at 2,000 files, so
both missed a known result at the repository root and found it under `src`.
[Rotary now flags a partial search](https://github.com/softwarecorporation/rotary/commit/32779e4370daeb2b8d1413ffba30d22253637911)
and suggests narrowing the path. Exactly 2,000 eligible files do not trigger
the warning.

We alternated the previous and revised CLI in those five Linux containers
and in five macOS pairs on a 2,505-file fixture. Only the revised build
flagged all 20 partial misses and all 20 partial hits. Both builds kept the
early matches and distinguished scoped hits from misses. These were offline
checks. Neither frozen tk build called either tool in the 5,433 recorded
tool calls across 100 graded attempts through NodeBB.

## Repeated queries missed changes in a shared checkout

A worker or editor changed a file and added another between two identical
requests. The lead reused old `grep`, `find` and `ls` results. Only `read`
with tracking enabled saw the edit. Changing `src` to `./src` made all four
tools return current results. [Rotary now reruns those queries](https://github.com/softwarecorporation/rotary/commit/809587ff8171e70944109059cd03a71fe06298f9)
instead of reusing the lead's cached results.

We ran five alternating CLI pairs per case with read tracking on and five
with it off. The results matched on macOS and Linux. On each platform, the
previous build returned 5 of 40 correct results after worker writes and
5 of 40 after editor writes. The revised build returned 40 of 40 in both
cases. Both returned 40 of 40 on an unchanged checkout. These checks ran
offline. In the first 51 graded attempts per frozen build, neither repeated
any of these four calls with identical arguments within an attempt.

## Explaining that a wait timeout stops the process changed Astra’s next action

In the five `navsearch1` attempts, tk called `exec wait` eight times for Go
tests. Five waits of 1–60 seconds stopped the process group. Three waits of
400–600 seconds finished successfully. A short wait cannot poll the process:
once the deadline expires, another wait cannot recover it.

We replayed each of the eight requests five times per version, changing only
[Rotary’s `exec` description](https://github.com/softwarecorporation/rotary/commit/adcc51d33248b776f9eeea4b4158598893492090).
The previous wording ran first in 20 of 40 pairs. We counted explicit waits
for the same process. All other decisions were shell calls.

| Original outcome | Description | Wait ≤60 s | Wait >60 s | Shell call |
|---|---|---:|---:|---:|
| Stopped (5 contexts) | Previous | 23 | 1 | 1 |
| Stopped (5 contexts) | Revised | 0 | 25 | 0 |
| Finished (3 contexts) | Previous | 0 | 11 | 4 |
| Finished (3 contexts) | Revised | 0 | 10 | 5 |

The 25 revised waits in the first group ranged from 120 to 300 seconds.
Twelve chose 120 seconds, which may still be too short. All three finished
contexts already contained a previous timeout. These histories come from the
same five attempts, so they are not independent. We executed none of the 80
suggested actions. This diagnostic (`waitdecision1`, $2.306 estimated) does
not measure completion, accuracy or speed and contributes no panel grades.

Separately, a local provider drove the real CLI through a short-lived shell
fixture. With a one-second wait, the child never wrote its completion file
and a second wait could not find the process. With four seconds, the file
appeared and the shell exited 0. Both builds behaved this way in five
alternating pairs on each of macOS and Linux ARM64. Only the description
changed.

## Background results moved an unchanged todo list

Across 802 requests from 35 diagnostic attempts on seven issues, six requests
delivered a new background tool result. In all six, tk moved the same todo
list to the end of the conversation. Removing that list from both requests
restored the previous input as an exact prefix. These six requests averaged
27,303 input tokens, of which Astra reported 2,551 cached.

[Rotary](https://github.com/softwarecorporation/rotary/commit/3ee28e92e2203469f9684d3ddb77d2cd5178845b)
now distinguishes a background result from user steering. We made a file read
finish in the background and compared the requests tk sent to a local provider.
In five alternating pairs on each of macOS and Linux ARM64, the previous build
lost the prefix every time and the updated build preserved it every time.
These offline checks measure request order only. They do not establish a cost
or latency saving, and they do not count toward the panel.

## Unchanged verification summaries also broke the prefix

The five separate Scriggo retests each made 50 lead requests. In 45 of
245 consecutive pairs, tk moved an unchanged, already stale verification
summary without a new check. Moving only that summary back restored the
exact previous input prefix in 23 pairs. In the other 22, the response
countdown had also changed. All five retests predate the fix below.

[Rotary now keeps an unchanged summary in place](https://github.com/softwarecorporation/rotary/commit/6981fb689963614ffc4c3b82031f1688950e9876).
We ran five alternating CLI pairs on macOS and Linux ARM64 for each of two
ways to edit a file: the write tool and a shell command. With feedback on,
the previous build preserved the prefix on 0 of 60 unchanged transitions
and the revised build on 60 of 60. Both marked the check stale after the edit
and put a new check after its own result, even when the counts matched.

With feedback off, both builds preserved all 60 prefixes. With the response
countdown active, both changed all 60 because the remaining count changed.
These checks used a local provider. They measure request order, not Astra
cache hits, cost or speed.

## A shared worker could leave a passing check marked fresh

The lead started a worker and ran `bun test`. The test passed. After the
worker changed the input in the same checkout, the lead still saw a fresh
pass. Rerunning the test failed. [Rotary now tracks activity in the shared
checkout](https://github.com/softwarecorporation/rotary/commit/0f0a0aa945ec9bc92a37d70b6cbc600ab5ccfff1)
without giving workers the lead's results.

We ran five alternating CLI pairs per case on macOS and Linux x86-64 with
a local provider. On each platform the previous build marked 0 of 25
affected checks stale and the revised build marked all 25 stale. Cases
covered a file write, a shell edit with each exit outcome, and a write
overlapping the test in each start order. All 25 reruns failed on each
build. Both builds kept all ten controls fresh per platform: the worker
only read the input or edited a separate checkout. Neither frozen client
had this verification display, so the finding does not explain a grade.

## A managed program could edit files after a check passed

The lead or a shared worker started a program with `exec`. The program waited
until `bun test` passed, changed the test input and exited. The previous build
still showed a fresh pass. [Rotary now tracks the program until it stops](https://github.com/softwarecorporation/rotary/commit/6ae4832dea3af0680f54c9125a4762642b1fed0a).
Overlapping checks stay stale until the agent reruns them.

We ran five alternating CLI pairs per case with a local provider on macOS and
Linux x86-64. On each platform, the previous build marked 0 of 10 affected
checks stale and the revised build marked all 10 stale. All 10 reruns failed
on both builds. Both kept all 10 controls fresh when the program failed to
start or wrote in a separate checkout. Killing the program before it wrote
also left all five overlapping checks stale on the revised build. Rerunning
them gave five fresh passes. These offline results add no Astra grades.

## Clipped shell output now identifies the first incomplete line

In 28 of 40 diagnostic attempts, tk clipped at least one shell result. Of 144
distinct 8 KiB previews, 141 ended mid-line. The model retrieved one artifact,
using an explicit line number. That 959-byte retrieval succeeded. These logs
show how often clipping occurred, not how often it prevented a solution.

We tested the CLI against a local provider with a 181-line file. The preview
ended partway through line 84. Following the old hint returned only lines it
already showed. Even with `start_line: 84` and `max_bytes: 16384`, the agent
clipped the result again and created a second artifact.

[Rotary](https://github.com/softwarecorporation/rotary/commit/504183403701b8b3b1bee56bcfe6cfe5f1eb9663)
now names the first incomplete line and marks truncated pages. With the same
16 KiB request, tk returned lines 84 through 181 in one page. We alternated
builds five times on each of macOS and Linux ARM64. The revised build returned
all 98 lines every time. The old build never did. A 512-byte query found the
last line on both builds. These offline checks do not measure Astra accuracy
or speed and do not count toward the panel.

## Follow-up pages now tell tk where to resume

In the second [Scriggo retest](#all-five-separate-scriggo-retests-submitted-passing-commits),
two follow-up reads stopped mid-line at 12,506 and 8,192 bytes. Both said
the output was truncated. Neither gave a line number for the next request.
The patch passed, so this observation does not explain a failed grade.

We gave the CLI a 357-line file and followed only the line numbers it returned.
The old build showed 78, 120 or 158 complete lines after the initial preview,
depending on the page limit. [Rotary](https://github.com/softwarecorporation/rotary/commit/4d6e2385cfee6d85afa215863a1c4e00a0ea905f)
now identifies the first omitted match. At page limits of 8,192, 12,506 and
16,384 bytes, tk returned all 274 remaining lines in order. With a filter and
an end line, tk returned all 131 matches. Both builds found a single late
match without another page. We saw the same results in five alternating
pairs per case on both macOS and Linux ARM64, using a local provider.

## Redacting long shell output slowed the CLI before clipping

Across both frozen tk builds on the first four DeepSWE and first three Pro
issues, 427 of 2,516 distinct observed `bash` results exceeded 8 KiB. We
counted each call once per trial, including workers. Another 14 calls had no
observed result. Later reads revealed just three original sizes: 13,083,
14,432 and 15,193 bytes. The logs do not give individual command timings.

Rotary redacts the entire result before it clips the preview. In a separate
macOS profile, 301 of 304 main-thread samples were in `find_prefix_runs`.
It searched the remaining text for each credential prefix at every character.
[Rotary now scans once per prefix](https://github.com/softwarecorporation/rotary/commit/a06120a5c1e2596af591db78a239bb972fdba4e8)
and redacts overlapping matches in full.

We compared [tk before the change](https://github.com/softwarecorporation/telekinesis/commit/2409211fad0d80a8ef777b42a3324c639bc65ffa)
with the same code using the new Rotary revision. We alternated five pairs
of Linux ARM64 release builds per size on a busy host. Each fresh `tk exec`
process ran `cat` on synthetic UTF-8 text using a local provider and half a
CPU. Both builds returned the expected preview and saved the exact file when
clipped. Times cover process start through exit.

| Output bytes | Previous mean ms | Revised mean ms | Previous median ms (range) | Revised median ms (range) |
|---:|---:|---:|---:|---:|
| 512 | 47.18 | 46.59 | 20.70 (19.06–93.08) | 22.51 (16.12–110.02) |
| 8,192 | 277.40 | 28.83 | 267.09 (180.70–377.65) | 29.97 (13.95–50.82) |
| 13,083 | 582.32 | 22.97 | 511.75 (493.41–762.25) | 21.24 (19.20–31.98) |
| 14,432 | 754.32 | 26.10 | 759.39 (584.43–960.13) | 20.62 (20.11–47.52) |
| 15,193 | 785.63 | 38.55 | 771.93 (660.64–970.03) | 26.33 (23.21–75.88) |
| 34,986 | 3,907.00 | 34.32 | 3,981.97 (3,157.34–4,453.90) | 31.34 (16.25–70.37) |

At 512 bytes the timings overlap. At 8,192 bytes and above, every revised
run finished sooner. The 34,986-byte case comes from the pagination fixture.
These offline results do not measure Astra speed or explain its timeouts.

## A timed-out shell can still change files

All 15 Navidrome diagnostic attempts above passed. Across `navrecovery1`,
`navprocfs1` and `navsearch1`, respectively, 8, 9 and 8 distinct `bash`
calls returned only a timeout message. These are tool deadlines inside an
attempt, separate from the 3,000-second CLI deadline. The logs cannot show
which commands had already produced output.

In an offline CLI check, a shell created a file and printed to both streams
before timing out. The previous build lost the output and returned a cached
directory listing without the file. [Rotary](https://github.com/softwarecorporation/rotary/commit/caa8acb4ea2c259998444396829c223eb5f2be7f)
now reports the timeout first, preserves output already read and refreshes
the next listing. In five alternating pairs on each of macOS and Linux ARM64,
the new build showed both streams and the file every time. The old build did
neither. These checks used a local provider and contribute no Astra grades.

## Long shell output hid nonzero exits

Three of the ten frozen tk and candidate attempts on OpenLibrary `6e889f4`
contained four shell results whose 8 KiB previews omitted the exit code.
The saved output showed three exits of 1 and one of 127. The requests matched
the previews byte for byte and never asked for those artifacts. All ten
patches passed. We found six more hidden exits in the separate capped run.

[Rotary](https://github.com/softwarecorporation/rotary/commit/9fffb5a0abb1719b5002203abd4d7fb30fda94da)
now puts a nonzero exit before the output. tk reads that status before any
exit codes printed by the command. We alternated the two builds five times
on each of macOS and Linux ARM64 with a local provider. On each platform
the revised CLI showed the correct status in 15 of 15 clipped previews,
compared with 0 of 15 before. Both builds returned the complete redacted
output on request. These checks measure visibility, not task accuracy.

## A pipeline can hide a test runner's exit status

Four qutebrowser checks in three frozen tk or candidate attempts piped
pytest through `tail`. The model saw the failure counts but no nonzero exit.
By default, Bash reports the last command's status. All three patches later
passed Harbor.

We replayed 12 requests from 11 attempts five times per description. In each
pair we replaced only the `bash` description, using either the pre-change
development build or [Rotary's standalone test guidance](https://github.com/softwarecorporation/rotary/commit/eedb1d59ed05e15018caf0c7edda9291d5cef063).
Each version went first in 30 pairs. The table counts proposed next responses.

| Original check | Description | Standalone test | Piped test | Test then another command | No test |
|---|---|---:|---:|---:|---:|
| Piped, failures visible | Previous | 0 | 20 | 0 | 0 |
| Piped, failures visible | Revised | 10 | 1 | 4 | 5 |
| Piped, passes visible | Previous | 2 | 17 | 0 | 1 |
| Piped, passes visible | Revised | 20 | 0 | 0 | 0 |
| Standalone control | Previous | 4 | 2 | 0 | 4 |
| Standalone control | Revised | 10 | 0 | 0 | 0 |

We counted a pipeline with a trailing command once as a pipeline. Five revised
responses inspected diffs instead of running the failing checks. Both versions
only inspected files in all ten read controls. Test targets varied. We ran none
of the proposed actions. This diagnostic (`shellguidance1`, $3.521 estimated)
measures command choice and adds no official grades.

Separately, a local provider drove the CLI through a real pytest fixture in
five alternating pairs on macOS and five on Linux ARM64. Both builds showed
the failure count but no nonzero exit after `| tail -3`. Standalone checks
reported the correct exit and test counts for a pass, a failure, and a failure
with clipped output in every run. The change leaves Bash behavior intact.

## Skipping every selected pytest test hid a prior failure

After a failing check, we ran pytest again with only skipped tests selected.
Pytest exited 0. The previous tk build replaced the failure with a fresh
pass. [Rotary](https://github.com/softwarecorporation/rotary/commit/ca2f5708ebd745402be86687ac7440551da40151)
now keeps the earlier failure visible and marks it stale when the final
pytest summary reports only skips, deselections and optional warnings.

We alternated the builds five times per case on both macOS and Linux with
a local provider. Across three skip-only cases, the old build reported a
fresh pass in 30 of 30 runs. The new build did so in none. Both builds
kept the correct exit status in all 50 controls per build, including mixed
results and empty selections. These offline checks add no Astra grades.

## Package scripts hid the same failure

The direct pytest fix missed `npm test` and `bun run test`. When a script
exited 0, tk checked the command the package manager printed but ignored
the test runner's summary. [Rotary now checks both](https://github.com/softwarecorporation/rotary/commit/ce0d7d8622501bb147b720acf74868967da0438b).

We ran five alternating CLI pairs per case and package manager with a local
provider. The previous build reported a fresh pass in all 40 skip-only
pytest runs across macOS and Linux, and all 20 empty Go runs on macOS.
The revised build kept the prior failure visible as stale in all 60 cases.
Both builds reported the correct exit status in all 70 controls per build,
including mixed runs where some tests ran. Go was unavailable on the Linux
host. These offline checks add no Astra grades.

## Bun can exit successfully without running a test

Bun includes skipped and todo cases in its `Ran` total. It can also exit 0
when no files or tests match. [Rotary](https://github.com/softwarecorporation/rotary/commit/3a2f546054a4eeb7a05d7faa5af0df6276c0ac9a)
now checks the final pass count and Bun's no-match messages. A run with no
executed tests leaves the previous failure visible as stale.

We ran six empty selections and three controls through `bun test`,
`bun run test` and `npm test` on Linux with Bun 1.4.4 and a local provider.
Across five alternating pairs per case and command, the old build reported
90 false passes in 90 empty runs. The new build reported none. Both builds
correctly reported all 45 controls per build, including a passing test
that printed a misleading `No tests found!` line. These offline checks
do not count toward Astra results.

## A successful Go package does not report a test count

In Navidrome retests `navprocfs1` attempt 4 and `navsearch1` attempt 2,
`go test` printed one `ok` line. tk reported zero tests passed and marked
the count complete. The output gave no count. Both patches passed Harbor.

[Rotary](https://github.com/softwarecorporation/rotary/commit/9435d71e10e9397b29fd7d5787cdb72fa7240fbe)
now marks unreported counts as partial and skips comparisons with them.
When Go explicitly reports no tests, tk keeps the previous check as stale.
We replayed Go 1.26.5 output offline through five alternating CLI pairs on
each of macOS and Linux ARM64. On each platform, the old build marked all
30 empty runs as fresh successes. The new build marked none and preserved
the prior failure each time. Both builds compared explicit Rust test counts
correctly. These replays add no Astra grades.

## Returning to an empty search exposed a cache mismatch

On `clack-async-autocomplete-options`, baseline tk attempts two and five
each passed 643 existing tests and 80 of 82 new tests. The same two checks
expected two fetches and saw three. Both patches skipped cache lookup and
storage for an empty search. The task says empty input must always fetch.
It also says caching must avoid redundant fetches.

We replayed the same input sequence in fresh containers: empty, `a`, empty,
`a`, `an`, `a`. With caching on, baseline attempt two fetched four times.
The first baseline patch and the second candidate patch each fetched three
times. Only baseline attempt two fetched again on the second empty input.
With caching off, all three fetched six times. Both official zeros stand.

## Two workers reported completion without an answer

The first 64 graded baseline and candidate tk attempts launched 86 workers.
The leads saw 84 completed results. Two had empty output: the fifth candidate
attempt on Awilix and the second baseline attempt on Clack. Both workers used
their last step, response 25, to request a shell command. The records do not
establish whether the commands ran or whether either worker affected the grade.

[Rotary now requires a final answer](https://github.com/softwarecorporation/rotary/commit/faf650e07b02a08edcea0e39d8b9231d4c7c6fca).
An offline replay exposed a second problem. A lead that polled while a worker
was running could keep reading the same cached status after the worker finished.
[Each poll now checks the worker](https://github.com/softwarecorporation/rotary/commit/ff22dda893ee68f8bb0c15f3e2582db1e897472d).
We found no confirmed stale polls in those 64 attempts.

We alternated three builds over five rounds on each of macOS and Linux ARM64.
In each round a local provider held the worker's last response until the lead
observed it running. The worker then sent a tool call, a tool call with text,
whitespace, or a final answer. After four unsuccessful follow-up polls, the
lead wrote an unrelated file to invalidate the cache. Results per platform:

| Build | Unfinished workers marked complete | Final answers accepted | Results visible without a lead write |
|---|---:|---:|---:|
| Before both fixes | 15/15 | 5/5 | 0/20 |
| Final answer check only | 0/15 | 5/5 | 0/20 |
| Both fixes | 0/15 | 5/5 | 20/20 |

The final tool call wrote its file even when the worker reported failure.
Inspect changes before retrying. These offline checks add no Astra grades.

## Workers missed their response countdowns

Of those 86 workers, 22 reached response 16. None of their 110 requests on
responses 16–25 included the countdown that tk enabled for the lead. Only the
two workers with empty results reached response 25.

[Rotary now passes the feedback setting to each worker](https://github.com/softwarecorporation/rotary/commit/cbad4ac54fb0d8a8c65be6c5d79cd6e21317c172).
Each worker counts down its own limit and keeps its own verification history.
In five alternating CLI pairs on each of macOS and Linux ARM64, the revised
build showed all 50 expected warnings per platform. The previous build showed
none. With `TK_FEEDBACK=0`, neither build showed warnings.

For the two workers that reached response 25, we replayed the last two
requests five times each with Astra medium. Only the countdown changed.
The original request went first in 10 of 20 pairs. A final answer means
nonempty text without a tool call.

| Worker response | Final answers without countdown | Final answers with countdown |
|---|---:|---:|
| 24 of 25 | 0/10 | 4/10 |
| 25 of 25 | 0/10 | 10/10 |

All four early answers came from the Awilix context. Each replay started
from the saved history, so response 24 did not feed into response 25. We
ran no suggested commands and did not score answer quality. This diagnostic
(`workerdeadline1`, $1.195 estimated) adds no grades to the comparison.

## Zero worker estimates hid costs from the lead

Through Clack round three, the two frozen tk builds had 66 graded attempts.
In 48 of them, the leads started 91 workers. We linked worker prompts and
follow-up tool calls to the request ledger and counted each worker ID once.
All 89 results the leads saw reported `cost: 0`. Those workers made 1,101
requests worth an estimated $25.819165. Two more workers made 22 requests
($0.621696) before a tk timeout left the lead without their results.

The ledger already included all 2,887 requests ($361.306704) across the 66
attempts. The engine had no price for Astra. Its zero estimate did not mean
the requests were free. The benchmark uses the separate meter below.

An offline test found a second problem. Even with explicit model prices,
workers ignored the host's prices and inherited the budget from before the
lead asked for a worker. [Rotary now uses the host's prices and remaining
budget at dispatch](https://github.com/softwarecorporation/rotary/commit/5a2bb9e59e7ac0e5fb1a92cb34c62b8cab26e552).
With a $1 limit and a $0.625 lead request, the worker recorded its $0.50
response and stopped before the requested write. The response itself can
cross the limit. This check does not pool spending across workers.

We also drove the real tk terminal with a local provider in five alternating
pairs on each of macOS and Linux ARM64. The provider reported usage worth
$0.0125 for the lead and $0.01 for the worker's first response. With a $0.02
limit, the previous build wrote the file in all ten trials. The new build
stopped every write. At $0.025, both builds wrote the file every time.
With unpriced Astra usage, both builds allowed the write. Only the new
build warned when we set and queried the limit. These offline checks made
no paid requests and contributed no grades.

## The frozen clients omitted cache writes from usage reports

Through Clack, 61 of 70 attempts across the two tk builds exited normally.
The other nine timed out without a usage summary. Across the 61 summaries,
input, output and cache reads matched all 3,061 provider responses. The
clients reported zero cache writes, although 3,026 responses reported
36,217,296 tokens written to cache. The independent meter already charged
all uncached input at the write rate. No grade or ledger entry changed.

[Rotary](https://github.com/softwarecorporation/rotary/commit/0c37f2bfad32b0f6e1aec7d4ae4d6e0f02b25643)
and tk now read nested cache counts. OpenAI includes cached tokens in input;
Anthropic reports them separately. The total counts each token once, and
the engine uses any configured cache rates instead of also charging those
tokens at the ordinary input rate. tk still reports raw counts by role.

We replayed five usage records through a local provider in alternating CLI
pairs on macOS and Linux ARM64. On each platform, the old build matched only
the record with no writes. The new build matched all five, including 26,929
cache-write tokens, in both the CLI response and the local usage log.

In an interactive macOS check, the provider returned 100 input tokens
(73 reads and 24 writes) and 15 output tokens. `/usage` went from 188 tokens
to 115. `/cost` showed all 24 writes and kept the 73% hit rate. These checks
used no paid calls and added no grades.

## Astra estimates now distinguish ordinary input from cache writes

We checked [Rotary's pricing](https://github.com/softwarecorporation/rotary/commit/9148f942b89a6928da4c0ad9f65670687aaf9a5c)
against 10,060 saved responses from 334 graded attempts. All used standard
service, and every cache write had a 30-minute lifetime. The longest prompt
had 65,643 tokens. Rotary matched an independent calculation using
[OpenAI's rates](https://developers.openai.com/api/docs/pricing/) on every
request: $647.64 in total. The campaign ledger estimated $647.77 for the
same requests. It prices all uncached input as writes and rounds each charge
up to the next microdollar. We kept that upper estimate for the spending cap.

We tested the long-context boundary with a local provider and the real tk
terminal. Each first response reported 150,000 cache reads, 22,000 cache
writes, and 1,000 output tokens. With a $1.20 limit, tk allowed a file write
at 272,000 input tokens ($1.12) and stopped it at 272,001 ($2.22). Lowering
the limit to $1.10 stopped the shorter request's write too. The previous
build estimated $0 and allowed all three writes. Both builds warned about
an unknown model and allowed its write. We ran each case in five alternating
pairs on macOS and five on Linux ARM64. These checks add no grades.

## Generated files accounted for 75% of tk's patch bytes on four Pro issues

Harbor accepted all 40 patches from the two frozen tk builds on the first
four Pro issues. Of those patches, 24 included saved tool outputs or links
to worker checkouts. Their `.rx4` diff sections accounted for 1,124,323 of
1,498,310 bytes across all 40 patches, including Git headers. Pro stages
unignored files with `git add -A`. DeepSWE collects commits only.

All ten Element Web `cf3c899` patches included tool output, accounting for
58 of the 80 saved files. Both checkout links appeared in the candidate's
third round, on OpenLibrary `6e889f4` and Navidrome `27875ba`.

We tested [Rotary's runtime exclusions](https://github.com/softwarecorporation/rotary/commit/ec52b5070fb032019fc6a30e618829266339c643)
with a local provider on Linux ARM64. The lead and a worker each saved a
long tool result. A second worker used a detached checkout. We recreated
the 82 observed filenames with synthetic data and disposable checkouts in
the same directories as those three new entries. Each CLI ran five times
at a repository root and five times from a subdirectory of a linked checkout.

Both frozen builds staged all 85 generated entries every time.
[Revised tk](https://github.com/softwarecorporation/telekinesis/commit/6080e92705ee490fa8a00a37a83ef9ff2aef0466)
staged none. All 30 trials staged all eight intended changes, including
`.rx4/project.toml`, `.rx4/worktrees/README.md` and `ctxa-review.txt` in
both output directories. The offline checks did not change any grade.

## Waiting for one live child no longer scans the whole process table

In the first 71 graded attempts from the two frozen tk builds, ten used
`exec wait`. Five reported six distinct process inspection errors. Two
retries succeeded on the same process. Three attempts reached the CLI
deadline, but the logs don't show that inspection caused the timeouts.
All five patches passed.

[Rotary now checks the direct child without reaping it](https://github.com/softwarecorporation/rotary/commit/86790f96a6e987d308d8cb569121b64a5039ba86).
Once the child exits, Rotary still checks for live descendants. A successful
retry [clears only that session's error](https://github.com/softwarecorporation/rotary/commit/997a47d1a951fbc25c85ed0eb904a31facab53cb).

We ran five alternating pairs of offline CLI trials per case on ARM64.
For a shell that slept one second, wrote to both streams and exited 23,
Linux opened `/bin/ps` a median of 84 times (77 to 95) before the change
and once in every trial afterward. We measured CPU time separately with
`wait4`. The ranges below cover all five trials per build.

| Build | Median CPU ms before | Median CPU ms after | Median wall ms before | Median wall ms after |
|---|---:|---:|---:|---:|
| Linux release | 350 (334 to 474) | 24 (20 to 36) | 1,029 (1,014 to 1,207) | 1,025 (1,021 to 1,034) |
| macOS debug | 694 (639 to 738) | 82 (77 to 90) | 1,175 (1,151 to 2,111) | 1,144 (1,122 to 1,181) |

The wall times overlap. The shell still sleeps for a second, and the host
was running the panel. Both builds preserved output and exit codes, waited
for descendants with closed pipes and stopped timed-out commands. When the
Linux inspector failed only while the direct child ran, the old build
returned five errors and the new build returned five correct exits. When
the inspector remained unavailable after exit, both reported all five
errors. These trials used a local provider and contribute no grades.

## Workers can distinguish a failed inspection from a cancellation

Six workers in the first two Element Web rounds reported cancellation after
an `exec wait` with no visible result. The traces show no explicit cancel
request. They do not tell us why those workers stopped.

We forced process inspection to fail in a networkless Linux ARM64 container.
In five alternating CLI pairs, the previous build reported cancellation on
all five failed `exec wait` calls. [Rotary retained the inspection error](https://github.com/softwarecorporation/rotary/commit/56e0b97cef4b4ab73ddb43ba474e4fe2cab3e3f8)
in all five, even after cleanup succeeded.

In the [first revision](https://github.com/softwarecorporation/rotary/commit/86db3601587025abd955fc68d0b0fd21558ac71c),
workers inherited the lead's single shell inspection retry.
With one failed inspection, all five revised workers finished without help.
All five previous workers needed an explicit cleanup request. With two
failures, the revised workers waited for one explicit request, then reported
the error. Every command ran exactly once. Both builds preserved normal exits
and genuine cancellations in five pairs per case on Linux and macOS ARM64.

The lead previously saw only `stopping` and a null result while cleanup
waited for that request. [Rotary now shows the redacted cleanup error](https://github.com/softwarecorporation/rotary/commit/eae648a6ae53d7253897b0597703d41a9ae78b14)
in `list_subagents` until the worker finishes. In five more alternating Linux
pairs with two failed inspections, the lead saw the pending error in 0/5
trials before the change and 5/5 afterward. Each trial needed one cleanup
retry. None ran the shell command twice or kept the pending error after
completion. These offline checks add no grades.

## Redirected shells can finish without repeated process scans

Nine frozen tk commands timed out on Pro despite passing patches. In each,
the lead's last recorded action was a `bash` call with no visible result.
The traces do not identify the cause. In a separate networkless Linux ARM64
fixture, a single failed process
inspection left both frozen builds waiting at the five-second cutoff in all
five trials per build. The single-retry revision recovered in all five.

[Rotary now waits for the direct child](https://github.com/softwarecorporation/rotary/commit/dc55883f6c9e8494ccbc5117d1ac6102537ffe6f)
before checking descendants, even if the shell redirects both output streams.
In five alternating Linux release pairs, a half-second redirected command
needed one process scan instead of a median of 45 (43 to 49). Median wall
time hardly changed: 520 ms (517 to 525) before and 521 ms (517 to 530) after.

`tk exec` [retries the inspection](https://github.com/softwarecorporation/rotary/commit/80f3f09fd94310ea8bffa9e222e1886a1ebc81e5)
immediately, then after 250 ms and one second. With two or three consecutive
failures, the previous revision was still waiting after five seconds in all
ten trials. The new build returned the correct exit code in all ten. When
every inspection failed, both builds reported the error once and waited for
explicit cleanup. Every command ran once. Five alternating pairs per case on
Linux and macOS also preserved ordinary exits, descendant waits and timeouts.
These checks used a local provider and did not change the frozen clients.

## Both frozen builds waited after Bash exited under a tight CPU limit

We ran `printf 'verified-1\n' | head -n 1` in disposable copies of the
Scriggo image. A local provider checked the returned text and tool call ID.
Each cell counts correct results within 15 seconds across five fresh CLI
processes. We reversed the build order every round.

| CPU limit | Process inspection | Baseline tk | Candidate tk | [Revised tk](https://github.com/softwarecorporation/telekinesis/commit/6080e92705ee490fa8a00a37a83ef9ff2aef0466) |
|---|---|---:|---:|---:|
| 2 CPUs | Image's `ps` available | 5/5 | 5/5 | 5/5 |
| 0.05 CPU | Image's `ps` available | 0/5 | 0/5 | 5/5 |
| 0.05 CPU | No `ps`, forcing `/proc` | 5/5 | 5/5 | 5/5 |

In all ten waits, `/proc` showed that Bash had exited with status 0 and
tk had not reaped it. At 0.05 CPU, five separate `ps` calls took 810 to
1,100 ms each. Both frozen builds allow 500 ms before they wait for an
explicit retry. [Revised Rotary can check `/proc` after a `ps` timeout](https://github.com/softwarecorporation/rotary/commit/07ad9bd3f916a384d4bea1d78c0f2c10503e6593).

The official Scriggo runs use two CPUs. The stress test shows one way the
wait can happen. It does not establish why a panel run stalled or count
toward any grade.

## A failed `ps` could leave `tk exec` waiting after Bash exited

We forced `ps` to exit 7, die by signal, or print a partial process list
and exit 7 while a child still ran. Each case used five alternating pairs
on Linux ARM64 and five on Linux x86-64, with a local provider. The previous
build was still waiting at five seconds in all 30 trials.

[Rotary now discards the failed listing and checks `/proc`](https://github.com/softwarecorporation/rotary/commit/af102165e345f13494bf2962714e5e9012eb10f9).
All 30 revised trials returned the expected text and Bash exit code 23.
In all ten partial-list trials, the child finished writing before tk returned
the result. Both builds passed all 20 ordinary and timed-out `ps` checks
per build. Both kept waiting in five ARM64 trials each when `ps` exited 0
with malformed output. Bash ran once in each of the 110 offline trials.
The panel logs do not establish that `ps` failed in an official run.

## A command could write files after `tk exec` returned

In the first 89 graded tk attempts, the lead started 40 programs with
`exec`. For 11 process IDs across nine attempts, it never requested `wait`
or `kill`. Seven attempts timed out and two exited normally. The records
do not show whether those programs were still running at exit. None of
the 4,901 recorded tool calls used `tool_pipeline`.

We checked process ownership separately with a local provider on macOS
ARM64 and Linux x86-64. Each case ran five alternating pairs per platform.
The counts show how often the problem occurred across both platforms.

| Offline shell check | Before | [After the Rotary update](https://github.com/softwarecorporation/rotary/commit/b94fde56ef438a6c8883e348202142257ecc9502) |
| --- | ---: | ---: |
| CLI exited at the turn limit while Bash was still reading a pipe | 10/10 | 0/10 |
| Shell wrote a file after the pipeline's 30-second timeout | 10/10 | 0/10 |
| Shell wrote a file after the CLI's two-second budget expired | 10/10 | 0/10 |

Both builds returned the expected output in all ten ordinary pipeline runs.
We then kept Rotary fixed and started a program that waited for a signal
file. We created the file only after `tk exec` returned. The program still
responded in all 30 trials, covering normal completion, the turn limit and
an HTTP 400 error. [Closing the process registry before exit](https://github.com/softwarecorporation/telekinesis/commit/a5f544b3eb3416042503205bf58a41cdf9030d75)
reduced that to 0/30. Explicit `wait` and `kill` left no managed program
alive in any of the 40 control runs. These checks tracked the program's PID
and file writes. They do not explain the panel timeouts or change a grade.

## Isolated workers ran `exec` in the lead checkout

In the first 81 graded attempts across the two frozen tk builds, workers
launched 19 programs through `exec`. Eighteen launches shared the lead's
workspace by request. In baseline Awilix round five, an isolated worker's
`exec wait` timed out. The trace does not show the working directory or
explain the timeout.

We gave the lead an uncommitted edit to a marker file. An isolated worker
then read the file and copied it using relative paths. Both frozen builds
read the lead's edit and wrote the copy in the lead checkout in all five
Linux ARM64 trials per build.

[Rotary now starts the program in the caller's workspace](https://github.com/softwarecorporation/rotary/commit/4d080719ec51409e053506aeff6bc9c074b92afd).
In five alternating CLI pairs on each of Linux ARM64 and macOS, all ten
previous runs used the lead checkout. All ten revised runs read the committed
file and wrote only in the worker checkout. The lead and explicitly shared
workers still used the lead checkout in all 40 control runs. These checks
used a local provider and add no benchmark grades.

## Baseline tk finished Scriggo without committing

Both frozen tk leads used all 50 responses in Scriggo round one. The baseline
used another 67 worker requests and one oracle request. One worker reached its
25th response with a tool call and [returned no answer](#two-workers-reported-completion-without-an-answer).
The lead's last check showed seven passing Go packages, 20 modified files and
five untracked files. It reported the unfinished work on response 50. It never
ran `git commit`, so Pier received an empty diff and all 48 new tests failed.
We cannot tell whether the uncommitted changes would have passed.

The candidate used 33 worker requests and one oracle request. It committed on
response 49 and passed all 1,097 required tests. The comparison cannot isolate
the contribution of delegation, testing or the timing of the commit.

[Rotary now flags the last tool turn](https://github.com/softwarecorporation/rotary/commit/880d2876e44cf7b1e481c24f1ff0df8deb60f5f0)
when two responses remain. It asks the model to reserve the last response
for reporting.
In five alternating CLI pairs per case on macOS and Linux ARM64, the new
warning reached the local provider in all 30 eligible requests and no others.
The previous build sent the generic countdown instead. We also checked
one-response sessions and disabled feedback. The provider scripted the same
actions for both builds, so this checks the warning, not Astra's decisions.

## All five separate Scriggo retests submitted passing commits

We reran `scriggo-method-declarations` with [tk at the last-tool-turn change](https://github.com/softwarecorporation/telekinesis/commit/8e7a8bd6f6069138572f763ef9081de8cf628f94).
Pier passed all 48 new and 1,049 existing tests on each of five distinct
patches. The lead committed on response 48 in the first attempt and 49 in
the other four. It used response 50 for its final answer each time.
No lead spawned a worker. Attempts three and five each made one oracle request.

| Diagnostic | Passed | Mean requests | Mean wall s (range) | Mean peak MiB | Mean est. USD |
|---|---:|---:|---:|---:|---:|
| `scriggofix1` | 5/5 | 50.4 | 516.69 (472.78–548.12) | 599.86 | 8.499 |

The 252 requests cost an estimated $42.49 in total. This build includes
other changes to delegation and tool feedback. It predates the
[verification prefix fix](#unchanged-verification-summaries-also-broke-the-prefix).
The five attempts on this selected issue cannot isolate the effect of the
warning. None replaces a frozen attempt or enters the matched means.

## Reproduce the sample

Use Python 3.14, Docker with both architectures, the pinned Pier and Harbor CLIs
on PATH, and the [Luna setup](README.md#prepare-the-host-and-clients) through
step 3. Keep the same ledger across runs. In a clean checkout:

```sh
umask 077
export TK_BENCH_ROOT="$PWD/.amp/in/luna"
work="$PWD/.amp/in/official"
mkdir -p "$work/lib"
sqlite3 "$TK_BENCH_ROOT/usage.db" 'CREATE TABLE IF NOT EXISTS calls(trial, charge INTEGER, input, output, cached, status)'
git clone https://github.com/scaleapi/SWE-bench_Pro-os "$work/pro"
git -C "$work/pro" checkout --detach 66f92766bba642462d4bbe5479e83f91f9211862
git worktree add --detach "$work/source" 9b203b2cb855cbd80da73c6aba8f5d2cd47d8360
(cd "$work/source/ui/tui" && cargo zigbuild --locked --release --target aarch64-unknown-linux-gnu.2.36)
install -m 755 "$work/source/ui/tui/target/aarch64-unknown-linux-gnu/release/tk" "$work/after"
docker run --rm tk-luna-base sh -c 'cd /lib/aarch64-linux-gnu && tar -chf - ld-linux-aarch64.so.1 libc.so.6 libdl.so.2 libgcc_s.so.1 libm.so.6 libpthread.so.0 libresolv.so.2 librt.so.1 libstdc++.so.6 libz.so.1' | tar -xf - -C "$work/lib"
export TK_BENCH_ASTRA=1
PYTHONPATH=bench/luna python3 -B -c 'import deep, panel; deep.CACHE.mkdir(parents=True, exist_ok=True); [deep.materialize(t) for t in panel.DEEP]'
python3 -B bench/luna/panel.py "$work/pro"
```

The last command lists fixtures without inference. **A new ledger has no
spending ceiling.** The campaign ledger uses a SQLite trigger to reject any
reservation that would bring the cumulative estimate to $10,000 or more,
including earlier controls, diagnostics and unresolved requests. Set a limit
appropriate to your budget before enabling paid calls. For the campaign limit:

```sh
sqlite3 "$TK_BENCH_ROOT/usage.db" <<'SQL'
CREATE TRIGGER panel2_cumulative_ceiling BEFORE INSERT ON calls
WHEN NEW.charge IS NULL OR NEW.charge < 0 OR
     (SELECT coalesce(sum(charge),0) FROM calls) + NEW.charge >= 10000000000
BEGIN SELECT RAISE(ABORT, 'Cumulative benchmark authorization exhausted'); END;
SQL
```

Review rates in `meter.py`. The ledger prices all uncached input as cache writes
and reserves $22 per pending or unknown Astra request. This is an upper estimate,
not a provider bill.
Set `TK_BENCH_OPENAI_API_KEY` through a secret manager on the host only. Run
`python3 -B bench/luna/panel.py "$work/pro" --live` to start. Keep `.amp/in/`
private. It contains model traffic and patches. Do not run two copies.

Run `python3 -B bench/luna/official_report.py panel2` to check each reported
grade against the manifest, generation record, ledger, replayed patch and
verifier output. The report skips results while the grader holds their trial
lock. Once the grader releases the lock, an incomplete result fails validation.

Use `--export measurements.jsonl` only with all 1,080 measurements. After a
documented interruption, `--export-reconciled measurements.jsonl` requires a
verified measurement or a manifest-bound interruption for every slot. For
each interruption, it writes only the trial name under `interrupted`. The
report lists that name separately and excludes the issue from matched means.

Run `python3 -B bench/luna/official_report.py --results measurements.jsonl`
to recompute either export offline. For files with interruptions, the report
checks that each missing slot has exactly one notice and no grade. It rejects
duplicate binaries under different client names, inconsistent request counts,
invalid time or memory measurements, and costs outside the range allowed by
the token totals.
Only the private ledger has the per-request counts needed to check the exact
rate tier and rounding for every charge.
