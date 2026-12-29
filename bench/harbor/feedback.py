"""Paired tk exec trials. No Harbor installation or host provider credentials."""

import argparse
import hashlib
import json
import math
from pathlib import Path
import re
import statistics
import subprocess
import uuid


# The expected workspace stays on the host. Never run candidate code to grade it.
TASKS = {
    "ports": (
        "Update only the public port in service.ini and its public URL in client.env "
        "from 8080 to 8443. Preserve all other bytes.",
        {"service.ini": "[public]\nport=8080\n[admin]\nport=8080\n",
         "client.env": "PUBLIC=http://api:8080\nADMIN=http://admin:8080\n"},
        {"service.ini": "[public]\nport=8443\n[admin]\nport=8080\n",
         "client.env": "PUBLIC=http://api:8443\nADMIN=http://admin:8080\n"},
    ),
    "inventory": (
        "Read changes.csv without modifying it. Sum signed quantities by SKU. "
        "Write totals.csv with the same header, ascending SKU order, omitting zero "
        "totals. Use LF including a final newline and no spaces.",
        {"changes.csv": "sku,qty\nC,8\nB,2\nA,-3\nB,-2\nC,-1\n"},
        {"changes.csv": "sku,qty\nC,8\nB,2\nA,-3\nB,-2\nC,-1\n",
         "totals.csv": "sku,qty\nA,-3\nC,7\n"},
    ),
}
METRICS = ("latency_ms", "tool_calls", "input_tokens", "output_tokens", "cost_usd",
           "requests", "reported_usage")
WORKER = Path(__file__).with_name("feedback_worker.py").read_text()
SMOKE = """
import json, os, pathlib, sys
assert sys.argv[1:4] == ['tk', 'exec', '--json']
assert os.environ['OPENAI_API_KEY'] == 'unused'
assert os.environ['TK_FEEDBACK'] in ('0', '1')
if pathlib.Path('service.ini').exists():
    for name in ['service.ini', 'client.env']:
        p = pathlib.Path(name)
        p.write_text(p.read_text().replace('8080', '8443', 1))
else:
    pathlib.Path('totals.csv').write_text('sku,qty\\nA,-3\\nC,7\\n')
role = dict(requests=1, reported_usage=1, input_tokens=10, output_tokens=5)
print(json.dumps(dict(ok=True, usage=dict(tool_calls=2, roles=[role], cost_usd=None))))
"""
# Override proxies Docker may otherwise copy from the operator's client config.
NO_PROXY_ENV = [f"--env={name}=" for kind in ("http", "https", "ftp", "all", "no")
                for name in (kind + "_proxy", kind.upper() + "_PROXY")]


def docker(*args, **kwargs):
    return subprocess.run(["docker", *args], capture_output=True, check=True,
                          timeout=kwargs.pop("timeout", 15), **kwargs).stdout


def sandbox(image, network):
    info = json.loads(docker("image", "inspect", "--", image))[0]
    if info["Config"].get("Volumes"):
        raise SystemExit("Use a clean image without volumes")
    if network:
        net = json.loads(docker("network", "inspect", "--", network))[0]
        if net["Internal"] is not True or net["Driver"] != "bridge":
            raise SystemExit("Live trials require a dedicated internal Docker bridge")
        network = net["Id"]
    return info["Id"], network or "none"


def container(image, network, payload):
    name = "tk-feedback-" + uuid.uuid4().hex
    try:
        raw = docker(
            "run", "--rm", "-i", "--name", name, "--pull=never", "--network", network,
            "--read-only", "--user=65534:65534", "--cap-drop=ALL",
            "--security-opt=no-new-privileges", "--memory=512m", "--cpus=1",
            "--pids-limit=96", "--tmpfs=/tmp:size=64m,mode=1777", "--log-driver=none",
            *NO_PROXY_ENV, "--entrypoint=python3", image, "-I", "-c", WORKER,
            input=json.dumps(payload).encode(), timeout=150,
        )
    except (subprocess.TimeoutExpired, KeyboardInterrupt):
        docker("rm", "-f", name)
        raise
    return json.loads(raw)


def trial(image, network, model, task, feedback):
    prompt, files, expected = TASKS[task]
    payload = dict(prompt=prompt, files=files, targets=list(expected), model=model,
                   feedback=feedback, smoke=SMOKE if network == "none" else None)
    return grade(container(image, network, payload), expected, feedback)


def grade(result, expected, feedback):
    hashes = {path: hashlib.sha256(text.encode()).hexdigest() for path, text in expected.items()}
    status = result["status"]
    if status not in ("ok", "timeout", "exec_error", "invalid_json"):
        raise ValueError("unexpected trial result")
    if status == "ok" and result["hashes"] != hashes:
        status = "wrong_files"
    row = dict(feedback=feedback, status=status, success=status == "ok")
    for key in METRICS:
        value = result.get(key)
        if value is not None and (type(value) not in (float, int) or not math.isfinite(value)
                                  or value < 0):
            raise ValueError("invalid metric")
        row[key] = value
    if feedback is not None and row["tool_calls"] is None and status in ("ok", "wrong_files"):
        raise SystemExit("Missing TK_EXEC_METRICS support in tk")
    return row


def summary(pairs):
    report = {}
    for arm in (0, 1):
        rows = [pair[arm] for pair in pairs]
        report["on" if arm else "off"] = {
            "runs": len(rows), "success_rate": statistics.mean(r["success"] for r in rows),
            **{key: mean_known([r[key] for r in rows]) for key in METRICS},
        }
    report["on_minus_off"] = {
        key: mean_known([on[key] - off[key] for off, on in pairs
                         if on[key] is not None and off[key] is not None])
        for key in ("success", *METRICS)
    }
    return report


def mean_known(values):
    known = [v for v in values if v is not None]
    return {"n": len(known), "mean": statistics.mean(known) if known else None}


def paired(models, repeats, run):
    runs, reports = [], {}
    for model in models:
        pairs = []
        for task in TASKS:
            for repeat in range(repeats):
                first = len(pairs) % 2
                pair = {}
                for arm in (first, 1 - first):
                    row = run(model, task, arm)
                    runs.append(dict(model=model, task=task, repeat=repeat, **row))
                    pair[arm] = row
                pairs.append((pair[0], pair[1]))
        reports[model] = summary(pairs)
    return dict(runs=runs, models=reports)


def preflight(models, check):
    for model in models:
        for arm in (0, 1):
            if check(model, arm) is not True:
                raise SystemExit(f"Preflight failed for {model} TK_FEEDBACK={arm}: expected two tool starts and duplicate-read elision only when enabled")


def benchmark(image, network, models, repeats):
    if network != "none":
        preflight(models, lambda model, arm: container(image, "none", dict(probe=True, model=model, feedback=arm)))
    report = paired(models, repeats, lambda *args: trial(image, network, *args))
    return dict(smoke=network == "none", image=image, **report)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", required=True, help="trusted local Linux image")
    parser.add_argument("--live-network", help="opt into live calls via an internal bridge")
    parser.add_argument("--model", action="append", help="repeat for multiple models")
    parser.add_argument("--repeats", type=int, default=2, help="pairs per task per model")
    args = parser.parse_args()
    if bool(args.live_network) != bool(args.model) or args.repeats < 1:
        parser.error("supply --live-network and --model together; repeats must be positive")
    models = [re.sub(r"^openai/", "", model, flags=re.I) for model in args.model or ["offline-stub"]]
    if len(set(models)) != len(models) or not all(re.fullmatch(r"[\w][\w.:/-]*", m) for m in models):
        parser.error("use unique public model identifiers")
    if any(m.lower().startswith("openai/") for m in models):
        parser.error("repeated provider prefix")
    try:
        report = benchmark(*sandbox(args.image, args.live_network), models, args.repeats)
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, IndexError, TypeError):
        raise SystemExit("Sandbox failed; check Docker, network and image prerequisites") from None
    print(json.dumps(report, indent=2))
    if any(row["status"] not in ("ok", "wrong_files") or (report["smoke"] and not row["success"])
           for row in report["runs"]):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
