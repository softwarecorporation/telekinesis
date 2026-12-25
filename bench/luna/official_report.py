"""Report only matched five-round panels, with incomplete attempts shown separately."""
import argparse
import json
from pathlib import Path
import sqlite3
from statistics import mean

from official import CLIENTS, WORK
from panel import DEEP, PRO
from run import ROOT, digest


def read(batch):
    with sqlite3.connect((ROOT / 'usage.db').as_uri() + '?mode=ro', uri=True) as db:
        for result in sorted((WORK / 'runs').glob(f'{batch}.*/result.json')):
            row = json.loads(result.read_text())
            trial = result.parent.name
            if trial != '.'.join([batch, row['suite'], row['task'], row['client'], str(row['repeat'])]):
                raise ValueError(trial)
            totals = db.execute('SELECT count(*),sum(input),sum(output),sum(cached),sum(status IS NOT 200),sum(charge) '
                                'FROM calls WHERE trial=?', (trial,)).fetchone()
            if (totals[:5] != (row['calls'], row['input'], row['output'], row['cached'], 0)
                    or row['patch_sha256'] != digest(result.with_name('model.patch'))):
                raise ValueError(f'usage or patch mismatch: {trial}')
            jobs = (json.loads(p.read_text()) for p in result.parent.glob(f"{row['suite']}-*/grade/*/result.json"))
            verified, = (j for j in jobs if j['finished_at'] and j['exception_info'] is None)
            if (verified['task_name'].split('/')[-1] != row['task']
                    or verified['verifier_result']['rewards']['reward'] != row['passed']):
                raise ValueError(f'verifier mismatch: {trial}')
            yield dict(row, task_checksum=verified['task_checksum'], estimated_usd=totals[-1] / 1e6)


def report(rows, fixed=True, clients=CLIENTS):
    seen, binaries, fixtures = {}, {}, {}
    expected = {'deep': DEEP, 'pro': PRO}
    scripts = None
    for r in rows:
        suite, task, client, i = (r[k] for k in ('suite', 'task', 'client', 'repeat'))
        key = suite, task, client, i
        fixture = r['image'], r['base'], r['prompt'], r['timeout_s'], r['task_checksum']
        if scripts is None:
            scripts = r['scripts']
        if (key in seen or client not in clients or suite not in ('deep','pro')
                or (fixed and task not in expected[suite]) or r['scripts'] != scripts
                or type(i) is not int or not 1 <= i <= 5 or type(r['passed']) is not bool
                or r['model'] != 'gpt-6.3-astra' or r['effort'] != 'medium'
                or binaries.setdefault(client, r['binary']) != r['binary']
                or fixtures.setdefault((suite, task), fixture) != fixture):
            raise ValueError(f'invalid or unmatched trial {key}')
        seen[key] = r
    for suite in ('deep', 'pro'):
        tasks = expected[suite] if fixed else [t for s,t in fixtures if s == suite]
        if not tasks:
            continue
        complete = [t for t in tasks if all((suite,t,c,i) in seen for c in clients for i in range(1,6))]
        graded = sum(s == suite for s, *_ in seen)
        total = len(tasks) * len(clients) * 5
        print(f'\n{suite}: {graded}/{total} graded, {len(complete)}/{len(tasks)} tasks matched' +
              (' (partial)' if graded < total else ''))
        print('| Client | Graded (all) | Passes (all) | Matched mean accuracy (round range) | Mean wall s | Mean peak MiB | Mean est. USD |')
        print('|---|---:|---:|---:|---:|---:|---:|')
        for client in clients:
            all_rows = [r for (s,t,c,i),r in seen.items() if s == suite and c == client]
            panel = [r for r in all_rows if r['task'] in complete]
            print(f"| {client} | {len(all_rows)} | {sum(r['passed'] for r in all_rows)} |", end=' ')
            if panel:
                rounds = [mean(r['passed'] for r in panel if r['repeat'] == i) for i in range(1, 6)]
                print(f"{mean(rounds):.2%} ({min(rounds):.2%}–{max(rounds):.2%}) | {mean(r['wall_s'] for r in panel):.2f} | "
                      f"{mean(r['peak_bytes'] for r in panel)/2**20:.2f} | {mean(r['estimated_usd'] for r in panel):.3f} |")
            else:
                print('— | — | — | — |')


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument('batch', nargs='?')
    source.add_argument('--results', type=Path, help='Recompute from published measurements, without the private ledger')
    parser.add_argument('--export', type=Path, help='Write verified measurements only, never prompts or transcripts')
    args = parser.parse_args()
    if args.results:
        if args.export:
            parser.error('export requires a live batch')
        report(json.loads(line) for line in args.results.read_text().splitlines())
    elif not args.batch.isidentifier():
        parser.error('expected a batch identifier')
    else:
        rows = list(read(args.batch))
        if args.batch in ('panel1', 'panel2'):
            if args.batch == 'panel1':
                print('panel1: historical 50-request control, excluded from panel2')
            report(rows)
        else:
            print(f'{args.batch}: diagnostic only, excluded from panel2')
            single_build = args.batch in ('focus1', 'combined1', 'review1', 'prefix1', 'sqlfix1',
                                          'qutefix1', 'aiofix1', 'aiofeature1')
            report(rows, fixed=False, clients=['candidate'] if single_build else CLIENTS)
        if args.export:
            if args.batch != 'panel2' or len(rows) != (len(DEEP) + len(PRO)) * len(CLIENTS) * 5:
                parser.error('export requires the complete panel2 sample')
            fields = ('suite task task_checksum client repeat model effort image base binary prompt scripts patch_sha256 patch_bytes '
                      'exit wall_s peak_bytes calls input output cached attempted timeout_s passed estimated_usd').split()
            with args.export.open('x') as out:
                for row in rows:
                    print(json.dumps({k: row[k] for k in fields}), file=out)
