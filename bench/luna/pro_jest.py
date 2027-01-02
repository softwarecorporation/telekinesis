"""Diagnose WebClients pristine omissions without changing the verifier or its reward."""

import argparse
from hashlib import sha256
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile

from official_grade import pro_test_names
from pro_control import check_control
from pro_holdout import fresh_queue, load_tasks


def check_omissions(config, original, replay, reference, failures):
    added = list(replay['tests'])
    for row in original['tests']:
        added.remove(row)
    names = {row['name'] for row in added}
    if (not failures or len(names) != len(added) or len(added) != failures
            or not names <= pro_test_names(config['fail_to_pass'])
            or any(row['status'] != 'FAILED' for row in added)
            or any(row['name'] in names for row in original['tests'])):
        raise ValueError('marker replay must only add distinct missing failures')
    counts = check_control(config, replay, reference)
    if counts['failed_then_passed'] != failures:
        raise ValueError('Jest failures do not match the required fixes')
    return dict(omitted_failures=sorted(names), **counts)


if __name__ == '__main__':
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('archive', type=Path)
    cli.add_argument('task')
    cli.add_argument('pristine', type=Path, help='directory with output.json and run-script-{stdout,stderr}.txt')
    cli.add_argument('reference', type=Path, help='reference output.json')
    args = cli.parse_args()
    queue = json.loads(fresh_queue(args.archive, disjoint=True))['queue']
    entry = next((e for e in queue if e['task'] == args.task), None)
    if not entry or not args.task.startswith('instance_protonmail__webclients-'):
        cli.error('expected a pinned WebClients control')
    files = load_tasks(args.archive)[args.task]
    for name in ('tests/config.json', 'tests/parser.py'):
        if sha256(files[name]).hexdigest() != entry['hashes'][name]:
            cli.error(f'changed input: {name}')
    original = json.loads((args.pristine / 'output.json').read_bytes())
    stderr = (args.pristine / 'run-script-stderr.txt').read_text(encoding='utf-8')
    normalized, failures = re.subn(r'(?m)^([ \t]*)✕(?=[ \t])', r'\1✗', stderr)
    if re.findall(r'(?m)^Tests:[ \t]+(\d+) failed\b', stderr) != [str(failures)]:
        cli.error('expected one matching Jest failure summary')
    reports = []
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        (root / 'stdout').write_bytes((args.pristine / 'run-script-stdout.txt').read_bytes())
        for index, text in enumerate((stderr, normalized)):
            (root / 'stderr').write_text(text, encoding='utf-8')
            output = root / f'{index}.json'
            subprocess.run([sys.executable, '-IB', '-', 'stdout', 'stderr', output],
                           input=files['tests/parser.py'], cwd=root, env={}, check=True, timeout=30)
            reports.append(json.loads(output.read_bytes()))
    if reports[0] != original:
        cli.error('raw logs do not reproduce the pristine report')
    result = check_omissions(json.loads(files['tests/config.json']), original, reports[1],
                             json.loads(args.reference.read_bytes()), failures)
    print(json.dumps(dict(task=args.task, diagnostic_only=True, **result)))
