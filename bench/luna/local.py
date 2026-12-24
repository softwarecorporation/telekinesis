#!/usr/bin/env python3
"""Offline Docker adapter for the 16 pinned Pikachu local tasks (stdlib only)."""

import argparse
import fcntl
import hashlib
import io
import json
import os
from pathlib import Path
import secrets
import shlex
import subprocess
import sys
import tarfile
import tempfile


ROOT = Path(__file__).resolve().parents[2]
CACHE = ROOT / ".amp/in/luna/local"
SOURCE = CACHE / "upstream"
REVISION = "4cc377dda40fdeae0a2eab71c732ecef7777f8ba"
URL = "https://github.com/govijr/Pikachu.git"
SUITE = "benchmarks/glm-5.3-flash"
STARTER = (
    "config_fix", "csv2json", "dedupe_emails", "fizzbuzz", "logparse",
    "median_fix", "rename_refactor", "wordfreq",
)
HARD = (
    "diffu", "expr_eval", "formula", "lru_ttl", "mdtable", "rate_fix",
    "refactor_statsapp", "todo_feature",
)
TASKS = {**dict.fromkeys(STARTER, "tasks"), **dict.fromkeys(HARD, "tasks-hard")}


class InfrastructureError(Exception):
    pass


def run(args, *, data=None, timeout=120, check=True):
    """Never let subprocess output contaminate the one-line JSON protocol."""
    try:
        result = subprocess.run(
            [str(arg) for arg in args], input=data, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, timeout=timeout, check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise InfrastructureError(f"{args[0]}: {exc}") from exc
    if check and result.returncode:
        raise InfrastructureError(
            f"{shlex.join(map(str, args))}: exit {result.returncode}\n"
            + result.stdout.decode(errors="replace")
            + result.stderr.decode(errors="replace")
        )
    return result


def ensure_cache():
    # This is shared Git metadata, so append only the specific required rule.
    exclude = Path(run(["git", "-C", ROOT, "rev-parse", "--git-path", "info/exclude"])
                   .stdout.decode().strip())
    if not exclude.is_absolute():
        exclude = ROOT / exclude
    existing = exclude.read_text() if exclude.exists() else ""
    if "/.amp/in/" not in existing.splitlines():
        exclude.parent.mkdir(parents=True, exist_ok=True)
        with exclude.open("a") as handle:
            handle.write("\n/.amp/in/\n")
    CACHE.mkdir(parents=True, exist_ok=True)


def source_files(task):
    """Read trusted commit objects, never editable source working-tree files."""
    with (CACHE / "source.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        if not (SOURCE / ".git").exists():
            run(["git", "clone", "--depth", "1", "--filter=blob:none", "--no-tags",
                 "--sparse", URL, SOURCE], timeout=300)
            run(["git", "-C", SOURCE, "sparse-checkout", "set", SUITE], timeout=300)
        if run(["git", "-C", SOURCE, "cat-file", "-e", f"{REVISION}^{{commit}}"],
               check=False).returncode:
            run(["git", "-C", SOURCE, "fetch", "--depth", "1", "origin", REVISION],
                timeout=300)
        prefix = f"{SUITE}/{TASKS[task]}/{task}/"
        archive = run(["git", "-C", SOURCE, "archive", REVISION, prefix], timeout=300)
    files = {}
    with tarfile.open(fileobj=io.BytesIO(archive.stdout)) as tar:
        for member in tar:
            if member.isfile() and member.name.startswith(prefix):
                relative = member.name[len(prefix):]
                if relative:
                    files[relative] = tar.extractfile(member).read()
    if "README.md" not in files or "verify.sh" not in files:
        raise InfrastructureError(f"incomplete upstream task: {task}")
    return files


def inspect(kind, target):
    return json.loads(run(["docker", kind, "inspect", target]).stdout)[0]


def base_image():
    requested = os.environ.get("TK_LUNA_BASE_IMAGE", "tk-luna-base")
    result = run(["docker", "image", "inspect", requested], check=False)
    if result.returncode:
        if "TK_LUNA_BASE_IMAGE" in os.environ:
            raise InfrastructureError(f"base image unavailable: {requested}")
        print("tk-luna-base unavailable; using early-control fallback node:22", file=sys.stderr)
        requested = "node:22"
        result = run(["docker", "image", "inspect", requested])
    return requested, json.loads(result.stdout)[0]["Id"]


def prepare(task):
    files = source_files(task)
    base_name, base_id = base_image()
    # BuildKit treats FROM sha256:... as a registry name, not a local image ID.
    pinned_base = f"tk-luna-base-pin:{base_id.split(':', 1)[1]}"
    run(["docker", "image", "tag", base_id, pinned_base])
    fixtures = {name: body for name, body in files.items() if name != "verify.sh"}
    # Include adapter version and base content ID: a new base cannot reuse an old tag.
    digest = hashlib.sha256(b"tk-luna-local-v1\0" + base_id.encode())
    for name, body in sorted(fixtures.items()):
        digest.update(name.encode() + b"\0" + body + b"\0")
    tag = f"tk-luna-local-{task}:{digest.hexdigest()[:20]}"
    cwd = f"/workspace/{task}"
    if run(["docker", "image", "inspect", tag], check=False).returncode:
        with tempfile.TemporaryDirectory(prefix="build-", dir=CACHE) as directory:
            context = Path(directory)
            for name, body in fixtures.items():
                target = context / "task" / name
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(body)
            # Only fixtures enter the build context; neither verifier nor host repo do.
            (context / "Dockerfile").write_text(
                f"FROM {pinned_base}\nUSER root\n"
                "RUN python3 --version && git --version && bash --version >/dev/null\n"
                f'LABEL tk.luna.task="{task}" tk.luna.revision="{REVISION}"\n'
                f"COPY task/ {cwd}/\nWORKDIR {cwd}\n"
                'ENTRYPOINT []\nCMD ["sleep", "infinity"]\n'
            )
            result = run(["docker", "build", "--network=none", "--pull=false",
                          "--tag", tag, context], timeout=300)
            print(result.stdout.decode(errors="replace"), end="", file=sys.stderr)
            print(result.stderr.decode(errors="replace"), end="", file=sys.stderr)
    (CACHE / f"{task}.json").write_text(json.dumps({
        "task": task, "revision": REVISION, "base": base_name,
        "base_id": base_id, "image": tag, "cwd": cwd,
    }, indent=2) + "\n")
    return {"image": tag, "cwd": cwd, "prompt": files["README.md"].decode()}


def grade(task, container):
    state = inspect("container", container)
    if not state["State"]["Running"]:
        raise InfrastructureError("grading requires a running container")
    if state["HostConfig"]["NetworkMode"] != "none":
        raise InfrastructureError("grading requires a --network none container")
    labels = inspect("image", state["Image"])["Config"].get("Labels") or {}
    if labels.get("tk.luna.task") != task or labels.get("tk.luna.revision") != REVISION:
        raise InfrastructureError("container does not use this task's prepared image")
    # Probe dependencies separately: a missing interpreter is infrastructure, not a loss.
    run(["docker", "exec", container, "bash", "-c",
         "python3 --version >/dev/null && command -v timeout >/dev/null"])
    files = source_files(task)
    verifier_dir = f"/tmp/tk-luna-grade-{secrets.token_hex(16)}"
    marker = f"TK_LUNA_EXIT_{secrets.token_hex(16)}="
    run(["docker", "exec", container, "mkdir", "-m", "700", verifier_dir])
    try:
        with tempfile.TemporaryDirectory(prefix="grade-", dir=CACHE) as directory:
            trusted = Path(directory)
            (trusted / "verify.sh").write_bytes(files["verify.sh"])
            # This verifier resolves its reset fixture relative to its own filename.
            if task == "todo_feature":
                (trusted / "todo-old.json").write_bytes(files["todo-old.json"])
            run(["docker", "cp", f"{trusted}/.", f"{container}:{verifier_dir}/"])
        wrapper = (
            f"timeout --kill-after=5s 120s /bin/bash {shlex.quote(verifier_dir + '/verify.sh')}; "
            f"rc=$?; printf '\\n{marker}%s\\n' \"$rc\""
        )
        result = run(["docker", "exec", "--workdir", f"/workspace/{task}",
                      container, "/bin/bash", "-c", wrapper], timeout=180)
        output = result.stdout.decode(errors="replace")
        print(output, end="", file=sys.stderr)
        print(result.stderr.decode(errors="replace"), end="", file=sys.stderr)
        lines = output.splitlines()
        if not lines or not lines[-1].startswith(marker):
            raise InfrastructureError("verifier did not produce an exit status")
        status = int(lines[-1][len(marker):])
        return {"passed": status == 0}
    finally:
        # Grading can modify task data (notably todo.json); do not reuse this container.
        cleanup = run(["docker", "exec", container, "rm", "-rf", verifier_dir], check=False)
        if cleanup.returncode:
            print("warning: could not remove injected verifier; discard container", file=sys.stderr)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("prepare", "grade"))
    parser.add_argument("task", choices=sorted(TASKS))
    parser.add_argument("container", nargs="?")
    args = parser.parse_args()
    if (args.action == "grade") != bool(args.container):
        parser.error("grade requires CONTAINER; prepare does not take one")
    try:
        ensure_cache()
        result = prepare(args.task) if args.action == "prepare" else grade(args.task, args.container)
    except (InfrastructureError, ValueError, KeyError, OSError) as exc:
        print(f"infrastructure error: {exc}", file=sys.stderr)
        return 2
    print(json.dumps(result))
    return 0


if __name__ == "__main__":
    sys.exit(main())
