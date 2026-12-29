"""Report only matched five-round panels, with incomplete attempts shown separately."""
import argparse
from contextlib import closing
import fcntl
import hashlib
import json
import math
from pathlib import Path
import sqlite3
from statistics import mean

from meter import ledger_path
from official import CLIENTS, WORK
from official_grade import required_tests, verified_trial
from panel import DEEP, PRO, interrupted
from run import ROOT

# NodeBB was the first task to need a checkout with pre-existing untracked files.
BEFORE_NODEBB = frozenset(DEEP[:5] + PRO[:4])
ORIGINAL_RUNNER = 'f9a447434074af7acf172147081d470109dbed106887c94234a655b2c372e840'
NODEBB_RUNNER = 'd86685ae7a4f502e076ecc5a44dd9e68090ab53f2cb7da9320a85a5e423ed17a'


def nanodollars(n, out, cached, *, long_context):
    write, read_rate, generated = (20_000, 800, 60_000) if long_context else (10_000, 400, 40_000)
    return (n - cached) * write + cached * read_rate + out * generated


def read(batch, *, include_interruptions=False):
    with closing(sqlite3.connect(ledger_path(ROOT).as_uri() + '?mode=ro', uri=True)) as db:
        for marker in sorted((WORK / 'runs').glob(f'{batch}.*/interrupted')):
            if interrupted(marker.parent):
                if include_interruptions:
                    yield {'interrupted': marker.parent.name}
                else:
                    print(f'Interrupted, excluded from grades and means: {marker.parent.name}')
        for result in sorted((WORK / 'runs').glob(f'{batch}.*/result.json')):
            # The grader holds this lock until it finishes writing result.json.
            with result.with_name('lock').open('rb') as lock:
                try:
                    fcntl.flock(lock, fcntl.LOCK_SH | fcntl.LOCK_NB)
                except BlockingIOError:
                    continue
                row = json.loads(result.read_text())
            trial = result.parent.name
            if trial != '.'.join([batch, row['suite'], row['task'], row['client'], str(row['repeat'])]):
                raise ValueError(trial)
            generation = json.loads(result.with_name('generation.json').read_text())
            manifest = json.loads(result.with_name('manifest.json').read_text())
            fields = 'client repeat task suite model effort image binary prompt scripts'.split()
            if (generation != {k: v for k, v in row.items() if k != 'passed'}
                    or manifest != {k: row[k] for k in fields}):
                raise ValueError(f'generation or manifest mismatch: {trial}')
            calls = db.execute('SELECT input,output,cached,status,charge FROM calls WHERE trial=?', (trial,)).fetchall()
            cost = 0
            for n, out, cached, status, charge in calls:
                if status != 200 or not 0 <= cached <= n or out < 0:
                    raise ValueError(f'invalid usage: {trial}')
                expected = (nanodollars(n, out, cached, long_context=n > 272_000) + 999) // 1000
                if charge != expected:
                    raise ValueError(f'charge mismatch: {trial}')
                cost += expected
            totals = tuple(sum(c[i] for c in calls) for i in range(3))
            patch = result.with_name('model.patch').read_bytes()
            if (not calls or len(calls) != row['calls'] or totals != (row['input'], row['output'], row['cached'])
                    or (batch == 'panel2' and row['attempted'] != len(calls))
                    or len(patch) != row['patch_bytes'] or hashlib.sha256(patch).hexdigest() != row['patch_sha256']):
                raise ValueError(f'usage or patch mismatch: {trial}')
            marker = result.with_name('accepted_job')
            accepted = marker.read_text() if marker.exists() else None
            jobs = ((p, json.loads(p.read_text())) for p in result.parent.glob(f"{row['suite']}-*/grade/*/result.json")
                    if accepted is None or p.parents[2].name == accepted)
            job, = (p for p, j in jobs if j['finished_at'] and j['exception_info'] is None)
            verified = verified_trial(job.parents[2], row['suite'], row['task'], patch)
            rewards = verified['verifier_result']['rewards']
            if rewards['reward'] != row['passed']:
                raise ValueError(f'verifier mismatch: {trial}')
            if not row['passed'] and not rewards.get('apply_failed'):
                suite = row['suite']
                label = 'DeepSWE' if suite == 'deep' else 'Pro'
                verifier = job.parent / 'verifier'
                try:
                    required = required_tests(verified, suite)
                    if suite == 'deep':
                        tests = json.loads((verifier / 'ctrf.json').read_text())['results']['tests']
                        # DeepSWE synthesizes a failed row when the test produced no result.
                        tests = (t for t in tests if not (t.get('message') or '').startswith('missing from report'))
                    else:
                        tests = json.loads((verifier / 'output.json').read_text())['tests']
                    unobserved = required.difference(t['name'] for t in tests)
                except (OSError, KeyError, SyntaxError, ValueError, TypeError, RuntimeError):
                    print(f'Review {trial}: required test coverage unknown ({label} zero)')
                else:
                    if unobserved:
                        print(f'Review {trial}: {len(unobserved)} of {len(required)} required tests unobserved ({label} zero)')
            yield dict(row, task_checksum=verified['task_checksum'], estimated_usd=cost / 1e6)


def read_results(path):
    for line_no, line in enumerate(path.read_text().splitlines(), 1):
        row = json.loads(line)
        if 'interrupted' in row:
            yield row
            continue
        n, out, cached, calls = (row[k] for k in ('input', 'output', 'cached', 'calls'))
        if (any(type(x) is not int or x < 0 for x in (n, out, cached, calls, row['attempted']))
                or cached > n or not calls or calls != row['attempted']):
            raise ValueError(f'invalid panel2 usage on line {line_no}')
        # Aggregate tokens lose per-request rate tiers and rounding. Bound the cost
        # with both tiers and allow each call to round up to the next microdollar.
        low = (nanodollars(n, out, cached, long_context=False) + 999) // 1000
        high = (nanodollars(n, out, cached, long_context=n > 272_000) + 999 * calls) // 1000
        usd = row['estimated_usd']
        if type(usd) not in (int, float) or not low / 1e6 <= usd <= high / 1e6:
            raise ValueError(f'estimated USD inconsistent with usage on line {line_no}')
        yield row


def report(rows, fixed=True, clients=CLIENTS):
    seen, binaries, fixtures = {}, {}, {}
    expected = {'deep': DEEP, 'pro': PRO}
    exclusions = []
    scripts = {}
    for r in rows:
        if 'interrupted' in r:
            if not fixed or len(r) != 1 or not isinstance(r['interrupted'], str):
                raise ValueError('An interruption must contain only the panel2 trial name')
            exclusions.append(r['interrupted'])
            continue
        suite, task, client, i = (r[k] for k in ('suite', 'task', 'client', 'repeat'))
        key = suite, task, client, i
        fixture = r['image'], r['base'], r['prompt'], r['timeout_s'], r['task_checksum']
        phase = 'before' if fixed and task in BEFORE_NODEBB else 'from_nodebb'
        if (key in seen or client not in clients or suite not in ('deep','pro')
                or (fixed and task not in expected[suite]) or not isinstance(r['scripts'], dict)
                or scripts.setdefault(phase, r['scripts']) != r['scripts']
                or type(i) is not int or not 1 <= i <= 5 or type(r['passed']) is not bool
                or type(r['exit']) is not int or type(r['peak_bytes']) is not int or r['peak_bytes'] <= 0
                or ('patch_bytes' in r and (type(r['patch_bytes']) is not int or r['patch_bytes'] < 0))
                or any(type(r[k]) not in (int, float) or not math.isfinite(r[k]) or r[k] <= 0
                       for k in ('wall_s', 'timeout_s'))
                or r['model'] != 'gpt-6.3-astra' or r['effort'] != 'medium'
                or binaries.setdefault(client, r['binary']) != r['binary']
                or fixtures.setdefault((suite, task), fixture) != fixture):
            raise ValueError(f'invalid or unmatched trial {key}')
        seen[key] = r
    if len(scripts) == 2 and scripts['before'] != scripts['from_nodebb']:
        before = scripts['before']
        if before.get('official') != ORIGINAL_RUNNER or scripts['from_nodebb'] != dict(before, official=NODEBB_RUNNER):
            raise ValueError('unexpected script change across the NodeBB boundary')
    if fixed and len(set(binaries.values())) != len(binaries):
        raise ValueError('distinct panel clients must use distinct binaries')
    if exclusions:
        missing = sorted(f'panel2.{s}.{t}.{c}.{i}' for s, tasks in expected.items() for t in tasks
                         for c in clients for i in range(1, 6) if (s, t, c, i) not in seen)
        if sorted(exclusions) != missing:
            raise ValueError('Reconciled panel2 requires exactly one interruption per missing measurement')
        for trial in missing:
            print(f'Interrupted, excluded from grades and means: {trial}')
    matched = []
    for suite in ('deep', 'pro'):
        tasks = expected[suite] if fixed else [t for s,t in fixtures if s == suite]
        if not tasks:
            continue
        complete = [t for t in tasks if all((suite,t,c,i) in seen for c in clients for i in range(1,6))]
        matched.extend((suite, t, i) for t in complete for i in range(1, 6))
        graded = sum(s == suite for s, *_ in seen)
        total = len(tasks) * len(clients) * 5
        print(f'\n{suite}: {graded}/{total} graded, {len(complete)}/{len(tasks)} tasks matched' +
              (' (partial)' if graded < total else ''))
        print('| Client | Graded (all) | Passes (all) | Timeouts (of which passed) | Matched mean accuracy (round range) | Mean wall s | Mean peak MiB | Mean est. USD |')
        print('|---|---:|---:|---:|---:|---:|---:|---:|')
        exit_notes = []
        empty_notes = []
        for client in clients:
            all_rows = [r for (s,t,c,i),r in seen.items() if s == suite and c == client]
            empty = [r for r in all_rows if r.get('patch_bytes') == 0]
            if empty:
                empty_notes.append(f"{client} {len(empty)} ({sum(r['passed'] for r in empty)})")
            timeouts, other = [], []
            for r in all_rows:
                if r['exit'] in (124, 137) and r['wall_s'] >= r['timeout_s']:
                    timeouts.append(r)
                elif r['exit'] != 0:
                    other.append(r)
            if other:
                exit_notes.append(f"{client} {len(other)} ({sum(r['passed'] for r in other)})")
            panel = [r for r in all_rows if r['task'] in complete]
            print(f"| {client} | {len(all_rows)} | {sum(r['passed'] for r in all_rows)} | "
                  f"{len(timeouts)} ({sum(r['passed'] for r in timeouts)}) |", end=' ')
            if panel:
                rounds = [mean(r['passed'] for r in panel if r['repeat'] == i) for i in range(1, 6)]
                print(f"{mean(rounds):.2%} ({min(rounds):.2%}–{max(rounds):.2%}) | {mean(r['wall_s'] for r in panel):.2f} | "
                      f"{mean(r['peak_bytes'] for r in panel)/2**20:.2f} | {mean(r['estimated_usd'] for r in panel):.3f} |")
            else:
                print('— | — | — | — |')
        if exit_notes:
            print('\nOther nonzero CLI exits (of which passed): ' + ', '.join(exit_notes))
        if empty_notes:
            kind = 'committed' if suite == 'deep' else 'working-tree'
            print(f'\nEmpty {kind} diffs (of which passed): ' + ', '.join(empty_notes))

    if not fixed or not matched:
        return
    shared = [(s, t, i) for s, t, i in matched if all(
        (r := seen[s, t, c, i])['passed'] and r['exit'] == 0 and r['wall_s'] <= r['timeout_s'] for c in clients)]
    planned = sum(map(len, expected.values())) * len(clients) * 5
    print(f"\nCombined: {sum(r['passed'] for r in seen.values())}/{len(seen)} passed, {len(seen)}/{planned} graded.")
    print(f'{len(shared)}/{len(matched)} shared successful task/round pairs (all clients passed on time with exit 0).\n')
    print('| Client | Matched passes | Mean accuracy | Mean wall s | Shared mean wall s | Mean peak MiB | Mean est. USD |')
    print('|---|---:|---:|---:|---:|---:|---:|')
    for client in clients:
        panel = [seen[s, t, client, i] for s, t, i in matched]
        times = [seen[s, t, client, i]['wall_s'] for s, t, i in shared]
        shared_mean = f'{mean(times):.2f}' if times else 'n/a'
        passes = sum(r['passed'] for r in panel)
        print(f"| {client} | {passes}/{len(panel)} | {passes/len(panel):.2%} | {mean(r['wall_s'] for r in panel):.2f} | "
              f"{shared_mean} | {mean(r['peak_bytes'] for r in panel)/2**20:.2f} | {mean(r['estimated_usd'] for r in panel):.3f} |")


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument('batch', nargs='?')
    source.add_argument('--results', type=Path, help='Recompute from published measurements, without the private ledger')
    output = parser.add_mutually_exclusive_group()
    output.add_argument('--export', type=Path, help='Write the complete panel2 measurements')
    output.add_argument('--export-reconciled', type=Path, help='Account for every panel2 slot, naming interruptions separately')
    args = parser.parse_args()
    destination = args.export or args.export_reconciled
    if destination and args.batch != 'panel2':
        parser.error('export requires the live panel2 batch')
    if args.results:
        report(read_results(args.results))
    elif not args.batch.isidentifier():
        parser.error('expected a batch identifier')
    else:
        rows = list(read(args.batch, include_interruptions=args.export_reconciled is not None))
        if destination and len(rows) != (len(DEEP) + len(PRO)) * len(CLIENTS) * 5:
            parser.error('export requires the complete panel2 sample' if args.export else
                         'reconciled export requires all panel2 slots to be accounted for')
        if args.batch in ('panel1', 'panel2'):
            if args.batch == 'panel1':
                print('panel1: historical 50-request control, excluded from panel2')
            report(rows)
        else:
            print(f'{args.batch}: diagnostic only, excluded from panel2')
            single_build = args.batch in ('focus1', 'combined1', 'review1', 'prefix1', 'sqlfix1',
                                          'qutefix1', 'aiofix1', 'aiofeature1', 'recovery1',
                                          'awilixfix1', 'isolation1', 'navrecovery1', 'navprocfs1',
                                          'navsearch1', 'scriggofix1')
            report(rows, fixed=False, clients=['candidate'] if single_build else CLIENTS)
        if destination:
            fields = ('suite task task_checksum client repeat model effort image base binary prompt scripts patch_sha256 patch_bytes '
                      'exit wall_s peak_bytes calls input output cached attempted timeout_s passed estimated_usd').split()
            with destination.open('x') as out:
                for row in rows:
                    keys = ('interrupted',) if 'interrupted' in row else fields
                    print(json.dumps({k: row[k] for k in keys}), file=out)
