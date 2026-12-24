"""Prepare the six pinned Pikachu Terminal-Bench tasks; grade offline in clean containers."""

import argparse
import fcntl
import json
from pathlib import Path
import subprocess as sp
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[2] / '.amp/in/luna/terminal'
V4 = '4070d6cef56a7d20cb5dc98d5e10ada88a6b9440'
V2 = '12b7565679ce5006230b820666353673a133db93'
PY312 = 'python:3.12-slim@sha256:2f17fc044b579bab302c2e8054d3a686e2cb9a83de48e70534b94cd8ebbe06a9'
PY313 = 'python:3.13-slim-bookworm@sha256:bb73517d48bd32016e15eade0c009b2724ec3a025a9975b5cd9b251d0dcadb33'
BASES = {'ontology-kg-querying': PY312, 'session-window-debug': PY312,
         'sound-change-cascade': PY312, 'wal-recovery-ordering': PY313,
         'cancel-async-tasks': PY313, 'constraints-scheduling': PY313}
OLD = {'cancel-async-tasks', 'constraints-scheduling'}
# Keep Desktop's selected socket, but don't use saved registry credentials.
SOCKET = sp.check_output(['docker', 'context', 'inspect', '--format', '{{.Endpoints.docker.Host}}'], text=True).strip()
DOCKER = ['docker', '--host', SOCKET, '--config', str(ROOT / 'docker')]
PIP = 'pip install --disable-pip-version-check --no-cache-dir '
RDF = 'rdflib==7.1.4 pyparsing==3.3.3'


def docker(*args):
    return sp.check_output([*DOCKER, *args], text=True).strip()


def checkout(task):
    repo, rev = ('terminal-bench-2-1', V2) if task in OLD else ('terminal-bench', V4)
    root = ROOT / repo
    path = root / 'tasks' / task
    git = ['git', '-c', 'credential.helper=', '-C', str(root)]
    root.mkdir(exist_ok=True)
    if not (root / '.git').exists():
        sp.run([*git, 'init', '-q'], check=True)
        sp.run([*git, 'remote', 'add', 'origin', f'https://github.com/harbor-framework/{repo}.git'], check=True)
    if sp.run([*git, 'cat-file', '-e', rev], stderr=sp.DEVNULL).returncode:
        sp.run([*git, 'fetch', '--depth=1', '--filter=blob:none', 'origin', rev], check=True)
    sp.run([*git, 'checkout', rev, '--', f'tasks/{task}'], check=True)
    return path


def build(tag, base, copies, command):
    if sp.run([*DOCKER, 'image', 'inspect', tag], stdout=sp.DEVNULL, stderr=sp.DEVNULL).returncode == 0:
        return
    cid = docker('create', '--platform=linux/arm64', '-w', '/app', '-e', 'LITELLM_LOCAL_MODEL_COST_MAP=True',
                 base, 'sh', '-ec', command)
    try:
        for source, dest in copies:
            docker('cp', str(source), f'{cid}:{dest}')
        sp.run([*DOCKER, 'start', '-a', cid], stdout=sys.stderr, check=True)
        if docker('inspect', '-f', '{{.State.ExitCode}}', cid) != '0':
            raise RuntimeError(f'failed to prepare {tag}')
        docker('commit', '--change', 'CMD ["bash"]', cid, tag)
    finally:
        docker('rm', '-f', cid)


def prepare(task, image, verifier):
    with (ROOT / 'checkout.lock').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        path = checkout(task)
    env = path / 'environment'
    base = BASES[task]
    tools = 'luna-terminal:tools-' + ('312' if base == PY312 else '313') + '-v2'
    build(tools, base, [], 'apt-get update && apt-get install -y --no-install-recommends git ripgrep tmux procps '
          '&& rm -rf /var/lib/apt/lists/* && timeout 5 bash -c "git --version && ps -p 1"')
    copies, command = [], ':'
    if task == 'ontology-kg-querying':
        copies = [(env / q, '/app/' + q) for q in ('2024-q1', '2024-q2')]
        command = PIP + RDF
    elif task == 'session-window-debug':
        copies = [(env / 'app', '/app/app')]
        command = PIP + 'uv==0.9.5'
    elif task == 'sound-change-cascade':
        copies = [(env / name, '/app/' + name) for name in ('engine', 'data')]
    elif task == 'wal-recovery-ordering':
        copies = [(str(env / 'app') + '/.', '/app')]
    elif task == 'constraints-scheduling':
        copies = [(str(env / 'inputs') + '/.', '/app')]
    build(image, tools, copies, command)

    if task in OLD:
        command = PIP + 'pytest==8.4.1 pytest-json-ctrf==0.3.5'
    else:
        command = (PIP + 'uv==0.9.5; cd /tests; UV_PROJECT_ENVIRONMENT=/usr/local '
                   'uv sync --no-cache --frozen --inexact --default-index https://pypi.org/simple; '
                   'python -c "import rewardkit"')
    build(verifier, base, [(path / 'tests', '/tests')], command)
    if task == 'ontology-kg-querying':
        # The isolated pip --target install cannot reuse globally installed rdflib.
        lock = tomllib.loads((env / 'uv.lock').read_text())
        checksums = '\n'.join(f"{w['hash'].removeprefix('sha256:')}  /wheels/{Path(w['url']).name}"
                              for pkg in lock['package'] for w in pkg.get('wheels', []))
        build(verifier + '-offline', verifier, [],
              f'pip download --disable-pip-version-check --no-cache-dir --only-binary=:all: -d /wheels {RDF}; '
              f"echo '{checksums}' >/wheels.sha256; sha256sum -c /wheels.sha256; "
              '''sed -i 's|"--target", str(AGENT_DEPS)|"--no-index", "--find-links", "/wheels", &|' /tests/test_outputs.py;
              grep -q -- '--no-index' /tests/test_outputs.py''')
    prompt = (path / 'instruction.md').read_text().strip()
    return dict(image=image, cwd='/app', prompt=prompt)


def grade(task, container, verifier):
    repo = 'terminal-bench-2-1' if task in OLD else 'terminal-bench'
    meta = tomllib.loads((ROOT / repo / 'tasks' / task / 'task.toml').read_text())
    if task == 'ontology-kg-querying':
        verifier += '-offline'
    cid = docker('run', '--pull=never', '-d', '--network', 'none', '--cpus=1.25',
                 '--memory=4g', '--memory-swap=4g', verifier, 'sleep', 'infinity')
    try:
        # Never unpack the candidate on the host or expose verifier files to the agent.
        with sp.Popen([*DOCKER, 'cp', f'{container}:/app/.', '-'], stdout=sp.PIPE) as src:
            sp.run([*DOCKER, 'cp', '-', f'{cid}:/app'], stdin=src.stdout, check=True)
        if src.returncode:
            raise RuntimeError('could not transfer submission')
        # RewardKit requires root-owned private paths, even with a group-writable umask.
        command = 'mkdir -p /logs/verifier; chmod 755 /logs; chown -R root:root /tests; '
        if task == 'ontology-kg-querying':
            command += 'sha256sum -c /wheels.sha256 || exit 2; '
        if task == 'wal-recovery-ordering':
            # The parent treats socket existence as readiness. Publish only after
            # listen(), otherwise a valid submission can get ECONNREFUSED at startup.
            command += '''sed -i '
                /^listener.bind(/c listener.bind(str(monitor / "pending"))
                /^listener.listen(/a (monitor / "pending").rename(os.environ["WAL_RPC_SOCKET"])
            ' /tests/_worker.py; '''
        if task in OLD:
            # Replace test.sh's online apt/uvx bootstrap with preinstalled pytest.
            if task == 'cancel-async-tasks':
                command += 'cp --remove-destination /tests/test.py /app/test.py; '
            command += 'exec python -I -m pytest --ctrf /logs/verifier/ctrf.json /tests/test_outputs.py -rA'
        else:
            command += 'exec bash /tests/test.sh'
        run = sp.run([*DOCKER, 'exec', cid, 'bash', '-ec', command], stdout=sys.stderr,
                     timeout=meta['verifier']['timeout_sec'])
        if run.returncode not in (0, 1):
            run.check_returncode()
        if task in OLD:
            docker('exec', cid, 'test', '-s', '/logs/verifier/ctrf.json')
            return dict(passed=run.returncode == 0)
        reward = docker('exec', cid, 'cat', '/logs/verifier/reward.txt')
        if reward not in ('0', '1') or (run.returncode and (reward != '0' or task != 'ontology-kg-querying')):
            raise RuntimeError('inconsistent verifier result')
        return dict(passed=reward == '1')
    finally:
        docker('rm', '-f', cid)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=['prepare', 'grade'])
    parser.add_argument('task', choices=BASES)
    parser.add_argument('container', nargs='?')
    args = parser.parse_args()
    if (args.action == 'grade') != bool(args.container):
        parser.error('only grade requires a container')
    image = f'luna-terminal:{args.task}-v2'
    verifier = f'luna-terminal:{args.task}-verifier-v1'
    if args.action == 'prepare':
        ROOT.mkdir(parents=True, exist_ok=True)
        with (ROOT / ('v2-' + ('312' if BASES[args.task] == PY312 else '313') + '.lock')).open('a') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            print(json.dumps(prepare(args.task, image, verifier)))
    else:
        print(json.dumps(grade(args.task, args.container, verifier)))
