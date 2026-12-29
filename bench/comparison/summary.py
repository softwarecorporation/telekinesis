"""Print a Markdown table from the matched GLM-5.3 batches. No network calls."""

import argparse
import json
from pathlib import Path
from statistics import median

TASKS = {f"HumanEval/{i}" for i in range(0, 100, 20)}


def summary(label, rows):
    if len(rows) != len(TASKS) or {r["task_id"] for r in rows} != TASKS:
        raise SystemExit(f"{label}: expected one trial per matched task")
    if any(r["model"] != "glm-5.3" for r in rows):
        raise SystemExit(f"{label}: unexpected requested model")
    replies = [
        r
        for r in rows
        if r["attempted"]
        and r.get("reported_model") == r["model"]
        and r["exit"] == 0
        and r["posts"] == 1
        and "adjusted_passed" in r
    ]

    def metric(key, spread=False):
        if not replies:
            return "—"
        values = [r[key] for r in replies]
        result = f"{median(values):.2f}"
        if spread:
            result += f" ({min(values):.2f}–{max(values):.2f})"
        return result

    def score(key):
        missing = sum(not isinstance(r.get(key), bool) for r in replies)
        if missing:
            return f"incomplete ({missing} missing)"
        return f"{sum(r[key] for r in replies)}/{len(rows)}"

    return [
        label,
        str(len(replies)),
        metric("wall_ms", True),
        metric("adapter_ms"),
        metric("cpu_ms"),
        metric("rss_mib", True),
        score("passed"),
        score("adjusted_passed"),
        score("no_footer_passed") if label == "pikachu" else "—",
    ]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "directory", nargs="?", type=Path, default=Path(__file__).parent
    )
    root = parser.parse_args().directory
    table = []
    for batch, clients in [
        ("tk-before", ["tk"]),
        ("tk-after", ["tk"]),
        ("tk-recheck", ["tk"]),
        ("tk-published", ["tk"]),
        ("references", ["fx", "codex", "pi", "opencode", "crush"]),
        ("pikachu-omp", ["pikachu", "omp"]),
    ]:
        path = root / f"{batch}.jsonl"
        if batch in {"tk-after", "tk-recheck", "tk-published"} and not path.exists():
            continue
        rows = [json.loads(line) for line in path.read_text().splitlines()]
        if {r["cli"] for r in rows} != set(clients):
            raise SystemExit(f"{path}: expected {clients}")
        for client in clients:
            label = batch if client == "tk" else client
            table.append(summary(label, [r for r in rows if r["cli"] == client]))

    print(
        "| CLI | Replies | Wall ms | Adapter ms | CPU ms | Peak MiB | Passed | Indent | No footer |"
    )
    print("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
    for row in table:
        print("| " + " | ".join(row) + " |")


if __name__ == "__main__":
    main()
