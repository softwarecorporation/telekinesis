"""Offline DeepSWE v1.1 adapter. Only changes committed in /app count, as upstream."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess as sp
import sys
import tarfile
import tempfile
import tomllib


ROOT = Path(__file__).resolve().parents[2]
CACHE = ROOT / '.amp/in/luna/deep'
REV = '0b9fabbb63b9104d678fe965e1632f2dd9eaa2ea'
HUB = '62314e1806886cf53a2277c5b976911b95e71eef'
PAIR = ['cattrs-partial-structuring-recovery', 'tomlkit-toml-table-converters']
PYTHON = 'python:3.12-slim-bookworm@sha256:632b142d1919e68b62ff253ce73cec78dc0ea7ae7809f096f50e36311ac3d0b2'


def download(name, url):
    path = CACHE / name
    if not path.exists():
        with tempfile.TemporaryDirectory(dir=CACHE) as tmp:
            part = Path(tmp) / name
            sp.run(['curl', '-qfsSL', '--retry', '3', url, '-o', part], check=True)
            part.replace(path)
    return path


def tasks():
    hub = download('hub.json', f'https://huggingface.co/spaces/harness-hub/harness-leaderboard/raw/{HUB}/hlb/data/benchmarks.json')
    pool = json.loads(hub.read_text())['benchmarks']['deep-swe']
    if pool['commit'] != REV:
        raise ValueError('wrong DeepSWE revision')
    # Exclude security tooling and executable session replay before sampling.
    eligible = [t for t in pool['subsets']['full'] if pool['task_strata'][t] == 'python'
                and t not in PAIR and not t.startswith(('bandit-', 'pwntools-', 'ipython-'))]
    return PAIR + sorted(eligible, key=lambda t: hashlib.sha256(('luna:' + t).encode()).digest())[:10]


def materialize(task):
    archive = download('pool.tgz', f'https://codeload.github.com/datacurve-ai/deep-swe/tar.gz/{REV}')
    path = CACHE / 'tasks' / task
    if not path.exists():
        with tempfile.TemporaryDirectory(dir=CACHE) as tmp, tarfile.open(archive) as tf:
            prefix = f'deep-swe-{REV}/tasks/{task}/'
            tf.extractall(tmp, members=(m for m in tf if m.name.startswith(prefix)), filter='data')
            path.parent.mkdir(exist_ok=True)
            try:
                (Path(tmp) / prefix).rename(path)
            except OSError:
                if not path.exists():
                    raise
    return path


def docker(*args, **kwargs):
    return sp.run(['docker', *args], check=True, stdout=sp.PIPE, **kwargs).stdout


def recipe(path, meta):
    upstream = (path / 'environment/Dockerfile').read_text()
    install = upstream.split('git submodule update --init --recursive || true)', 1)[1].split('# v1.1')[0].strip()
    if path.name == PAIR[1]:
        install = '''RUN git submodule update --init --depth 1 tests/toml-test
RUN pip install -e . 'pytest>=7.2,<8' 'pytest-cov>=4,<5' PyYAML'''
    elif path.name in ('sqlfmt-create-table-ddl-formatting', 'sqlite-utils-safe-import-checkpoints'):
        # Newer pytest shortens long parameter IDs, breaking the frozen JUnit node lists.
        install += '\nRUN pip install pytest==9.0.2'
    return f'''FROM {PYTHON}
RUN apt-get update && apt-get install -y --no-install-recommends git ripgrep && rm -rf /var/lib/apt/lists/*
WORKDIR /app
ENV PIP_NO_CACHE_DIR=1 PIP_DISABLE_PIP_VERSION_CHECK=1
RUN git init -b main && git config user.name Agent && git config user.email agent@example.invalid && git config core.hooksPath /dev/null
RUN git fetch --no-tags --depth=1 {meta['repository_url']} {meta['base_commit_hash']} && git reset --hard FETCH_HEAD
{install}
RUN apt-get update && apt-get install -y --no-install-recommends procps && rm -rf /var/lib/apt/lists/*
RUN git diff --exit-code HEAD && bash -c 'timeout 5 ps -p 1 -o pid,comm'
CMD ["/bin/bash"]
'''.encode()


def prepare(path, tag, source):
    if sp.run(['docker', 'image', 'inspect', tag], capture_output=True).returncode:
        # Use an empty Docker config for anonymous public builds. No host context.
        host = docker('context', 'inspect', '--format', '{{.Endpoints.docker.Host}}').decode().strip()
        plugins = docker('info', '--format', '{{json .ClientInfo.Plugins}}')
        with tempfile.TemporaryDirectory(dir=CACHE) as tmp:
            for plugin in json.loads(plugins):
                if plugin['Name'] == 'buildx':
                    (Path(tmp) / 'cli-plugins').mkdir()
                    (Path(tmp) / 'cli-plugins/docker-buildx').symlink_to(plugin['Path'])
            sp.run(['docker', 'build', '--platform=linux/arm64', '-t', tag, '-'], input=source, check=True,
                   stdout=sys.stderr, env={'DOCKER_CONFIG': tmp, 'DOCKER_HOST': host, 'PATH': os.environ['PATH']}, timeout=1800)
    return {'image': tag, 'cwd': '/app', 'prompt': (path / 'instruction.md').read_text()}


def grade(path, tag, base, agent):
    image = docker('image', 'inspect', '-f', '{{.Id}}', tag).strip()
    if docker('container', 'inspect', '-f', '{{.Image}} {{.HostConfig.NetworkMode}}', agent).strip() != image + b' none':
        raise ValueError('expected a network-isolated agent from the prepared image')
    patch = docker('exec', '-w', '/app', agent, 'git', 'diff', '--binary', base, 'HEAD', timeout=300)
    # Keep temporary SQLite test journals off Docker Desktop's slow overlay fsync path.
    scratch = ['--tmpfs=/tmp:size=1g'] if path.name == 'sqlite-utils-safe-import-checkpoints' else []
    verifier = docker('run', '-d', '--network=none', '--cpus=2', '--memory=8g', '--pull=never',
                      *scratch, image.decode(), 'sleep', 'infinity').decode().strip()
    try:
        docker('cp', str(path / 'tests'), f'{verifier}:/tests')
        docker('exec', '-i', verifier, 'bash', '-ec', 'mkdir -p /logs/artifacts; cat >/logs/artifacts/model.patch', input=patch)
        result = sp.run(['docker', 'exec', verifier, 'bash', '/tests/test.sh'],
                        stdout=sp.PIPE, stderr=sp.STDOUT, timeout=1800)
        if result.returncode:
            print(result.stdout[-1800:].decode(errors='replace'), file=sys.stderr)
        result.check_returncode()
        score = json.loads(docker('exec', verifier, 'cat', '/logs/verifier/reward.json'))
        if score['reward'] not in (0, 1):
            raise ValueError('unexpected verifier reward')
        hashes = {f.name: hashlib.sha256(f.read_bytes()).hexdigest()
                  for f in sorted((path / 'tests').iterdir()) if f.is_file()}
        print(json.dumps({'task': path.name, 'image_id': image.decode(), 'verifier_sha256': hashes,
                          'patch_sha256': hashlib.sha256(patch).hexdigest(), **score}), file=sys.stderr)
        return {'passed': score['reward'] == 1}
    finally:
        docker('rm', '-f', verifier)


def main():
    exclude = sp.check_output(['git', '-C', ROOT, 'rev-parse', '--path-format=absolute', '--git-path', 'info/exclude'], text=True).strip()
    if '/.amp/in/' not in Path(exclude).read_text().splitlines():
        raise RuntimeError('add /.amp/in/ to the repository-local info/exclude first')
    CACHE.mkdir(parents=True, exist_ok=True)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=['list', 'prepare', 'grade'])
    parser.add_argument('task', nargs='?')
    parser.add_argument('container', nargs='?')
    args = parser.parse_args()
    ids = tasks()
    if args.action == 'list':
        return ids
    if args.task not in ids or bool(args.container) != (args.action == 'grade'):
        parser.error('use prepare TASK or grade TASK CONTAINER; list shows accepted tasks')
    path = materialize(args.task)
    meta = tomllib.loads((path / 'task.toml').read_text())['metadata']
    source = recipe(path, meta)
    tag = f'luna-deep:{args.task}-{hashlib.sha256(source).hexdigest()[:12]}'
    if args.action == 'prepare':
        return prepare(path, tag, source)
    return grade(path, tag, meta['base_commit_hash'], args.container)


if __name__ == '__main__':
    print(json.dumps(main()))
