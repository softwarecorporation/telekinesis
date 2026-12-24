# Reproduce the five-task coding comparison

The [reference clients](references.jsonl) ran in rotating order during
concurrent builds. [TK v0.6.30](tk-before.jsonl) ran separately after its
release build finished. The 15-core Mac had a one-minute load average of
52 at the start of the reference trials and 34 before TK. Model latency
and host load vary too much to infer a speed ranking from these samples.

Run from the repository root on macOS with Python 3.14 and `sandbox-exec`.
The reference run used Apple silicon, Node 22.23.1, Pi 0.73.1, FX 0.0.5,
OpenCode 2.0.25, native Codex 0.165.0, and Crush 1.1.0. Put the clients
on `PATH`. Use a private scratch directory outside the repository.

```sh
set -e
s=$(mktemp -d)
git archive 2359c330afac444a132c1664761c989c53735ecb bench/{pilot,compare,cli,grade}.py | tar xf - -C "$s"
python3 -m venv "$s/env"
"$s/env/bin/pip" install wasmtime==51.0.0
curl -fsSLo "$s/HumanEval.jsonl.gz" https://raw.githubusercontent.com/openai/human-eval/master/data/HumanEval.jsonl.gz
curl -fsSLo "$s/py.zip" https://github.com/brettcannon/cpython-wasi-build/releases/download/v3.15.2/python-3.15.2-wasi_sdk-33.zip
echo "b8a63559c56760bbdc310dedb74fd69d10bcbafae26b705bea0ad353ad256888  $s/py.zip" | shasum -a 256 -c -
unzip -q "$s/py.zip" -d "$s/wasi"
curl -fsSLo "$s/crush.tgz" https://github.com/charmbracelet/crush/releases/download/v1.1.0/crush_1.1.0_Darwin_arm64.tar.gz
echo "c6947caee78c21f19a0d2ab650544a8cdc4423363c5c1b32404af8fd260ef485  $s/crush.tgz" | shasum -a 256 -c -
tar xf "$s/crush.tgz" -C "$s"
run() {
    PATH="$s/crush_1.1.0_Darwin_arm64:$PATH" PYTHONPATH="$s/bench" \
        "$s/env/bin/python" -B bench/comparison/live.py "$s" "$@"
}
run crush fx pi codex opencode
run tk --tk /path/to/release/tk
```

Inspect the offline request templates in `"$s"/*.json` for private context.
Keep them local. Each live command requires `ZAI_CODING_PLAN_KEY` in the
environment and consumes up to five Coding Plan requests per client. Use a
new output file each time. Repeat the offline step before changing binaries.

```sh
run crush fx pi codex opencode --live "$s/references.jsonl"
run tk --tk /path/to/release/tk --live "$s/tk.jsonl"
```

The runner imports the v0.6.30 pilot, including its model adapter and WASI
grader. It takes HumanEval 0, 20, 40, 60, and 80 in order and rotates the
client order each round. Each CLI starts with a fresh home and workspace.
It sees a loopback fixture named `gpt-5`. Only the Python adapter receives
the plan key. It checks the captured text context and sends no tools to
GLM-5.3 (temperature 0, thinking disabled, 2,048 tokens). Crush gets a
local title and the adapter removes leading newlines from its user prompt.

`passed` counts tests on stdout after the pilot's fence and indentation
normalization. `adjusted_passed` separately allows a first-line indentation
repair after a syntax error. The offline canonical answer must pass at least
this second check. The grader runs completions only in a fresh WASI guest.
The tests share the guest interpreter with the completion.

`wall_ms` covers sandbox launch through CLI exit, including the blocking
model round trip (`adapter_ms`), but excludes setup and grading. `wait4`
records CPU time and peak RSS in MiB for the launched process, not the sum
of a process tree. Keep failed grades in the denominator. These five single
turns test prompt and output handling, not edits or tool use.
