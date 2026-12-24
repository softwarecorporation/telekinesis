"""Compare fresh CLI processes with an identical, non-inference response."""

import argparse
import contextlib
import json
import os
from pathlib import Path
import secrets
import shutil
import signal
import tempfile
import threading
from http.server import HTTPServer

from cli import Provider, check, check_read_turn, measure, message_text, timeout

PROMPT = "Reply READY."
MODEL = "gpt-5"


class Reply(Provider):
    def do_POST(self):
        if self.path == "/v1/chat/completions":
            return super().do_POST()
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.posts.append((self.path, data))
        text = self.server.answer
        if (
            self.path == "/v1/chat"
            and self.server.case == "read"
            and len(self.server.posts) == 1
        ):
            events = [
                dict(
                    type="tool-call",
                    toolCallId="call_1",
                    toolName="read_file",
                    input=json.dumps(dict(path="evidence.txt")),
                ),
                dict(
                    type="finish",
                    finishReason=dict(unified="tool-calls", raw="tool_calls"),
                ),
            ]
        elif self.path == "/v1/chat":
            events = [
                dict(type="text-delta", id="0", delta=text),
                dict(type="finish", finishReason=dict(unified="stop", raw="stop")),
            ]
        elif self.path == "/v1/responses":
            item = dict(
                id="msg_1",
                type="message",
                role="assistant",
                status="completed",
                content=[dict(type="output_text", text=text, annotations=[])],
            )
            events = [
                dict(type="response.created", response=dict(id="resp_1")),
                dict(
                    type="response.output_item.added",
                    output_index=0,
                    item={**item, "content": []},
                ),
                dict(
                    type="response.output_text.delta",
                    item_id="msg_1",
                    output_index=0,
                    content_index=0,
                    delta=text,
                ),
                dict(type="response.output_item.done", output_index=0, item=item),
                dict(
                    type="response.completed",
                    response=dict(id="resp_1", status="completed", output=[item]),
                ),
            ]
        else:
            return self.send_error(404)
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for event in events:
            self.wfile.write(f"data: {json.dumps(event)}\n\n".encode())
        if self.path == "/v1/chat":
            self.wfile.write(b"data: [DONE]\n\n")


def setup(name, home, base, env):
    url = base + "/v1"
    if name == "tk":
        (home / ".telekinesis").mkdir()
        (home / ".telekinesis/prefs.json").write_text(
            '{"plugins":{"model_mode":{"enabled":false}}}'
        )
        env.update(OPENAI_API_KEY="fixture", OPENAI_BASE_URL=url)
        return ["exec", "--provider", "openai", "--model", MODEL, PROMPT]
    if name == "pi":
        env.update(PI_OFFLINE="1", PI_TELEMETRY="0")
        d = home / ".pi/agent"
        d.mkdir(parents=True)
        cfg = dict(
            baseUrl=url,
            api="openai-completions",
            apiKey="fixture",
            models=[dict(id=MODEL)],
        )
        (d / "models.json").write_text(json.dumps(dict(providers=dict(mock=cfg))))
        return ["-p", "--no-session", "--provider", "mock", "--model", MODEL, PROMPT]
    if name == "codex":
        env.update(CODEX_HOME=str(home), FIXTURE_KEY="fixture")
        (home / "config.toml").write_text(f"""model_provider = "mock"
[analytics]
enabled = false
[model_providers.mock]
name = "mock"
base_url = "{url}"
env_key = "FIXTURE_KEY"
wire_api = "responses"
""")
        return ["exec", "--skip-git-repo-check", "--ephemeral", "-m", MODEL, PROMPT]
    if name == "fx":
        env.update(
            FX_DISABLE_KEYCHAIN="1",
            FX_AUTO_UPGRADE="0",
            AI_GATEWAY_API_KEY="fixture",
            FX_GATEWAY_BASE_URL=base,
            FX_GATEWAY_CHAT_URL=url + "/chat",
            FX_E2E_GATEWAY_MODELS_URL=url + "/models",
            FX_E2E_GATEWAY_CREDITS_URL=base + "/credits",
            FX_MODEL="openai/" + MODEL,
        )
        return ["ask", "--no-save", PROMPT]
    cfg = dict(
        npm="@ai-sdk/openai-compatible",
        name="Mock",
        options=dict(baseURL=url, apiKey="fixture"),
        models={MODEL: dict(name=MODEL)},
    )
    env["OPENCODE_CONFIG_CONTENT"] = json.dumps(
        dict(autoupdate=False, enabled_providers=["mock"], provider=dict(mock=cfg))
    )
    for flag in ("AUTOUPDATE", "MODELS_FETCH", "PROJECT_CONFIG", "FILEWATCHER", "FFF"):
        env["OPENCODE_DISABLE_" + flag] = "1"
    return ["run", "--standalone", "--title", "test", "-m", "mock/" + MODEL]


def sample(name, binary, server, version):
    with tempfile.TemporaryDirectory() as root, tempfile.TemporaryFile() as inp:
        home = Path(root).resolve() / "home"
        home.mkdir()
        work = home.parent / "work"
        work.mkdir()
        env = dict(HOME=str(home), PATH=os.environ["PATH"], TMPDIR=root, NO_COLOR="1")
        for part in ("CONFIG", "DATA", "CACHE", "STATE"):
            env[f"XDG_{part}_HOME"] = str(home / part)
        args = setup(name, home, f"http://127.0.0.1:{server.server_port}", env)
        if version:
            args = ["--version"]
        elif name == "opencode":
            inp.write(PROMPT.encode())
            inp.seek(0)
        server.posts = []
        server.answer = "READY-" + secrets.token_hex(6)
        read = not version and server.case == "read"
        if read:
            check(name in ("tk", "fx"), "unsupported read protocol")
            args[-1] = "Read evidence.txt and return its only line."
            (work / "evidence.txt").write_text(server.answer + "\n")
        # chdir before timing so macOS can use posix_spawn instead of forking Python.
        with contextlib.chdir(work):
            stdout, metrics = measure([binary, *args], env, None, inp)
        if version:
            check(
                not server.posts and stdout.strip() and len(stdout.splitlines()) == 1,
                repr(stdout),
            )
        elif read:
            check(len(server.posts) == 2, str([p for p, _ in server.posts]))
            first, second = (body for _, body in server.posts)
            key = "prompt" if name == "fx" else "messages"
            check(
                any(
                    m.get("role") == "user" and message_text(m) == args[-1]
                    for m in first.get(key, [])
                )
                and server.answer not in str(first),
                "bad prompt",
            )
            check_read_turn(
                second.get(key, []), args[-1], server.answer, fx=name == "fx"
            )
            check(stdout.strip() == server.answer, repr(stdout))
        else:
            check(len(server.posts) == 1, str([p for p, _ in server.posts]))
            path, body = server.posts[0]
            key = (
                "prompt" if name == "fx" else "input" if name == "codex" else "messages"
            )
            check(
                any(
                    m.get("role") == "user" and message_text(m) == PROMPT
                    for m in body.get(key, [])
                )
                and stdout.strip() == server.answer,
                f"{name} {path}: {stdout!r}",
            )
        return metrics, stdout.strip()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tk", type=Path, nargs="+")
    parser.add_argument(
        "--fx",
        action="store_true",
        help="compare TK builds with FX, including file reads",
    )
    args = parser.parse_args()
    if not args.fx and len(args.tk) != 1:
        parser.error("use --fx for multiple TK builds")
    clients = {
        p.name if args.fx else "tk": ("tk", str(p.resolve(strict=True)))
        for p in args.tk
    }
    if len(clients) != len(args.tk) or "fx" in clients:
        parser.error("give each TK build a distinct filename other than fx")
    for name in (["fx"] if args.fx else ["pi", "fx", "opencode", "codex"]):
        clients[name] = (name, shutil.which(name))
    signal.signal(signal.SIGALRM, timeout)
    with HTTPServer(("127.0.0.1", 0), Reply) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        for r in range(31 if args.fx else 16):
            names = list(clients)
            start = r % len(names)
            for name in names[start:] + names[:start]:
                server.case = "answer"
                version, label = sample(*clients[name], server, True)
                answer, _ = sample(*clients[name], server, False)
                row = dict(
                    round=r, cli=name, version=label, start=version, answer=answer
                )
                if args.fx:
                    server.case = "read"
                    row["read"], _ = sample(*clients[name], server, False)
                print(json.dumps(row), flush=True)


if __name__ == "__main__":
    main()
