"""Offline protocol controls: python3 -B -m unittest discover -s bench -p test_protocol.py."""

from contextlib import redirect_stdout
import copy
import fcntl
import hashlib
import io
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import cli
import compare


class ProtocolTests(unittest.TestCase):
    def sample(self, client, case, mutate=lambda posts: None):
        server = SimpleNamespace(server_port=1, case=case)
        prompt = (
            "Read evidence.txt and return its only line."
            if case == "read"
            else (
                "Reply with an indented Python function body."
                if client == "cli"
                else compare.PROMPT
            )
        )
        key = (
            "prompt" if client == "fx" else "input" if client == "codex" else "messages"
        )
        path = (
            "/v1/chat"
            if client == "fx"
            else "/v1/responses" if client == "codex" else "/v1/chat/completions"
        )

        def measure(*args, **kwargs):
            content = prompt
            if client in ("fx", "pi", "codex"):
                content = [
                    {
                        "type": "input_text" if client == "codex" else "text",
                        "text": prompt,
                    }
                ]
            messages = [{"role": "user", "content": content}]
            if client == "codex":
                messages.insert(
                    0,
                    {
                        "role": "user",
                        "content": [{"type": "input_text", "text": "environment"}],
                    },
                )
            body = {key: messages, "stream": True, "model": cli.MODEL}
            server.posts = [(path, body)]
            if case == "read":
                second = copy.deepcopy(body)
                if client == "fx":
                    second[key] += [
                        {
                            "role": "assistant",
                            "content": [
                                {
                                    "type": "tool-call",
                                    "toolCallId": "call_1",
                                    "toolName": "read_file",
                                    "input": {"path": "evidence.txt"},
                                }
                            ],
                        },
                        {
                            "role": "tool",
                            "content": [
                                {
                                    "type": "tool-result",
                                    "toolCallId": "call_1",
                                    "toolName": "read_file",
                                    "output": {
                                        "type": "text",
                                        "value": "1\t" + server.answer,
                                    },
                                }
                            ],
                        },
                    ]
                else:
                    second[key] += [
                        {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [
                                {
                                    "id": "call_1",
                                    "type": "function",
                                    "function": {
                                        "name": "read",
                                        "arguments": '{"path":"evidence.txt"}',
                                    },
                                }
                            ],
                        },
                        {
                            "role": "tool",
                            "tool_call_id": "call_1",
                            "content": "1:" + server.answer,
                        },
                    ]
                server.posts.append((path, second))
            mutate(server.posts)
            stdout = (
                json.dumps(dict(ok=True, error=None, text=server.answer))
                if client == "cli"
                else server.answer
            )
            return stdout, (0, 0, 0)

        module = cli if client == "cli" else compare
        with patch.object(module, "measure", measure):
            if client == "cli":
                cli.sample("unused", server, case)
            else:
                compare.sample(client, "unused", server, False)

    def test_positive_protocols(self):
        for client in ("cli", "tk", "fx", "pi", "codex", "opencode"):
            for case in (
                ("answer", "read") if client in ("cli", "tk", "fx") else ("answer",)
            ):
                with self.subTest(client=client, case=case):
                    self.sample(client, case)

    def test_prompt_in_metadata_is_not_a_user_prompt(self):
        for client in ("cli", "tk", "fx", "pi", "codex", "opencode"):
            for case in (
                ("answer", "read") if client in ("cli", "tk", "fx") else ("answer",)
            ):
                for location in ("metadata", "system", "nontext-part"):

                    def mutate(posts):
                        body = posts[0][1]
                        key = (
                            "prompt"
                            if client == "fx"
                            else "input" if client == "codex" else "messages"
                        )
                        user = body[key][-1]
                        content = user["content"]
                        user["content"] = "Wrong prompt"
                        if location == "metadata":
                            body["metadata"] = content
                        elif location == "system":
                            body[key].insert(0, {"role": "system", "content": content})
                        else:
                            user["content"] = [
                                {
                                    "type": "image_url",
                                    "text": (
                                        content
                                        if isinstance(content, str)
                                        else content[0]["text"]
                                    ),
                                }
                            ]

                    with self.subTest(client=client, case=case, location=location):
                        with self.assertRaises(RuntimeError):
                            self.sample(client, case, mutate)

    def test_read_requires_prompt_call_and_result_in_order(self):
        for client in ("cli", "tk", "fx"):
            for defect in (
                "tool-only",
                "no-user",
                "wrong-user",
                "user-after-call",
                "no-call",
                "no-result",
                "wrong-id",
                "wrong-name",
                "wrong-args",
                "invalid-args",
                "duplicate-call",
                "duplicate-result",
                "reordered",
                "metadata-result",
            ):

                def mutate(posts):
                    key = "prompt" if client == "fx" else "messages"
                    messages = posts[1][1][key]
                    user, assistant, tool = messages
                    if defect == "tool-only":
                        messages[:] = [tool]
                    elif defect == "no-user":
                        messages.remove(user)
                    elif defect == "wrong-user":
                        posts[1][1]["metadata"] = user["content"]
                        user["content"] = "Wrong prompt"
                    elif defect == "user-after-call":
                        messages[:] = [assistant, user, tool]
                    elif defect == "no-call":
                        messages.remove(assistant)
                    elif defect == "no-result":
                        messages.remove(tool)
                    elif defect == "duplicate-call":
                        messages.insert(2, copy.deepcopy(assistant))
                    elif defect == "duplicate-result":
                        messages.append(copy.deepcopy(tool))
                    elif defect == "reordered":
                        messages[:] = [user, tool, assistant]
                    elif client == "fx":
                        call, result = assistant["content"][0], tool["content"][0]
                        if defect == "wrong-id":
                            result["toolCallId"] = "other"
                        elif defect == "wrong-name":
                            call["toolName"] = "write_file"
                        elif defect == "wrong-args":
                            call["input"] = {"path": "other.txt"}
                        elif defect == "invalid-args":
                            call["input"] = '{"path":"evidence.txt"}'
                        else:
                            tool["metadata"] = result["output"]
                            result["output"] = {"type": "text", "value": "wrong"}
                    else:
                        call = assistant["tool_calls"][0]
                        if defect == "wrong-id":
                            tool["tool_call_id"] = "other"
                        elif defect == "wrong-name":
                            call["function"]["name"] = "write"
                        elif defect == "wrong-args":
                            call["function"]["arguments"] = '{"path":"other.txt"}'
                        elif defect == "invalid-args":
                            call["function"]["arguments"] = '{"path":'
                        else:
                            tool["metadata"] = tool["content"]
                            tool["content"] = "wrong"

                with self.subTest(client=client, defect=defect):
                    with self.assertRaises(RuntimeError):
                        self.sample(client, "read", mutate)


class AstraReportTests(unittest.TestCase):
    def test_only_unbilled_setup_can_retry_and_failed_work_is_not_graded(self):
        with patch.object(sys, "path", [str(Path(__file__).parent / "luna"), *sys.path]):
            import official

        with tempfile.TemporaryDirectory() as tmp, redirect_stdout(io.StringIO()):
            root = Path(tmp)
            (root / "after").write_bytes(b"test client")
            (root / "instruction.md").write_text("offline fixture")
            (root / "task.toml").write_text('''
[task]
name = "swebench-pro/example"
[environment]
docker_image = "ghcr.io/scaleapi/swe-bench_pro-v2:example"
cpus = 1
memory_mb = 128
[agent]
network_mode = "no-network"
timeout_sec = 10
''')
            with sqlite3.connect(root / "usage.db") as db:
                db.execute("CREATE TABLE calls (trial, charge)")
            args = SimpleNamespace(batch="check", task=root, grade_only=False, generate_only=True)
            folder = root / "runs" / f"check.pro.{root.name}.candidate.1"
            image = "fixture"

            def docker(*argv):
                if argv[1] == "image":
                    return image
                if argv[1] == "run":
                    return "container"
                if "rev-parse" in argv:
                    return "base"
                return ""

            def fail(*argv):
                log = folder / "cli.log"
                with log.open("x") as stream:
                    stream.write("startup")
                if not list(folder.glob("startup-*")):
                    raise RuntimeError("setup")
                with db:
                    db.execute("INSERT INTO calls VALUES (?, 17)", (folder.name,))
                raise RuntimeError("provider")

            def diff(argv, *, stdout, **kwargs):
                stdout.write(b"recovered bytes")

            with patch.multiple(official, ROOT=root, WORK=root, output=docker, execute=fail), \
                    patch.object(official.sp, "run", diff), patch.dict(os.environ, TK_BENCH_ROOT=tmp):
                with self.assertRaisesRegex(RuntimeError, "setup"):
                    official.trial(args, "candidate", 1)
                image = "replaced"
                with self.assertRaisesRegex(RuntimeError, "different experiment"):
                    official.trial(args, "candidate", 1)
                image = "fixture"
                with self.assertRaisesRegex(RuntimeError, "provider"):
                    official.trial(args, "candidate", 1)
                self.assertEqual(next(folder.glob("startup-*/cli.log")).read_text(), "startup")
                self.assertEqual((folder / "failed.patch").read_bytes(), b"recovered bytes")
                self.assertEqual(json.loads((folder / "failure.json").read_text())["charge"], 17)
                self.assertFalse((folder / "generation.json").exists())
                self.assertFalse((folder / "result.json").exists())
                with self.assertRaisesRegex(RuntimeError, "previous spend"):
                    official.trial(args, "candidate", 1)
            db.close()

    def test_pro_pass_requires_matching_reward_and_all_required_tests(self):
        with patch.object(sys, "path", [str(Path(__file__).parent / "luna"), *sys.path]):
            from official_grade import verified_trial

        def save(path, **fields):
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(json.dumps(fields))

        with tempfile.TemporaryDirectory() as folder:
            run = Path(folder)
            root = run / "grade/trial"
            verifier = root / "verifier"
            source = run / "reference/task/agent/model.patch"
            source.parent.mkdir(parents=True)
            source.touch()
            save(root / "agent/replay.json", task="task", patch=None)
            save(run / "tests/config.json", fail_to_pass="['new']", pass_to_pass=["existing"])
            save(
                run / "grade/result.json",
                finished_at="done",
                n_total_trials=1,
                stats=dict(n_completed_trials=1, n_errored_trials=0),
            )
            save(
                root / "result.json",
                finished_at="done",
                exception_info=None,
                task_name="task",
                task_id=dict(path=folder),
                verifier_result=dict(rewards=dict(reward=1)),
            )
            new = dict(name="new", status="PASSED")
            existing = dict(name="existing", status="PASSED")
            optional = dict(name="optional", status="FAILED")
            save(verifier / "output.json", tests=[new, existing, optional])
            (verifier / "reward.txt").write_text("1")
            (verifier / "test-stdout.txt").write_text("RESULT: PASSED\n")
            verified_trial(run, "pro", "task", b"")

            for reward, tests in (
                (0, [new, existing]),
                (1, [new]),
                (1, [new | {"status": "FAILED"}, existing]),
            ):
                with self.subTest(reward=reward, tests=tests):
                    (verifier / "reward.txt").write_text(str(reward))
                    save(verifier / "output.json", tests=tests)
                    with self.assertRaises(RuntimeError):
                        verified_trial(run, "pro", "task", b"")

    def test_report_skips_only_active_writes(self):
        with patch.object(sys, "path", [str(Path(__file__).parent / "luna"), *sys.path]):
            import official_report

        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder).resolve()
            (root / "usage.db").touch()
            trial = root / "runs/panel2.deep.clack-async-autocomplete-options.tk.1"
            trial.mkdir(parents=True)
            with patch.multiple(official_report, ROOT=root, WORK=root):
                with (trial / "lock").open("a") as writer:
                    fcntl.flock(writer, fcntl.LOCK_EX)
                    (trial / "result.json").touch()
                    self.assertEqual(list(official_report.read("panel2")), [])
                with self.assertRaises(json.JSONDecodeError):
                    list(official_report.read("panel2"))

    def test_interruption_discloses_only_the_original_unfinished_trial(self):
        with patch.object(sys, "path", [str(Path(__file__).parent / "luna"), *sys.path]):
            import official_report

        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder).resolve()
            (root / "usage.db").touch()
            task = "clack-async-autocomplete-options"
            trial = root / f"runs/panel2.deep.{task}.tk.1"
            trial.mkdir(parents=True)
            manifest = json.dumps(dict(suite="deep", task=task, client="tk", repeat=1)).encode()
            (trial / "manifest.json").write_bytes(manifest)
            (trial / "interrupted").write_text(hashlib.sha256(manifest).hexdigest())
            with patch.multiple(official_report, ROOT=root, WORK=root), redirect_stdout(io.StringIO()) as log:
                self.assertEqual(list(official_report.read("panel2")), [])
                self.assertIn(trial.name, log.getvalue())
                self.assertEqual(
                    list(official_report.read("panel2", include_interruptions=True)),
                    [{"interrupted": trial.name}],
                )
                for name in ("generation.json", "result.json"):
                    (trial / name).touch()
                    with self.subTest(name=name), self.assertRaisesRegex(ValueError, "interruption"):
                        list(official_report.read("panel2"))
                    (trial / name).unlink()
                (trial / "manifest.json").write_bytes(manifest + b"\n")
                with self.subTest("changed manifest"), self.assertRaises(ValueError):
                    list(official_report.read("panel2"))
                (trial / "manifest.json").write_bytes(manifest)
                trial.rename(trial.with_name(f"panel2.deep.{task}.tk.2"))
                with self.subTest("wrong round"), self.assertRaises(ValueError):
                    list(official_report.read("panel2"))

    def measurement(self):
        return dict(
            suite="deep",
            task="aiomonitor-task-snapshots-diff",
            repeat=1,
            client="tk",
            binary="a" * 64,
            model="gpt-6.3-astra",
            effort="medium",
            image="fixture",
            base="base",
            prompt="prompt",
            scripts={},
            task_checksum="check",
            patch_bytes=743,
            passed=True,
            exit=0,
            wall_s=54.5,
            timeout_s=10800,
            peak_bytes=1000,
            calls=2,
            attempted=2,
            input=100000,
            cached=20000,
            output=2800,
            estimated_usd=0.92,
        )

    def test_reconciled_report_requires_every_slot_but_scores_only_measurements(self):
        with patch.object(sys, "path", [str(Path(__file__).parent / "luna"), *sys.path]):
            import official_report as report

        rows = [
            dict(self.measurement(), suite=suite, task=task, client=client, repeat=i, binary=client)
            for suite, tasks in (("deep", report.DEEP), ("pro", report.PRO))
            for task in tasks
            for client in report.CLIENTS
            for i in range(1, 6)
        ]
        first, missing, *_ = [r for r in rows if r["task"] == report.PRO[0] and r["client"] == "pi"]
        rows.remove(missing)
        notice = {"interrupted": f"panel2.pro.{report.PRO[0]}.pi.2"}
        first.update(passed=False, wall_s=900)
        for row in rows:
            if row["task"] == report.DEEP[0] and row["client"] == "tk":
                row["wall_s"] = 10 * row["repeat"]
        peer = [r for r in rows if r["task"] == report.DEEP[0] and r["client"] == "pi"]
        peer[0].update(passed=False)
        peer[1].update(exit=1)
        peer[2].update(exit=124, wall_s=10800)
        peer[3].update(wall_s=10801)
        peer[4].update(wall_s=10800)
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "reconciled.jsonl"
            for case, records in (
                ("accounted", [notice, *rows]),
                ("unrecorded", [notice, *rows[1:]]),
                ("duplicate", [notice, notice, *rows[1:]]),
                ("overlap", [notice, missing, *rows[1:]]),
                ("scored interruption", [notice | {"passed": True}, *rows]),
            ):
                path.write_text("\n".join(map(json.dumps, records)))
                with self.subTest(case=case), redirect_stdout(io.StringIO()) as log:
                    if case != "accounted":
                        with self.assertRaises(ValueError):
                            report.report(report.read_results(path))
                        self.assertEqual(log.getvalue(), "")
                        continue
                    report.report(report.read_results(path))
                    output = log.getvalue()
                    self.assertIn(notice["interrupted"], output)
                    self.assertIn("pro: 539/540 graded, 11/12 tasks matched", output)
                    self.assertIn("| pi | 59 | 58 | 0 (0) | 100.00% (100.00%–100.00%) | 54.50 |", output)
                    self.assertIn("111/115 shared successful task/round pairs", output)
                    self.assertIn("| tk | 115/115 | 100.00% | 53.43 | 54.46 |", output)

    def test_report_allows_only_the_recorded_nodebb_runner_transition(self):
        with patch.object(sys, "path", [str(Path(__file__).parent / "luna"), *sys.path]):
            import official_report as report

        before = dict(official="f9a447434074af7acf172147081d470109dbed106887c94234a655b2c372e840", run="fixed")
        after = dict(before, official="d86685ae7a4f502e076ecc5a44dd9e68090ab53f2cb7da9320a85a5e423ed17a")
        scriggo = dict(self.measurement(), task=report.DEEP[4], scripts=before)
        nodebb = dict(self.measurement(), suite="pro", task=report.PRO[4], scripts=after)
        arktype = dict(self.measurement(), task=report.DEEP[5], scripts=after)
        with redirect_stdout(io.StringIO()):
            report.report([nodebb, scriggo, arktype])
            for records in (
                [scriggo, dict(nodebb, scripts=dict(after, run="changed"))],
                [scriggo, dict(nodebb, scripts=dict(after, official="unknown"))],
                [scriggo, nodebb, dict(nodebb, repeat=2, scripts=before)],
                [scriggo, nodebb, dict(arktype, scripts=before)],
                [dict(scriggo, scripts=after), dict(nodebb, scripts=before)],
            ):
                with self.subTest(records=records), self.assertRaises(ValueError):
                    report.report(records)

    def test_offline_report_rejects_relabelled_builds_and_invalid_measurements(self):
        script = Path(__file__).parent / "luna/official_report.py"
        baseline = self.measurement()
        candidate = dict(baseline, client="candidate", binary="b" * 64, patch_bytes=0, passed=False)
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "measurements.jsonl"
            for changes in (
                {},
                {"binary": baseline["binary"]},
                {"estimated_usd": 920000},
                {"wall_s": -1},
                {"patch_bytes": -1},
                {"attempted": 3},
            ):
                with self.subTest(changes=changes):
                    path.write_text(
                        json.dumps(baseline) + "\n" + json.dumps(candidate | changes)
                    )
                    result = subprocess.run(
                        [sys.executable, "-B", script, "--results", path],
                        env=dict(os.environ, TK_BENCH_ASTRA="1", TK_BENCH_ROOT=folder),
                        capture_output=True,
                        text=True,
                    )
                    if changes:
                        self.assertNotEqual(result.returncode, 0)
                        self.assertEqual(result.stdout, "")
                    else:
                        self.assertEqual(result.returncode, 0, result.stderr)
                        self.assertIn("2/540 graded, 0/12 tasks matched", result.stdout)
                        self.assertIn("Empty committed diffs (of which passed): candidate 1 (0)", result.stdout)


if __name__ == "__main__":
    unittest.main()
