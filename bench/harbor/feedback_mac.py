"""Apple Silicon tk pilot. Offline scripted replies unless --live is explicit."""

import argparse
import hashlib
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import platform
import secrets
import subprocess
import tempfile
import threading
import time
from urllib.error import HTTPError
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener

from feedback import TASKS, grade, paired, preflight
from feedback_worker import digest, probe

MODELS = ("glm-5.3", "glm-5.3-flash")
ENDPOINT = "https://api.z.ai/api/coding/paas/v4/chat/completions"
FIELDS = {"read": ("path",), "edit": ("path", "old_string", "new_string"), "write": ("path", "content")}
LIMIT = 8


def require(condition):
    if not condition:
        raise ValueError("unexpected transport data")


def tools(paths):
    result = []
    for name, keys in FIELDS.items():
        props = {k: {"type": "string"} for k in keys}
        props["path"]["enum"] = list(paths)
        params = dict(type="object", properties=props, required=list(keys), additionalProperties=False)
        result.append(dict(type="function", function=dict(name=name, parameters=params)))
    return result


def checked_calls(calls, paths, turn):
    # Rebuild every call. Never relay untrusted SSE, call IDs or extra arguments.
    require(isinstance(calls, list) and len(calls) <= 4)
    safe = []
    for index, call in enumerate(calls):
        fn = call["function"]
        name = fn["name"]
        require(call["type"] == "function" and name in FIELDS)
        args = json.loads(fn["arguments"])
        require(isinstance(args, dict) and set(args) == set(FIELDS[name]))
        require(all(isinstance(s, str) and len(s) <= 4096 for s in args.values()))
        require(args["path"] in paths)
        safe.append(
            dict(
                index=index,
                id=f"call_{turn}_{index}",
                type="function",
                function=dict(name=name, arguments=json.dumps(args)),
            )
        )
    return safe


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def coding_plan(model, messages, paths, key):
    require(model in MODELS)
    body = dict(
        model=model,
        messages=messages,
        tools=tools(paths),
        stream=False,
        temperature=0,
        max_tokens=1024,
        thinking={"type": "disabled"},
    )
    request = Request(
        ENDPOINT,
        data=json.dumps(body).encode(),
        headers={"Authorization": "Bearer " + key, "Content-Type": "application/json"},
    )
    with build_opener(ProxyHandler({}), NoRedirect()).open(request, timeout=45) as response:
        data = json.loads(response.read(256 * 1024))
    require(data["model"] == model)
    choice = data["choices"][0]
    require(choice["finish_reason"] in ("stop", "tool_calls"))
    return choice["message"].get("tool_calls") or [], data.get("usage") or {}


def scripted(task, turn):
    if task == "ports":
        steps = [
            ("read", dict(path="service.ini")),
            (
                "edit",
                dict(
                    path="service.ini",
                    old_string="[public]\nport=8080",
                    new_string="[public]\nport=8443",
                ),
            ),
            ("edit", dict(path="client.env", old_string="api:8080", new_string="api:8443")),
        ]
    else:
        steps = [
            ("read", dict(path="changes.csv")),
            ("write", dict(path="totals.csv", content="sku,qty\nA,-3\nC,7\n")),
        ]
    if turn > len(steps):
        return [], {}
    name, args = steps[turn - 1]
    return [dict(type="function", function=dict(name=name, arguments=json.dumps(args)))], {}


class Mediator(HTTPServer):
    def handle_error(self, *args):
        self.error = "transport"

    def reply(self, request):
        require(not self.error and self.turn < LIMIT and request["model"] == self.model)
        self.turn += 1
        paths = TASKS[self.task][2].keys()
        require(FIELDS.keys() <= {t["function"]["name"] for t in request["tools"]})
        messages = request["messages"]
        require(
            isinstance(messages, list)
            and all(m["role"] in ("system", "user", "assistant", "tool") for m in messages)
        )
        require(any(m.get("content") == TASKS[self.task][0] for m in messages))
        if self.key:
            encoded = json.dumps(messages).replace(str(self.root), "/tmp/trial")
            require(self.token not in encoded and self.key not in encoded and "/Users/" not in encoded)
            messages = json.loads(encoded)
            calls, usage = coding_plan(self.model, messages, paths, self.key)
        else:
            calls, usage = scripted(self.task, self.turn)
        incoming, outgoing = usage.get("prompt_tokens"), usage.get("completion_tokens")
        if all(type(v) is int and v >= 0 for v in (incoming, outgoing)):
            self.usage.append((incoming, outgoing))
        safe = checked_calls(calls, paths, self.turn)
        delta = dict(tool_calls=safe) if safe else dict(content="Done.")
        chunks = [dict(choices=[dict(index=0, delta=delta)])]
        if len(self.usage) == self.turn:
            chunks.append(
                dict(
                    choices=[],
                    usage=dict(
                        prompt_tokens=incoming,
                        completion_tokens=outgoing,
                        total_tokens=incoming + outgoing,
                    ),
                )
            )
        chunks.append(
            dict(choices=[dict(index=0, delta={}, finish_reason="tool_calls" if safe else "stop")])
        )
        return ("".join(f"data: {json.dumps(c)}\n\n" for c in chunks) + "data: [DONE]\n\n").encode()


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def setup(self):
        super().setup()
        self.connection.settimeout(5)

    def do_POST(self):
        if (
            self.path != "/v1/chat/completions"
            or self.headers.get("Authorization") != "Bearer " + self.server.token
        ):
            self.send_error(403)
            return
        try:
            size = int(self.headers["Content-Length"])
            require(0 < size <= 512 * 1024)
            payload = self.server.reply(json.loads(self.rfile.read(size)))
        except HTTPError as exc:
            self.server.error = f"upstream_http_{exc.code}"
        except Exception as exc:
            self.server.error = type(exc).__name__
        if self.server.error:
            self.send_error(400)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


def sandbox(binary, root, port):
    profile = f"""(version 1)(deny default)(import "dyld-support.sb")
      (allow process-exec file-map-executable file-read* (literal (param "TK")))
      (allow file-read-metadata file-test-existence (path-ancestors (param "ROOT")))
      (allow file-read* file-write* (subpath (param "ROOT")) (literal "/dev/null"))
      (allow file-read* (literal "/dev/urandom") (literal "/dev/random"))
      (allow sysctl-read)
      (deny network*)(allow network-outbound (remote ip "localhost:{port}"))"""
    return ["/usr/bin/sandbox-exec", "-D", f"TK={binary}", "-D", f"ROOT={root}", "-p", profile, binary]


def trial(binary, key, model, task, arm):
    prompt, files, expected = TASKS[task]
    with tempfile.TemporaryDirectory() as tmp, Mediator(("127.0.0.1", 0), Handler) as server:
        root = server.root = Path(tmp).resolve()
        home, work = root / "home", root / "work"
        (home / ".telekinesis").mkdir(parents=True)
        (home / ".telekinesis/prefs.json").write_text('{"plugins":{"model_mode":{"enabled":false}}}')
        work.mkdir()
        for name, content in files.items():
            (work / name).write_text(content)
        server.model, server.task, server.key = model, task, key
        server.token, server.turn, server.error, server.usage = secrets.token_hex(32), 0, None, []
        port = server.server_port
        env = dict(
            HOME=str(home),
            TMPDIR=str(root),
            PATH=os.defpath,
            OPENAI_BASE_URL=f"http://127.0.0.1:{port}/v1",
            OPENAI_API_KEY=server.token,
            TK_MAX_TURNS=str(LIMIT),
            TK_MAX_DURATION_SECS="115",
        )
        if arm is not None:
            env.update(TK_FEEDBACK=str(arm), TK_EXEC_METRICS="1")
        cmd = [
            *sandbox(binary, root, port),
            "exec",
            "--provider",
            "openai",
            "--model",
            model,
            "--effort",
            "low",
            "--json",
            prompt,
        ]
        thread = threading.Thread(target=server.serve_forever, args=(0.05,))
        thread.start()
        start = time.monotonic()
        result = {"status": "exec_error"}
        try:
            proc = subprocess.run(cmd, cwd=work, env=env, capture_output=True, input=b"", timeout=120)
            if proc.stdout:
                reply = json.loads(proc.stdout)
                if not proc.returncode and reply["ok"] is True and server.turn and not server.error:
                    result["status"] = "ok"
                result["tool_calls"] = (reply.get("usage") or {}).get("tool_calls")
        except subprocess.TimeoutExpired:
            result["status"] = "timeout"
        except (ValueError, KeyError, TypeError):
            result["status"] = "invalid_json"
        finally:
            result["latency_ms"] = (time.monotonic() - start) * 1000
            server.shutdown()
            thread.join()
        result.update(
            requests=server.turn or None,
            reported_usage=len(server.usage) if server.turn and key else None,
            hashes={p: digest(work / p) for p in expected},
        )
        if server.turn and len(server.usage) == server.turn:
            result["input_tokens"], result["output_tokens"] = map(sum, zip(*server.usage))
        row = grade(result, expected, arm)
        if server.error:
            row["transport_error"] = server.error
        if arm is None:
            del row["feedback"]
        return row


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--live", action="store_true", help="use Z.AI Coding Plan quota")
    parser.add_argument("--paired", action="store_true", help="candidate with feedback and metrics")
    parser.add_argument("--repeats", type=int, default=2)
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    if platform.system() != "Darwin" or platform.machine() != "arm64" or args.repeats < 1:
        parser.error("requires Apple Silicon and a positive repeat count")
    key = os.environ.get("ZAI_CODING_PLAN_KEY") if args.live else None
    if args.live and not key:
        parser.error("missing ZAI_CODING_PLAN_KEY")
    report = dict(live=args.live, binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest())
    if args.paired:

        def check(model, arm):
            return probe(model, arm, lambda root, port: sandbox(binary, root, port))

        preflight(MODELS, check)
        report.update(paired(MODELS, args.repeats, lambda *job: trial(binary, key, *job)))
    else:
        report["runs"] = [
            dict(model=model, task=task, **trial(binary, key, model, task, None))
            for model in MODELS
            for task in TASKS
        ]
    print(json.dumps(report, indent=2))
    if any(
        not row["success"] and (not args.live or row["status"] != "wrong_files")
        for row in report["runs"]
    ):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
