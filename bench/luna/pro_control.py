"""Check a Pro V2 pristine/reference pair using the verifier's raw test rows."""

import argparse
from hashlib import sha256
import json
import math
from pathlib import Path
import re

from official_grade import pro_test_names, pro_test_statuses
from pro_holdout import CONTROL_QUEUES, FROZEN_MANIFESTS, MATCHED_SHA


def redis_files(base, incremental):
    return {
        'appendonlydir/appendonly.aof.1.base.rdb': base,
        'appendonlydir/appendonly.aof.1.incr.aof': incremental,
        'appendonlydir/appendonly.aof.manifest': 'ca465c5845ad4d4c0a2b4cda8853efeb9423cb4242a4eaaa5ecbaa00a4e75492',
    }


# These NodeBB images ship untracked Redis state. Both replays must attest it.
NODEBB_BASELINES = {
    '462fdee4f8ea9c200c4719e2bc890c190f356f6f874541c93f2883ab5683e60f': (
        '754965b572f33bfd864e98e4805e1182c1960080', redis_files(
            '7da0ab70f33b10d65d38330966c2e2b9a21e3f53c1cae5b522816f3f961162e0',
            'ba8f0750fc86248f960fe63af67975c7bd1d73984968895ad343c0ee12f8e3f9')),
    '785ae39ed1b1bcca2fc540413c17cabc8ff9a815149bb5af8f7aef62ce910d14': (
        '163c977d2f4891fa7c4372b9f6a686b1fa34350f', redis_files(
            'deaa8a0704e057318fb047e8cf19dee9f646e60fd0d1c46d51f45a50daf36750',
            '6c369ed56a31a50807e3055ed90bf438533e1a6d80d8e481c42fdb1050203350')),
    'b150ab8cdbbd7617d19301677c5d11e565e5665d39f2fc8da4d528e6d513e030': (
        '6ecc791db9bfbb2a22e113e4630071da87ce3c1e', redis_files(
            'fff1e1d616fc15d6842f80166334cf0634528c5d9eedd6d52392c63c851e5871',
            'a9a115bcc90f228b3f915967983e76895c412ed2269dcdba3e9312de2242c63a')),
    '34b46f94d3e0de832abffc0be226dfaa4050f02c0e983eca763da827bebec159': (
        '6bbe3d1c4cefe56f81629dfa3343fd0a875d9cf1', redis_files(
            'fa69b3baaad9d92e72f58ac35c7835a18fea225d964062f0d0fca48777efd7c7',
            '72ea12c9f473d9d87c6a458f2120b03afeeaa1fe48dd990504a9e24ac7d342cf')),
    '53c1bb4f422d3ede500ff695be350726131863e5b983545d2c1e18b91e7f9869': (
        '7f48edc02aa68c547d96ad7d6432ff8c1e359742', redis_files(
            '3108f8237a8bf0d8e6c867eb470dfb523fd0e8bb30508427735d9754c6a28f45',
            'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855')),
    'accc3e9848f3606e8c96506eac2b3f80d88f414863903e0fe4403d071c6d92b6': (
        'd9c42c000cd6c624794722fd55a741aff9d18823', redis_files(
            '647fd087bd05cc6470af243d8c1320195d591213d0839de5a0f7e52b1cd57141',
            'a841edc937f6308a3365c4cf4e102a8c9188cb5e5a29085c577c2e00cc4128fd')),
}


def check_rotation(task, index, summaries):
    order = ['fx', 'tk', 'codex', 'opencode']
    start = index % len(order)
    pending = order[start:] + order[:start]
    attempts = {}
    head = None
    for summary in summaries:
        rows = summary['clients']
        if head is None:
            head = summary['base_head']
        if (summary['task'] != task or not re.fullmatch('[0-9a-f]{40}', head)
                or summary['base_head'] != head or summary['order'] != pending or not rows
                or [r['client'] for r in rows] != pending[:len(rows)]):
            raise ValueError('mismatched task, base or client rotation')
        for row in rows:
            reason = row['stop_reason']
            if (reason not in ('', 'deadline', 'client', 'truncated') or row['base_head'] != head
                    or row['completed'] is not (reason == '') or row['incomplete'] is not bool(reason)
                    or type(row['requests']) is not int or row['requests'] < 1
                    or type(row['apply_check']) is not int
                    or not re.fullmatch('[0-9a-f]{64}', row['patch_sha256'])):
                raise ValueError('invalid native attempt')
            attempts[row['client']] = row
        pending = pending[len(rows):]
        truncated = rows[-1]['stop_reason'] == 'truncated'
        if (any(r['stop_reason'] == 'truncated' for r in rows[:-1])
                or summary.get('halted') != ('truncated' if truncated else None)
                or (pending and not truncated)):
            raise ValueError('unexpected native halt')
    if pending:
        raise ValueError(f'missing clients: {pending}')
    return attempts


def check_control(config, pristine, reference, candidate=None, *, frozen_pristine=None):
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
            if frozen_pristine is not None:
                frozen = pro_test_statuses(required, frozen_pristine['tests'])
                for name, status in observed.items():
                    if frozen[name] != status:
                        raise ValueError(f'pristine drift for {name}: {frozen[name]} -> {status}')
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
    image_digest = entry['image'].split('@sha256:')[1]
    expected_head, files = NODEBB_BASELINES.get(image_digest, (head, {}))
    for name, (grade, output), success in [('pristine', pristine, False), (client, candidate, passed)]:
        if (grade['setup'] != 'ok' or grade['baseline_dirty'] is not bool(files)
                or head != expected_head or grade.get('baseline_files', {}) != files
                or grade['task'] != entry['task'] or grade['image'] != entry['image']
                or grade['image_digest'] != image_digest
                or grade['head'] != head or grade['client'] != name
                or grade['output_sha256'] != sha256(output).hexdigest()
                or grade['reward'] != ('1' if success else '0')
                or type(grade['test_exit']) is not int
                or grade['test_exit'] != (0 if success else 1)):
            raise ValueError(f'{name}: mismatched replay or verdict')
    if candidate[0]['patch_sha256'] != digest:
        raise ValueError('grader used a different patch')


def check_ledger(generation, result, usage):
    for key in ('client', 'base_head', 'patch_sha256', 'apply_check', 'completed', 'incomplete', 'stop_reason'):
        if result[key] != generation[key] or type(result[key]) is not type(generation[key]):
            raise ValueError(f'mismatched client result: {key}')
    reason = generation['stop_reason']
    ledger = result['ledger']
    if (result['client_error'] is not None or result['provider'] is not (reason == 'truncated')
            or type(generation['requests']) is not int or not ledger
            or generation['requests'] != len(ledger) or len(usage) != len(ledger)):
        raise ValueError('invalid native ledger')
    previous = 1
    for i, (row, record) in enumerate(zip(ledger, usage), 1):
        # The runner checks the deadline before appending another request.
        cutoff = i == len(ledger) and (
            reason == 'truncated' or (reason == 'deadline' and row['finish'] != 'tool_calls'))
        if (record != dict(row, failed=cutoff, reason=reason if cutoff else '')
                or record['failed'] is not cutoff or row['retry'] is not False
                or type(row['turn']) is not int or not previous <= row['turn'] <= 2
                or type(row['wall_s']) not in (int, float) or not 0 <= row['wall_s'] <= 600
                or not re.fullmatch('[0-9a-f]{64}', row['request_sha256'])):
            raise ValueError('usage log differs from native ledger')
        if cutoff:
            if (row['http_status'] != (None if reason == 'deadline' else 200)
                    or row['finish'] is not None or row['usage'] is not None):
                raise ValueError('invalid provider cutoff')
        elif (row['http_status'] != 200 or row['finish'] not in ('stop', 'tool_calls')
              or not isinstance(row['usage'], dict)
              or any(type(row['usage'].get(k)) is not int or row['usage'][k] <= 0
                     for k in ('prompt_tokens', 'completion_tokens'))):
            raise ValueError('invalid provider request')
        previous = row['turn']


def check_incomplete(attempt, result, usage, patch):
    check_ledger(attempt, result, usage)
    turns = result['turns']
    if (attempt['stop_reason'] not in ('client', 'deadline', 'truncated')
            or attempt['completed'] is not False or attempt['incomplete'] is not True
            or sha256(patch).hexdigest() != attempt['patch_sha256']
            or [t['label'] for t in turns] not in (['turn1'], ['turn1', 'turn2'])
            or {row['turn'] for row in usage} != set(range(1, len(turns) + 1))
            or turns[-1]['status'] not in ('failed', 'stopped')
            or type(turns[-1]['exit']) is not int or turns[-1]['exit'] == 0
            or (attempt['stop_reason'] == 'deadline' and not turns[-1]['wall_s'] >= 600)):
        raise ValueError('inconsistent incomplete attempt')
    check_measurements(result)


def check_metrics(generation, result, usage):
    check_ledger(generation, result, usage)
    if (generation['stop_reason'] or generation['completed'] is not True or generation['incomplete'] is not False
            or [t['label'] for t in result['turns']] != ['turn1', 'turn2']):
        raise ValueError('invalid native completion')
    return check_measurements(result)


def cached_tokens(call):
    usage = call['usage']
    details = usage.get('prompt_tokens_details')
    if details is None:
        return None
    if not isinstance(details, dict):
        raise ValueError('invalid cached tokens detail')
    cached = details.get('cached_tokens')
    if cached is not None and (type(cached) is not int or not 0 <= cached <= usage['prompt_tokens']):
        raise ValueError('invalid cached tokens count')
    return cached


def check_measurements(result):
    turns = result['turns']
    wall = result['client_wall_s']
    launch, peak = result['memory_peak_at_launch_bytes'], result['memory_peak_bytes']
    if (type(result['git_before_peak']) is not int or result['git_before_peak'] != 0
            or type(launch) is not int or type(peak) is not int or not 0 < launch <= peak
            or type(wall) not in (int, float) or not math.isfinite(wall) or wall <= 0):
        raise ValueError('invalid native measurement')
    breakdown = []
    for index, turn in enumerate(turns, 1):
        calls = [row for row in result['ledger'] if row['turn'] == index]
        provider_wall = sum(c['wall_s'] for c in calls)
        if (not calls or type(turn['wall_s']) not in (int, float) or not math.isfinite(turn['wall_s'])
                or turn['wall_s'] <= 0 or provider_wall > turn['wall_s'] + (len(calls) + 1) * 0.0005):
            raise ValueError(f'invalid native turn duration {index}')
        if result['incomplete'] and index == len(turns):
            break
        if (calls[-1]['finish'] != 'stop' or turn['status'] != 'completed' or turn['wall_s'] > 600
                or type(turn['exit']) is not int or turn['exit'] != 0
                or (result['client'] == 'tk' and turn['stop_reason'] != 'end_turn')):
            raise ValueError(f'incomplete native turn {index}')
        breakdown.append(dict(wall_s=turn['wall_s'], provider_wall_s=round(provider_wall, 3), requests=len(calls),
                              first_cached_tokens=cached_tokens(calls[0]), last_cached_tokens=cached_tokens(calls[-1])))
    # Each duration is rounded independently to milliseconds by the native runner.
    if wall + 0.002 < sum(t['wall_s'] for t in turns):
        raise ValueError('client time shorter than its turns')
    return dict(wall_s=wall, peak_bytes=peak, requests=len(result['ledger']), turns=breakdown)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('manifest', type=Path)
    parser.add_argument('task', type=Path, help='directory containing tests/config.json')
    parser.add_argument('pristine', type=Path, help='pristine verifier output.json')
    parser.add_argument('reference', type=Path, help='reference verifier output.json')
    parser.add_argument('--frozen-pristine', type=Path, help='original pristine output.json from task selection')
    parser.add_argument('--candidate', type=Path, help='compare a completed patch against pristine output')
    parser.add_argument('--generation', type=Path, help='verify the submission and both replay records')
    parser.add_argument('--metrics', action='store_true', help='check native result.json and usage.jsonl beside generation')
    parser.add_argument('--summaries', nargs='+', type=Path, help='native summary.json files in attempt order')
    args = parser.parse_args()
    if args.metrics and not args.generation:
        parser.error('--metrics requires --generation')
    if args.generation and not args.candidate:
        parser.error('--generation requires --candidate')
    data = args.manifest.read_bytes()
    digest = sha256(data).hexdigest()
    if digest == MATCHED_SHA and args.candidate and not args.frozen_pristine:
        parser.error('matched candidates require --frozen-pristine')
    if digest in CONTROL_QUEUES:
        if args.candidate or args.summaries:
            parser.error('control queues only support pristine and reference reports')
        tasks = {e['task']: (None, e) for e in json.loads(data)['queue']}
    elif digest in FROZEN_MANIFESTS:
        tasks = {e['task']: (i, e) for panel in json.loads(data)['panels'] for i, e in enumerate(panel)}
    else:
        parser.error('expected a frozen Pro V2 manifest or control queue')
    config = (args.task / 'tests/config.json').read_bytes()
    index, entry = tasks.get(args.task.name, (None, None))
    if not entry or sha256(config).hexdigest() != entry['hashes']['tests/config.json']:
        parser.error('unknown task or changed test configuration')
    pristine = args.pristine.read_bytes()
    candidate = args.candidate.read_bytes() if args.candidate else None
    counts = check_control(json.loads(config), json.loads(pristine), json.loads(args.reference.read_bytes()),
                           json.loads(candidate) if candidate is not None else None,
                           frozen_pristine=json.loads(args.frozen_pristine.read_bytes()) if args.frozen_pristine else None)
    if args.summaries:
        summaries = [json.loads(p.read_bytes()) for p in args.summaries]
        attempts = check_rotation(args.task.name, index, summaries)
        for path, summary in zip(args.summaries, summaries):
            for row in summary['clients']:
                if row['incomplete']:
                    cell = path.parent / row['client']
                    check_incomplete(row, json.loads((cell / 'result.json').read_bytes()),
                                     list(map(json.loads, (cell / 'usage.jsonl').read_bytes().splitlines())),
                                     (cell / 'incomplete.patch').read_bytes())
        counts['rotation'] = {name: row['stop_reason'] or 'completed' for name, row in attempts.items()}
    if args.generation:
        generation = json.loads(args.generation.read_bytes())
        if args.summaries and not attempts[generation['client']].items() <= generation.items():
            raise ValueError('generation differs from native summary')
        result = counts['candidate']
        check_replay(entry, generation, args.generation.with_name('model.patch').read_bytes(),
                     (json.loads(args.pristine.with_name('grade.json').read_bytes()), pristine),
                     (json.loads(args.candidate.with_name('grade.json').read_bytes()), candidate),
                     not result['regressed'] and not result['still_failing'])
        counts['verified_replay'] = generation['client']
        if args.metrics:
            result = json.loads(args.generation.with_name('result.json').read_bytes())
            usage = args.generation.with_name('usage.jsonl').read_bytes().splitlines()
            counts['metrics'] = check_metrics(generation, result, [json.loads(line) for line in usage])
    print(json.dumps(dict(task=args.task.name, **counts)))
