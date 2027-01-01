import unittest

from holdout_report import CLIENTS, summarize
from official_grade import pro_test_names


class ProTests(unittest.TestCase):
    def test_serialized_test_lists_match_native_lists(self):
        for names in ([], ['suite::case[1]', 'other']):
            self.assertEqual(pro_test_names(repr(names)), set(names))
            self.assertEqual(pro_test_names(names), set(names))
        with self.assertRaises(ValueError):
            pro_test_names("[' ']")


class PanelTests(unittest.TestCase):
    def setUp(self):
        self.panel = [dict(task=str(i)) for i in range(20)]
        self.rows = [dict(task=str(i), client=c, passed=i != 19 or c == 'tk',
                          wall_s=8 if c == 'tk' else 10, peak_bytes=80 if c == 'tk' else 100)
                     for i in range(20) for c in CLIENTS]

    def report(self):
        return summarize([self.panel], self.rows)[0]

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
