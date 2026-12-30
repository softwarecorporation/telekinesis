import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from repo_calibration import Calibration, NoRedirect
from repo_generation import quartet
from repo_preflight import OutputLimit, reply


class CalibrationTests(unittest.TestCase):
    def test_changed_campaign_stops_before_starting_another_task(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            clients = root / 'clients'
            clients.mkdir()
            for name in ('tk', 'fx', 'opencode', 'codex', 'codex-code-mode-host'):
                (clients / name).write_text(name)
            lib = root / 'lib'
            lib.mkdir()
            saved = root / 'runs/previous.codex'
            saved.mkdir(parents=True)
            (saved / 'started').touch()
            with self.assertRaisesRegex(ValueError, 'interrupted'):
                quartet(root / 'next', clients, lib, saved.parent, None)
            (saved / 'generation.json').write_text(json.dumps(dict(
                task='previous', client='codex', scripted=True, protocol='old', binary='old')))
            with self.assertRaisesRegex(ValueError, 'incompatible'):
                quartet(root / 'next', clients, lib, saved.parent, None)
            self.assertEqual(list(saved.parent.iterdir()), [saved])

    @patch('repo_calibration.time.monotonic', side_effect=[0, 1, 2, 5, 6, 8])
    @patch('repo_calibration.build_opener')
    def test_repeated_commands_have_local_ids_without_recording_contents(self, opener, clock):
        run = Calibration('local-test-key')
        response = opener.return_value.open.return_value.__enter__.return_value
        for cmd in ('cat loader.py', 'cat layers.py', 'cat loader.py'):
            fn = dict(name='shell', arguments=json.dumps(dict(command=cmd)))
            response.read.return_value = json.dumps(dict(
                model='glm-5.3', usage=dict(prompt_tokens=123, completion_tokens=17),
                choices=[dict(finish_reason='tool_calls', message=dict(tool_calls=[dict(function=fn)]))])).encode()
            self.assertEqual(run.next_command('tk', {'messages': []}), cmd)
        self.assertEqual(run.turns, [dict(plan_s=s, finish='tool_calls', command_id=i)
                                     for s, i in [(1, 1), (3, 2), (2, 1)]])

    @patch('repo_calibration.build_opener')
    def test_codex_shell_history_and_usage_cross_the_plan_bridge(self, opener):
        run = Calibration('local-test-key')
        run.prompt = 'Read loader.py.\nCommit the fix.\n'
        body = dict(model='glm-5.3', tools=[dict(type='function', name='exec_command')], input=[
            dict(type='message', role='user', content=[dict(type='input_text', text=run.prompt)]),
            dict(type='function_call', call_id='x', name='exec_command', arguments='{"cmd":"ls"}'),
            dict(type='function_call_output', call_id='x', output='loader.py'),
        ])
        response = opener.return_value.open.return_value.__enter__.return_value
        response.read.return_value = json.dumps(dict(
            model='glm-5.3', usage=dict(prompt_tokens=123, completion_tokens=17),
            choices=[dict(finish_reason='stop', message=dict(content='Finished.'))])).encode()
        _, stream = reply('codex', '/v1/responses', body, 1, None, run)
        request = opener.return_value.open.call_args.args[0]
        self.assertEqual(request.full_url, 'https://api.z.ai/api/coding/paas/v4/chat/completions')
        self.assertIsInstance(opener.call_args.args[1], NoRedirect)
        self.assertNotIn(b'local-test-key', request.data)
        sent = json.loads(request.data)
        self.assertEqual([tool['function']['name'] for tool in sent['tools']], ['shell'])
        call, result = sent['messages'][-2:]
        fn = call['tool_calls'][0]['function']
        self.assertEqual(fn['name'], 'shell')
        self.assertEqual(json.loads(fn['arguments']), {'command': 'ls'})
        self.assertEqual(result, dict(role='tool', tool_call_id='x', content='loader.py'))
        completed = json.loads(stream.strip().splitlines()[-1].removeprefix(b'data: '))['response']
        self.assertEqual(completed['usage']['total_tokens'], 140)
        self.assertEqual(completed['output'][0]['content'][0]['text'], 'Finished.')

    @patch('repo_calibration.build_opener')
    def test_truncated_shell_call_counts_usage_without_running(self, opener):
        run = Calibration('local-test-key')
        response = opener.return_value.open.return_value.__enter__.return_value
        response.read.return_value = json.dumps(dict(
            model='glm-5.3', usage=dict(prompt_tokens=700, completion_tokens=2048),
            choices=[dict(finish_reason='length', message=dict(tool_calls=[
                dict(function=dict(name='shell', arguments='{"command":"git add'))]))])).encode()
        with self.assertRaises(OutputLimit):
            run.next_command('tk', {'messages': []})
        self.assertEqual(run.usage, [[700, 2048]])
        self.assertFalse(run.finished)

    @patch('repo_calibration.build_opener')
    def test_no_fallback_on_plan_failure(self, opener):
        opener.return_value.open.side_effect = TimeoutError
        with self.assertRaises(TimeoutError):
            Calibration('local-test-key').next_command('tk', {'messages': []})
        opener.return_value.open.assert_called_once()
