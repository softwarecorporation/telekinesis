# Reproduce the five-task coding comparison

The [first five reference clients](references.jsonl) ran in rotating order
during concurrent builds. [TK v0.6.30](tk-before.jsonl) ran separately after
its release build finished. [Pikachu and Oh My Pi](pikachu-omp.jsonl)
alternated in a later batch. The 15-core Mac had one-minute load averages
of 52, 34, and 46 at the start of these batches. Model latency and host
load vary too much to infer a speed ranking from these samples.

Run from the repository root on macOS with Python 3.14 and `sandbox-exec`.
The reference run used Apple silicon, Node 22.23.1, Pi 0.73.1, FX 0.0.5,
OpenCode 2.0.25, native Codex 0.165.0, Crush 1.1.0, Pikachu 0.2.5, and
Oh My Pi (`omp`) 18.0.0. Put the clients on `PATH`. The commands below
fetch Crush and build Pikachu in a private scratch directory.

```sh
set -e
s=$(mktemp -d)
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
run tk --tk /path/to/release/tk
```

Inspect the offline request templates in `"$s"/*.json` for private context.
Keep them local. Each live command requires `ZAI_CODING_PLAN_KEY` in the
environment and consumes up to five Coding Plan requests per client. Use a
new output file each time. Repeat the offline step before changing binaries.

```sh
run crush fx pi codex opencode --live "$s/references.jsonl"
run pikachu omp --live "$s/pikachu-omp.jsonl"
run tk --tk /path/to/release/tk --live "$s/tk.jsonl"
```

The runner imports the v0.6.30 pilot, including its model adapter and WASI
grader. It takes HumanEval 0, 20, 40, 60, and 80 in order and rotates the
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
without the indentation repair. The offline canonical answer must pass at
least one check. The grader runs completions only in a fresh WASI guest.
The tests share the guest interpreter with the completion.

`wall_ms` covers sandbox launch through CLI exit, including the blocking
model round trip (`adapter_ms`), but excludes setup and grading. `wait4`
records CPU time and peak RSS in MiB for the launched process, not the sum
of a process tree. Keep failed grades in the denominator. These five single
turns test prompt and output handling, not edits or tool use.
