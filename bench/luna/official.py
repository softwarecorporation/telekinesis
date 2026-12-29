"""Generate offline Astra patches and replay them through Pier or Harbor."""
import argparse
import concurrent.futures as futures
from contextlib import closing
import fcntl
import json
import os
from pathlib import Path
import random
import shutil
import sqlite3
import subprocess as sp
import tempfile
import tomllib

from meter import ASTRA, EFFORT, MODEL, ROOT, ledger_path
from run import HERE, digest, execute, output
from setup import check_exclusion

WORK = HERE.parents[1] / '.amp/in/official'
CLIENTS = ['tk', 'candidate', 'pikachu', 'crush', 'codex', 'fx', 'omp', 'opencode', 'pi']
NODEBB_IMAGE = 'sha256:da4618074db41e0b6216f0656808d81bba03bdc0b4fae11cf82b0373a9f090b0'
NODEBB_BASE = 'a2ebf53b6098635c3abcab3fd9144c766e32b350'
NODEBB_REDIS = {
    'appendonlydir/appendonly.aof.1.base.rdb': 'f7a50dd170a3e82e50026736cb2447db9b6ede59b6417c1df17f59137f386729',
    'appendonlydir/appendonly.aof.1.incr.aof': '7bf6b31e8807364760bb505a9f007bba9fbd0f01a681f24f657bb26759813450',
    'appendonlydir/appendonly.aof.manifest': 'ca465c5845ad4d4c0a2b4cda8853efeb9423cb4242a4eaaa5ecbaa00a4e75492',
}


def trial(args, name, repeat):
    task = args.task.resolve(strict=True)
    config = tomllib.loads((task / 'task.toml').read_text())
    suite = 'pro' if config['task']['name'].startswith('swebench-pro/') else 'deep'
    env = config['environment']
    if config['agent']['network_mode'] != 'no-network' or not env['docker_image'].startswith(
            'ghcr.io/scaleapi/swe-bench_pro-v2:' if suite == 'pro' else 'public.ecr.aws/'):
        raise ValueError('expected an offline task with a prebuilt image')
    label = f'{args.batch}.{suite}.{task.name}.{name}.{repeat}'
    folder = WORK / 'runs' / label
    folder.mkdir(parents=True, exist_ok=True)
    patch = folder / 'model.patch'
    stats = folder / 'generation.json'
    result = folder / 'result.json'
    with (folder / 'lock').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        if result.exists():
            return
        if shutil.disk_usage(folder).free < 6 * 2**30:
            raise RuntimeError('disk reserve reached')
        if not stats.exists():
            if args.grade_only:
                return
            ledger = ledger_path(ROOT).as_uri() + '?mode=ro'
            with closing(sqlite3.connect(ledger, uri=True)) as db:
                if db.execute('SELECT 1 FROM calls WHERE trial=?', (label,)).fetchone():
                    raise RuntimeError(f'{label}: previous spend without a generation record; inspect before retry')
            if any((folder / p).exists() for p in ('interrupted', 'model.patch', 'failed.patch', 'failure.json')):
                raise RuntimeError(f'{label}: incomplete generation; inspect before retry')
            image = output('docker', 'image', 'inspect', '-f', '{{.Id}}', env['docker_image'])
            binary = {'tk': ROOT / 'bin/candidate', 'candidate': WORK / 'after',
                      'pi': ROOT / 'clients/pi/pi'}.get(name, ROOT / 'clients' / name)
            row = dict(client=name, repeat=repeat, task=task.name, suite=suite, model=MODEL,
                       effort=EFFORT, image=image, binary=digest(binary), prompt=digest(task / 'instruction.md'),
                       scripts={p: digest(HERE / (p + '.py')) for p in ('official','clients','run','meter','bridge')})
            manifest = folder / 'manifest.json'
            if manifest.exists():
                if json.loads(manifest.read_text()) != row:
                    raise RuntimeError(f'{label}: different experiment, choose a new batch name')
                logs = [path for path in (folder / 'cli.log', folder / 'private.jsonl') if path.exists()]
                if logs:
                    archive = Path(tempfile.mkdtemp(dir=folder, prefix='startup-'))
                    for path in logs:
                        path.rename(archive / path.name)
            else:
                with manifest.open('x') as out:
                    json.dump(row, out)
            mounts = ['-v', f'{WORK}/lib:/lib/aarch64-linux-gnu:ro', '-v', f'{ROOT}/clients:/opt/clients:ro']
            if name in ('tk', 'candidate'):
                mounts += ['-v', f'{binary}:/opt/bin/{name}:ro']
            container = output('docker', 'run', '-d', '--network=none', '--security-opt=no-new-privileges',
                               '--pids-limit=512', f"--cpus={env['cpus']}", f"--memory={env['memory_mb']}m",
                               f"--memory-swap={env['memory_mb']}m", *mounts, '--entrypoint', 'sleep', image, 'infinity')
            captured = True  # Setup failures have no inference work to recover.
            try:
                cmd = ['docker', 'exec', '-w', '/app', container]
                output(*cmd, 'ln', '-s', '/lib/aarch64-linux-gnu/ld-linux-aarch64.so.1', '/lib/ld-linux-aarch64.so.1')
                output(*cmd, 'git', 'config', 'user.name', 'Agent')
                output(*cmd, 'git', 'config', 'user.email', 'agent@example.invalid')
                base = output(*cmd, 'git', 'rev-parse', 'HEAD')
                if suite == 'deep' and base != config['metadata']['base_commit_hash']:
                    raise RuntimeError('unexpected DeepSWE base')
                if suite == 'pro' and image == NODEBB_IMAGE:
                    # Fresh replay already has this Redis state. Leave it on disk, outside git add -A.
                    status = output(*cmd, 'git', 'status', '--porcelain', '-uall').splitlines()
                    if base != NODEBB_BASE or status != ['?? ' + p for p in NODEBB_REDIS]:
                        raise RuntimeError('unexpected NodeBB fixture')
                    hashes = output(*cmd, 'sha256sum', *NODEBB_REDIS).splitlines()
                    if hashes != [f'{sha}  {p}' for p, sha in NODEBB_REDIS.items()]:
                        raise RuntimeError('unexpected NodeBB Redis state')
                    output(*cmd, 'sh', '-c', 'printf "\\n/%s\\n" "$@" >> .git/info/exclude', 'sh', *NODEBB_REDIS)
                if output(*cmd, 'git', 'status', '--porcelain'):
                    raise RuntimeError('dirty starting tree')
                spec = dict(prompt=(task / 'instruction.md').read_text(), cwd='/app')
                print('start', label, flush=True)
                captured = False
                try:
                    row.update(execute(container, spec, name, label, folder, int(config['agent']['timeout_sec'])))
                except BaseException as error:
                    with closing(sqlite3.connect(ledger, uri=True)) as db:
                        calls, charge = db.execute('SELECT count(*), sum(charge) FROM calls WHERE trial=?',
                                                   (label,)).fetchone()
                    if calls:
                        # Preserve even uncommitted files for inspection, never for scoring.
                        failed = folder / 'failed.patch'
                        output(*cmd, 'git', 'add', '-A')
                        with failed.open('xb') as out:
                            sp.run([*cmd, 'git', 'diff', '--binary', '--cached', base], stdout=out,
                                   check=True, timeout=300)
                        row.update(base=base, error=type(error).__name__, calls=calls, charge=charge,
                                   patch_sha256=digest(failed), patch_bytes=failed.stat().st_size)
                        with (folder / 'failure.json').open('x') as out:
                            json.dump(row, out)
                    captured = True
                    raise
                if suite == 'pro':
                    output(*cmd, 'git', 'add', '-A')
                diff = ['--cached', base] if suite == 'pro' else [base, 'HEAD']
                with patch.open('xb') as out:
                    sp.run([*cmd, 'git', 'diff', '--binary', *diff], stdout=out, check=True, timeout=300)
                row.update(base=base, patch_sha256=digest(patch), patch_bytes=patch.stat().st_size)
                stats.write_text(json.dumps(row))
                captured = True
                print('captured', label, row['calls'], row['exit'], row['patch_bytes'], flush=True)
            finally:
                if captured:
                    output('docker', 'rm', '-f', container)
                else:
                    print('capture failed; retained container for recovery:', label, container, flush=True)
        if not args.generate_only:
            from official_grade import grade
            row = json.loads(stats.read_text())
            if row['patch_sha256'] != digest(patch) or row['prompt'] != digest(task / 'instruction.md'):
                raise ValueError('patch or task drift')
            row['passed'] = grade(task, patch, folder, suite)
            result.write_text(json.dumps(row) + '\n')
            print('graded', label, row['passed'], flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('batch')
    parser.add_argument('task', type=Path)
    parser.add_argument('--clients', nargs='+', choices=CLIENTS, default=CLIENTS)
    parser.add_argument('--rounds', nargs='+', type=int, choices=range(1, 6), default=range(1, 6))
    parser.add_argument('--workers', type=int, choices=(1, 2, 3), default=1)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--grade-only', action='store_true')
    mode.add_argument('--generate-only', action='store_true')
    parser.add_argument('--live', action='store_true')
    args = parser.parse_args()
    if not args.batch.isidentifier() or not ASTRA:
        parser.error('use an identifier and enable TK_BENCH_ASTRA=1')
    if args.batch == 'panel1' and not args.grade_only:
        parser.error('panel1 used a 50-request cap; only saved patch replay is allowed')
    os.umask(0o077)
    check_exclusion()
    jobs = [(c, i) for i in args.rounds for c in random.Random(20261225 + i).sample(CLIENTS, len(CLIENTS))
            if c in args.clients]
    if not args.live:
        print(jobs)
    else:
        if not args.grade_only and not os.getenv('TK_BENCH_OPENAI_API_KEY'):
            parser.error('missing dedicated key')
        with futures.ThreadPoolExecutor(args.workers) as pool:
            for _ in pool.map(lambda job: trial(args, *job), jobs, buffersize=args.workers):
                pass
