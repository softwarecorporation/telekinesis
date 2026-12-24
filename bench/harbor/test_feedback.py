import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import feedback
import feedback_worker


class FeedbackTests(unittest.TestCase):
    def test_absent_usage_is_not_zero(self):
        for usage in ({}, {"roles": []}):
            for field in feedback.METRICS:
                self.assertIsNone(feedback_worker.metrics(usage).get(field))

    def test_preflight_checks_tool_results_not_just_settings(self):
        tag = "[probe.txt#8525f686b028fa74]\n"
        text = tag + feedback_worker.MARKER
        notice = tag + "Unchanged since previous read of this range. Repeat or use force=true to show content again."
        for arm in (0, 1):
            self.assertEqual(feedback_worker.verified_reads([text, text], arm), arm == 0)
            self.assertEqual(feedback_worker.verified_reads([text, notice], arm), arm == 1)
            for invalid in ("error: duplicate tool call rejected", "unchanged", "read error",
                            notice.replace("8525", "aaaa"), "error: " + notice):
                with self.subTest(arm=arm, invalid=invalid):
                    self.assertFalse(feedback_worker.verified_reads([text, invalid], arm))

    @patch("feedback.container", side_effect=[True, False])
    def test_no_live_trial_until_both_probes_pass(self, container):
        with self.assertRaisesRegex(SystemExit, "Preflight failed"):
            feedback.benchmark("image", "internal", ["A"], 2)
        self.assertEqual([c.args[1] for c in container.call_args_list], ["none", "none"])

    @patch("sys.argv", ["feedback", "--image", "image", "--live-network", "private",
                        "--model", "OpenAI/foo", "--model", "foo"])
    @patch("sys.stderr")
    def test_reject_duplicate_normalized_models(self, stderr):
        with self.assertRaises(SystemExit) as caught:
            feedback.main()
        self.assertEqual(caught.exception.code, 2)

    def test_released_usage_requires_all_roles_to_report(self):
        main = dict(requests=1, reported_usage=1, input_tokens=11, output_tokens=2)
        child = dict(requests=1, reported_usage=1, input_tokens=6, output_tokens=0)
        usage = dict(roles=[main, child], cost_usd=None, tool_calls=3)
        counts = feedback_worker.metrics(usage)
        self.assertEqual(counts, dict(requests=2, reported_usage=2, input_tokens=17,
                                      output_tokens=2, cost_usd=None, tool_calls=3))
        child["requests"] += 1
        partial = feedback_worker.metrics(usage)
        self.assertIsNone(partial.get("input_tokens"))
        self.assertIsNone(partial.get("output_tokens"))

    @patch.dict(os.environ, {"OPENAI_API_KEY": "host-secret"})
    @patch("feedback.docker")
    def test_pairs_and_independent_verification(self, docker):
        jobs = []

        def container(*args, **kwargs):
            self.assertNotIn("host-secret", str((args, kwargs)))
            self.assertIn("--read-only", args)
            self.assertNotIn("--mount", args)
            job = json.loads(kwargs["input"])
            if job.get("probe"):
                return "true"
            self.assertIsNone(job["smoke"])
            jobs.append(job)
            prompt = job["prompt"]
            expected = next(files for p, _, files in feedback.TASKS.values() if p == prompt)
            # The CLI always claims success. Only model B actually completed the work.
            files = expected if job["model"] == "B" else job["files"]
            hashes = {p: hashlib.sha256(s.encode()).hexdigest() for p, s in files.items()}
            return json.dumps(dict(status="ok", hashes=hashes, latency_ms=1,
                                   tool_calls=3 - job["feedback"], text="host-secret"))

        docker.side_effect = container
        report = feedback.benchmark("image", "internal", ["A", "B"], 2)
        self.assertNotIn("host-secret", json.dumps(report))
        self.assertEqual([j.pop("feedback") for j in jobs], [0, 1, 1, 0] * 4)
        self.assertEqual(jobs[::2], jobs[1::2])
        self.assertEqual(report["models"]["A"]["on"]["success_rate"], 0)
        self.assertEqual(report["models"]["B"]["off"]["success_rate"], 1)
        self.assertEqual(report["models"]["B"]["on_minus_off"]["tool_calls"]["mean"], -1)

    def test_cost_delta_uses_only_complete_pairs(self):
        def row(cost):
            return dict(dict.fromkeys(feedback.METRICS), success=False, cost_usd=cost)

        report = feedback.summary([(row(1), row(0)), (row(None), row(10))])
        self.assertEqual(report["on_minus_off"]["cost_usd"], {"n": 1, "mean": -1})
        self.assertIsNone(report["off"]["tool_calls"]["mean"])

    @patch.dict(os.environ, {"PRIVATE_VALUE": "host-secret"})
    @patch("feedback_worker.os.chdir")
    @patch("feedback_worker.Path")
    @patch("feedback_worker.subprocess.run")
    def test_worker_only_changes_switch_and_counts_timeout(self, run, path, chdir):
        run.side_effect = subprocess.TimeoutExpired("tk", 120)
        for arm in (0, 1):
            result = feedback_worker.run(dict(files={}, model="model", feedback=arm,
                                              prompt="task", smoke=None))
            self.assertEqual(result["status"], "timeout")
        off, on = run.call_args_list
        self.assertEqual(off.args[0][:3], ["tk", "exec", "--json"])
        self.assertNotIn("host-secret", str(run.call_args_list))
        self.assertEqual(off.kwargs["env"].pop("TK_FEEDBACK"), "0")
        self.assertEqual(on.kwargs["env"].pop("TK_FEEDBACK"), "1")
        self.assertEqual(off, on)

    @patch("feedback.docker")
    def test_rejects_external_network(self, docker):
        docker.side_effect = ['[{"Config": {}, "Id": "image"}]',
                              '[{"Internal": false, "Driver": "bridge"}]']
        with self.assertRaisesRegex(SystemExit, "internal"):
            feedback.sandbox("image", "bridge")

    def test_symlink_does_not_count_as_output(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "output"
            path.symlink_to(__file__)
            self.assertIsNone(feedback_worker.digest(path))


if __name__ == "__main__":
    unittest.main()
