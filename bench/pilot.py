"""Matched single-turn pilot on macOS. Review offline captures before using --live."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import gzip
import hashlib
from http.server import HTTPServer
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import textwrap
import threading
from urllib.error import HTTPError
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener

from compare import PROMPT, Reply, check, setup
from grade import Grader

MODEL = "glm-5.3"
CLIENTS = ("tk", "fx", "pi", "codex", "opencode")
PREFIX = (
    "Complete the last Python function. Return only its indented function body, "
    "without the signature, Markdown or explanations.\n"
)


def messages(body, root):
    result = []
    if "instructions" in body:
        result.append(dict(role="system", content=body["instructions"]))
    for item in body.get("messages", body.get("prompt", body.get("input"))):
        role = item["role"]
        check(role in ("system", "developer", "user"), "unexpected role")
        text = item["content"]
        if isinstance(text, list):
            check(all(p["type"] in ("text", "input_text") for p in text), "non-text")
            text = "\n".join(p["text"] for p in text)
        text = re.sub(root, "/tmp/pilot", text).replace(
            str(Path.home()), "/home/client"
        )
        result.append(
            dict(role="system" if role == "developer" else role, content=text)
        )
    return result


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def generate(turn, row):
    payload = dict(
        model=MODEL,
        temperature=0,
        max_tokens=2048,
        thinking={"type": "disabled"},
        messages=turn,
    )
    request = Request(
        "https://api.z.ai/api/coding/paas/v4/chat/completions",
        data=json.dumps(payload).encode(),
        headers={
            "Authorization": "Bearer " + os.environ["ZAI_API_KEY"],
            "Content-Type": "application/json",
        },
    )
    row["attempted"] = True
    with build_opener(ProxyHandler({}), NoRedirect()).open(
        request, timeout=90
    ) as response:
        data = json.load(response)
    choice = data["choices"][0]
    row.update(
        reported_model=data["model"],
        finish=choice["finish_reason"],
        usage=data.get("usage"),
    )
    check(
        data["model"] == MODEL and not choice["message"].get("tool_calls"),
        "unexpected reply",
    )
    return choice["message"]["content"] or ""


class Pilot(HTTPServer):
    # Reply reads answer only after recording the request, on one server thread.
    case = "answer"

    @property
    def answer(self):
        if len(self.posts) != 1:
            self.row.setdefault("error", "extra request")
            return "STOP"
        try:
            turn = messages(self.posts[0][1], re.escape(str(self.root)))
            if self.expected is not None:
                check(turn == self.expected, "unexpected CLI context")
            self.row["messages"] = turn
            return generate(turn, self.row) if self.live else self.control
        except HTTPError as exc:
            self.row["error"] = f"HTTP {exc.code}"
        except RuntimeError as exc:
            self.row["error"] = str(exc)
        except Exception as exc:
            self.row["error"] = type(exc).__name__
        return "STOP"


def sample(scratch, name, task, live, capture=False):
    row = dict(cli=name, task_id=task["task_id"], model=MODEL, attempted=False)
    # TK trims trailing whitespace; give every client the same text on the wire.
    prompt = PROMPT if capture else PREFIX + task["prompt"].rstrip()
    path = scratch / f"{name}.json"
    expected = None
    if capture:
        check(not live, "capture must be offline")
    else:
        expected = json.loads(path.read_text())
        check(sum(m["content"] == PROMPT for m in expected) == 1, "missing prompt")
        for m in expected:
            if m["content"] == PROMPT:
                m["content"] = prompt
    binary = scratch / "tk" if name == "tk" else Path(shutil.which(name))
    node = Path(shutil.which("node"))
    with tempfile.TemporaryDirectory() as tmp, Pilot(("127.0.0.1", 0), Reply) as server:
        root = Path(tmp).resolve()
        home, work = root / "home", root / "work"
        home.mkdir()
        work.mkdir()
        env = dict(
            HOME=str(home),
            TMPDIR=str(root),
            NO_COLOR="1",
            PATH=f"{node.parent}:{os.defpath}",
        )
        for part in ("CONFIG", "DATA", "CACHE", "STATE"):
            env[f"XDG_{part}_HOME"] = str(home / part)
        port = server.server_port
        args = setup(name, home, f"http://127.0.0.1:{port}", env)
        if name != "opencode":
            args[args.index(PROMPT)] = prompt
        # OpenCode also starts its own ephemeral loopback server.
        remote = "*" if name == "opencode" else port
        profile = f"""(version 1)(allow default)
            (deny network*)(allow network-outbound (remote ip "localhost:{remote}"))
            (allow network-inbound network-bind (local ip "localhost:*"))
            (deny file-write*)(allow file-write* (subpath "{root}") (literal "/dev/null"))
            (deny file-read-data (subpath "/Users"))
            (allow file-read-data (literal "{binary.resolve()}") (literal "{node.resolve()}")
                (subpath "{node.parent.parent}/lib/node_modules"))"""
        server.posts = []
        server.root, server.expected, server.row = root, expected, row
        server.live, server.control = live, task["canonical_solution"]
        thread = threading.Thread(target=server.serve_forever, args=(0.05,))
        thread.start()
        try:
            result = subprocess.run(
                ["/usr/bin/sandbox-exec", "-p", profile, binary, *args],
                env=env,
                cwd=work,
                capture_output=True,
                text=True,
                timeout=110,
                input=prompt if name == "opencode" else "",
            )
            row.update(stdout=result.stdout, exit=result.returncode)
            if result.returncode or not server.posts:
                row.setdefault("error", "client failed")
                if not live:
                    print(name, result.stderr[:500])
        except subprocess.TimeoutExpired:
            row.setdefault("error", "client timeout")
        finally:
            server.shutdown()
            thread.join()
        row["posts"] = len(server.posts)
        if capture and "error" not in row:
            with path.open("x") as out:
                json.dump(row["messages"], out, indent=2)
    return row


def score(grader, task, row):
    if "error" in row:
        return
    text = row["stdout"]
    if text.strip().startswith("```") and text.strip().endswith("```"):
        text = "\n".join(text.strip().splitlines()[1:-1])
    body = textwrap.indent(textwrap.dedent(text).strip("\n"), "    ") + "\n"
    error = grader.grade(task, body)
    adjusted = error
    if error == "syntax" and body.startswith("    "):
        adjusted = grader.grade(task, body[:4] + body[4:].replace("\n    ", "\n"))
    row.update(
        completion=body,
        passed=error is None,
        error=error,
        adjusted_passed=adjusted is None,
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("scratch", type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--capture",
        action="store_true",
        help="save offline request templates for review",
    )
    mode.add_argument("--live", action="store_true", help="use 45 Z.AI coding requests")
    args = parser.parse_args()
    scratch = args.scratch.resolve()
    raw = (scratch / "HumanEval.jsonl.gz").read_bytes()
    check(
        hashlib.sha256(raw).hexdigest()
        == "b796127e635a67f93fb35c04f4cb03cf06f38c8072ee7cee8833d7bee06979ef",
        "dataset",
    )
    tasks = [json.loads(line) for line in gzip.decompress(raw).splitlines()][::20]
    check(len(tasks) == 9, "task count")
    grader = Grader(Path(os.environ["PYTHON_WASI"]))
    check(
        grader.grade(tasks[0], "    return False\n") == "assertion", "negative control"
    )
    for name in CLIENTS:
        row = sample(scratch, name, tasks[0], False, args.capture)
        score(grader, tasks[0], row)
        print(name, "control", row.get("error"), row.get("passed"), flush=True)
        check(row.get("adjusted_passed"), "control failed")
    if not args.live:
        return
    check(os.getenv("ZAI_API_KEY"), "missing key")
    with (scratch / "pilot.jsonl").open("x") as out, ThreadPoolExecutor(3) as pool:
        jobs = []
        for i, task in enumerate(tasks):
            start = i % len(CLIENTS)
            for name in CLIENTS[start:] + CLIENTS[:start]:
                jobs.append((task, pool.submit(sample, scratch, name, task, True)))
        for task, future in jobs:
            row = future.result()
            score(grader, task, row)
            print(json.dumps(row), file=out, flush=True)
            print(row["cli"], row["task_id"], row["error"], flush=True)


if __name__ == "__main__":
    main()
