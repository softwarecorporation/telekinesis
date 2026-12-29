"""Run from the repository root. Agent containers have no outside network."""
import argparse
import concurrent.futures as futures
import functools
import hashlib
import json
import os
from pathlib import Path
import random
import secrets
import sqlite3
import subprocess as sp
import sys
import time

from meter import ASTRA, EFFORT, MODEL, ROOT, ledger_path, serve

LOCAL = 'config_fix csv2json dedupe_emails fizzbuzz logparse median_fix rename_refactor wordfreq diffu expr_eval formula lru_ttl mdtable rate_fix refactor_statsapp todo_feature'.split()
TERMINAL = 'ontology-kg-querying session-window-debug sound-change-cascade wal-recovery-ordering cancel-async-tasks constraints-scheduling'.split()
DEEP = ['cattrs-partial-structuring-recovery', 'tomlkit-toml-table-converters']
HERE = Path(__file__).resolve().parent
BASE = 'http://127.0.0.1:8181/v1'


def output(*args):
    return sp.check_output(args, text=True).strip()


@functools.cache
def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def identity(name, spec, source):
    binary = ROOT / ('bin' if name in ('tk', 'candidate') else 'clients') / name
    if name == 'pi':
        binary /= 'pi'
    scripts = ['run', 'bridge', 'meter', 'clients', source]
    return dict(binary=digest(binary), image=output('docker', 'image', 'inspect', '-f', '{{.Id}}', spec['image']),
                prompt=hashlib.sha256(spec['prompt'].encode()).hexdigest(),
                scripts={script: digest(HERE / (script + '.py')) for script in scripts})


def agent(name, prompt):
    token = 'sk-local-' + secrets.token_hex(16)
    if name in ('tk', 'candidate'):
        return ['/opt/bin/' + name, 'exec', '--json', '--provider', 'openai', '--model', MODEL, prompt], {
            'OPENAI_BASE_URL': BASE, 'OPENAI_API_KEY': token}
    from clients import command
    return command(name, BASE, token, prompt, MODEL)


def execute(container, spec, name, trial, folder, timeout):
    argv, env = agent(name, spec['prompt'])
    if name == 'candidate' or (ASTRA and name == 'tk'):
        argv[2:2] = ['--effort', EFFORT]
    if not ASTRA and name in ('tk', 'candidate') and spec['cwd'] == '/app':
        # The published Ubuntu binary needs glibc 2.39 even on Debian bookworm fixtures.
        argv = ['/opt/bin/ld-linux-aarch64.so.1', '--library-path', '/opt/bin', *argv]
    env['HOME'] = '/tmp/agent'
    flags = [arg for k, v in env.items() for arg in ('-e', f'{k}={v}')]
    cmd = ['docker', 'exec', '-w', spec['cwd'], *flags, container, 'timeout', '-k', '3', str(timeout), *argv]
    output('docker', 'exec', container, 'mkdir', '-p', '/tmp/agent')
    side = 'luna-' + secrets.token_hex(8)
    with (folder / 'cli.log').open('xb') as log, futures.ThreadPoolExecutor(1) as pool:
        proc = sp.Popen(['docker', 'run', '--rm', '-i', '--name', side, '--network', 'container:' + container,
                         'tk-luna-base', 'python3', '-uc', (HERE / 'bridge.py').read_text(), MODEL],
                        stdin=sp.PIPE, stdout=sp.PIPE, stderr=log)
        try:
            if proc.stdout.readline() != b'ready\n':
                raise RuntimeError('bridge startup failed')
            meter = pool.submit(serve, proc, trial, folder)
            start = time.monotonic()
            rc = sp.run(cmd, stdout=log, stderr=log, timeout=timeout + 15).returncode
            seconds = round(time.monotonic() - start, 3)
            peak = int(output('docker', 'exec', container, 'cat', '/sys/fs/cgroup/memory.peak'))
        finally:
            sp.run(['docker', 'rm', '-f', side], stdout=sp.DEVNULL)
            try:
                proc.wait(timeout=10)
            except sp.TimeoutExpired:
                # The Docker client can remain blocked on stdin after removal.
                proc.kill()
                proc.wait()
        attempts = meter.result()
    with sqlite3.connect(ROOT / 'usage.db') as db:
        calls, tokens, generated, cached, errors = db.execute(
            'SELECT count(*),sum(input),sum(output),sum(cached),sum(status!=200) FROM calls WHERE trial=?', (trial,)).fetchone()
    if not tokens or errors:
        raise RuntimeError(f'{trial} provider failure ({calls} calls, {errors} errors)')
    return dict(exit=rc, wall_s=seconds, peak_bytes=peak, calls=calls, input=tokens, output=generated,
                cached=cached, attempted=attempts, timeout_s=timeout)


def attempt(job):
    batch, name, task, repeat = job
    trial = f'{batch}.{name}.{task}.{repeat}'
    folder = ROOT / 'runs' / trial
    result = folder / 'result.json'
    source = 'local' if task in LOCAL else 'terminal' if task in TERMINAL else 'deep'
    adapter = [sys.executable, '-B', HERE / (source + '.py')]
    if task == 'calibration':
        spec = dict(image='tk-luna-base', cwd='/tmp', prompt='Create a file named answer.txt containing exactly 42 in the current directory.')
    else:
        spec = json.loads(output(*adapter, 'prepare', task))
    manifest = identity(name, spec, source)
    if result.exists():
        if json.loads((folder / 'manifest.json').read_text()) != manifest:
            raise RuntimeError(f'{trial}: different experiment, choose a new batch name')
        return
    folder.mkdir(parents=True, exist_ok=False)
    (folder / 'manifest.json').write_text(json.dumps(manifest) + '\n')
    container = output('docker', 'run', '-d', '--network', 'none', '--cpus=1.25', '--memory=4g', '--memory-swap=4g',
                       '--pids-limit=512', '--security-opt=no-new-privileges', '-v', f'{ROOT}/bin:/opt/bin:ro',
                       '-v', f'{ROOT}/clients:/opt/clients:ro', '--entrypoint', 'sleep', manifest['image'], 'infinity')
    try:
        limit = 900 if task == 'cancel-async-tasks' else 1200 if source != 'local' else 300
        stats = execute(container, spec, name, trial, folder, limit)
        if task == 'calibration':
            passed = output('docker', 'exec', container, 'cat', '/tmp/answer.txt') == '42'
        else:
            with (folder / 'grade.log').open('xb') as log:
                grade = sp.check_output([*adapter, 'grade', task, container], stderr=log)
            passed = json.loads(grade)['passed']
        if type(passed) is not bool:
            raise ValueError('invalid grade')
        row = dict(task=task, client=name, repeat=repeat, passed=passed, model=MODEL, **stats)
        result.write_text(json.dumps(row) + '\n')
        print(trial, passed, stats, flush=True)
    finally:
        output('docker', 'rm', '-f', container)


if __name__ == '__main__':
    if ASTRA:
        raise SystemExit('Use official.py for Astra trials')
    parser = argparse.ArgumentParser()
    parser.add_argument('batch')
    parser.add_argument('--clients', nargs='+', default=['tk'])
    parser.add_argument('--tasks', nargs='+', default=LOCAL + TERMINAL + DEEP)
    parser.add_argument('--repeats', type=int, default=5)
    parser.add_argument('--workers', type=int, default=2)
    parser.add_argument('--live', action='store_true')
    args = parser.parse_args()
    os.umask(0o077)
    rng = random.Random(20261224)
    jobs = []
    for repeat in range(1, args.repeats + 1):
        for task in rng.sample(args.tasks, len(args.tasks)):
            for client in rng.sample(args.clients, len(args.clients)):
                jobs.append((args.batch, client, task, repeat))
    if not args.live:
        print(json.dumps(jobs))
    else:
        ledger_path(ROOT)
        if not os.getenv('TK_BENCH_OPENAI_API_KEY'):
            parser.error('missing dedicated key')
        from setup import check_exclusion
        check_exclusion()
        if not args.batch.isidentifier() or any(not n.isidentifier() for n in args.clients):
            parser.error('use simple identifiers for batch and clients')
        with futures.ThreadPoolExecutor(args.workers) as pool:
            remaining = iter(jobs)
            pending = set()
            while True:
                for _ in range(args.workers - len(pending)):
                    job = next(remaining, None)
                    if job is None:
                        break
                    pending.add(pool.submit(attempt, job))
                if not pending:
                    break
                done, pending = futures.wait(pending, return_when=futures.FIRST_COMPLETED)
                for completed in done:
                    completed.result()
