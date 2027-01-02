"""Score complete, independently replayed GLM panels from a single run directory."""

import argparse
from decimal import Decimal
from hashlib import sha256
import json
import math
from pathlib import Path
import re
from statistics import median

from holdout import MANIFEST_SHA
from official_grade import required_tests, verified_trial
from repo_preflight import MODEL, PLAN_MODELS

CLIENTS = ('tk', 'codex', 'opencode', 'fx')
OPA = 'opa-rego-rule-profiling'
V2_MANIFEST_SHA = '1a08566356281de45e49d10d65203995ece171fd7ec1dd5e412a374c2b907f7b'


def changed_only(log, patch_sha256):
    if not log.exists():
        return None
    test = Path(__file__).with_name('independent') / 'changed_only_test.go'
    lines = log.read_text(errors='replace').splitlines()
    if (len(lines) < 3 or not lines[0].startswith(patch_sha256 + '  ')
            or not lines[1].startswith(sha256(test.read_bytes()).hexdigest() + '  ')):
        raise ValueError(f'mismatched changed-only replay: {log}')
    if lines[-1] == 'PASS' and any(line.startswith('--- PASS: TestChangedOnly ') for line in lines):
        return True
    if lines[-1] == 'CHANGED_ONLY_FAILED' and any(line.startswith('--- FAIL: TestChangedOnly ') for line in lines):
        return False
    raise ValueError(f'incomplete changed-only replay: {log}')


def missing_tests(run, trial):
    rewards = trial['verifier_result']['rewards']
    if rewards['reward'] or rewards.get('apply_failed'):
        return 0
    report, = (run / 'grade').glob('*/verifier/ctrf.json')
    tests = json.loads(report.read_bytes())['results']['tests']
    observed = {test['name'] for test in tests
                if not (test.get('message') or '').startswith('missing from report')}
    return len(required_tests(trial, 'deep') - observed)


def verified_rows(root, panels, model=MODEL, *, tasks_root=None):
    tasks = {entry['task']: entry for panel in panels for entry in panel}
    builds, images, checksums = {}, {}, {}
    protocol = None
    for result in sorted(root.glob('*/result.json')):
        row = json.loads(result.read_bytes())
        reported = row.pop('passed')
        if row != json.loads(result.with_name('generation.json').read_bytes()):
            raise ValueError(f'changed generation: {result}')
        task, client = row['task'], row['client']
        if task not in tasks or client not in CLIENTS or result.parent.name != f'{task}.{client}':
            raise ValueError(f'unexpected trial: {result}')
        entry = tasks[task]
        if (row['model'] != model or row['scripted'] is not False
                or row['base'] != entry['base'] or row['prompt'] != entry['hashes']['instruction.md']
                or row['status'] not in ('completed', 'timeout', 'request_limit', 'output_limit', 'invalid_call')
                or type(row['requests']) is not int or not 1 <= row['requests'] <= 10
                or (row['status'] == 'request_limit' and row['requests'] != 10)
                or (row['status'] == 'completed' and row['wall_s'] > 240)
                or not isinstance(row['usage'], list)
                or not row['usage'] or len(row['usage']) != row['requests']
                or any(not isinstance(pair, list) or len(pair) != 2 for pair in row['usage'])
                or not all(type(n) is int and n > 0 for pair in row['usage'] for n in pair)):
            raise ValueError(f'invalid measurement: {result}')
        for field in ('binary', 'protocol', 'image'):
            if not re.fullmatch('[0-9a-f]{64}', row[field]):
                raise ValueError(f'invalid {field}: {result}')
        protocol = protocol or row['protocol']
        if (protocol != row['protocol'] or builds.setdefault(client, row['binary']) != row['binary']
                or images.setdefault(task, row['image']) != row['image']
                or len(set(builds.values())) != len(builds)):
            raise ValueError(f'incomparable trial: {result}')
        patch = result.with_name('model.patch').read_bytes()
        if row['status'] != 'completed' and patch:
            raise ValueError(f'nonempty submission after incomplete generation: {result}')
        job = result.with_name('accepted_job').read_text().strip()
        if not re.fullmatch('deep-[a-z0-9_]+', job) or sha256(patch).hexdigest() != row['patch_sha256']:
            raise ValueError(f'invalid replay: {result}')
        run = result.parent / job
        trial = verified_trial(run, 'deep', task, patch, tasks_root=tasks_root)
        checksum = trial['task_checksum']
        if not checksum or checksums.setdefault(task, checksum) != checksum:
            raise ValueError(f'inconsistent verifier: {task}')
        source = Path(trial['task_id']['path'])
        for name, digest in entry['hashes'].items():
            if sha256((source / name).read_bytes()).hexdigest() != digest:
                raise ValueError(f'changed verifier inputs: {task}/{name}')
        # An incomplete generation already failed before the pristine base was replayed.
        if row['status'] == 'completed' and (count := missing_tests(run, trial)):
            raise ValueError(f'{task}.{client}: {count} required tests unobserved; review replay')
        row['passed'] = row['status'] == 'completed' and trial['verifier_result']['rewards']['reward'] == 1
        if row['passed'] is not reported:
            raise ValueError(f'grade mismatch: {result}')
        if task == OPA and reported:
            row['changed_only'] = changed_only(result.with_name('changed_only.log'), row['patch_sha256'])
        yield row


def summarize(panels, rows):
    by_pair = {}
    for row in rows:
        key = row['task'], row['client']
        if key in by_pair:
            raise ValueError(f'duplicate trial: {key}')
        for field in ('wall_s', 'peak_bytes'):
            value = row[field]
            if type(value) not in (int, float) or not math.isfinite(value) or value <= 0:
                raise ValueError(f'invalid {field}: {key}')
        by_pair[key] = row
    reports = []
    seen = set()
    for panel in panels:
        tasks = [entry['task'] for entry in panel]
        for task in tasks:
            if task in seen:
                raise ValueError(f'duplicate task: {task}')
            seen.add(task)
        missing = sum((task, client) not in by_pair for task in tasks for client in CLIENTS)
        if missing:
            reports.append(dict(missing=missing, qualifies=False))
            continue
        passes = {c: sum(by_pair[t, c]['passed'] for t in tasks) for c in CLIENTS}
        shared = [t for t in tasks if all(by_pair[t, c]['passed'] for c in CLIENTS)]
        medians = {}
        if shared:
            medians['wall_s'] = {c: median(Decimal(str(by_pair[t, c]['wall_s'])) for t in shared)
                                 for c in CLIENTS}
            medians['peak_bytes'] = {c: median(by_pair[t, c]['peak_bytes'] for t in shared) for c in CLIENTS}
        lead = passes['tk'] - max(passes[c] for c in CLIENTS[1:])
        qualifies = len(tasks) >= 20 and bool(shared) and 100 * lead >= 5 * len(tasks) and all(
            5 * values['tk'] <= 4 * values[c] for values in medians.values() for c in CLIENTS[1:])
        if shared:
            medians['wall_s'] = {c: float(value) for c, value in medians['wall_s'].items()}
        report = dict(passes=passes, shared=len(shared), medians=medians, qualifies=qualifies)
        if OPA in tasks:
            # Never let an official false positive benefit either side of the comparison.
            audit = {c: by_pair[OPA, c].get('changed_only') for c in CLIENTS}
            report['changed_only'] = audit
            if any(by_pair[OPA, c]['passed'] and audit[c] is not True for c in CLIENTS):
                report['qualifies'] = False
        reports.append(report)
    return reports


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('manifest', type=Path)
    parser.add_argument('runs', type=Path)
    parser.add_argument('--tasks-root', type=Path, help='local DeepSWE tasks directory for transferred runs')
    parser.add_argument('--model', choices=PLAN_MODELS, default=MODEL)
    args = parser.parse_args()
    data = args.manifest.read_bytes()
    if sha256(data).hexdigest() not in (MANIFEST_SHA, V2_MANIFEST_SHA) or not args.runs.is_dir():
        parser.error('expected the frozen manifest and a run directory')
    panels = json.loads(data)['panels']
    reports = summarize(panels, verified_rows(args.runs, panels, args.model, tasks_root=args.tasks_root))
    print(json.dumps([dict(model=args.model, **report) for report in reports], indent=2))
