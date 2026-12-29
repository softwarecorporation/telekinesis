"""Offline HumanEval grader: python3 bench/grade.py HumanEval.jsonl.gz completions.jsonl

Requires wasmtime==51.0.0 and PYTHON_WASI pointing to the unpacked, trusted
brettcannon/cpython-wasi-build python-3.15.2-wasi_sdk-33.zip (python.wasm + lib/).
Each completion runs inside a fresh guest. Tests share the candidate's Python
interpreter, so the score is not tamper-proof against deliberate test cheating.
"""

import argparse
import gzip
import json
import os
from pathlib import Path
from threading import Timer

import wasmtime as wasm

# Only the guest evaluates source. Keep tests out of the candidate's source
# string and require an explicit success signal (ordinary exit 0 is failure).
DRIVER = """
from os import _exit
namespace = {'__name__': '__main__'}
try:
    exec(%a, namespace)
    exec(%a, namespace)
    namespace['check'](namespace[%a])
except SyntaxError:
    _exit(41)
except AssertionError:
    _exit(42)
except MemoryError:
    _exit(43)
except BaseException:
    _exit(44)
_exit(45)
"""


class Grader:
    def __init__(self, root):
        config = wasm.Config()
        config.consume_fuel = True
        config.epoch_interruption = True
        self.engine = wasm.Engine(config)
        self.module = wasm.Module.from_file(self.engine, root / "python.wasm")
        self.lib = str(root / "lib")
        self.linker = wasm.Linker(self.engine)
        self.linker.define_wasi()
        # Epoch interrupts cannot wake a blocking host sleep. Deny WASI poll.
        self.linker.allow_shadowing = True
        poll = next(i for i in self.module.imports if i.name == "poll_oneoff")
        self.linker.define_func(
            poll.module, poll.name, poll.type, lambda *_: 52
        )  # ENOSYS

    def grade(self, task, completion):
        if not isinstance(completion, str) or len(completion) > 65536:
            return "invalid"
        wasi = wasm.WasiConfig()
        wasi.env = [("PYTHONHOME", "/")]
        wasi.preopen_dir(self.lib, "/lib", fs_mutable=False)
        script = DRIVER % (
            task["prompt"] + completion,
            task["test"],
            task["entry_point"],
        )
        wasi.argv = ["/python.wasm", "-B", "-S", "-c", script]
        with wasm.Store(self.engine) as store:
            store.set_limits(memory_size=128 << 20)
            store.set_fuel(6_000_000_000)
            store.set_epoch_deadline(1)
            store.set_wasi(wasi)
            instance = self.linker.instantiate(store, self.module)
            timer = Timer(5, self.engine.increment_epoch)
            timer.start()
            try:
                instance.exports(store)["_start"](store)
            except wasm.ExitTrap as exc:
                return {
                    41: "syntax",
                    42: "assertion",
                    43: "memory",
                    44: "runtime",
                    45: None,
                }.get(exc.code, "exit")
            except wasm.Trap as exc:
                if exc.trap_code in (
                    wasm.TrapCode.OUT_OF_FUEL,
                    wasm.TrapCode.INTERRUPT,
                ):
                    return "timeout"
                return "trap"
            finally:
                timer.cancel()
                timer.join()
            return "exit"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dataset")
    parser.add_argument("completions")
    args = parser.parse_args()
    with gzip.open(args.dataset, "rt", encoding="utf-8") as data:
        tasks = {task["task_id"]: task for task in map(json.loads, data)}
    grader = Grader(Path(os.environ["PYTHON_WASI"]))
    seen = set()
    with open(args.completions, encoding="utf-8") as rows:
        for row in map(json.loads, rows):
            task_id = row["task_id"]
            key = (row["model"], task_id)
            if key in seen or row.get("reported_model", row["model"]) != row["model"]:
                raise ValueError(f"duplicate or mismatched model: {key}")
            seen.add(key)
            body = row["completion"]
            error = grader.grade(tasks[task_id], body)
            # Sensitivity check only: a chat endpoint may trim initial whitespace.
            adjusted = error
            if error == "syntax" and body.startswith("    "):
                adjusted = grader.grade(
                    tasks[task_id], body[:4] + body[4:].replace("\n    ", "\n")
                )
            print(
                json.dumps(
                    dict(
                        task_id=task_id,
                        model=row["model"],
                        passed=error is None,
                        error=error,
                        adjusted_passed=adjusted is None,
                        finish=row.get("finish"),
                    )
                ),
                flush=True,
            )
    for model in {key[0] for key in seen}:
        if any((model, task_id) not in seen for task_id in tasks):
            raise ValueError(f"incomplete dataset for {model}")
    if not seen:
        raise ValueError("no completions")


if __name__ == "__main__":
    main()
