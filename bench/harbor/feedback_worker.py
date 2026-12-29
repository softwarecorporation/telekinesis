"""Docker worker and shared offline checks for the native sandbox runner."""

import hashlib
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import re
import secrets
import stat
import subprocess
import sys
import tempfile
import threading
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
    if not roles:
        return {"tool_calls": usage.get("tool_calls"), "cost_usd": usage.get("cost_usd")}
    requests = sum(r["requests"] for r in roles)
    reported = sum(r["reported_usage"] for r in roles)
    totals = {"tool_calls": usage.get("tool_calls"), "cost_usd": usage.get("cost_usd"),
              "requests": requests, "reported_usage": reported}
    if requests and reported == requests:
        for key in ("input_tokens", "output_tokens"):
            totals[key] = sum(r[key] for r in roles)
    return totals


MARKER = "fixture-content-7402"


def verified_reads(results, arm):
    if len(results) != 2 or not all(isinstance(r, str) for r in results):
        return False
    tag, _, body = results[0].partition("\n")
    if not re.fullmatch(r"\[probe\.txt#[0-9a-f]{16}\]", tag) or MARKER not in body:
        return False
    if arm == 0:
        return results[1] == results[0]
    return results[1] == (
        f"{tag}\nUnchanged since previous read of this range. "
        "Repeat or use force=true to show content again."
    )


class Probe(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        if self.path != "/v1/chat/completions" or self.headers.get("Authorization") != "Bearer " + self.server.token:
            self.send_error(403)
            return
        size = int(self.headers["Content-Length"])
        if not 0 < size <= 512 * 1024:
            self.send_error(400)
            return
        request = json.loads(self.rfile.read(size))
        self.server.turn += 1
        turn = self.server.turn
        if turn <= 2:
            fn = dict(name="read", arguments='{"path":"probe.txt"}')
            delta = dict(tool_calls=[dict(index=0, id=f"probe_{turn}", type="function", function=fn)])
        else:
            self.server.results = [m["content"] for m in request["messages"] if m["role"] == "tool"]
            delta = dict(content="Done.")
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for choice in [dict(index=0, delta=delta), dict(index=0, delta={}, finish_reason="tool_calls" if turn <= 2 else "stop")]:
            self.wfile.write(("data: " + json.dumps(dict(choices=[choice])) + "\n\n").encode())
        self.wfile.write(b"data: [DONE]\n\n")


def probe(model, arm, launcher):
    with tempfile.TemporaryDirectory() as tmp, HTTPServer(("127.0.0.1", 0), Probe) as server:
        root = Path(tmp).resolve()
        (root / ".telekinesis").mkdir()
        (root / ".telekinesis/prefs.json").write_text('{"plugins":{"model_mode":{"enabled":false}}}')
        (root / "probe.txt").write_text("".join(f"{i} {MARKER}\n" for i in range(96)))
        server.turn, server.results, server.token = 0, [], secrets.token_hex(32)
        env = dict(PATH="/usr/local/bin:/usr/bin:/bin", HOME=str(root), TMPDIR=str(root),
                   TK_FEEDBACK=str(arm), TK_EXEC_METRICS="1", TK_MAX_TURNS="3",
                   OPENAI_BASE_URL=f"http://127.0.0.1:{server.server_port}/v1", OPENAI_API_KEY=server.token)
        cmd = [*launcher(root, server.server_port), "exec", "--json", "--provider", "openai",
               "--model", model, "--effort", "low", "Read probe.txt twice."]
        thread = threading.Thread(target=server.serve_forever, args=(0.05,))
        thread.start()
        try:
            proc = subprocess.run(cmd, cwd=root, env=env, capture_output=True, input=b"", timeout=15)
        finally:
            server.shutdown()
            thread.join()
        if proc.returncode or server.turn != 3:
            return False
        result = json.loads(proc.stdout)
        count = (result.get("usage") or {}).get("tool_calls")
        return result.get("ok") is True and count == 2 and verified_reads(server.results, arm)


def run(job):
    if job.get("probe"):
        return probe(job["model"], job["feedback"], lambda root, port: ["tk"])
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
