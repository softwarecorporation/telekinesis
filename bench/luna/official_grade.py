"""Grade a captured git diff locally with the suite's official Docker verifier."""

import ast
import json
import os
from pathlib import Path
import shutil
import subprocess as sp
import tempfile
import tomllib


def replay_source(run, suite, task_name):
    return run / 'model.patch' if suite == 'deep' else run / 'reference' / task_name / 'agent/model.patch'


def pro_test_names(names):
    # Pro fixtures contain both lists and serialized Python lists of strings.
    if isinstance(names, str):
        names = ast.literal_eval(names)
    if not isinstance(names, list) or not all(isinstance(n, str) and n.strip() for n in names):
        raise ValueError('expected a list of Pro test names')
    return set(names)


def pro_test_statuses(required, tests):
    # Jest and Mocha can emit several cases with the same display name.
    observed = {}
    for test in tests:
        name = test['name']
        if name in required and observed.setdefault(name, test['status']) != test['status']:
            raise ValueError(f'conflicting results for required test: {name}')
    if missing := required - observed.keys():
        raise ValueError(f'{len(missing)} required tests not reported')
    return observed


def required_tests(trial, suite):
    config = json.loads((Path(trial['task_id']['path']) / 'tests/config.json').read_text())
    if suite == 'deep':
        if not any(name.strip() for name in config['f2p_node_ids']):
            raise RuntimeError('DeepSWE requires at least one fail-to-pass test')
        return {f'[{bucket}] {name.strip()}' for bucket in ('f2p', 'p2p')
                for name in config[bucket + '_node_ids'] if name.strip()}
    return pro_test_names(config['fail_to_pass']) | pro_test_names(config['pass_to_pass'])


def grade(task: Path, patch: Path, folder: Path, suite: str) -> bool:
    if suite not in ('deep', 'pro'):
        raise ValueError(f'Unknown suite: {suite}')
    task = task.resolve(strict=True)
    folder.mkdir(parents=True, exist_ok=True)
    run = Path(tempfile.mkdtemp(prefix=f'{suite}-', dir=folder.resolve()))
    job = run / 'grade'
    source = replay_source(run, suite, task.name)
    env = {k: os.environ[k] for k in ('PATH', 'HOME', 'DOCKER_HOST', 'DOCKER_CONTEXT') if k in os.environ}
    env['PYTHONDONTWRITEBYTECODE'] = '1'
    if suite == 'deep':
        config = tomllib.loads((task / 'task.toml').read_text())
        if config['verifier']['environment_mode'] != 'separate':
            raise ValueError('DeepSWE requires a separate verifier')
        env.update(PYTHONPATH=str(Path(__file__).resolve().parent), DOCKER_DEFAULT_PLATFORM='linux/amd64')
        cmd = ['pier', 'run', '--agent-import-path', 'pier_replay:ReplayAgent',
               '--ak', f'patch={source}', '--ak', f"base={config['metadata']['base_commit_hash']}"]
    else:
        # Official V2 replay looks up instance_*/result.json in a source job.
        reference = run / 'reference' / task.name
        source.parent.mkdir(parents=True)
        (reference / 'result.json').write_text(json.dumps({'task_name': task.name}))
        env['PYTHONPATH'] = str(task.parents[1] / 'tooling')
        cmd = ['harbor', 'run', '-a', 'patch_replay:PatchReplayAgent', '--model', 'replay',
               '--ak', f'source_job={reference.parent}']
    shutil.copyfile(patch, source)
    with (run / 'cli.log').open('w') as log:
        sp.run([*cmd, '-p', task, '--jobs-dir', run, '--job-name', job.name, '--max-retries', '0'],
               cwd=run, env=env, stdout=log, stderr=sp.STDOUT, check=True)
    trial = verified_trial(run, suite, task.name, patch.read_bytes())
    (folder / 'accepted_job').write_text(run.name)
    return bool(trial['verifier_result']['rewards']['reward'])


def verified_trial(run: Path, suite: str, task_name: str, patch: bytes, *, tasks_root: Path | None = None) -> dict:
    source = replay_source(run, suite, task_name)
    if source.read_bytes() != patch:
        raise RuntimeError(f'Replay source differs from generated patch: {run}')
    job = run / 'grade'
    result = json.loads((job / 'result.json').read_text())
    stats = result['stats']
    if (not result['finished_at'] or result['n_total_trials'] != 1
            or stats['n_completed_trials'] != 1 or stats['n_errored_trials']):
        raise RuntimeError(f'Incomplete or failed job: {job}')
    trial_path, = job.glob('*/result.json')
    trial = json.loads(trial_path.read_text())
    if (trial['exception_info'] is not None or not trial['finished_at']
            or trial['task_name'].split('/')[-1] != task_name):
        raise RuntimeError(f'Failed trial: {trial_path}')
    if tasks_root is not None:
        if suite != 'deep' or Path(trial['task_id']['path']).name != task_name:
            raise ValueError(f'Unexpected task path: {trial_path}')
        trial['task_id']['path'] = str(tasks_root / task_name)
    rewards = trial['verifier_result']['rewards']
    reward = rewards['reward']
    if type(reward) not in (int, float) or reward not in (0, 1):
        raise RuntimeError(f'Invalid reward {reward!r}: {trial_path}')

    root = trial_path.parent
    verifier = root / 'verifier'
    output = (verifier / 'test-stdout.txt').read_text(errors='replace')
    if suite == 'deep':
        raw = json.loads((verifier / 'reward.json').read_text())['reward']
        collected = root / 'artifacts/model.patch'
        marker = 'model.patch applied' if patch else 'no model.patch submitted'
        if rewards.get('apply_failed') and reward == 0:
            marker = 'model.patch failed to apply'
        if marker not in output or collected.read_bytes() != patch:
            raise RuntimeError(f'DeepSWE patch not reproduced: {root}')
        if reward:
            tests = json.loads((verifier / 'ctrf.json').read_text())['results']['tests']
    else:
        raw = float((verifier / 'reward.txt').read_text())
        replay = json.loads((root / 'agent/replay.json').read_text())
        expected = str(source) if patch else None
        if (replay['task'] != task_name or replay['patch'] != expected
                or (expected and replay['apply_rc'] != 0)):
            raise RuntimeError(f'Pro patch replay failed: {root}')
        marker = 'RESULT: PASSED' if reward else 'RESULT: FAILED'
        tests = json.loads((verifier / 'output.json').read_text())['tests']
        if marker not in output.splitlines() or not tests:
            raise RuntimeError(f'Pro verifier did not complete: {root}')
    if type(raw) not in (int, float) or raw != reward:
        raise RuntimeError(f'Raw reward differs from trial: {root}')
    if reward:
        required = required_tests(trial, suite)
        if suite == 'pro':
            try:
                observed = pro_test_statuses(required, tests)
            except ValueError as exc:
                raise RuntimeError(f'Invalid Pro pass: {root}: {exc}') from exc
            complete = all(status == 'PASSED' for status in observed.values())
        else:
            passed = {t['name'] for t in tests if t['status'] == 'passed'}
            complete = passed == required and len(tests) == len(required)
        if not required or not complete:
            raise RuntimeError(f'Pass without all required tests: {root}')
    return trial
