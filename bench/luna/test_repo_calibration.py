from contextlib import redirect_stdout
from hashlib import sha256
from io import StringIO
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from repo_calibration import Calibration, NoRedirect
from repo_generation import quartet
from repo_preflight import InvalidCall, OutputLimit, reply


class CalibrationTests(unittest.TestCase):
    @patch('repo_generation.grade', return_value=True)
    @patch('repo_generation.Repository')
    @patch('repo_generation.trial')
    def test_grade_only_never_fills_missing_generations_or_needs_plan_access(self, trial, repo, grade):
        def generate(client, clients, run, repository, model):
            self.assertEqual(run.model, model)
            (runs / f'fixture.{client}/model.patch').write_bytes(b'edit')
            if trial.call_count == 1:
                repo.return_value.image = 'sha256:changed'
            return dict(client=client, task='fixture', model=model, binary=sha256(client.encode()).hexdigest(),
                        image='original', status='completed', patch_sha256=sha256(b'edit').hexdigest())

        trial.side_effect = generate
        with TemporaryDirectory() as tmp, redirect_stdout(StringIO()):
            root = Path(tmp)
            task, clients, lib, runs = (root / name for name in ('fixture', 'clients', 'lib', 'runs'))
            for folder in (task, clients, lib):
                folder.mkdir()
            (task / 'instruction.md').write_text('Edit')
            for name in ('tk', 'fx', 'opencode', 'codex', 'codex-code-mode-host'):
                (clients / name).write_text(name)
            manifest = root / 'manifest.json'
            manifest.write_text(json.dumps({'panels': [[{'task': 'fixture', 'hashes': {}}]]}))
            args = task, clients, lib, runs, manifest
            frozen = dict(MANIFEST_SHA=sha256(manifest.read_bytes()).hexdigest())
            with patch.dict('sys.modules', holdout=type('Fixture', (), frozen)), patch.dict(os.environ, {}, clear=True):
                with self.assertRaisesRegex(ValueError, 'all four'):
                    quartet(*args, 'grade')
                with patch.dict(os.environ, ZAI_CODING_PLAN_KEY='fixture'):
                    repo.return_value.image = 'sha256:original'
                    with self.assertRaisesRegex(ValueError, 'image changed'):
                        quartet(*args, 'generate')
                    with self.assertRaisesRegex(ValueError, 'image changed'):
                        quartet(*args, 'generate')
                    self.assertEqual(len(list(runs.glob('*/started'))), 1)
                    with self.assertRaisesRegex(ValueError, 'incompatible saved generation'):
                        quartet(*args, 'generate', model='glm-5.3-flash')
                    self.assertEqual(trial.call_count, 1)
                    repo.return_value.image = 'sha256:original'
                    quartet(*args, 'generate')
                self.assertEqual(len(list(runs.glob('*/generation.json'))), 4)
                self.assertFalse(list(runs.glob('*/result.json')))
                repo.return_value.image = 'sha256:changed'
                with self.assertRaisesRegex(ValueError, 'image changed'):
                    quartet(*args, 'grade')
                repo.return_value.image = 'sha256:original'
                quartet(*args, 'grade')
                self.assertEqual(len(list(runs.glob('*/result.json'))), 4)
                self.assertEqual(trial.call_count, 4)
                self.assertEqual(grade.call_count, 4)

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
    def test_repeated_commands_share_a_digest_without_recording_contents(self, opener, clock):
        run = Calibration('local-test-key')
        response = opener.return_value.open.return_value.__enter__.return_value
        for cmd in ('cat loader.py', 'cat layers.py', 'cat loader.py'):
            fn = dict(name='shell', arguments=json.dumps(dict(command=cmd)))
            response.read.return_value = json.dumps(dict(
                model='glm-5.3', usage=dict(prompt_tokens=123, completion_tokens=17),
                choices=[dict(finish_reason='tool_calls', message=dict(tool_calls=[dict(function=fn)]))])).encode()
            self.assertEqual(run.next_command('tk', {'messages': []}), cmd)
        digests = {cmd: sha256(cmd.encode()).hexdigest()
                   for cmd in ('cat loader.py', 'cat layers.py')}
        self.assertEqual(run.turns, [
            dict(plan_s=s, finish='tool_calls', command_id=i, command_sha256=digests[cmd])
            for s, i, cmd in [(1, 1, 'cat loader.py'), (3, 2, 'cat layers.py'), (2, 1, 'cat loader.py')]])
        self.assertNotIn('cat loader.py', json.dumps(run.turns))

    @patch('repo_calibration.build_opener')
    def test_multiple_calls_share_one_response_and_only_first_reaches_client(self, opener):
        response = opener.return_value.open.return_value.__enter__.return_value
        calls = [dict(function=dict(name='shell', arguments=json.dumps(dict(command=cmd))))
                 for cmd in ('cat loader.py', 'cat layers.py')]
        response.read.return_value = json.dumps(dict(
            model='glm-5.3', usage=dict(prompt_tokens=126, completion_tokens=50),
            choices=[dict(finish_reason='tool_calls', message=dict(tool_calls=calls))])).encode()
        run = Calibration('local-test-key')
        body = dict(model='glm-5.3', stream=False, tools=[dict(function=dict(name='shell'))],
                    messages=[dict(role='user', content=run.prompt)])
        _, data = reply('opencode', '/v1/chat/completions', body, 0, None, run)
        call, = json.loads(data)['choices'][0]['message']['tool_calls']
        self.assertEqual(json.loads(call['function']['arguments']), {'command': 'cat loader.py'})
        self.assertEqual(run.usage, [[126, 50]])
        self.assertEqual(run.turns[0]['extra_calls'], 1)

    @patch('repo_calibration.build_opener')
    def test_codex_shell_history_and_usage_cross_the_plan_bridge(self, opener):
        run = Calibration('local-test-key', 'glm-5.3-flash')
        run.prompt = 'Read loader.py.\nCommit the fix.\n'
        body = dict(model='glm-5.3-flash', tools=[dict(type='function', name='exec_command')], input=[
            dict(type='message', role='user', content=[dict(type='input_text', text=run.prompt)]),
            dict(type='function_call', call_id='x', name='exec_command', arguments='{"cmd":"ls"}'),
            dict(type='function_call_output', call_id='x', output='loader.py'),
        ])
        response = opener.return_value.open.return_value.__enter__.return_value
        response.read.return_value = json.dumps(dict(
            model='glm-5.3-flash', usage=dict(prompt_tokens=123, completion_tokens=17),
            choices=[dict(finish_reason='stop', message=dict(content='Finished.'))])).encode()
        _, stream = reply('codex', '/v1/responses', body, 1, None, run, model=run.model)
        request = opener.return_value.open.call_args.args[0]
        self.assertEqual(request.full_url, 'https://api.z.ai/api/coding/paas/v4/chat/completions')
        self.assertIsInstance(opener.call_args.args[1], NoRedirect)
        self.assertNotIn(b'local-test-key', request.data)
        sent = json.loads(request.data)
        self.assertEqual(sent['model'], 'glm-5.3-flash')
        self.assertEqual([tool['function']['name'] for tool in sent['tools']], ['shell'])
        call, result = sent['messages'][-2:]
        fn = call['tool_calls'][0]['function']
        self.assertEqual(fn['name'], 'shell')
        self.assertEqual(json.loads(fn['arguments']), {'command': 'ls'})
        self.assertEqual(result, dict(role='tool', tool_call_id='x', content='loader.py'))
        completed = json.loads(stream.strip().splitlines()[-1].removeprefix(b'data: '))['response']
        self.assertEqual(completed['model'], 'glm-5.3-flash')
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
    def test_malformed_shell_arguments_count_without_dispatch(self, opener):
        response = opener.return_value.open.return_value.__enter__.return_value
        for arguments in ('{"command": "git add', '[]', '{}', '{"command":null}', '{"command":"  "}'):
            with self.subTest(arguments=arguments):
                run = Calibration('local-test-key')
                response.read.return_value = json.dumps(dict(
                    model=run.model, usage=dict(prompt_tokens=700, completion_tokens=123),
                    choices=[dict(finish_reason='tool_calls', message=dict(tool_calls=[
                        dict(function=dict(name='shell', arguments=arguments))]))])).encode()
                with self.assertRaises(InvalidCall):
                    run.next_command('codex', {'input': []})
                self.assertEqual(run.usage, [[700, 123]])
                self.assertNotIn('command_id', run.turns[0])

    @patch('repo_calibration.build_opener')
    def test_no_fallback_on_plan_failure(self, opener):
        opener.return_value.open.side_effect = TimeoutError
        with self.assertRaises(TimeoutError):
            Calibration('local-test-key').next_command('tk', {'messages': []})
        opener.return_value.open.assert_called_once()
