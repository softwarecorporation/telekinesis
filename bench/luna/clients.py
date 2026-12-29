"""Linux ARM64 clients for fresh, networkless containers.

Run `python3 bench/luna/clients.py` on the host to install the pinned releases.
The meter forces reasoning effort to none, including for Chat clients that
disable reasoning by omitting the field.
"""

import json
import shlex
from pathlib import Path

HOME = Path('/tmp/agent')
MODEL = 'gpt-6-luna'
QUALIFIED = 'luna/' + MODEL


def command(name, base_url, token, prompt):
    path = None
    env = dict(HOME=str(HOME), NO_COLOR='1', LUNA_TOKEN=token, SHELL='/bin/bash')
    binary = '/opt/clients/' + name
    if name in ('pikachu', 'pi', 'omp'):
        model = dict(id=MODEL, contextWindow=128000, maxTokens=16384)
        provider = dict(api='openai-completions', baseUrl=base_url, models=[model])
        if name == 'pikachu':
            provider['apiKeyEnv'] = 'LUNA_TOKEN'
            env['PIKACHU_UPDATE_CHECK'] = 'off'
            path = '.pikachu/models.json'
            args = ['--no-save', '--no-undo', '--yolo', '-p', 'luna', '-m', MODEL, '-e', 'default']
        else:
            provider['apiKey'] = token
            model['reasoning'] = False
            env.update(PI_OFFLINE='1', PI_TELEMETRY='0')
            path = '.pi/agent/models.json' if name == 'pi' else '.omp/agent/models.yml'
            args = ['-p', '--no-session', '--model', QUALIFIED, '--thinking', 'off']
            if name == 'pi':
                binary += '/pi'
            else:
                args.append('--no-title')
        data = json.dumps(dict(providers=dict(luna=provider)))
    elif name == 'crush':
        model = dict(id=MODEL, name=MODEL, context_window=128000, default_max_tokens=16384)
        provider = dict(type='openai-compat', base_url=base_url, api_key=token, models=[model])
        options = dict(disable_provider_auto_update=True, disable_metrics=True)
        path = '.config/crush/crush.json'
        data = json.dumps(dict(providers=dict(luna=provider), options=options))
        args = ['run', '--quiet', '--yolo', '--model', QUALIFIED, '--small-model', QUALIFIED]
    elif name == 'codex':
        env['CODEX_HOME'] = str(HOME)
        path = 'config.toml'
        data = f'''model_provider = "luna"
model_reasoning_effort = "none"
approval_policy = "never"
web_search = "disabled"
check_for_update_on_startup = false
[analytics]
enabled = false
[model_providers.luna]
name = "luna"
base_url = {json.dumps(base_url)}
env_key = "LUNA_TOKEN"
wire_api = "responses"
'''
        args = [
            'exec',
            '--skip-git-repo-check',
            '--ephemeral',
            '--sandbox',
            'danger-full-access',
            '-m',
            MODEL,
        ]
    elif name == 'fx':
        env.update(FX_DISABLE_KEYCHAIN='1', FX_AUTO_UPGRADE='0')
        provider = dict(
            protocol='openai-chat-completions', base_url=base_url, auth=dict(type='bearer', env='LUNA_TOKEN')
        )
        path = '.fx/settings.json'
        data = json.dumps(dict(provider='luna', providers=dict(luna=provider), models=dict(luna=MODEL)))
        args = ['ask', '--no-save', '--full-access', '--provider', 'luna', '--model', MODEL]
    elif name == 'opencode':
        provider = dict(
            npm='@ai-sdk/openai-compatible',
            name='Luna',
            options=dict(baseURL=base_url, apiKey=token),
            models={MODEL: dict(name=MODEL)},
        )
        env['OPENCODE_CONFIG_CONTENT'] = json.dumps(
            dict(
                autoupdate=False,
                enabled_providers=['luna'],
                provider=dict(luna=provider),
                model=QUALIFIED,
                small_model=QUALIFIED,
            )
        )
        for flag in ('AUTOUPDATE', 'MODELS_FETCH', 'PROJECT_CONFIG', 'FILEWATCHER', 'FFF'):
            env['OPENCODE_DISABLE_' + flag] = '1'
        args = ['run', '--standalone', '--auto', '--title', 'Luna', '-m', QUALIFIED]
    else:
        raise ValueError(name)
    argv = [binary, *args, prompt]
    if path:
        target = HOME / path
        setup = f'''mkdir -p {target.parent}; printf %s {shlex.quote(data)} > {target}; exec "$@"'''
        argv = ['/bin/sh', '-ec', setup, name, *argv]
    return argv, env


# Destination, repository, tag, asset, extracted member, SHA-256.
RELEASES = [
    (
        'pikachu',
        'govijr/Pikachu',
        'v1.0.1',
        'pikachu-linux-arm64.tar.gz',
        'pikachu/bin/pikachu',
        'b8aa0e559bd59120b62f55d1c4ab2ea055c4412c135b0698555fb9530c566527',
    ),
    (
        'crush',
        'charmbracelet/crush',
        'v1.2.0',
        'crush_1.2.0_Linux_arm64.tar.gz',
        'crush_1.2.0_Linux_arm64/crush',
        'd091fecd3ce7cce55cc61d5392b6bf35108926e1fb6e81a9a291f405dd1ed699',
    ),
    (
        'codex',
        'openai/codex',
        'rust-v0.180.0',
        'codex-aarch64-unknown-linux-musl.tar.gz',
        'codex-aarch64-unknown-linux-musl',
        '4ed8e88d543f90fb5d695303f739f3ec50a515cf1d8cf04f6c24e3d5c9b7409c',
    ),
    (
        'codex-code-mode-host',
        'openai/codex',
        'rust-v0.180.0',
        'codex-code-mode-host-aarch64-unknown-linux-musl.tar.gz',
        'codex-code-mode-host-aarch64-unknown-linux-musl',
        'e8bf862489d767f387807ddfd3b1c2c5fd51ecfba38d9fc432a35c83b92590e8',
    ),
    (
        'pi',
        'earendil-works/pi',
        'v1.11.0',
        'pi-linux-arm64.tar.gz',
        'pi',
        'd13dfb0ea87bbac2b740b7a290e44aeded314aef8376a709cb01254528186ca9',
    ),
    (
        'opencode',
        'anomalyco/opencode',
        'v2.6.7',
        'opencode-linux-arm64.tar.gz',
        'opencode',
        '0dfa90d9c80b232d017b6d14432306e47ed491eb9e99efdf2a8c2b4e261ee184',
    ),
    (
        'fx',
        'vercel-labs/fx',
        'v0.0.21',
        'fx-linux-aarch64.tar.gz',
        'fx',
        '4577b9ee7bdd052a4ff77301b7205ddf39fad1ad7060a1535e9a9b18ef015bfa',
    ),
    (
        'omp',
        'can1357/oh-my-pi',
        'v19.8.14',
        'omp-linux-arm64',
        None,
        '443d295404a20375635343310c8d74aa1edb95f807e10b70ff26416da48a2432',
    ),
]


def install():
    import hashlib
    import subprocess
    import tempfile

    root = Path(__file__).resolve().parents[2] / '.amp/in/luna/clients'
    root.mkdir(parents=True, exist_ok=True)
    for name, repo, tag, asset, member, digest in RELEASES:
        print(name, tag, flush=True)
        url = f'https://github.com/{repo}/releases/download/{tag}/{asset}'
        with tempfile.TemporaryDirectory(dir=root) as tmp:
            archive = Path(tmp) / asset
            subprocess.run(['curl', '-qfsSL', '--retry', '2', url, '-o', archive], check=True)
            with archive.open('rb') as stream:
                if hashlib.file_digest(stream, 'sha256').hexdigest() != digest:
                    raise ValueError(f'checksum mismatch for {asset}')
            if name == 'pi':
                # Pi needs its sibling assets, docs and native libraries.
                subprocess.run(['tar', 'xzf', archive, '-C', root, member], check=True)
            else:
                if member:
                    subprocess.run(['tar', 'xzf', archive, '-C', tmp, member], check=True)
                binary = Path(tmp) / (member or asset)
                binary.chmod(0o755)
                binary.replace(root / name)


if __name__ == '__main__':
    install()
