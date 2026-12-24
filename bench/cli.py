"""Fresh-process benchmark: python3 bench/cli.py /path/to/release/tk (macOS/Linux)."""

import argparse
import json
import os
import platform
import secrets
import signal
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from statistics import median

MODEL = "gpt-6.1-sol"
RUNS = 15
# Expected streaming completion requests. Disable role discovery to stay offline.
CASES = {"version": 0, "answer": 1, "read": 2}


def check(condition, message):
    if not condition:
        raise RuntimeError(message)


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        posts = self.server.posts
        posts.append(
            (
                self.path,
                json.loads(self.rfile.read(int(self.headers["Content-Length"]))),
            )
        )
        if self.server.case == "read" and len(posts) == 1:
            function = {
                "name": "read",
                "arguments": json.dumps({"path": "evidence.txt"}),
            }
            delta = {
                "tool_calls": [
                    {
                        "index": 0,
                        "id": "call_1",
                        "type": "function",
                        "function": function,
                    }
                ]
            }
            finish = "tool_calls"
        else:
            delta = {"content": self.server.answer}
            finish = "stop"
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for part, reason in [(delta, None), ({}, finish)]:
            choice = {"index": 0, "delta": part, "finish_reason": reason}
            self.wfile.write(
                ("data: " + json.dumps({"choices": [choice]}) + "\n\n").encode()
            )
        self.wfile.write(b"data: [DONE]\n\n")


def timeout(signum, frame):
    raise TimeoutError("tk exceeded 15 seconds")


def measure(command, env, work, stdin=subprocess.DEVNULL):
    # Files avoid pipe backpressure. Blocking wait4 gives this PID's counters
    # without adding polling latency or carrying forward previous RSS maxima.
    with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
        start = time.perf_counter()
        with subprocess.Popen(
            command,
            cwd=work,
            env=env,
            stdin=stdin,
            stdout=out,
            stderr=err,
            close_fds=work is not None,
        ) as child:
            signal.alarm(15)
            try:
                _, status, usage = os.wait4(child.pid, 0)
                wall = time.perf_counter() - start
                child.returncode = os.waitstatus_to_exitcode(status)
            except TimeoutError:
                child.kill()
                raise
            finally:
                signal.alarm(0)
        err.seek(0)
        stderr = err.read()
        check(child.returncode == 0, f"exit {child.returncode}: {stderr!r}")
        out.seek(0)
        cpu = usage.ru_utime + usage.ru_stime
        rss = usage.ru_maxrss / (1024**2 if sys.platform == "darwin" else 1024)
        output = out.read() or (stderr if command[-1] == "--version" else b"")
        return output.decode(), (wall * 1000, cpu * 1000, rss)


def sample(binary, server, case):
    with tempfile.TemporaryDirectory() as root:
        home = Path(root).resolve() / "home"
        work = home.parent / "work"
        work.mkdir()
        (home / ".telekinesis").mkdir(parents=True)
        prefs = {"plugins": {"model_mode": {"enabled": False}}}
        (home / ".telekinesis/prefs.json").write_text(json.dumps(prefs))
        env = {
            "HOME": str(home),
            "PATH": os.defpath,
            "TMPDIR": root,
            "OPENAI_API_KEY": "local-fixture",
            "TK_OS_SANDBOX": "1",
            "OPENAI_BASE_URL": f"http://127.0.0.1:{server.server_port}/v1",
        }
        server.case = case
        server.posts = []
        server.answer = (
            "FILE-" + secrets.token_hex(12)
            if case == "read"
            else "    if ready:\n        return True"
        )
        if case == "read":
            (work / "evidence.txt").write_text(server.answer + "\n")
        prompt = (
            "Read evidence.txt and return its only line."
            if case == "read"
            else "Reply with an indented Python function body."
        )
        args = (
            ["--version"]
            if case == "version"
            else ["exec", "--json", "--provider", "openai", "--model", MODEL, prompt]
        )
        stdout, metrics = measure([binary, *args], env, work)
        paths = [path for path, _ in server.posts]
        check(
            paths == ["/v1/chat/completions"] * CASES[case], f"unexpected POSTs {paths}"
        )
        if case == "version":
            check(stdout.startswith("tk ") and len(stdout.split()) == 2, repr(stdout))
            return metrics, stdout.strip()
        for _, body in server.posts:
            check(
                body["stream"] is True and body["model"] == MODEL,
                "wrong stream or model",
            )
        first_user = next(
            (m for m in server.posts[0][1].get("messages", []) if m["role"] == "user"),
            None,
        )
        check(
            first_user is not None and first_user.get("content") == prompt,
            f"wrong first user prompt: {first_user}",
        )
        if case == "read":
            check(
                server.answer not in str(server.posts[0]), "fixture leaked before read"
            )
            tools = [m for m in server.posts[1][1]["messages"] if m["role"] == "tool"]
            check(
                len(tools) == 1
                and tools[0]["tool_call_id"] == "call_1"
                and tools[0]["content"].splitlines()[-1] == "1:" + server.answer,
                f"wrong read result: {tools}",
            )
        result = json.loads(stdout)
        check(
            result["ok"] is True
            and result["error"] is None
            and result["text"] == server.answer,
            f"unexpected response: {stdout}",
        )
        return metrics, None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    binary = parser.parse_args().binary.expanduser().resolve(strict=True)
    signal.signal(signal.SIGALRM, timeout)
    samples = {case: [] for case in CASES}
    with HTTPServer(("127.0.0.1", 0), Provider) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            for run in range(RUNS + 1):
                for case in CASES:
                    try:
                        metrics, version = sample(binary, server, case)
                        if run == 0 and version:
                            print(version, binary, platform.platform())
                        if run:
                            samples[case].append(metrics)
                    except Exception as exc:
                        sys.exit(f"{case} round {run} (0=warmup): {exc}")
        finally:
            server.shutdown()
    print(f"1 warmup + {RUNS} interleaved rounds; median [min, max]")
    # Linux wait4 includes the Python parent's resident set before exec.
    labels = ("wall ms", "CPU ms")
    if sys.platform == "darwin":
        labels += ("peak RSS MiB",)
    for case, rows in samples.items():
        print(f"{case}: POST={CASES[case]} per run")
        for label, values in zip(labels, zip(*rows)):
            print(
                f"  {label:12} {median(values):.2f} [{min(values):.2f}, {max(values):.2f}]"
            )


if __name__ == "__main__":
    main()
