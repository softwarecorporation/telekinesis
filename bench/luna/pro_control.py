"""Check a Pro V2 pristine/reference pair using the verifier's raw test rows."""

import argparse
from hashlib import sha256
import json
from pathlib import Path

from official_grade import pro_test_names, pro_test_statuses
from pro_holdout import MANIFEST_SHA, PANEL_ONE_SHA


def check_control(config, pristine, reference, candidate=None):
    fixes = pro_test_names(config['fail_to_pass'])
    regressions = pro_test_names(config['pass_to_pass'])
    if not fixes or not regressions or fixes & regressions:
        raise ValueError('expected separate, nonempty test groups')
    required = fixes | regressions
    for label, report in [('pristine', pristine), ('reference', reference)]:
        observed = pro_test_statuses(required, report['tests'])
        for name, status in observed.items():
            if status == 'PASSED' or (label == 'pristine' and name in fixes and status == 'FAILED'):
                continue
            raise ValueError(f'{label}: unexpected {status} for {name}')
        if label == 'pristine':
            failed = {name for name in fixes if observed[name] == 'FAILED'}
            if not failed:
                raise ValueError('pristine already passes every required test')
    counts = dict(failed_then_passed=len(failed), already_passing=len(fixes - failed),
                  preserved=len(regressions))
    if candidate is not None:
        observed = pro_test_statuses(required, candidate['tests'])
        for name, status in observed.items():
            if status not in ('PASSED', 'FAILED'):
                raise ValueError(f'candidate: unexpected {status} for {name}')
        broken = {name for name, status in observed.items() if status == 'FAILED'}
        counts['candidate'] = dict(fixed=sorted(failed - broken), regressed=sorted(broken - failed),
                                   still_failing=sorted(failed & broken), preserved=len(required - failed - broken))
    return counts


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('manifest', type=Path)
    parser.add_argument('task', type=Path, help='directory containing tests/config.json')
    parser.add_argument('pristine', type=Path, help='pristine verifier output.json')
    parser.add_argument('reference', type=Path, help='reference verifier output.json')
    parser.add_argument('--candidate', type=Path, help='compare a completed patch against pristine output')
    args = parser.parse_args()
    data = args.manifest.read_bytes()
    if sha256(data).hexdigest() not in (MANIFEST_SHA, PANEL_ONE_SHA):
        parser.error('expected the frozen Pro V2 manifest')
    tasks = {e['task']: e for panel in json.loads(data)['panels'] for e in panel}
    config = (args.task / 'tests/config.json').read_bytes()
    entry = tasks.get(args.task.name)
    if not entry or sha256(config).hexdigest() != entry['hashes']['tests/config.json']:
        parser.error('unknown task or changed test configuration')
    counts = check_control(json.loads(config), json.loads(args.pristine.read_bytes()),
                           json.loads(args.reference.read_bytes()),
                           json.loads(args.candidate.read_bytes()) if args.candidate else None)
    print(json.dumps(dict(task=args.task.name, **counts)))
