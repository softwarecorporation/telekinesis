import json
from pathlib import Path
import shutil
import unittest
from unittest.mock import Mock, patch

import live
from summary import summary


class ComparisonTests(unittest.TestCase):
    def test_omp_can_find_bun_outside_node_directory(self):
        paths = {"node": "/opt/node/bin/node", "bun": "/Users/test/.bun/bin/bun"}
        task = dict(task_id="control", canonical_solution="return True")
        with patch.object(shutil, "which", side_effect=paths.get), patch.object(
            live, "measure"
        ) as measure:
            live.sample("omp", Path("/opt/bin/omp"), task, None, False)
        cmd, _, env, *_ = measure.call_args.args
        self.assertIn("/Users/test/.bun/bin", env["PATH"].split(":"))
        self.assertIn('(literal "/Users/test/.bun/bin/bun")', cmd[2])

    def test_pikachu_footer_durations(self):
        grader = Mock()
        grader.grade.side_effect = lambda _, body: (
            None if body == "    return 1\n" else "syntax"
        )
        for duration in ("59.9s", "1m 00s", "12m 34s", "1m 60s"):
            with self.subTest(duration=duration):
                row = dict(
                    cli="pikachu",
                    stdout=(
                        f"return 1\n  {duration} · 1 request · in 0 (cache read 0, write 0) · out 0\n"
                    ),
                )
                live.score(grader, {}, row)
                self.assertFalse(row["passed"])
                if duration == "1m 60s":
                    self.assertNotIn("no_footer_passed", row)
                else:
                    self.assertTrue(row["no_footer_passed"])

    def test_missing_footer_check_is_not_a_failed_grade(self):
        data = Path(__file__).with_name("pikachu-omp.jsonl").read_text()
        rows = [r for r in map(json.loads, data.splitlines()) if r["cli"] == "pikachu"]
        rows[0]["no_footer_passed"] = False
        self.assertEqual(summary("pikachu", rows)[-1], "4/5")
        del rows[1]["no_footer_passed"]
        self.assertEqual(summary("pikachu", rows)[-1], "incomplete (1 missing)")
