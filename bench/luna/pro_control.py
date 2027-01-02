"""Check a Pro V2 pristine/reference pair using the verifier's raw test rows."""

import argparse
from hashlib import sha256
import json
from pathlib import Path
import re

from official_grade import pro_test_names, pro_test_statuses
from pro_holdout import FROZEN_MANIFESTS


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


def check_replay(entry, generation, patch, pristine, candidate, passed):
    head = generation['base_head']
    client = generation['client']
    digest = sha256(patch).hexdigest()
    if (generation['completed'] is not True or generation['incomplete'] is not False
            or generation['stop_reason'] != '' or type(generation['apply_check']) is not int
            or generation['apply_check'] != 0
            or generation['task'] != entry['task'] or generation['image'] != entry['image']
            or client not in ('tk', 'codex', 'opencode', 'fx') or not re.fullmatch('[0-9a-f]{40}', head)
            or generation['patch_sha256'] != digest):
        raise ValueError('incomplete or mismatched generation')
    for name, (grade, output), success in [('pristine', pristine, False), (client, candidate, passed)]:
        if (grade['setup'] != 'ok' or grade['baseline_dirty'] is not False
                or grade['task'] != entry['task'] or grade['image'] != entry['image']
                or grade['image_digest'] != entry['image'].split('@sha256:')[1]
                or grade['head'] != head or grade['client'] != name
                or grade['output_sha256'] != sha256(output).hexdigest()
                or grade['reward'] != ('1' if success else '0')
                or type(grade['test_exit']) is not int
                or grade['test_exit'] != (0 if success else 1)):
            raise ValueError(f'{name}: mismatched replay or verdict')
    if candidate[0]['patch_sha256'] != digest:
        raise ValueError('grader used a different patch')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('manifest', type=Path)
    parser.add_argument('task', type=Path, help='directory containing tests/config.json')
    parser.add_argument('pristine', type=Path, help='pristine verifier output.json')
    parser.add_argument('reference', type=Path, help='reference verifier output.json')
    parser.add_argument('--candidate', type=Path, help='compare a completed patch against pristine output')
    parser.add_argument('--generation', type=Path, help='verify the submission and both replay records')
    args = parser.parse_args()
    if args.generation and not args.candidate:
        parser.error('--generation requires --candidate')
    data = args.manifest.read_bytes()
    if sha256(data).hexdigest() not in FROZEN_MANIFESTS:
        parser.error('expected the frozen Pro V2 manifest')
    tasks = {e['task']: e for panel in json.loads(data)['panels'] for e in panel}
    config = (args.task / 'tests/config.json').read_bytes()
    entry = tasks.get(args.task.name)
    if not entry or sha256(config).hexdigest() != entry['hashes']['tests/config.json']:
        parser.error('unknown task or changed test configuration')
    pristine = args.pristine.read_bytes()
    candidate = args.candidate.read_bytes() if args.candidate else None
    counts = check_control(json.loads(config), json.loads(pristine), json.loads(args.reference.read_bytes()),
                           json.loads(candidate) if candidate is not None else None)
    if args.generation:
        generation = json.loads(args.generation.read_bytes())
        result = counts['candidate']
        check_replay(entry, generation, args.generation.with_name('model.patch').read_bytes(),
                     (json.loads(args.pristine.with_name('grade.json').read_bytes()), pristine),
                     (json.loads(args.candidate.with_name('grade.json').read_bytes()), candidate),
                     not result['regressed'] and not result['still_failing'])
        counts['verified_replay'] = generation['client']
    print(json.dumps(dict(task=args.task.name, **counts)))
