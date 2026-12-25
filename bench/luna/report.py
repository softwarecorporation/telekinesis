"""Export only measured aggregates, never CLI output or provider transcripts."""
import argparse
import hashlib
import json
from pathlib import Path
import sqlite3
from statistics import mean

from run import DEEP, HERE, LOCAL, MODEL, ROOT, TERMINAL

CORE = ['tk', 'candidate', 'pikachu', 'crush']
ALL = CORE + ['codex', 'fx', 'omp', 'opencode', 'pi']
SUITE = LOCAL + TERMINAL + DEEP
EXTRA = '''mobly-grouped-test-barriers adaptix-name-mapping-aliases
returns-validated-error-accumulation httpx-multipart-response-parsing
textual-richlog-follow-state sqlite-utils-safe-import-checkpoints
httpx-streaming-json-iteration python-statemachine-state-data-scoping
kombu-single-active-consumer-priority sqlfmt-create-table-ddl-formatting'''.split()
FIELDS = 'task client repeat passed model exit wall_s peak_bytes calls input output cached'.split()


def export(batches, legacy=()):
    with sqlite3.connect(f'file:{ROOT}/usage.db?mode=ro', uri=True) as db:
        for batch in batches:
            for file in sorted((ROOT / 'runs').glob(f'{batch}.*/*result.json')):
                row = json.loads(file.read_text())
                trial = file.parent.name
                if trial != f"{batch}.{row['client']}.{row['task']}.{row['repeat']}":
                    raise ValueError(f'unexpected trial identity: {trial}')
                totals = db.execute('SELECT count(*),sum(input),sum(output),sum(cached),sum(status IS NOT 200) '
                                    'FROM calls WHERE trial=?', (trial,)).fetchone()
                if totals != (row['calls'], row['input'], row['output'], row['cached'], 0):
                    raise ValueError(f'provider mismatch: {trial}')
                record = {k: row[k] for k in FIELDS + ['attempted', 'timeout_s'] if k in row}
                if row['task'] in DEEP + EXTRA:
                    last = file.with_name('grade.log').read_text().strip().splitlines()[-1]
                    grade = json.loads(last.removeprefix('[verifier] reward.json='))
                    if bool(grade['reward']) != row['passed']:
                        raise ValueError(f'grade mismatch: {trial}')
                    if 'patch_sha256' in grade:
                        record['empty_patch'] = grade['patch_sha256'] == hashlib.sha256(b'').hexdigest()
                manifest = file.with_name('manifest.json')
                if manifest.exists():
                    identity = json.loads(manifest.read_text())
                    record.update({k: identity[k] for k in ('binary', 'prompt', 'image')})
                elif batch not in legacy:
                    raise ValueError(f'missing manifest: {trial}')
                record['batch'] = batch
                yield record


def index(rows):
    trials = {}
    binaries, fixtures = {}, {}
    for row in rows:
        key = row['client'], row['task'], row['repeat']
        if key[1] not in SUITE and not (key[1] in EXTRA and key[0] in CORE[:2] and key[2] == 1):
            raise ValueError(f'unplanned extra observation: {key}')
        if 'binary' in row:
            fixture = row['prompt'], row['image']
            if (binaries.setdefault(key[0], row['binary']) != row['binary']
                    or fixtures.setdefault(key[1], fixture) != fixture):
                raise ValueError(f'inconsistent binary or fixture: {key}')
        if (key in trials or key[0] not in ALL or row['model'] != MODEL
                or type(key[2]) is not int or not 1 <= key[2] <= 5
                or any(type(row[k]) is not int or row[k] < 0
                       for k in ('calls', 'input', 'output', 'cached', 'attempted') if k in row)
                or row.get('attempted', row['calls']) < row['calls']
                or type(row['passed']) is not bool or not 0 < row['calls'] <= 50
                or not 0 <= row['cached'] <= row['input'] or min(row['wall_s'], row['peak_bytes']) <= 0):
            raise ValueError(f'invalid or duplicate observation: {key}')
        trials[key] = row
    return trials


def describe(values):
    return f'{mean(values):.2f} ({min(values):.2f}–{max(values):.2f})' if values else 'n/a'


def table(trials, clients, tasks, repeats=5):
    rounds = range(1, repeats + 1)
    pairs = [(task, i) for task in tasks for i in rounds]
    shared = [(t, i) for t, i in pairs if all(
        (r := trials.get((c, t, i))) and r['passed'] and r['exit'] == 0
        and r['wall_s'] <= r.get('timeout_s', 300 if t in LOCAL else 1200) for c in clients)]
    print(f'\n{len(tasks)} tasks × {repeats} attempt(s). {len(shared)} shared successful task/repeat pairs.\n')
    print('Arithmetic means (min–max). Pass rates use complete rounds only; incomplete panels show n/a.\n')
    print('| CLI | Graded | Passed | Pass % by round | All repeats passed | Wall s, all | Wall s, shared | Peak MiB, all | Calls, all | At 50 calls | Nonzero exits |')
    print('|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|')
    for c in clients:
        rows = [trials[c, t, i] for t, i in pairs if (c, t, i) in trials]
        rates = [100 * mean(trials[c, t, i]['passed'] for t in tasks) for i in rounds] if len(rows) == len(pairs) else []
        clean = sum(all(trials.get((c, t, i), {}).get('passed') for i in rounds) for t in tasks)
        times = [trials[c, t, i]['wall_s'] for t, i in shared]
        memory = [r['peak_bytes'] / 2**20 for r in rows]
        calls = [r['calls'] for r in rows]
        print(f"| {c} | {len(rows)}/{len(pairs)} | {sum(r['passed'] for r in rows)} | {describe(rates)} | {clean} | "
              f"{describe([r['wall_s'] for r in rows])} | "
              f"{describe(times)} | {describe(memory)} | {describe(calls)} | {calls.count(50)} | "
              f"{sum(r['exit'] != 0 for r in rows)} |")


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--batches', nargs='+', help='verify live measurements against the local meter')
    parser.add_argument('--legacy', nargs='+', default=[], help='explicitly include named pre-manifest batches')
    parser.add_argument('--write', type=Path, help='export sanitized JSONL')
    args = parser.parse_args()
    trials = index(export(args.batches, args.legacy) if args.batches else
                   map(json.loads, (HERE / 'results.jsonl').read_text().splitlines()))
    if args.write:
        with args.write.open('x') as out:
            for key in sorted(trials):
                print(json.dumps(trials[key], separators=(',', ':')), file=out)
    table(trials, CORE, SUITE)
    table(trials, ALL, LOCAL)
    table(trials, CORE[:2], EXTRA, 1)
