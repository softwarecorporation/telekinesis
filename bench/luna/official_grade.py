"""Grade a captured git diff locally with the suite's official Docker verifier."""

import json
import os
from pathlib import Path
import shutil
import subprocess as sp
import tempfile
import tomllib


def grade(task: Path, patch: Path, folder: Path, suite: str) -> bool:
    if suite not in ('deep', 'pro'):
        raise ValueError(f'Unknown suite: {suite}')
    task = task.resolve(strict=True)
    folder.mkdir(parents=True, exist_ok=True)
    run = Path(tempfile.mkdtemp(prefix=f'{suite}-', dir=folder.resolve()))
    job = run / 'grade'
    env = {k: os.environ[k] for k in ('PATH', 'HOME', 'DOCKER_HOST', 'DOCKER_CONTEXT') if k in os.environ}
    env['PYTHONDONTWRITEBYTECODE'] = '1'
    if suite == 'deep':
        config = tomllib.loads((task / 'task.toml').read_text())
        if config['verifier']['environment_mode'] != 'separate':
            raise ValueError('DeepSWE requires a separate verifier')
        source = run / 'model.patch'
        env.update(PYTHONPATH=str(Path(__file__).resolve().parent), DOCKER_DEFAULT_PLATFORM='linux/amd64')
        cmd = ['pier', 'run', '--agent-import-path', 'pier_replay:ReplayAgent',
               '--ak', f'patch={source}', '--ak', f"base={config['metadata']['base_commit_hash']}"]
    else:
        # Official V2 replay looks up instance_*/result.json in a source job.
        reference = run / 'reference' / task.name
        source = reference / 'agent/model.patch'
        source.parent.mkdir(parents=True)
        (reference / 'result.json').write_text(json.dumps({'task_name': task.name}))
        env['PYTHONPATH'] = str(task.parents[1] / 'tooling')
        cmd = ['harbor', 'run', '-a', 'patch_replay:PatchReplayAgent', '--model', 'replay',
               '--ak', f'source_job={reference.parent}']
    shutil.copyfile(patch, source)
    with (run / 'cli.log').open('w') as log:
        sp.run([*cmd, '-p', task, '--jobs-dir', run, '--job-name', job.name, '--max-retries', '0'],
               cwd=run, env=env, stdout=log, stderr=sp.STDOUT, check=True)

    result = json.loads((job / 'result.json').read_text())
    stats = result['stats']
    if (not result['finished_at'] or result['n_total_trials'] != 1
            or stats['n_completed_trials'] != 1 or stats['n_errored_trials']):
        raise RuntimeError(f'Incomplete or failed job: {job}')
    trial_path, = job.glob('*/result.json')
    trial = json.loads(trial_path.read_text())
    if trial['exception_info'] is not None or not trial['finished_at']:
        raise RuntimeError(f'Failed trial: {trial_path}')
    rewards = trial['verifier_result']['rewards']
    reward = rewards['reward']
    if type(reward) not in (int, float) or reward not in (0, 1):
        raise RuntimeError(f'Invalid reward {reward!r}: {trial_path}')

    root = trial_path.parent
    output = (root / 'verifier/test-stdout.txt').read_text(errors='replace')
    if suite == 'deep':
        collected = root / 'artifacts/model.patch'
        marker = 'model.patch applied' if source.stat().st_size else 'no model.patch submitted'
        if rewards.get('apply_failed') and reward == 0:
            marker = 'model.patch failed to apply'
        if marker not in output or collected.read_bytes() != source.read_bytes():
            raise RuntimeError(f'DeepSWE patch not reproduced: {root}')
    else:
        replay = json.loads((root / 'agent/replay.json').read_text())
        expected = str(source) if source.stat().st_size else None
        if (replay['task'] != task.name or replay['patch'] != expected
                or (expected and replay['apply_rc'] != 0)):
            raise RuntimeError(f'Pro patch replay failed: {root}')
        marker = 'RESULT: PASSED' if reward else 'RESULT: FAILED'
        tests = json.loads((root / 'verifier/output.json').read_text())['tests']
        if marker not in output.splitlines() or (reward and not tests):
            raise RuntimeError(f'Pro verifier did not complete: {root}')
        if not tests:
            print(f'Official zero with no parsed tests; inspect {root}', flush=True)
    return bool(reward)
