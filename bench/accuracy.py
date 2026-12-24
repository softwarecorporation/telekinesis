"""Score two Z.AI coding-plan models on the same Python traces via TK."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import tempfile
import time

# Run only these fixed local programs. Model output is parsed as JSON, never run.
CASES = {
    "slicing": "a = list(range(13))\nresult = [a[-2:1:-3], a[2:-2:4], a[2:-1:-1]]",
    "aliasing": "a = [[]] * 3\nb = a[:]\na[1] += [2]\nb[0] = [3]\na[2].append(5)\nresult = [a, b]",
    "closures": "f = [lambda x: x+i for i in range(4)]\ng = [lambda x,i=i: x+i for i in range(4)]\nresult = [h(j) for j,h in enumerate(f+g)]",
    "iterator": "it = iter(range(10))\nresult = [list(zip(it, it, it)), list(it)]",
    "division": "result = [divmod(x,y) for x in (-11,0,11) for y in (-4,4)]",
    "ordering": 'd = dict.fromkeys("banana", 0)\nd["a"] += 1\nd["b"] = d.pop("b") + 2\nresult = list(d.items())',
    "loop_else": "result = []\nfor i in range(2,22):\n    for j in range(2,i):\n        if i%j == 0: break\n    else: result.append(i)",
    "defaults": "def f(n, xs=[]):\n    xs.append(n)\n    return xs\nresult = [f(2), f(4,[]), f(6)[:], f(8)]",
    "recursion": "def f(n):\n    if n < 3: return n\n    return f(n-2) + 2*f(n-3)\nresult = [f(n) for n in (4,7,10,13,16)]",
    "bitmask": "s = 23\nresult = []\nfor n in (2,5,0,7,4):\n    s = ((s << 2) ^ (s >> 1) ^ n) & 63\n    result.append(s)",
}


def trial(binary, model, code, key):
    expected = subprocess.check_output(
        ["python3", "-I", "-c", code + "\nimport json; print(json.dumps(result))"],
        text=True,
    )
    prompt = (
        "Trace this Python 3 program without tools. Reply with only the JSON "
        "value of result, encoding tuples as arrays. No Markdown.\n" + code
    )
    with tempfile.TemporaryDirectory() as root:
        env = dict(
            PATH=os.environ["PATH"],
            HOME=root,
            ZAI_API_KEY=key,
            TK_MAX_TURNS="1",
            TK_OS_SANDBOX="1",
        )
        start = time.monotonic()
        try:
            run = subprocess.run(
                [
                    binary,
                    "exec",
                    "--json",
                    "--no-yolo",
                    "--provider",
                    "zai",
                    "--model",
                    model,
                    "--effort",
                    "low",
                    prompt,
                ],
                cwd=root,
                env=env,
                capture_output=True,
                text=True,
                stdin=subprocess.DEVNULL,
                timeout=45,
            )
        except subprocess.TimeoutExpired:
            return "timeout", time.monotonic() - start
        elapsed = time.monotonic() - start
    if run.returncode or f" / {model} / " not in run.stderr:
        return "execution_error", elapsed
    response = json.loads(run.stdout)
    if not response["ok"]:
        return "execution_error", elapsed
    try:
        actual = json.loads(response["text"])
    except json.JSONDecodeError:
        return "invalid_json", elapsed
    return ("correct" if json.dumps(actual) == expected.strip() else "wrong"), elapsed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default="tk")
    parser.add_argument(
        "--live",
        required=True,
        action="store_true",
        help="use Z.AI coding quota for 20 prompts",
    )
    args = parser.parse_args()
    key = os.environ["ZAI_API_KEY"]
    binary = Path(shutil.which(args.binary)).resolve()
    print(json.dumps({"sha256": hashlib.sha256(binary.read_bytes()).hexdigest()}))
    results = {"glm-5.3": [], "glm-5.3-flash": []}
    for i, (case, code) in enumerate(CASES.items()):
        for model in (reversed(results) if i % 2 else results):
            status, seconds = trial(binary, model, code, key)
            results[model].append((status, seconds))
            print(
                json.dumps(
                    dict(
                        model=model, case=case, status=status, seconds=round(seconds, 4)
                    )
                ),
                flush=True,
            )
    for model, rows in results.items():
        times = [t for s, t in rows if s not in ("timeout", "execution_error")]
        print(
            json.dumps(
                dict(
                    model=model,
                    correct=sum(s == "correct" for s, _ in rows),
                    total=len(rows),
                    completed=len(times),
                    median_seconds=statistics.median(times) if times else None,
                    range_seconds=[min(times), max(times)] if times else None,
                )
            )
        )
    if any(
        s in ("timeout", "execution_error")
        for rows in results.values()
        for s, _ in rows
    ):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
