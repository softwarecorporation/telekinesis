"""Time the v0.6.30 pilot on five matched HumanEval tasks (macOS)."""

import argparse
import gzip
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import tempfile
import threading
import time

import pilot
from compare import PROMPT, Reply, check, setup
from grade import Grader


class Trial(pilot.Pilot):
    @property
    def answer(self):
        if self.row["cli"] == "crush":
            messages = self.posts[-1][1]["messages"]
            if messages[0]["content"].startswith("You will generate a short title"):
                self.posts.pop()
                self.row["local_titles"] = self.row.get("local_titles", 0) + 1
                return "Benchmark"
            messages[-1]["content"] = messages[-1]["content"].lstrip("\n")
        elif self.row["cli"] == "pikachu":
            # The system prompt assigns a fresh delimiter to each session.
            system = self.posts[-1][1]["messages"][0]
            if system["role"] == "system":
                system["content"] = re.sub(
                    r"(</?pikachu-(?:note|instructions|tools) )[0-9a-f]{32}>",
                    r"\1pilot>",
                    system["content"],
                )
        start = time.perf_counter()
        result = super().answer
        self.row["adapter_ms"] = round((time.perf_counter() - start) * 1000, 2)
        return result


def crush(home, base):
    model = dict(
        id="gpt-5", name="gpt-5", context_window=64000, default_max_tokens=2048
    )
    provider = dict(
        type="openai-compat", base_url=base + "/v1", api_key="fixture", models=[model]
    )
    options = dict(disable_provider_auto_update=True, disable_metrics=True)
    config = home / "CONFIG/crush"
    config.mkdir(parents=True)
    (config / "crush.json").write_text(
        json.dumps(dict(providers=dict(mock=provider), options=options))
    )
    return [
        "run",
        "--quiet",
        "--normal",
        "--model",
        "mock/gpt-5",
        "--small-model",
        "mock/gpt-5",
        PROMPT,
    ]


def measure(cmd, work, env, stdin, row, live):
    with tempfile.TemporaryFile() as inp, tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
        inp.write(stdin.encode())
        inp.seek(0)
        start = time.perf_counter()
        with subprocess.Popen(
            cmd,
            cwd=work,
            env=env,
            stdin=inp,
            stdout=out,
            stderr=err,
            start_new_session=True,
        ) as proc:

            def stop():
                row["error"] = "timeout"
                os.killpg(proc.pid, signal.SIGKILL)

            timer = threading.Timer(110 if live else 30, stop)
            timer.start()
            _, status, usage = os.wait4(proc.pid, 0)
            elapsed = time.perf_counter() - start
            timer.cancel()
            proc.returncode = os.waitstatus_to_exitcode(status)
        row.update(
            exit=proc.returncode,
            wall_ms=round(elapsed * 1000, 2),
            cpu_ms=round((usage.ru_utime + usage.ru_stime) * 1000, 2),
            rss_mib=round(usage.ru_maxrss / 2**20, 2),
        )
        out.seek(0)
        row["stdout"] = out.read().decode(errors="replace")
        if proc.returncode:
            row.setdefault("error", "client failed")
            if not live:
                err.seek(0)
                print(err.read(700))


def sample(name, binary, task, template, live):
    row = dict(
        cli=name,
        task_id=task["task_id"],
        model=pilot.MODEL,
        attempted=False,
        passed=False,
    )
    prompt = PROMPT if template is None else pilot.PREFIX + task["prompt"].rstrip()
    node = Path(shutil.which("node"))
    with tempfile.TemporaryDirectory() as tmp, Trial(("127.0.0.1", 0), Reply) as server:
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
        base = f"http://127.0.0.1:{port}"
        if name == "crush":
            args = crush(home, base)
        elif name in ("pikachu", "omp"):
            provider = dict(
                api="openai-completions",
                baseUrl=base + "/v1",
                models=[dict(id="gpt-5", contextWindow=64000, maxTokens=2048)],
            )
            if name == "pikachu":
                env["PIKACHU_UPDATE_CHECK"] = "off"
                provider["requiresKey"] = False
                config = home / ".pikachu/models.json"
                args = ["--no-save", "--no-undo", "-p", "mock", "-m", "gpt-5", PROMPT]
            else:
                provider["apiKey"] = "fixture"
                config = home / ".omp/agent/models.yml"
                args = [
                    "-p",
                    "--no-session",
                    "--no-title",
                    "--model",
                    "mock/gpt-5",
                    PROMPT,
                ]
            config.parent.mkdir(parents=True)
            config.write_text(json.dumps(dict(providers=dict(mock=provider))))
        else:
            args = setup(name, home, base, env)
        if name != "opencode":
            args[args.index(PROMPT)] = prompt
        remote = "*" if name == "opencode" else port
        profile = f"""(version 1)(allow default)
            (deny network*)(allow network-outbound (remote ip "localhost:{remote}"))
            (allow network-inbound network-bind (local ip "localhost:*"))
            (deny file-write*)(allow file-write* (subpath "{root}") (literal "/dev/null"))
            (deny file-read-data (subpath "/Users"))
            (allow file-read-data (literal "{binary.resolve()}") (literal "{node.resolve()}")
                (subpath "{node.parent.parent}/lib/node_modules"))"""
        # The npm launcher uses /usr/bin/env bun; standalone OMP does not.
        if name == "omp" and (bun := shutil.which("bun")):
            env["PATH"] = f"{Path(bun).absolute().parent}:{env['PATH']}"
            runtime = json.dumps(str(Path(bun).resolve()), ensure_ascii=False)
            profile += f"(allow file-read-data (literal {runtime}))"
        server.posts = []
        server.root, server.row = root, row
        # OMP prefixes the user text with a reminder containing the /var alias.
        if name == "omp":
            server.root = str(root).removeprefix("/private")
        server.expected = template and [
            dict(m, content=m["content"].replace(PROMPT, prompt)) for m in template
        ]
        server.live, server.control = live, task["canonical_solution"]
        thread = threading.Thread(target=server.serve_forever, args=(0.05,))
        thread.start()
        try:
            measure(
                ["/usr/bin/sandbox-exec", "-p", profile, binary, *args],
                work,
                env,
                prompt if name == "opencode" else "",
                row,
                live,
            )
        finally:
            server.shutdown()
            thread.join()
        row["posts"] = len(server.posts)
        if len(server.posts) != 1:
            row.setdefault("error", "request count")
    return row


def score(grader, task, row):
    pilot.score(grader, task, row)
    # Keep the pilot's stdout grade. Separately test Pikachu's answer without
    # its mandatory turn_summary line (the local fixture sends no usage).
    if row["cli"] == "pikachu" and "completion" in row:
        footer = (
            r"\n  (?:\d+\.\d|[1-9]\d*m [0-5]\d)s · 1 request · "
            r"in 0 \(cache read 0, write 0\) · out 0\n\Z"
        )
        match = re.search(footer, row["stdout"])
        if match:
            answer = dict(stdout=row["stdout"][: match.start()])
            pilot.score(grader, task, answer)
            row.update(
                no_footer_passed=answer["passed"], no_footer_error=answer["error"]
            )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("scratch", type=Path)
    parser.add_argument(
        "clients", nargs="+", choices=(*pilot.CLIENTS, "crush", "pikachu", "omp")
    )
    parser.add_argument("--tk", type=Path)
    parser.add_argument("--live", type=Path, metavar="OUTPUT")
    args = parser.parse_args()
    if args.live:
        check(os.getenv("ZAI_CODING_PLAN_KEY"), "missing plan key")
        os.environ["ZAI_API_KEY"] = os.environ["ZAI_CODING_PLAN_KEY"]
    raw = (args.scratch / "HumanEval.jsonl.gz").read_bytes()
    check(
        hashlib.sha256(raw).hexdigest()
        == "b796127e635a67f93fb35c04f4cb03cf06f38c8072ee7cee8833d7bee06979ef",
        "dataset",
    )
    tasks = list(map(json.loads, gzip.decompress(raw).splitlines()))[:100:20]
    grader = Grader(args.scratch / "wasi")
    check(
        grader.grade(tasks[0], "    return False\n") == "assertion", "negative control"
    )
    clients = args.clients
    binaries = {
        name: args.tk.resolve() if name == "tk" else Path(shutil.which(name))
        for name in clients
    }
    templates = {}
    for name, binary in binaries.items():
        path = args.scratch / f"{name}.json"
        template = json.loads(path.read_text()) if args.live else None
        row = sample(name, binary, tasks[0], template, False)
        score(grader, tasks[0], row)
        print(name, "control", row.get("error"), row["posts"], flush=True)
        check(
            row.get("adjusted_passed") or row.get("no_footer_passed"), "control failed"
        )
        messages = template or row["messages"]
        check(
            sum(m["content"].count(PROMPT) for m in messages) == 1
            and any(
                m["role"] == "user" and m["content"].endswith(PROMPT) for m in messages
            ),
            "prompt",
        )
        if not args.live:
            path.write_text(json.dumps(row["messages"], indent=2))
        templates[name] = template
    if not args.live:
        return
    with args.live.open("x") as output:
        for i, task in enumerate(tasks):
            j = i % len(clients)
            for name in clients[j:] + clients[:j]:
                row = sample(name, binaries[name], task, templates[name], True)
                score(grader, task, row)
                for key in ("messages", "stdout", "completion", "usage"):
                    row.pop(key, None)
                print(json.dumps(row), file=output, flush=True)
                print(
                    name, row["task_id"], row.get("error"), row["wall_ms"], flush=True
                )


if __name__ == "__main__":
    main()
