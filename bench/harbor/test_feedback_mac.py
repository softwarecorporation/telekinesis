import json
from pathlib import Path
import platform
import socket
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import feedback_mac as mac


class MacPilotTests(unittest.TestCase):
    def test_tools_are_rebuilt_and_bounded_to_fixture(self):
        paths = mac.TASKS["inventory"][2].keys()
        self.assertEqual({t["function"]["name"] for t in mac.tools(paths)}, {"read", "edit", "write"})
        calls, _ = mac.scripted("inventory", 2)
        calls[0]["id"] = "ignored"
        self.assertEqual(mac.checked_calls(calls, paths, 2)[0]["id"], "call_2_0")
        for name, args in [
            ("exec", {"command": "unused"}),
            ("read", {"path": "../changes.csv"}),
            ("read", {"path": "/tmp/changes.csv"}),
            ("read", {"path": "changes.csv", "extra": True}),
            ("write", {"path": "totals.csv", "content": "x" * 4097}),
        ]:
            with self.subTest(name=name), self.assertRaises(ValueError):
                mac.checked_calls(
                    [dict(type="function", function=dict(name=name, arguments=json.dumps(args)))],
                    paths,
                    1,
                )

    @patch("feedback_mac.build_opener")
    def test_fixed_plan_route_and_model(self, opener):
        response = opener.return_value.open.return_value.__enter__.return_value
        response.read.return_value = b'{"model":"wrong"}'
        with self.assertRaises(ValueError):
            mac.coding_plan("glm-5.3", [], ["a"], "test-value")
        request = opener.return_value.open.call_args.args[0]
        self.assertEqual(request.full_url, "https://api.z.ai/api/coding/paas/v4/chat/completions")
        self.assertIsInstance(opener.call_args.args[1], mac.NoRedirect)
        self.assertNotIn(b"test-value", request.data)
        with self.assertRaises(ValueError):
            mac.coding_plan("other", [], ["a"], "test-value")
        opener.assert_called_once()

    @patch("feedback_mac.subprocess.run")
    def test_child_sees_no_plan_key_and_baseline_has_no_treatment(self, run):
        run.return_value = subprocess.CompletedProcess([], 0, b'{"ok":true}')
        row = mac.trial(Path("/fake/tk"), "isolated-credential", "glm-5.3", "ports", None)
        self.assertNotIn("isolated-credential", str(run.call_args))
        self.assertNotIn("TK_FEEDBACK", run.call_args.kwargs["env"])
        self.assertEqual(run.call_args.args[0][0], "/usr/bin/sandbox-exec")
        self.assertNotIn("feedback", row)
        self.assertFalse(row["success"])

    @unittest.skipUnless(platform.system() == "Darwin", "macOS seatbelt")
    def test_sandbox_prevents_an_unrelated_file_read(self):
        with tempfile.TemporaryDirectory() as tmp:
            cmd = mac.sandbox("/bin/cat", Path(tmp).resolve(), 12345)
            result = subprocess.run([*cmd, "/etc/hosts"], env={}, capture_output=True, timeout=5)
            self.assertEqual(result.returncode, 1)
            self.assertIn(b"Operation not permitted", result.stderr)
            self.assertEqual(result.stdout, b"")

    @unittest.skipUnless(platform.system() == "Darwin", "macOS seatbelt")
    def test_sandbox_allows_only_the_mediator_port(self):
        with tempfile.TemporaryDirectory() as tmp, socket.socket() as mediator, socket.socket() as other:
            for sock in (mediator, other):
                sock.bind(("127.0.0.1", 0))
                sock.listen()
            cmd = mac.sandbox("/usr/bin/nc", Path(tmp).resolve(), mediator.getsockname()[1])
            for sock in (mediator, other):
                argv = [*cmd, "-n", "-vz", "127.0.0.1", str(sock.getsockname()[1])]
                result = subprocess.run(argv, env={}, capture_output=True, timeout=5)
                self.assertEqual(result.returncode == 0, sock is mediator)
