"""Apple Silicon tk pilot. Offline scripted replies unless --live is explicit."""

import argparse
import hashlib
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import platform
import secrets
import signal
import socket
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

# Keep the original feedback experiment frozen. The matched pilot adds a
# small repository where the caller determines which initialization is eager.
SCOPE = (
    "def warm(scope):\n"
    "    for key in scope.visible_keys():\n"
    "        scope.resolve(key)\n\n"
    "def inspect(scope):\n"
    "    return list(scope.visible_keys())\n"
)
REGISTRY = (
    "class Scope:\n"
    "    def visible_keys(self):\n"
    "        return self.parent.keys() | self.local.keys()\n\n"
    "    def owned_keys(self):\n"
    "        return self.local.keys()\n\n"
    "    def resolve(self, key):\n"
    "        if key in self.local:\n"
    "            return self.local[key](self)\n"
    "        return self.parent[key](self)\n"
)
EDIT_TASKS = {
    **TASKS,
    "scope": (
        "Warming a child before its parent starts unrelated parent services. In startup.py, "
        "replace only the iterator method name in warm with the correct existing Scope method "
        "from registry.py. Inherited dependencies must still resolve and inspect must still "
        "list inherited services. Preserve all other bytes.",
        {"startup.py": SCOPE, "registry.py": REGISTRY},
        {"startup.py": SCOPE.replace("visible_keys", "owned_keys", 1), "registry.py": REGISTRY},
    ),
}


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
            ("read", dict(path="client.env")),
            ("edit", dict(path="client.env", old_string="api:8080", new_string="api:8443")),
        ]
    elif task == "scope":
        steps = [
            ("read", dict(path="registry.py")),
            ("read", dict(path="startup.py")),
            (
                "edit",
                dict(
                    path="startup.py",
                    old_string="in scope.visible_keys():",
                    new_string="in scope.owned_keys():",
                ),
            ),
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


def fx_messages(request):
    """Translate FX gateway turns to the same bounded tools the model sees for tk."""
    names = {name + "_file": name for name in FIELDS}
    require(names.keys() <= {t["name"] for t in request["tools"]})
    messages = []
    for message in request["prompt"]:
        role, content = message["role"], message["content"]
        if role == "system":
            require(isinstance(content, str))
            for native, common in names.items():
                content = content.replace(native, common)
            messages.append(dict(role=role, content=content))
        elif role == "user":
            require(len(content) == 1 and content[0]["type"] == "text")
            messages.append(dict(role=role, content=content[0]["text"]))
        elif role == "assistant":
            calls = []
            for part in content:
                require(part["type"] == "tool-call")
                fn = dict(name=names[part["toolName"]], arguments=json.dumps(part["input"]))
                calls.append(dict(type="function", id=part["toolCallId"], function=fn))
            messages.append(dict(role=role, content=None, tool_calls=calls))
        else:
            require(role == "tool")
            for part in content:
                require(
                    part["type"] == "tool-result"
                    and part["output"]["type"] in ("text", "error-text")
                )
                messages.append(
                    dict(
                        role=role, tool_call_id=part["toolCallId"], content=part["output"]["value"]
                    )
                )
    return messages


def edit_fields(calls, *, native):
    names = {"old_string": "oldString", "new_string": "newString"}
    if not native:
        names = {value: key for key, value in names.items()}
    for call in calls:
        fn = call["function"]
        if fn["name"] == "edit":
            args = json.loads(fn["arguments"])
            fn["arguments"] = json.dumps({names.get(k, k): v for k, v in args.items()})


class Mediator(HTTPServer):
    fx = False
    opencode = False
    expected_read = None
    finished = False
    tool_count = 0
    redacted = False

    def handle_error(self, *args):
        self.error = "transport"

    def reply(self, request):
        require(not self.error and not self.finished and self.turn < LIMIT)
        self.turn += 1
        paths = EDIT_TASKS[self.task][2].keys()
        if self.fx:
            messages = fx_messages(request)
        else:
            require(request["model"] == self.model)
            require(FIELDS.keys() <= {t["function"]["name"] for t in request["tools"]})
            messages = request["messages"]
            if self.opencode:
                for message in messages:
                    if message["role"] == "assistant":
                        edit_fields(message.get("tool_calls", []), native=False)
        require(
            isinstance(messages, list)
            and all(m["role"] in ("system", "user", "assistant", "tool") for m in messages)
        )
        prompt, files, _ = EDIT_TASKS[self.task]
        require(any(m["role"] == "user" and m.get("content") == prompt for m in messages))
        if self.expected_read is not None:
            require(messages[-1]["role"] == "tool")
            require(all(line in messages[-1]["content"] for line in self.expected_read.splitlines()))
            self.expected_read = None
        self.redacted |= any(
            m["role"] == "tool" and "[REDACTED:" in str(m.get("content")) for m in messages
        )
        if self.key:
            encoded = json.dumps(messages).replace(str(self.root), "/tmp/trial")
            require(self.token not in encoded and self.key not in encoded and "/Users/" not in encoded)
            if self.opencode:
                require(self.password not in encoded)
            messages = json.loads(encoded)
            calls, usage = coding_plan(self.model, messages, paths, self.key)
        else:
            calls, usage = scripted(self.task, self.turn)
        incoming, outgoing = usage.get("prompt_tokens"), usage.get("completion_tokens")
        if all(type(v) is int and v >= 0 for v in (incoming, outgoing)):
            self.usage.append((incoming, outgoing))
        safe = checked_calls(calls, paths, self.turn)
        if self.opencode:
            edit_fields(safe, native=True)
            if not self.key and safe and safe[0]["function"]["name"] == "read":
                self.expected_read = files[json.loads(safe[0]["function"]["arguments"])["path"]]
        self.tool_count += len(safe)
        self.finished = not safe
        if self.fx:
            events = [
                dict(
                    type="tool-call",
                    toolCallId=c["id"],
                    toolName=c["function"]["name"] + "_file",
                    input=c["function"]["arguments"],
                )
                for c in safe
            ]
            if not safe:
                events.append(dict(type="text-delta", id="0", delta="Done."))
            events.append(
                dict(
                    type="finish",
                    finishReason=dict(
                        unified="tool-calls" if safe else "stop",
                        raw="tool_calls" if safe else "stop",
                    ),
                )
            )
            return (
                "".join(f"data: {json.dumps(e)}\n\n" for e in events) + "data: [DONE]\n\n"
            ).encode()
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
            self.path != ("/v1/chat" if self.server.fx else "/v1/chat/completions")
            or (self.server.fx and self.headers.get("ai-language-model-id") != "openai/" + self.server.model)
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


def sandbox(binary, root, port, *, fx=False):
    profile = f"""(version 1)(deny default)(import "dyld-support.sb")
      (allow process-exec file-map-executable file-read* (literal (param "TK")))
      (allow file-read-metadata file-test-existence (path-ancestors (param "ROOT")))
      (allow file-read* file-write* (subpath (param "ROOT")) (literal "/dev/null"))
      (allow file-read* (literal "/dev/urandom") (literal "/dev/random"))
      (allow sysctl-read)
      (deny network*)(allow network-outbound (remote ip "localhost:{port}"))"""
    # FX opens ancestor directories to resolve mutations. Never grant access to their children.
    if fx:
        profile += '(allow file-read-data (path-ancestors (param "ROOT")))'
    return ["/usr/bin/sandbox-exec", "-D", f"TK={binary}", "-D", f"ROOT={root}", "-p", profile, binary]


def measured_run(cmd, work, env, stdin=subprocess.DEVNULL):
    # Wait on the CLI itself. A timed-out wrapper can otherwise orphan the client.
    def expired(*_):
        raise subprocess.TimeoutExpired(cmd, 120)

    with tempfile.TemporaryFile() as out, subprocess.Popen(
        cmd, cwd=work, env=env, stdin=stdin, stdout=out, stderr=subprocess.DEVNULL
    ) as child:
        previous = signal.signal(signal.SIGALRM, expired)
        try:
            signal.alarm(120)
            _, status, usage = os.wait4(child.pid, 0)
            child.returncode = os.waitstatus_to_exitcode(status)
        except subprocess.TimeoutExpired:
            child.kill()
            raise
        finally:
            signal.alarm(0)
            signal.signal(signal.SIGALRM, previous)
        out.seek(0)
        proc = subprocess.CompletedProcess(cmd, child.returncode, out.read())
        return proc, usage.ru_maxrss / 1024**2


def opencode_run(cmd, work, env, server, prompt):
    for part in ("CONFIG", "DATA", "CACHE", "STATE"):
        env[f"XDG_{part}_HOME"] = str(Path(env["HOME"]) / part)
    for flag in ("AUTOUPDATE", "MODELS_FETCH", "PROJECT_CONFIG", "FILEWATCHER", "FFF"):
        env["OPENCODE_DISABLE_" + flag] = "1"
    env["OPENCODE_PASSWORD"] = secrets.token_hex(32)
    server.password = env["OPENCODE_PASSWORD"]
    provider = dict(
        npm="@ai-sdk/openai-compatible", name="Mock",
        options=dict(baseURL=f"http://127.0.0.1:{server.server_port}/v1", apiKey=server.token),
        models={server.model: dict(name=server.model)},
    )
    env["OPENCODE_CONFIG_CONTENT"] = json.dumps(
        dict(autoupdate=False, enabled_providers=["mock"], provider=dict(mock=provider))
    )
    # Standalone picks an unknown port. Pin both ends to one private loopback listener.
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    cmd[-2] += f'''(allow file-read* (subpath "/usr/share/icu"))(allow process-fork)
        (allow network-inbound network-bind (local ip "localhost:{port}"))
        (allow network-outbound (remote ip "localhost:{port}"))'''
    with subprocess.Popen(
        [*cmd, "serve", "--hostname", "127.0.0.1", "--port", str(port)], cwd=work, env=env,
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    ) as service:
        try:
            for _ in range(100):
                if service.poll() is not None:
                    raise ValueError("server exited")
                with socket.socket() as probe:
                    if probe.connect_ex(("127.0.0.1", port)) == 0:
                        break
                time.sleep(0.05)
            else:
                raise subprocess.TimeoutExpired(cmd, 5)
            # Positional arguments containing spaces get wrapped in literal quotes.
            with tempfile.TemporaryFile() as source:
                source.write(prompt.encode())
                source.seek(0)
                args = ["run", "--auto", "--server", f"http://127.0.0.1:{port}", "--title", "test"]
                return measured_run([*cmd, *args, "-m", "mock/" + server.model], work, env, source)
        finally:
            service.kill()
            if service.returncode is None:
                _, status, usage = os.wait4(service.pid, 0)
                service.returncode = os.waitstatus_to_exitcode(status)
                server.service_rss = usage.ru_maxrss / 1024**2


def trial(binary, key, model, task, arm, *, client=None):
    fx = client == "fx"
    prompt, files, expected = EDIT_TASKS[task]
    with tempfile.TemporaryDirectory(dir="/private/tmp" if client else None) as tmp, Mediator(
        ("127.0.0.1", 0), Handler
    ) as server:
        root = server.root = Path(tmp).resolve()
        home, work = root / "home", root / "work"
        (home / ".telekinesis").mkdir(parents=True)
        (home / ".telekinesis/prefs.json").write_text(
            '{"plugins":{"model_mode":{"enabled":false}}}'
        )
        work.mkdir()
        for name, content in files.items():
            (work / name).write_text(content)
        server.model, server.task, server.key, server.fx = model, task, key, fx
        server.opencode = client == "opencode"
        server.token, server.turn, server.error, server.usage = secrets.token_hex(32), 0, None, []
        port = server.server_port
        base = f"http://127.0.0.1:{port}"
        env = dict(HOME=str(home), TMPDIR=str(root), PATH=os.defpath)
        if server.opencode:
            args = []
        elif fx:
            env.update(
                FX_DISABLE_KEYCHAIN="1",
                FX_AUTO_UPGRADE="0",
                AI_GATEWAY_API_KEY=server.token,
                FX_GATEWAY_BASE_URL=base,
                FX_GATEWAY_CHAT_URL=base + "/v1/chat",
                FX_E2E_GATEWAY_MODELS_URL=base + "/v1/models",
                FX_E2E_GATEWAY_CREDITS_URL=base + "/credits",
                FX_MODEL="openai/" + model,
            )
            args = ["ask", "--no-save", prompt]
        else:
            env.update(
                OPENAI_BASE_URL=base + "/v1",
                OPENAI_API_KEY=server.token,
                TK_MAX_TURNS=str(LIMIT),
                TK_MAX_DURATION_SECS="115",
            )
            args = [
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
        if arm is not None:
            env.update(TK_FEEDBACK=str(arm), TK_EXEC_METRICS="1")
        cmd = [*sandbox(binary, root, port, fx=fx), *args]
        thread = threading.Thread(target=server.serve_forever, args=(0.05,))
        thread.start()
        start = time.monotonic()
        result = {"status": "exec_error"}
        rss = None
        try:
            if server.opencode:
                proc, rss = opencode_run(cmd, work, env, server, prompt)
            elif client:
                proc, rss = measured_run(cmd, work, env)
            else:
                proc = subprocess.run(cmd, cwd=work, env=env, capture_output=True, input=b"", timeout=120)
            if fx or server.opencode:
                if not proc.returncode and proc.stdout.strip() == b"Done." and server.turn and not server.error:
                    result["status"] = "ok"
            elif proc.stdout:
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
        if client:
            result["tool_calls"] = server.tool_count
            if not server.finished and result["status"] == "ok":
                result["status"] = "exec_error"
        if server.turn and len(server.usage) == server.turn:
            result["input_tokens"], result["output_tokens"] = map(sum, zip(*server.usage))
        row = grade(result, expected, arm)
        if client:
            if server.opencode:
                row.update(rss_mib=None, cli_rss_mib=rss, service_rss_mib=getattr(server, "service_rss", None))
            else:
                row["rss_mib"] = rss
            row["redacted_tool_output"] = server.redacted
        if server.error:
            row["transport_error"] = server.error
        if arm is None:
            del row["feedback"]
        return row


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--live", action="store_true", help="use Z.AI Coding Plan quota")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--paired", action="store_true", help="candidate with feedback and metrics")
    mode.add_argument("--fx", type=Path, help="compare tk and FX on GLM-5.3")
    mode.add_argument("--opencode", type=Path, help="compare tk and OpenCode on GLM-5.3")
    parser.add_argument("--task", choices=EDIT_TASKS, help="run one matched edit")
    parser.add_argument("--repeats", type=int, default=2)
    args = parser.parse_args()
    if args.task and not (args.fx or args.opencode):
        parser.error("--task requires --fx or --opencode")
    binary = args.binary.resolve(strict=True)
    if platform.system() != "Darwin" or platform.machine() != "arm64" or args.repeats < 1:
        parser.error("requires Apple Silicon and a positive repeat count")
    key = os.environ.get("ZAI_CODING_PLAN_KEY") if args.live else None
    if args.live and not key:
        parser.error("missing ZAI_CODING_PLAN_KEY")
    report = dict(live=args.live, binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest())
    if args.fx or args.opencode:
        competitor = "fx" if args.fx else "opencode"
        other = (args.fx or args.opencode).resolve(strict=True)
        report[competitor + "_sha256"] = hashlib.sha256(other.read_bytes()).hexdigest()
        report["runs"] = []
        clients = [("tk", binary), (competitor, other)]
        model = MODELS[0]
        tasks = [args.task] if args.task else list(EDIT_TASKS)
        if key:
            for name, path in clients:
                for task in tasks:
                    if not trial(path, None, model, task, None, client=name)["success"]:
                        parser.error(f"{name} failed offline preflight on {task}")
        for repeat in range(args.repeats):
            for index, task in enumerate(tasks):
                for name, path in (clients if (repeat + index) % 2 == 0 else clients[::-1]):
                    row = trial(path, key, model, task, None, client=name)
                    report["runs"].append(
                        dict(client=name, model=model, task=task, repeat=repeat, **row)
                    )
                    if row["status"] not in ("ok", "wrong_files"):
                        print(json.dumps(report, indent=2))
                        raise SystemExit(1)
    elif args.paired:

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
