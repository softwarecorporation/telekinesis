"""Executed only inside a disposable container, with the trial on stdin."""

import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import time


def digest(path):
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(fd, "rb") as f:
            if stat.S_ISREG(os.fstat(fd).st_mode):
                return hashlib.sha256(f.read(65536)).hexdigest()
    except OSError:
        return None


def metrics(usage):
    roles = usage.get("roles", [])
    requests = sum(r["requests"] for r in roles)
    reported = sum(r["reported_usage"] for r in roles)
    totals = {"tool_calls": usage.get("tool_calls"), "cost_usd": usage.get("cost_usd"),
              "requests": requests, "reported_usage": reported}
    if requests and reported == requests:
        for key in ("input_tokens", "output_tokens"):
            totals[key] = sum(r[key] for r in roles)
    return totals


def run(job):
    os.chdir("/tmp")
    Path("home/.telekinesis").mkdir(parents=True)
    Path("home/.telekinesis/prefs.json").write_text(
        '{"plugins":{"model_mode":{"enabled":false}}}'
    )
    Path("work").mkdir()
    os.chdir("work")
    for path, text in job["files"].items():
        Path(path).write_text(text)
    env = dict(PATH="/usr/local/bin:/usr/bin:/bin", HOME="/tmp/home",
               TK_FEEDBACK=str(job["feedback"]), TK_EXEC_METRICS="1",
               TK_MAX_TURNS="12", TK_MAX_DURATION_SECS="110",
               OPENAI_BASE_URL="http://gateway:8000/v1", OPENAI_API_KEY="unused")
    cmd = ["tk", "exec", "--json", "--provider", "openai", "--model", job["model"],
           "--effort", "low", job["prompt"]]
    if job["smoke"]:
        cmd = [sys.executable, "-I", "-c", job["smoke"], *cmd]
    start = time.monotonic()
    try:
        proc = subprocess.run(cmd, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                              stderr=subprocess.DEVNULL, timeout=120)
    except subprocess.TimeoutExpired:
        return {"status": "timeout", "latency_ms": (time.monotonic() - start) * 1000}
    elapsed = (time.monotonic() - start) * 1000
    try:
        result = json.loads(proc.stdout)
        counts = metrics(result.get("usage") or {})
        if proc.returncode or result["ok"] is not True:
            return {**counts, "status": "exec_error", "latency_ms": elapsed}
    except (ValueError, TypeError, KeyError, AttributeError):
        return {"status": "invalid_json", "latency_ms": elapsed}
    return {**counts, "status": "ok", "latency_ms": elapsed,
            "hashes": {p: digest(p) for p in job["targets"]}}


if __name__ == "__main__":
    if not Path("/.dockerenv").is_file():
        raise SystemExit("Use feedback.py to start an isolated trial")
    print(json.dumps(run(json.load(sys.stdin))))
