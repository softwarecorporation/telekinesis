# Five live coding tasks on GLM-5.3

All four tk builds passed all five tasks. From the local 0.6.30 build to
the published 0.6.31 binary, median wall time fell from 1,785.40 to 1,328.07 ms.
Median adapter time fell from 1,761.86 to 1,298.56 ms. Median peak RSS rose
from 5.88 to 5.91 MiB. These runs don't establish a speed advantage.

All 55 requests returned GLM-5.3 responses. Each build got one attempt at
each of the same five [HumanEval](https://github.com/openai/human-eval)
Python functions. Times and memory are medians, with the minimum and maximum
in parentheses. **Passed** is the primary stdout score. The last two columns
show separate grading checks, not additional attempts.

| CLI | Replies | Wall ms | Adapter ms | CPU ms | Peak MiB | Passed | Indent | No footer |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| tk-before | 5 | 1785.40 (1120.07–2228.78) | 1761.86 | 14.79 | 5.88 (5.84–5.91) | 5/5 | 5/5 | — |
| tk-after | 5 | 1349.68 (1019.47–4772.72) | 1331.08 | 12.26 | 5.98 (5.94–6.06) | 5/5 | 5/5 | — |
| tk-recheck | 5 | 1466.44 (1359.52–2574.53) | 1437.80 | 15.91 | 6.08 (6.06–6.16) | 5/5 | 5/5 | — |
| tk-published | 5 | 1328.07 (1163.34–6128.00) | 1298.56 | 9.77 | 5.91 (5.86–5.97) | 5/5 | 5/5 | — |
| fx | 5 | 1899.82 (1709.96–5533.49) | 1739.93 | 37.60 | 6.45 (6.39–6.47) | 5/5 | 5/5 | — |
| codex | 5 | 4182.74 (2341.13–6499.20) | 2688.50 | 421.54 | 87.34 (87.05–87.95) | 5/5 | 5/5 | — |
| pi | 5 | 6353.86 (5090.84–10714.37) | 2458.82 | 1357.05 | 171.94 (166.91–174.55) | 4/5 | 4/5 | — |
| opencode | 5 | 6806.66 (4967.63–9264.92) | 1232.68 | 2196.16 | 397.11 (357.12–398.05) | 1/5 | 5/5 | — |
| crush | 5 | 7806.14 (6758.04–11224.01) | 2096.61 | 269.51 | 81.78 (81.05–82.53) | 4/5 | 5/5 | — |
| pikachu | 5 | 2108.74 (1476.89–14769.41) | 2067.17 | 27.89 | 9.73 (9.64–9.78) | 0/5 | 0/5 | 5/5 |
| omp | 5 | 7694.82 (5415.70–19408.05) | 1725.57 | 2199.37 | 630.81 (603.27–638.75) | 5/5 | 5/5 | — |

Pikachu appended a usage line to every answer. All five failed as Python
with that line and passed without it. Restoring indentation fixed four
OpenCode syntax errors (0, 20, 40, 80) and one Crush syntax error (20).
Pi failed an assertion on task 20. These outcomes measure what a script
can use from stdout, not just whether the model produced correct code.

## Scope and sources

The [first five reference clients](references.jsonl) ran in rotating order
during concurrent builds. [TK v0.6.30](tk-before.jsonl) ran separately after
its release build finished. [Pikachu and Oh My Pi](pikachu-omp.jsonl)
alternated in a later batch. The 15-core Mac had one-minute load averages
of 52, 34, and 46 at the start of these batches. Model latency and host
load vary too much to infer a speed ranking from these samples.

The run notes place the [first 0.6.31 candidate](tk-after.jsonl) at a
lower load of about 12, and identify it as
[d44327b](https://github.com/softwarecorporation/telekinesis/commit/d44327b2b67948643ffb2dce5a90cad148dae257).
The release executable grew from 7,706,496 to 9,178,816 bytes. The JSONL
records timings and grades, not build revisions or host load.

The [post-review rerun](tk-recheck.jsonl) used
[c9121af](https://github.com/softwarecorporation/telekinesis/commit/c9121af23759d3048d7b4a00c4001b8a55d036ed)
at a one-minute load of 16.93. The local release build measured 9,211,968
bytes before release packaging and profile-guided optimization. Its offline
request template matched the first candidate byte for byte.

The [published run](tk-published.jsonl) used the [v0.6.31 macOS ARM64 archive](https://github.com/softwarecorporation/telekinesis/releases/download/v0.6.31/tk-aarch64-apple-darwin.tar.gz)
at a one-minute load of 13.15. The executable measured 8,240,240 bytes.
The archive matched the published checksum and the offline request matched
the first candidate. Only this run used the profile-guided release package.

The separate [editing pilot](paired.json) used an earlier 0.6.31 build
and the [native paired runner](https://github.com/softwarecorporation/telekinesis/blob/d44327b2b67948643ffb2dce5a90cad148dae257/bench/harbor/README.md).
Each model tried `ports` and `inventory` twice with feedback off and twice
with it on. GLM-5.3 passed 4/4 per arm
(13 model calls off, 14 on). GLM-5.3 Flash passed 4/4 per arm (12 calls
each). The runner records the binary digest and per-run metrics. Cost is unknown.

Measured versions: [TK v0.6.30](https://github.com/tschk/telekinesis/tree/2359c330afac444a132c1664761c989c53735ecb),
[FX 0.0.5](https://github.com/vercel-labs/fx), [Codex CLI 0.165.0](https://github.com/openai/codex)
(native executable), [Pi 0.73.1](https://github.com/earendil-works/pi),
[OpenCode 2.0.25](https://github.com/anomalyco/opencode),
[Crush 1.1.0](https://github.com/charmbracelet/crush/releases/tag/v1.1.0),
[Pikachu 0.2.5](https://github.com/govijr/Pikachu/tree/6c841c9bf3af273b2f9149fb9923d45cab2b5c79),
and [Oh My Pi 18.0.0](https://github.com/can1357/oh-my-pi) (`omp`).
The [earlier benchmarks](../README.md) used different releases, local
scripted replies, or a nine-task pilot. Their numbers are separate.

**Not measured:** [Zero](https://github.com/gitlawb/zero),
[T3 Code](https://github.com/pingdotgg/t3code), and
[Zed](https://github.com/zed-industries/zed) are other
[repository references](../../.gitmodules). None has a matched trial here.
The [design notes](../../RESEARCH.md) also mention [Claude Code](https://code.claude.com/),
[Cursor](https://cursor.com/), and [GitHub Copilot](https://github.com/features/copilot)
as external agents. No scores are inferred for them.

## Recompute the table offline

Run `python3 bench/comparison/summary.py` from the repository root.
The [summary command](summary.py) includes `tk-after.jsonl` in the same
directory when present. It rejects missing or duplicate tasks. Failed
requests count against accuracy but don't enter timing or memory statistics.
Completed answers that fail the tests still count in those statistics.
If a completed Pikachu reply lacks a footer check, **No footer** shows
`incomplete` and the missing count instead of treating it as a failed test.
With `wasmtime` installed as below, run the offline regression tests with
`PYTHONPATH=bench python3 -B -m unittest discover -s bench/comparison`.

## Reproduce the live runs

Use macOS on Apple silicon with Python 3.14, `sandbox-exec`, Rust, CMake,
and Node 22.23.1. Put the clients on `PATH`. The npm distribution of Oh My
Pi 18.0.0 also needs Bun ≥1.3.14 on `PATH` for its `#!/usr/bin/env bun`
launcher. Bun can be installed separately from Node. The standalone binary
doesn't require a separate Bun installation. The commands below fetch Crush
and build Pikachu and the TK baseline in a private scratch directory.

```sh
set -e
s=$(mktemp -d)
mkdir "$s/baseline"
git archive 2359c330afac444a132c1664761c989c53735ecb | tar xf - -C "$s/baseline"
env -u SDKROOT -u DEVELOPER_DIR cargo build --release --locked \
    --manifest-path "$s/baseline/ui/tui/Cargo.toml" --target-dir "$s/target"
python3 -m venv "$s/env"
"$s/env/bin/pip" install wasmtime==51.0.0
curl -fsSLo "$s/HumanEval.jsonl.gz" https://raw.githubusercontent.com/openai/human-eval/master/data/HumanEval.jsonl.gz
curl -fsSLo "$s/py.zip" https://github.com/brettcannon/cpython-wasi-build/releases/download/v3.15.2/python-3.15.2-wasi_sdk-33.zip
echo "b8a63559c56760bbdc310dedb74fd69d10bcbafae26b705bea0ad353ad256888  $s/py.zip" | shasum -a 256 -c -
unzip -q "$s/py.zip" -d "$s/wasi"
curl -fsSLo "$s/crush.tgz" https://github.com/charmbracelet/crush/releases/download/v1.1.0/crush_1.1.0_Darwin_arm64.tar.gz
echo "c6947caee78c21f19a0d2ab650544a8cdc4423363c5c1b32404af8fd260ef485  $s/crush.tgz" | shasum -a 256 -c -
tar xf "$s/crush.tgz" -C "$s"
git clone --no-checkout https://github.com/govijr/Pikachu.git "$s/upstream"
mkdir "$s/pika" "$s/buildhome"
git -C "$s/upstream" archive 6c841c9bf3af273b2f9149fb9923d45cab2b5c79 | tar xf - -C "$s/pika"
env -i HOME="$s/buildhome" PATH=/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin \
    cmake -S "$s/pika" -B "$s/pika-build" -DCMAKE_BUILD_TYPE=Release -DBUILD_TESTING=OFF
env -i HOME="$s/buildhome" PATH=/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin \
    cmake --build "$s/pika-build" --target pikachu -j 5
run() {
    PATH="$s/pika-build:$s/crush_1.1.0_Darwin_arm64:$PATH" PYTHONPATH=bench \
        "$s/env/bin/python" -B bench/comparison/live.py "$s" "$@"
}
run crush fx pi codex opencode
run pikachu omp
run tk --tk "$s/target/release/tk"
```

Inspect the offline request templates in `"$s"/*.json` for private context.
Keep them local. Each live command requires `ZAI_CODING_PLAN_KEY` in the
environment and consumes up to five Coding Plan requests per client. Use a
new output file each time. Repeat the offline step before changing binaries.

```sh
run crush fx pi codex opencode --live "$s/references.jsonl"
run pikachu omp --live "$s/pikachu-omp.jsonl"
run tk --tk "$s/target/release/tk" --live "$s/tk-before.jsonl"
python3 bench/comparison/summary.py "$s"
```

To add a candidate, run `run tk --tk /path/to/candidate/tk` first. Review
`$s/tk.json` again. Then repeat the command with `--live "$s/tk-after.jsonl"`
and rerun the summary against `"$s"`. Use `tk-recheck.jsonl` for a second
candidate. Reserve `tk-published.jsonl` for the binary extracted from a
published release after verifying the archive against `checksums.txt`.
The summary takes its labels from filenames and cannot verify binary identity.
Keep each revision with its results. Never commit the private request templates.

## Measurement and grading

The [runner](live.py) imports the [v0.6.30 pilot](../pilot.py), including
its model adapter and [WASI grader](../grade.py). It takes HumanEval 0,
20, 40, 60, and 80 in order and rotates the
client order each round. Each CLI starts with a fresh home and workspace.
It sees a loopback fixture named `gpt-5`. Only the Python adapter receives
the plan key. It checks the captured text context and sends no tools to
GLM-5.3 (temperature 0, thinking disabled, 2,048 tokens). Crush gets a
local title and the adapter removes leading newlines from its user prompt.
Oh My Pi keeps its reminder with a normalized working directory. The adapter
normalizes the random delimiters in Pikachu's system prompt. Pikachu uses
`--no-save --no-undo` because its default Git snapshot exceeded the 30-second
offline timeout before the first request in this empty sandbox.

`passed` counts tests on stdout after the pilot's fence and indentation
normalization. `adjusted_passed` separately allows a first-line indentation
repair after a syntax error. Pikachu appends a usage line even on a pipe.
`no_footer_passed` grades its answer after removing only that final line,
without the indentation repair. The runner recognizes both `59.9s` and
`1m 00s` duration formats. The offline canonical answer must pass at
least one check. The grader runs completions only in a fresh WASI guest.
The tests share the guest interpreter with the completion.

`wall_ms` covers sandbox launch through CLI exit, including the blocking
model round trip (`adapter_ms`), but excludes setup and grading. `wait4`
records CPU time and peak RSS in MiB for the launched process, not the sum
of a process tree. Keep failed grades in the denominator. These five single
turns test prompt and output handling, not edits or tool use.
