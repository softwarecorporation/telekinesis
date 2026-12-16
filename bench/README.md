# TK benchmarks

The [v0.6.28 release](https://github.com/softwarecorporation/telekinesis/releases/tag/v0.6.28) took 18.64 ms to start, read a file and exit with a scripted local provider. Live Python questions took seconds. These are different workloads: the local timing excludes remote inference and is not a prediction of response time.

Measured 2026-12-16 on an Apple M5 Pro, macOS 27.0 arm64, Python 3.14.6. The Mac was in normal use. Both tests used the public Apple Silicon binary, SHA-256 `fe0c55aa03d9dfd70a408b4281e79601ea0c1d88f371e85593f29395b735d09a`.

## Local process cost

Run `python3 bench/cli.py /path/to/tk` on macOS or Linux with Python 3.9+. No credentials or external provider required.

| Task | Wall time (ms) | CPU time (ms) | Peak RSS (MiB) |
| --- | ---: | ---: | ---: |
| `tk --version` | 13.00 (12.33–19.48) | 8.26 (7.53–9.91) | 6.56 (6.53–6.59) |
| `tk exec` answer | 17.41 (15.08–18.19) | 11.28 (10.20–12.30) | 9.94 (9.86–9.97) |
| `tk exec` file read | 18.64 (17.24–26.56) | 12.46 (10.87–13.70) | 10.38 (10.31–10.45) |

Each cell shows the median (minimum–maximum) across 15 interleaved rounds after one warmup per task. All 45 measured runs passed. Each starts a fresh process with an empty home and workspace; OS caches stay warm. Wall time includes launch, local HTTP and shutdown. `wait4` measures TK's user and system CPU and peak resident memory, excluding the Python server.

The [local provider](cli.py) streams a fixed answer in one request or asks TK to read a random file and checks its contents in the second request. The benchmark verifies the final answer, exit status and request count. It pins the model and disables role discovery. It does not measure interactive routing, model speed or model accuracy.

## Live Python tracing

With `ZAI_API_KEY` set, `python3 bench/accuracy.py --binary /path/to/tk --live` uses Z.AI coding-plan quota for 20 prompts. The [ten programs](accuracy.py) cover slicing, aliasing, closures, iterators, division, dictionary ordering, loop `else`, mutable defaults, recursion and bit operations.

| Model | Correct | Completed | Median wall time (range) |
| --- | ---: | ---: | ---: |
| GLM-5.3 | 10/10 | 10/10 | 6.26 s (4.60–13.41) |
| GLM-5.3 Flash | 9/10 | 10/10 | 6.72 s (3.97–36.97) |

Each model saw each program once, alternating which went first. TK used low effort, one turn and a fresh workspace. The prompt requested JSON without tools. Python executed the fixed programs independently; the scorer parsed each reply as JSON and compared it with the expected output. Wrong answers, invalid JSON, execution failures and 45-second timeouts count against accuracy. Times include network and inference for completed responses, including incorrect ones.

Flash missed the mutable-default case. Both answers to the bitmask case were correct, but Flash took 36.97 seconds. See the [per-case results](accuracy-0.6.28.jsonl). One miss and overlapping time ranges on ten short tasks do not establish a model ranking or measure repository repair, tool selection or delegation.
