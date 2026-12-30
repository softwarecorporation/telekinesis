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
    def test_opencode_preflight_rejects_denied_read_before_scripted_edit(self):
        with mac.Mediator(("127.0.0.1", 0), mac.Handler) as server:
            server.opencode, server.model, server.task = True, "glm-5.3", "ports"
            server.error, server.key, server.turn, server.usage = None, None, 0, []
            prompt, files, expected = mac.EDIT_TASKS["ports"]
            messages = [dict(role="user", content=prompt)]
            request = dict(model=server.model, tools=mac.tools(expected), messages=messages)
            server.reply(request)
            messages.append(dict(role="tool", content=files["service.ini"]))
            edit = server.reply(request)
            self.assertIn(b"oldString", edit)
            self.assertIn(b"newString", edit)
            messages.append(dict(role="tool", content="Edited service.ini"))
            server.reply(request)
            messages.append(dict(role="tool", content="permission.rejected"))
            with self.assertRaises(ValueError):
                server.reply(request)

    def test_fx_maps_multiple_calls_and_preserves_their_results(self):
        calls = [
            dict(type="tool-call", toolCallId=i, toolName="read_file", input={"path": path})
            for i, path in [("a", "service.ini"), ("b", "client.env")]
        ]
        results = [
            dict(type="tool-result", toolCallId=i, output=dict(type="text", value=value))
            for i, value in [("b", "PUBLIC=read_file"), ("a", "port=8080")]
        ]
        request = dict(
            tools=[dict(name=n) for n in ("read_file", "edit_file", "write_file")],
            prompt=[dict(role="assistant", content=calls), dict(role="tool", content=results)],
        )
        assistant, second, first = mac.fx_messages(request)
        call = assistant["tool_calls"][1]
        self.assertEqual(call["function"]["name"], "read")
        self.assertEqual(json.loads(call["function"]["arguments"]), {"path": "client.env"})
        self.assertEqual(
            second, dict(role="tool", tool_call_id=call["id"], content="PUBLIC=read_file")
        )
        self.assertEqual(first["tool_call_id"], "a")

    @unittest.skipUnless(platform.system() == "Darwin", "macOS seatbelt")
    def test_fx_ancestor_access_does_not_allow_sibling_reads(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve() / "trial"
            root.mkdir()
            sibling = root.parent / "unrelated"
            sibling.write_text("private")
            cmd = mac.sandbox("/bin/cat", root, 12345, fx=True)
            result = subprocess.run([*cmd, sibling], env={}, capture_output=True, timeout=5)
            self.assertIn(b"Operation not permitted", result.stderr)
            self.assertEqual(result.stdout, b"")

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
