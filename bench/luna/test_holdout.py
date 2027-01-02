from hashlib import sha256
import unittest

from holdout_report import CLIENTS, summarize
from official_grade import pro_test_names
from pro_control import NODEBB_BASELINES, check_control, check_incomplete, check_metrics, check_replay, check_rotation
from pro_jest import check_omissions


class ProTests(unittest.TestCase):
    def test_jest_marker_replay_can_only_explain_missing_failures(self):
        config = dict(fail_to_pass=['broken'], pass_to_pass=['stable'])
        stable = dict(name='stable', status='PASSED')
        failure = dict(name='broken', status='FAILED')
        original = dict(tests=[stable])
        reference = dict(tests=[stable, dict(failure, status='PASSED')])
        replay = dict(tests=[failure, stable])
        self.assertEqual(check_omissions(config, original, replay, reference, 1)['omitted_failures'], ['broken'])
        for report, count in [(reference, 1), (replay, 2), (dict(tests=[failure]), 1),
                              (dict(tests=[failure, failure, stable]), 2),
                              (dict(tests=[stable, dict(failure, name='unrelated')]), 1)]:
            with self.subTest(report=report, count=count), self.assertRaises(ValueError):
                check_omissions(config, original, report, reference, count)
        with self.assertRaises(ValueError):
            check_control(config, original, reference)

    def test_native_continuations_cover_the_rotation_once(self):
        order = ['codex', 'opencode', 'fx', 'tk']
        head = 'a' * 40
        rows = [dict(client=name, base_head=head, requests=3, apply_check=0, patch_sha256='b' * 64,
                     completed=not reason, incomplete=bool(reason), stop_reason=reason)
                for name, reason in zip(order, ['deadline', 'truncated', 'truncated', ''])]
        first = dict(task='issue', base_head=head, order=order, clients=rows[:2], halted='truncated')
        second = dict(first, order=order[2:], clients=rows[2:3])
        last = dict(first, order=order[3:], clients=rows[3:], halted=None)
        self.assertEqual(list(check_rotation('issue', 2, [first, second, last])), order)
        for attempts in [[first, last], [first, second], [first, second, second, last],
                         [dict(first, halted='plan'), second, last],
                         [first, dict(second, base_head='c' * 40), last],
                         [first, second, dict(last, clients=[dict(rows[-1], requests=0)])]]:
            with self.subTest(attempts=attempts), self.assertRaises(ValueError):
                check_rotation('issue', 2, attempts)

    def test_truncation_requires_the_original_partial_patch_and_cutoff_record(self):
        run = dict(client='fx', base_head='a' * 40, patch_sha256=sha256(b'partial').hexdigest(),
                   apply_check=0, completed=False, incomplete=True, stop_reason='truncated', requests=1)
        call = dict(turn=1, request_sha256='b' * 64, http_status=200, finish=None, usage=None,
                    retry=False, wall_s=90)
        result = dict(run, ledger=[call], client_error=None, provider=True,
                      client_wall_s=91, git_before_peak=0, memory_peak_at_launch_bytes=10, memory_peak_bytes=30,
                      turns=[dict(label='turn1', status='stopped', exit=1, wall_s=90)])
        usage = [dict(call, failed=True, reason='truncated')]
        check_incomplete(run, result, usage, b'partial')
        for change in [dict(client_wall_s=89), dict(memory_peak_bytes=9), dict(git_before_peak=1),
                       dict(turns=[dict(result['turns'][0], wall_s=89)]),
                       dict(turns=[dict(result['turns'][0], wall_s=float('nan'))])]:
            with self.subTest(change=change), self.assertRaises(ValueError):
                check_incomplete(run, dict(result, **change), usage, b'partial')
        with self.assertRaises(ValueError):
            check_incomplete(run, result, usage, b'')
        with self.assertRaises(ValueError):
            check_incomplete(run, result, [dict(usage[0], reason='plan')], b'partial')
        for change in [dict(http_status=429), dict(retry=True), dict(finish='stop')]:
            with self.subTest(change=change), self.assertRaises(ValueError):
                check_incomplete(run, dict(result, ledger=[dict(call, **change)]),
                                 [dict(usage[0], **change)], b'partial')

    def test_deadline_between_requests_keeps_the_last_successful_tool_call(self):
        run = dict(client='codex', base_head='a' * 40, patch_sha256=sha256(b'').hexdigest(),
                   apply_check=128, completed=False, incomplete=True, stop_reason='deadline', requests=1)
        call = dict(turn=1, request_sha256='b' * 64, http_status=200, finish='tool_calls',
                    usage=dict(prompt_tokens=50, completion_tokens=10), retry=False, wall_s=3)
        turn = dict(label='turn1', status='stopped', exit=124, wall_s=600)
        result = dict(run, ledger=[call], client_error=None, provider=False, turns=[turn],
                      client_wall_s=600, git_before_peak=0, memory_peak_at_launch_bytes=10, memory_peak_bytes=30)
        usage = [dict(call, failed=False, reason='')]
        check_incomplete(run, result, usage, b'')
        with self.assertRaises(ValueError):
            check_incomplete(run, dict(result, turns=[dict(turn, wall_s=599)]), usage, b'')
        with self.assertRaises(ValueError):
            check_incomplete(run, result, [dict(call, failed=True, reason='deadline')], b'')

        # A review timeout still requires a completed edit turn.
        run = dict(run, requests=2)
        edit = dict(turn, status='completed', exit=0, wall_s=4)
        review = dict(turn, label='turn2')
        ledger = [dict(call, finish='stop'), dict(call, turn=2)]
        result = dict(result, turns=[edit, review], ledger=ledger, requests=2, client_wall_s=604)
        usage = [dict(row, failed=False, reason='') for row in ledger]
        check_incomplete(run, result, usage, b'')
        ledger[0]['finish'] = usage[0]['finish'] = 'tool_calls'
        with self.assertRaisesRegex(ValueError, 'incomplete native turn 1'):
            check_incomplete(run, result, usage, b'')

    def test_native_metrics_require_two_complete_turns_and_matching_usage(self):
        run = dict(client='tk', base_head='a' * 40, patch_sha256='b' * 64, apply_check=0,
                   completed=True, incomplete=False, stop_reason='', requests=3)
        turns = [dict(label=f'turn{i}', exit=0, wall_s=i, status='completed', stop_reason='end_turn')
                 for i in (1, 2)]
        ledger = [dict(turn=i, request_sha256=str(i) * 64, http_status=200, finish='stop', retry=False,
                       wall_s=0.8, usage=dict(prompt_tokens=20, completion_tokens=5)) for i in (1, 2)]
        ledger.insert(1, dict(ledger[1], request_sha256='3' * 64, finish='tool_calls', wall_s=0.4))
        ledger[0]['usage']['prompt_tokens_details'] = dict(cached_tokens=16)
        ledger[1]['usage'] = dict(ledger[1]['usage'], prompt_tokens_details=dict(cached_tokens=0))
        result = dict(run, turns=turns, client_error=None, provider=False, client_wall_s=3.1,
                      git_before_peak=0, memory_peak_at_launch_bytes=10, memory_peak_bytes=30, ledger=ledger)
        usage = [dict(row, failed=False, reason='') for row in ledger]
        self.assertEqual(check_metrics(run, result, usage), dict(wall_s=3.1, peak_bytes=30, requests=3, turns=[
            dict(wall_s=1, provider_wall_s=0.8, requests=1, first_cached_tokens=16, last_cached_tokens=16),
            dict(wall_s=2, provider_wall_s=1.2, requests=2, first_cached_tokens=0, last_cached_tokens=None),
        ]))
        for cached in (-1, 21, True):
            changed = dict(ledger[0], usage=dict(ledger[0]['usage'], prompt_tokens_details=dict(cached_tokens=cached)))
            with self.subTest(cached=cached), self.assertRaisesRegex(ValueError, 'cached tokens'):
                check_metrics(run, dict(result, ledger=[changed, *ledger[1:]]),
                              [dict(changed, failed=False, reason=''), *usage[1:]])
        for change in [dict(turns=turns[:1]), dict(client_wall_s=2), dict(memory_peak_bytes=9),
                       dict(patch_sha256='c' * 64), dict(git_before_peak=1)]:
            with self.subTest(change=change), self.assertRaises(ValueError):
                check_metrics(run, dict(result, **change), usage)
        with self.assertRaises(ValueError):
            check_metrics(run, result, usage[:-1])
        for change in [dict(retry=True), dict(turn=1), dict(finish='tool_calls'), dict(wall_s=2.1)]:
            with self.subTest(change=change), self.assertRaises(ValueError):
                check_metrics(run, dict(result, ledger=[*ledger[:-1], dict(ledger[-1], **change)]),
                              [*usage[:-1], dict(usage[-1], **change)])

    def test_replay_binds_raw_results_to_the_completed_submission(self):
        entry = dict(task='issue', image='image@sha256:abc')
        head = 'a' * 40
        digest = sha256(b'patch').hexdigest()
        run = dict(entry, client='tk', base_head=head, patch_sha256=digest, apply_check=0,
                   completed=True, incomplete=False, stop_reason='')
        base = dict(entry, client='pristine', head=head, setup='ok', baseline_dirty=False, image_digest='abc',
                    reward='0', test_exit=1, output_sha256=sha256(b'before').hexdigest())
        grade = dict(base, client='tk', patch_sha256=digest, reward='1', test_exit=0,
                     output_sha256=sha256(b'after').hexdigest())
        pristine = base, b'before'
        check_replay(entry, run, b'patch', pristine, (grade, b'after'), True)
        for bad in [dict(grade, head='b' * 40), dict(grade, patch_sha256='other'), dict(grade, baseline_dirty=True),
                    dict(grade, client='fx'), dict(grade, reward='0'), dict(grade, image_digest='def')]:
            with self.subTest(grade=bad), self.assertRaises(ValueError):
                check_replay(entry, run, b'patch', pristine, (bad, b'after'), True)
        with self.assertRaises(ValueError):
            check_replay(entry, run, b'patch', pristine, (grade, b'reference'), True)
        with self.assertRaises(ValueError):
            check_replay(entry, dict(run, completed=False), b'patch', pristine, (grade, b'after'), True)

        for image_digest, (head, files) in NODEBB_BASELINES.items():
            entry = dict(entry, image='image@sha256:' + image_digest)
            submission = dict(run, **entry, base_head=head)
            receipt = dict(entry, head=head, image_digest=image_digest, baseline_dirty=True, baseline_files=files)
            before, after = dict(base, **receipt), dict(grade, **receipt)
            check_replay(entry, submission, b'patch', (before, b'before'), (after, b'after'), True)
            for change in [dict(baseline_dirty=False, baseline_files={}), dict(baseline_files={}),
                           dict(baseline_files=dict(files, unexpected='x')),
                           dict(baseline_files={**files, next(iter(files)): '0' * 64})]:
                with self.assertRaises(ValueError):
                    check_replay(entry, submission, b'patch', (dict(before, **change), b'before'), (after, b'after'), True)
                with self.assertRaises(ValueError):
                    check_replay(entry, submission, b'patch', (before, b'before'), (dict(after, **change), b'after'), True)

    def test_serialized_test_lists_match_native_lists(self):
        for names in ([], ['suite::case[1]', 'other']):
            self.assertEqual(pro_test_names(repr(names)), set(names))
            self.assertEqual(pro_test_names(names), set(names))
        with self.assertRaises(ValueError):
            pro_test_names("[' ']")

    def test_control_requires_observed_failures_and_preserved_tests(self):
        config = dict(fail_to_pass="['bug', 'partial']", pass_to_pass=['stable'])
        reference = dict(tests=[dict(name=n, status='PASSED') for n in ('bug', 'partial', 'stable')])
        pristine = dict(tests=[dict(name='bug', status='FAILED'), *reference['tests'][1:]])
        self.assertEqual(check_control(config, pristine, reference),
                         dict(failed_then_passed=1, already_passing=1, preserved=1))
        self.assertEqual(check_control(config, dict(tests=pristine['tests'] * 2),
                                       dict(tests=reference['tests'] * 4)),
                         dict(failed_then_passed=1, already_passing=1, preserved=1))
        with self.assertRaisesRegex(ValueError, 'conflicting'):
            check_control(config, pristine, dict(tests=pristine['tests'][:1] + reference['tests']))
        for bad in [reference, dict(tests=pristine['tests'][1:]),
                    dict(tests=pristine['tests'] + reference['tests'][:1]),
                    dict(tests=[dict(name='bug', status='ERROR'), *reference['tests'][1:]]),
                    dict(tests=[*pristine['tests'][:2], dict(name='stable', status='FAILED')])]:
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                check_control(config, bad, reference)
        with self.assertRaises(ValueError):
            check_control(config, pristine, pristine)

    def test_candidate_compares_actual_pristine_results_not_group_labels(self):
        config = dict(fail_to_pass=['a', 'b', 'c'], pass_to_pass=['d', 'e'])

        def report(failures):
            return dict(tests=[dict(name=n, status='FAILED' if n in failures else 'PASSED')
                               for n in 'abcde'])

        controls = config, report('ab'), report('')
        with self.assertRaisesRegex(ValueError, 'pristine drift'):
            check_control(*controls, report('bcd'), frozen_pristine=report('ac'))
        self.assertEqual(check_control(*controls, report('bcd'), frozen_pristine=report('ab'))['candidate'],
                         dict(fixed=['a'], regressed=['c', 'd'], still_failing=['b'], preserved=1))
        candidate = report('')
        candidate['tests'][0]['status'] = 'ERROR'
        with self.assertRaisesRegex(ValueError, 'candidate'):
            check_control(*controls, candidate)
        candidate['tests'].pop(0)
        with self.assertRaisesRegex(ValueError, 'not reported'):
            check_control(*controls, candidate)


class PanelTests(unittest.TestCase):
    def setUp(self):
        self.panel = [dict(task=str(i)) for i in range(20)]
        self.rows = [dict(task=str(i), client=c, passed=i != 19 or c == 'tk',
                          wall_s=8 if c == 'tk' else 10, peak_bytes=80 if c == 'tk' else 100)
                     for i in range(20) for c in CLIENTS]

    def report(self):
        return summarize([self.panel], self.rows)[0]

    def test_one_winning_task_cannot_count_twice(self):
        for panels in [[self.panel + self.panel[-1:]], [self.panel, self.panel[-1:]]]:
            with self.subTest(panels=panels), self.assertRaisesRegex(ValueError, 'duplicate task'):
                summarize(panels, self.rows)

    def test_changed_only_audit_cannot_create_or_hide_an_accuracy_lead(self):
        task = 'opa-rego-rule-profiling'
        self.panel[0]['task'] = task
        for row in self.rows[:4]:
            row['task'] = task
        self.assertFalse(self.report()['qualifies'])
        for row in self.rows[:4]:
            row['changed_only'] = True
        self.assertTrue(self.report()['qualifies'])
        for row in self.rows[:4]:
            row['changed_only'] = False
            report = self.report()
            self.assertFalse(report['qualifies'])
            self.assertEqual(report['passes'], dict(tk=20, codex=19, opencode=19, fx=19))
            self.assertIs(report['changed_only'][row['client']], False)
            row['changed_only'] = True

    def test_inclusive_boundaries_and_strongest_competitor(self):
        self.assertTrue(self.report()['qualifies'])
        for field, value in [('wall_s', 9.99), ('peak_bytes', 99)]:
            rows = [row for row in self.rows if row['client'] == 'fx']
            for row in rows:
                row[field] = value
            self.assertFalse(self.report()['qualifies'])
            for row in rows:
                row[field] = 10 if field == 'wall_s' else 100
        self.rows[-2]['passed'] = True
        self.assertFalse(self.report()['qualifies'])

    def test_exact_twenty_percent_time_cutoff(self):
        for row in self.rows:
            row['wall_s'] = 80.004 if row['client'] == 'tk' else 100.005
        self.assertTrue(self.report()['qualifies'])
        for row in self.rows:
            if row['task'] == '18':
                row['passed'] = False
            late = int(row['task']) >= 9
            if row['client'] == 'tk':
                row['wall_s'] = 80.009 if late else 80.007
            else:
                row['wall_s'] = 100.011 if late else 100.009
        self.assertTrue(self.report()['qualifies'])
        self.rows[0]['wall_s'] = 80.008
        self.assertFalse(self.report()['qualifies'])

    def test_only_four_way_successes_contribute_to_medians(self):
        for row in self.rows:
            if row['client'] == 'tk' and int(row['task']) >= 10:
                row['wall_s'] = 100
        self.assertEqual(self.report()['medians']['wall_s']['tk'], 8)
        for row in self.rows:
            if row['client'] == 'codex':
                row['passed'] = False
        self.assertFalse(self.report()['qualifies'])

    def test_missing_duplicate_and_invalid_trials(self):
        self.rows.append(self.rows[0])
        with self.assertRaises(ValueError):
            self.report()
        self.rows.pop()
        self.rows.pop()
        self.assertEqual(self.report(), dict(missing=1, qualifies=False))
        self.rows[0]['wall_s'] = float('nan')
        with self.assertRaises(ValueError):
            self.report()
