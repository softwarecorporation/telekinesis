"""Run one matched DeepSWE quartet. Default to an offline, unscored transport check."""

import argparse
from hashlib import file_digest, sha256
import json
import os
from pathlib import Path
import subprocess as sp
import tomllib

from repo_calibration import Calibration
from repo_preflight import MODEL, PLAN_MODELS, SHELL, trial
from official_grade import grade


def digest(path):
    with path.open('rb') as stream:
        return file_digest(stream, 'sha256').hexdigest()


class Probe:
    prompt = 'Create a new file called .probe containing the word ready.\nCommit the file.'
    finished = False
    answer = 'Done.'

    def __init__(self):
        self.usage = []

    def next_command(self, client, body):
        self.usage.append([1, 1])
        if len(self.usage) == 1:
            return 'echo ready > .probe && git add -f .probe && git commit -qm probe'
        self.finished = True
        return None


class Repository:
    def __init__(self, task, lib, folder):
        self.folder = folder
        self.task = task
        config = tomllib.loads((task / 'task.toml').read_text())
        env = config['environment']
        tag = env['docker_image']
        if (not tag.startswith('public.ecr.aws/') or config['metadata']['task_id'] != task.name
                or config['verifier']['environment_mode'] != 'separate'
                or any(config[r]['network_mode'] != 'no-network' for r in ('agent', 'verifier'))):
            raise ValueError('expected isolated DeepSWE task')
        self.base = config['metadata']['base_commit_hash']
        self.image = sp.check_output(['docker', 'image', 'inspect', '-f', '{{.Id}}', tag],
                                     text=True, timeout=10).strip()
        self.options = ['--platform=linux/amd64', '--pids-limit=512', f"--cpus={env['cpus']}",
                        f"--memory={env['memory_mb']}m", f"--memory-swap={env['memory_mb']}m"]
        self.arm_runtime = any(lib.iterdir())
        if self.arm_runtime:
            self.options.extend(['--mount', f'type=bind,src={lib},dst=/lib/aarch64-linux-gnu,readonly'])
        self.options.append(self.image)

    def prepare(self, execute):
        if self.arm_runtime:
            sp.run([*execute, 'ln', '-s', '/lib/aarch64-linux-gnu/ld-linux-aarch64.so.1',
                    '/lib/ld-linux-aarch64.so.1'], check=True, timeout=10)
        head = sp.check_output([*execute, 'git', 'rev-parse', 'HEAD'], text=True, timeout=10).strip()
        if head != self.base or sp.check_output([*execute, 'git', 'status', '--porcelain'], timeout=30):
            raise ValueError('unexpected repository base or dirty starting tree')
        main = sp.check_output([*execute, 'git', 'branch', '--list', '--format=%(objectname)', 'main'],
                               text=True, timeout=10).strip()
        if not main:
            sp.run([*execute, 'git', 'branch', 'main', self.base], check=True, timeout=10)
        elif main != self.base:
            raise ValueError('main differs from the pinned repository base')

    def capture(self, execute, status):
        patch = self.folder / 'model.patch'
        with patch.open('xb') as out:
            # Never race a command still executing at the request or time limit.
            if status == 'completed':
                sp.run([*execute, 'git', 'diff', '--binary', self.base, 'HEAD'], stdout=out,
                       check=True, timeout=30)
        return dict(task=self.task.name, base=self.base, image=self.image.removeprefix('sha256:'),
                    prompt=digest(self.task / 'instruction.md'), patch_sha256=digest(patch))


def quartet(task, clients, lib, runs, manifest, phase='both', model=MODEL):
    if manifest is None and phase != 'both':
        raise ValueError('split phases require the frozen manifest')
    key = None
    offset = 0
    if manifest is not None:
        from holdout import MANIFEST_SHA
        data = manifest.read_bytes()
        if sha256(data).hexdigest() != MANIFEST_SHA:
            raise ValueError('expected the frozen manifest')
        entries = [entry for panel in json.loads(data)['panels'] for entry in panel]
        matches = [(i, e) for i, e in enumerate(entries) if e['task'] == task.name]
        if len(matches) != 1:
            raise ValueError('task outside frozen panels')
        (offset, entry), = matches
        if any(digest(task / name) != sha for name, sha in entry['hashes'].items()):
            raise ValueError('changed task inputs')
        if phase != 'grade':
            key = os.environ['ZAI_CODING_PLAN_KEY']
            if not key:
                raise ValueError('missing Coding Plan key')
    protocol = sha256()
    for name in ('repo_generation.py', 'repo_preflight.py', 'repo_calibration.py', 'clients.py',
                 'bridge.py', 'meter.py'):
        protocol.update(Path(__file__).with_name(name).read_bytes())
    for path in sorted(lib.iterdir()):
        if path.is_symlink() or not path.is_file():
            raise ValueError('expected regular runtime libraries')
        protocol.update(path.name.encode() + digest(path).encode())
    protocol.update(digest(clients / 'codex-code-mode-host').encode())
    scripted = manifest is None
    order = list(SHELL)
    binaries = {client: digest(clients / client) for client in order}
    if len(set(binaries.values())) != len(order):
        raise ValueError('expected four distinct clients')

    images = {}

    def check_image(name, image):
        if images.setdefault(name, image) != image:
            raise ValueError(f'task image changed: {name}')

    def validate(folder, row):
        if (row['scripted'] is not scripted or row['protocol'] != protocol.hexdigest() or row['model'] != model
                or row['client'] not in binaries or row['binary'] != binaries[row['client']]
                or folder.name != f"{row['task']}.{row['client']}"
                or row['patch_sha256'] != digest(folder / 'model.patch')):
            raise ValueError(f'incompatible saved generation: {folder}')
        check_image(row['task'], row['image'])

    # Check the entire campaign before spending quota on the first missing client.
    saved = {}
    for folder in runs.glob('*'):
        generation = folder / 'generation.json'
        result = folder / 'result.json'
        if generation.exists():
            row = json.loads(generation.read_bytes())
            validate(folder, row)
            if result.exists():
                graded = json.loads(result.read_bytes())
                if scripted or type(graded.pop('passed', None)) is not bool or graded != row:
                    raise ValueError(f'incompatible saved result: {folder}')
            saved[folder] = row
        elif (folder / 'started').exists() or result.exists():
            raise ValueError(f'interrupted generation: {folder}')

    offset %= len(order)
    folders = {client: runs / f'{task.name}.{client}' for client in order[offset:] + order[:offset]}
    if phase == 'grade' and not all(folder in saved for folder in folders.values()):
        raise ValueError('grading requires all four saved generations')
    for client, folder in folders.items():
        folder.mkdir(parents=True, exist_ok=True)
        generation = folder / 'generation.json'
        if folder in saved:
            row = saved[folder]
        else:
            repo = Repository(task, lib, folder)
            check_image(task.name, repo.image.removeprefix('sha256:'))
            run = Calibration(key, model) if key else Probe()
            if key:
                run.prompt = (task / 'instruction.md').read_text()
            # An interrupted generation must be investigated, never silently retried.
            (folder / 'started').touch(exist_ok=False)
            row = trial(client, clients, run, repository=repo, model=model)
            row.update(protocol=protocol.hexdigest(), scripted=scripted)
            if key:
                row['turns'] = run.turns
            validate(folder, row)
            with generation.open('x') as out:
                json.dump(row, out)
            saved[folder] = row
        patch = folder / 'model.patch'
        if scripted:
            lines = patch.read_bytes().splitlines()
            if (row['status'] != 'completed' or len(lines) != 7 or lines[0] != b'diff --git a/.probe b/.probe'
                    or lines[-2:] != [b'@@ -0,0 +1 @@', b'+ready']):
                raise ValueError('offline probe did not commit the expected edit')
        if scripted or phase == 'generate':
            print(json.dumps(row), flush=True)

    if scripted or phase == 'generate':
        return
    # Keep verifier CPU, cache and disk activity out of the timed quartet.
    for folder in folders.values():
        row = saved[folder]
        result = folder / 'result.json'
        if not result.exists():
            patch = folder / 'model.patch'
            check_image(task.name, Repository(task, lib, folder).image.removeprefix('sha256:'))
            row['passed'] = grade(task, patch, folder, 'deep') and row['status'] == 'completed'
            with result.open('x') as out:
                json.dump(row, out)
        print(result.read_text(), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('task', 'clients', 'lib', 'runs'):
        parser.add_argument(name, type=Path)
    parser.add_argument('--live-manifest', type=Path, help='use up to 40 Coding Plan requests')
    parser.add_argument('--model', choices=PLAN_MODELS, default=MODEL)
    parser.add_argument('--phase', choices=('generate', 'grade', 'both'), default='both')
    args = parser.parse_args()
    quartet(args.task.resolve(strict=True), args.clients.resolve(strict=True), args.lib.resolve(strict=True),
            args.runs.resolve(), args.live_manifest, args.phase, args.model)
