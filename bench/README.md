# TK benchmarks

TK finished a scripted local reply and a file read faster than FX. FX printed its version fastest. A separate five-client coding pilot exposed a bug in how TK printed indented code.

## TK and FX: fresh processes, warm OS caches

| Build | Version ms | Reply ms | Read ms | Reply peak MiB |
| --- | ---: | ---: | ---: | ---: |
| TK default before | 6.72 | 9.22 | 9.91 | 10.00 |
| TK default after | 3.04 | 5.15 | 6.25 | 5.89 |
| TK full before | 7.50 | 10.03 | 11.09 | 11.31 |
| TK full after | 7.58 | 9.84 | 10.83 | 11.38 |
| FX 0.0.5 | 2.85 | 21.66 | 35.10 | 6.41 |

[30 rotating rounds](fx-macos-arm64.jsonl), medians excluding round 0, same machine and timing method as below. Read requires two requests: the CLI must return a random file's contents in a tool result before printing the exact answer. A local server scripts the tool call and reply. No remote inference. The ranges for the full builds overlap substantially. The default binary now links only libSystem; the full build still uses Apple frameworks for optional features.

Build `c870bf3` and `7a4f172` in `ui/tui` with `cargo build --locked --release --bin tk`, with and without `--features full`. Save each binary under the names below. These are local builds, not the public download. The final build includes the output fix below as well as the linker change.

```sh
sandbox-exec -p '(version 1)(allow default)(deny network*)(allow network* (local ip "localhost:*") (remote ip "localhost:*"))' python3 -B bench/compare.py --fx default-old default-final full-old full-final
```

## Five clients, one model: single-turn pilot

| CLI | Passed | After indentation adjustment |
| --- | ---: | ---: |
| TK 0.6.28 (public) | 5/9 | 9/9 |
| FX | 9/9 | 9/9 |
| Pi | 9/9 | 9/9 |
| Codex CLI | 8/9 | 8/9 |
| OpenCode | 6/9 | 7/9 |

[All 45 outcomes](pilot-results.jsonl). We took every twentieth HumanEval problem starting at 0, gave each CLI the same function prompt, and graded stdout with the WASI tests below. The [adapter](pilot.py) kept each client's text instructions, mapped developer messages to system text, normalized temporary paths and sent no tools. Clients used the local fixture model label; Z.AI reported GLM-5.3 on all 45 calls. Each got one attempt with temperature 0, thinking disabled and a 2,048-token cap. This small sample tests prompt construction and output handling, not repository edits, tool choice or overall agent quality.

TK stripped indentation from the first line, even when the server returned a known-good reference answer. All four syntax failures passed the separate indentation check described below. The fixed full build passed all nine **reference-answer controls** without adjustment. That is not a new live score.

To reproduce on macOS, use the WASI setup below, put `HumanEval.jsonl.gz` and a trusted `tk` executable in a fresh directory, and put the other four CLIs and Node on PATH. Run `python3 -B bench/pilot.py DIRECTORY --capture` offline. Inspect the five JSON templates for private context before running `python3 -B bench/pilot.py DIRECTORY --live`. This sends matching text to Z.AI using 45 coding-plan requests. Keep the resulting prompts and completions private.

## Five CLIs, one local reply

Measured 2026-12-16 on an Apple M5 Pro, macOS 27.0 arm64, Python 3.14.6, Node 22.23.1. The Mac was in normal use. These are installed versions, not necessarily the newest. TK is the public Apple Silicon binary, SHA-256 `fe0c55aa03d9dfd70a408b4281e79601ea0c1d88f371e85593f29395b735d09a`.

| CLI | `--version` ms | Reply ms (min–max) | Reply CPU ms | Peak RSS MiB |
| --- | ---: | ---: | ---: | ---: |
| TK 0.6.28 | 7.25 | 9.53 (8.26–15.19) | 6.78 | 9.86 |
| Vercel Labs FX 0.0.5 | 3.14 | 22.40 (20.39–26.64) | 8.42 | 6.41 |
| Codex CLI 0.153.4 | 50.32 | 127.40 (111.79–208.43) | 148.74 | 75.31 |
| Pi 0.73.1 | 498.81 | 519.80 (486.83–844.67) | 688.73 | 172.50 |
| OpenCode 2.0.25 | 149.39 | 581.72 (503.23–1185.52) | 1066.51 | 346.17 |

[Raw rounds](cli-macos-arm64.jsonl): exclude warmup round 0. Each vector contains elapsed ms, CPU ms and peak resident MiB from `wait4`. CPU can exceed elapsed time for parallel work. RSS is the OS counter, not the sum of process-tree memory. The [runner](compare.py) rotates order for 15 rounds. All 150 measured processes exited successfully. Each answer required exactly one request containing the prompt and exact output of a fresh random string. No AI ran. The mock speaks each client's protocol. OpenCode receives stdin and an explicit title. The runner disables discovery and session storage where supported. Every process has a fresh home and workspace, with warm OS caches. The launchers, runtimes, configuration and shutdown are included. These times do not predict interactive, warm-session or remote model latency.

Reproduce on macOS with Python 3.11+, the other four commands on PATH and a trusted TK binary:

```sh
sandbox-exec -p '(version 1)(allow default)(deny network*)(allow network* (local ip "localhost:*") (remote ip "localhost:*"))' python3 -B bench/compare.py /path/to/tk > rounds.jsonl
```

## HumanEval: one generation per problem

| Model | Strict pass@1 | With indentation adjustment | Syntax failures before adjustment |
| --- | ---: | ---: | ---: |
| GLM-5.3 | 154/164 (93.9%) | 154/164 (93.9%) | 1 |
| GLM-5.3 Flash | 115/164 (70.1%) | 150/164 (91.5%) | 39 |

The strict gap depends heavily on formatting. For the second column of scores we rechecked syntax failures after removing four leading spaces from subsequent indented lines, keeping the first line intact. This post-hoc check used the same outputs without retries. It is not the primary score. [All outcomes](humaneval.jsonl) include the three token-limit stops. These public problems may appear in training data. The results measure short Python functions, not agent quality.

We sent each [OpenAI HumanEval](https://github.com/openai/human-eval) prompt directly to Z.AI with identical instructions, temperature 0, thinking disabled and a 2,048-token output cap. [Generation](generate.py) strips an enclosing code fence and normalizes common indentation to four spaces. [Grading](grade.py) appends the body and runs the original tests in a fresh WebAssembly guest with read-only Python libraries, no network, 128 MiB memory, six billion fuel units and a five-second deadline. All 164 reference solutions passed. The guest isolates the host, but tests and candidate share an interpreter.

Use a disposable Python environment with `wasmtime==51.0.0`. Set `PYTHON_WASI` to the unpacked [CPython WASI 3.15.2 distribution](https://github.com/brettcannon/cpython-wasi-build/releases/download/v3.15.2/python-3.15.2-wasi_sdk-33.zip) (ZIP SHA-256 `b8a63559c56760bbdc310dedb74fd69d10bcbafae26b705bea0ad353ad256888`). Generation uses `ZAI_API_KEY` coding quota for 328 responses; reuse the output path only to resume the same run.

```sh
curl -fsSLo HumanEval.jsonl.gz https://raw.githubusercontent.com/openai/human-eval/master/data/HumanEval.jsonl.gz
python3 bench/generate.py HumanEval.jsonl.gz completions.jsonl --live
python3 bench/grade.py HumanEval.jsonl.gz completions.jsonl > scores.jsonl
```

## Earlier TK-only controls

These measurements used a separate run and Python launch path with a working-directory change inside process creation. Do not compare them to the five-way run as a speedup.

Run `python3 bench/cli.py /path/to/tk` on macOS or Linux with Python 3.9+. No credentials or external provider required.

| Task | Wall time (ms) | CPU time (ms) | Peak RSS (MiB) |
| --- | ---: | ---: | ---: |
| `tk --version` | 13.00 (12.33–19.48) | 8.26 (7.53–9.91) | 6.56 (6.53–6.59) |
| `tk exec` answer | 17.41 (15.08–18.19) | 11.28 (10.20–12.30) | 9.94 (9.86–9.97) |
| `tk exec` file read | 18.64 (17.24–26.56) | 12.46 (10.87–13.70) | 10.38 (10.31–10.45) |

Each cell shows the median (minimum–maximum) across 15 interleaved rounds after one warmup per task. All 45 measured runs passed. Each starts a fresh process with an empty home and workspace; OS caches stay warm. Wall time includes launch, local HTTP and shutdown. `wait4` measures TK's user and system CPU and peak resident memory, excluding the Python server.

The [local provider](cli.py) streams a fixed answer in one request or asks TK to read a random file and checks its contents in the second request. The benchmark verifies the final answer, exit status and request count. It pins the model and disables role discovery. It does not measure interactive routing, model speed or model accuracy.

### Python tracing smoke test only

With `ZAI_API_KEY` set, `python3 bench/accuracy.py --binary /path/to/tk --live` uses Z.AI coding-plan quota for 20 prompts. The [ten programs](accuracy.py) cover slicing, aliasing, closures, iterators, division, dictionary ordering, loop `else`, mutable defaults, recursion and bit operations.

| Model | Correct | Completed | Median wall time (range) |
| --- | ---: | ---: | ---: |
| GLM-5.3 | 10/10 | 10/10 | 6.26 s (4.60–13.41) |
| GLM-5.3 Flash | 9/10 | 10/10 | 6.72 s (3.97–36.97) |

Each model saw each program once, alternating which went first. TK used low effort, one turn and a fresh workspace. The prompt requested JSON without tools. Python executed the fixed programs independently; the scorer parsed each reply as JSON and compared it with the expected output. Wrong answers, invalid JSON, execution failures and 45-second timeouts count against accuracy. Times include network and inference for completed responses, including incorrect ones.

Flash missed the mutable-default case. Both answers to the bitmask case were correct, but Flash took 36.97 seconds. See the [per-case results](accuracy-0.6.28.jsonl). One miss and overlapping time ranges on ten short tasks do not establish a model ranking or measure repository repair, tool selection or delegation.
