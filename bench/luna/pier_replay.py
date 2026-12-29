"""Local replay agent for Pier's separate DeepSWE verifier."""

from pathlib import Path
import shlex

from pier.agents.base import BaseAgent


class ReplayAgent(BaseAgent):
    def __init__(self, *args, patch, base, **kwargs):
        super().__init__(*args, **kwargs)
        self.patch = Path(patch)
        self.base = base

    @staticmethod
    def name():
        return 'committed-replay'

    def version(self):
        return '1.0.0'

    async def setup(self, environment):
        pass

    async def run(self, instruction, environment, context):
        command = f'cd /app && git config --global --add safe.directory /app && git reset --hard {shlex.quote(self.base)}'
        if self.patch.stat().st_size:
            await environment.upload_file(source_path=self.patch, target_path='/tmp/replay.patch')
            command += (' && git apply --index /tmp/replay.patch'
                        ' && git -c user.name=Replay -c user.email=replay@example.invalid commit -m Replay')
        result = await environment.exec(command=command, timeout_sec=300)
        (self.logs_dir / 'replay.log').write_text((result.stdout or '') + (result.stderr or ''))
        if result.return_code != 0:
            raise RuntimeError(f'Patch replay failed: {self.logs_dir}/replay.log')
