"""Offline transport and committed-edit check. Never calls a model provider."""

import argparse
import base64
import hashlib
import json
from pathlib import Path
import secrets
import selectors
import subprocess as sp
import time

from clients import command
from meter import chat_reply

MODEL = 'glm-5.3'
PLAN_MODELS = ('glm-4.5', 'glm-4.5-air', 'glm-4.6', 'glm-4.7', 'glm-5', 'glm-5-turbo',
               'glm-5.1', 'glm-5.2', MODEL, 'glm-5.3-flash', 'glm-5.3-flashx',
               'glm-5.3-flashx-legal', 'glm-5.4')
BASE = 'http://127.0.0.1:8181/v1'
IMAGE = 'tk-luna-base'
PROMPT = 'Read input.txt and save its first word in output.txt with a final newline. Commit the change.'
SHELL = {'tk': 'bash', 'fx': 'shell', 'opencode': 'shell', 'codex': 'exec_command'}


class OutputLimit(Exception):
    """A plan response exhausted its token allowance before completing."""


class InvalidCall(Exception):
    """A billed model response supplied unusable shell arguments."""


def response_events(response):
    item, = response['output']
    added = dict(item, status='in_progress')
    if item['type'] == 'function_call':
        added['arguments'] = ''
        delta = dict(type='response.function_call_arguments.delta', delta=item['arguments'])
    else:
        added['content'] = []
        delta = dict(type='response.output_text.delta', content_index=0, delta=item['content'][0]['text'])
    events = [
        dict(type='response.created', response=dict(response, output=[], status='in_progress')),
        dict(type='response.output_item.added', output_index=0, item=added),
        dict(**delta, item_id=item['id'], output_index=0),
        dict(type='response.output_item.done', output_index=0, item=item),
        dict(type='response.completed', response=response),
    ]
    return 'text/event-stream', ''.join(f'data: {json.dumps(event)}\n\n' for event in events).encode()


def reply(client, path, body, turn, marker, calibration=None, *, model=MODEL):
    codex = client == 'codex'
    if path != ('/v1/responses' if codex else '/v1/chat/completions') or body['model'] != model:
        raise ValueError('unexpected endpoint or model')
    tools = {tool.get('function', tool).get('name') for tool in body['tools']}
    messages = body['input' if codex else 'messages']
    prompt = calibration.prompt if calibration else PROMPT
    user_content = (m['content'] for m in messages if m.get('role') == 'user')
    texts = (content if isinstance(content, str) else ''.join(part['text'] for part in content)
             for content in user_content)
    if SHELL[client] not in tools or not any(prompt.strip() in text for text in texts):
        raise ValueError('missing shell or task')
    if turn and not calibration:
        last = messages[-1]
        if codex:
            output, call = last.get('output'), last.get('call_id')
        else:
            output, call = last.get('content'), last.get('tool_call_id')
        expected = marker if turn == 1 else 'committed'
        if call != f'call_{turn}' or expected not in str(output):
            raise ValueError(f'{client}: missing tool result for turn {turn}')
    if calibration:
        cmd = calibration.next_command(client, body)
    elif turn == 0:
        cmd = 'cat input.txt'
    elif turn == 1:
        cmd = (
            f'printf "%s\\n" {marker} > output.txt && git add output.txt && '
            'git commit -qm update && echo committed'
        )
    else:
        cmd = None
    if cmd is not None:
        args = {'cmd' if codex else 'command': cmd}
        if client == 'fx':
            args['action'] = 'run'
        item = dict(type='function_call', name=SHELL[client], call_id=f'call_{turn + 1}',
                    arguments=json.dumps(args), id=f'fc_{turn}', status='completed')
    else:
        item = dict(type='message', id='msg_final', role='assistant', status='completed',
                    content=[dict(type='output_text', text=calibration.answer if calibration else 'Done.',
                                  annotations=[])])
    incoming, outgoing = calibration.usage[-1] if calibration else (1, 1)
    response = dict(id=f'resp_{turn}', model=model, created_at=int(time.time()), status='completed',
                    output=[item], usage=dict(input_tokens=incoming, output_tokens=outgoing,
                                             total_tokens=incoming + outgoing))
    return response_events(response) if codex else chat_reply(response, body['stream'])


def trial(client, root, calibration=None, *, repository=None, model=MODEL):
    marker = secrets.token_hex(8)
    token = secrets.token_hex(32)
    prompt = calibration.prompt if calibration else PROMPT
    if client == 'tk':
        argv = ['/opt/clients/tk', 'exec', '--provider', 'openai', '--model', model, '--json', prompt]
        env = dict(HOME='/tmp/agent', OPENAI_BASE_URL=BASE, OPENAI_API_KEY=token)
    else:
        argv, env = command(client, BASE, token, prompt, model)
    flags = [arg for key, value in env.items() for arg in ('-e', f'{key}={value}')]
    mounts = []
    binaries = [client, 'codex-code-mode-host'] if client == 'codex' else [client]
    for name in binaries:
        binary = root / name
        if binary.is_symlink() or not binary.is_file():
            raise ValueError(f'expected a regular binary: {name}')
        mounts.extend(['--mount', f'type=bind,src={binary},dst=/opt/clients/{name},readonly'])
    agent = 'repo-' + secrets.token_hex(10)
    side = agent + '-bridge'
    docker = ['docker', 'run', '--rm', '--pull=never', '--security-opt=no-new-privileges']
    # Docker may inject proxy credentials from the operator's client configuration.
    for proxy in ('http_proxy', 'https_proxy', 'ftp_proxy', 'all_proxy', 'no_proxy'):
        docker.extend(['-e', proxy + '=', '-e', proxy.upper() + '='])
    execute = ['docker', 'exec', agent]
    bridge = Path(__file__).with_name('bridge.py').read_text()
    timeout = 240 if calibration else 40
    limit = 10 if calibration else 3
    try:
        options = ['--memory=1g', '--cpus=1', '--read-only', '--tmpfs=/app:size=64m,exec',
                   '--tmpfs=/tmp:size=256m,exec', '--pids-limit=128', IMAGE]
        if repository:
            options = repository.options
        sp.run([*docker, '-d', '--name', agent, '--network=none', *mounts, '-w', '/app',
                '--entrypoint', 'sleep', *options, str(timeout + 120)],
               check=True, stdout=sp.DEVNULL, timeout=15)
        if repository:
            repository.prepare(execute)
        else:
            sp.run([*execute, 'git', 'init', '-q'], check=True, timeout=10)
        sp.run([*execute, 'sh', '-ec', 'mkdir /tmp/agent; git config user.name Agent; '
                'git config user.email a@example.invalid'], check=True, timeout=10)
        if not repository:
            files = calibration.files if calibration else {'input.txt': marker + ' second\n'}
            for name, content in files.items():
                sp.run([*execute, 'sh', '-ec', 'printf %s "$1" > "$2"', 'init', content, name],
                       check=True, timeout=10)
            sp.run([*execute, 'sh', '-ec', 'git add . && git commit -qm base'], check=True, timeout=10)
        with sp.Popen([*docker, '-i', '--name', side, '--network=container:' + agent, IMAGE,
                       'python3', '-uc', bridge, model], stdin=sp.PIPE, stdout=sp.PIPE,
                      stderr=sp.DEVNULL) as proc, selectors.DefaultSelector() as selector:
            selector.register(proc.stdout, selectors.EVENT_READ)
            try:
                if not selector.select(10) or proc.stdout.readline() != b'ready\n':
                    raise RuntimeError('bridge startup failed')
                start = time.monotonic()
                deadline = start + timeout
                status = 'request_limit'
                with sp.Popen(['docker', 'exec', *flags, agent, 'timeout', str(timeout), *argv],
                              stdin=sp.DEVNULL, stdout=sp.DEVNULL, stderr=sp.DEVNULL) as cli:
                    try:
                        for turn in range(limit):
                            remaining = deadline - time.monotonic()
                            if repository and remaining <= 0:
                                status = 'timeout'
                                break
                            # The bridge stays alive after a client exits. Don't wait out the
                            # entire repository budget for a request that cannot arrive.
                            until = deadline if repository else time.monotonic() + (30 if calibration else 12)
                            while not selector.select(min(0.25, max(0, until - time.monotonic()))):
                                code = cli.poll()
                                if repository and calibration.usage and (code == 124 or time.monotonic() >= deadline):
                                    status = 'timeout'
                                    break
                                if code is not None:
                                    raise RuntimeError(f'{client}: exited {code} before request {turn + 1}')
                                if time.monotonic() >= until:
                                    raise RuntimeError(f'{client}: no request on turn {turn + 1}')
                            if status == 'timeout':
                                break
                            raw = proc.stdout.readline()
                            if token.encode() in raw:
                                raise ValueError('unexpected local token in request')
                            path, body = json.loads(raw)
                            if repository and time.monotonic() >= deadline:
                                status = 'timeout'
                                break
                            try:
                                mime, data = reply(client, path, body, turn, marker, calibration, model=model)
                            except OutputLimit:
                                status = 'output_limit'
                                break
                            except InvalidCall:
                                status = 'invalid_call'
                                break
                            if repository and time.monotonic() >= deadline:
                                status = 'timeout'
                                break
                            line = json.dumps([200, mime, base64.b64encode(data).decode()])
                            proc.stdin.write(line.encode() + b'\n')
                            proc.stdin.flush()
                            if calibration and calibration.finished:
                                status = 'completed'
                                break
                        if calibration and status != 'completed':
                            proc.stdin.close()
                        else:
                            code = cli.wait(timeout=10)
                            if repository and time.monotonic() >= deadline:
                                status = 'timeout'
                            elif code or selector.select(0):
                                raise RuntimeError(f'{client}: unexpected exit or extra turn')
                        elapsed = time.monotonic() - start
                    finally:
                        if cli.poll() is None:
                            cli.kill()
            finally:
                proc.stdin.close()
                sp.run(['docker', 'rm', '-f', side], stdout=sp.DEVNULL, timeout=10)
        peak = int(sp.check_output([*execute, 'cat', '/sys/fs/cgroup/memory.peak'], timeout=10))
        with (root / client).open('rb') as binary:
            sha = hashlib.file_digest(binary, 'sha256').hexdigest()
        if repository:
            return dict(client=client, binary=sha, model=model, scripted=False, requests=len(calibration.usage),
                        status=status, wall_s=elapsed, peak_bytes=peak, usage=calibration.usage,
                        **repository.capture(execute, status))
        if calibration:
            return dict(client=client, binary=sha, model=model, scripted=False, requests=turn + 1,
                        status=status, wall_s=elapsed, peak_bytes=peak,
                        passed=status == 'completed' and calibration.grade(execute),
                        usage=calibration.usage)
        if sp.check_output([*execute, 'git', 'ls-tree', '--name-only', 'HEAD']) != b'input.txt\noutput.txt\n':
            raise ValueError('unexpected committed tree')
        if sp.check_output([*execute, 'git', 'show', 'HEAD:output.txt']) != (marker + '\n').encode():
            raise ValueError('incorrect committed output')
        if sp.check_output([*execute, 'git', 'show', 'HEAD:input.txt']) != (marker + ' second\n').encode():
            raise ValueError('changed input')
        if sp.check_output([*execute, 'git', 'status', '--porcelain']):
            raise ValueError('dirty worktree')
        return dict(client=client, binary=sha, model=model, scripted=True, requests=3, wall_s=elapsed, peak_bytes=peak)
    finally:
        sp.run(['docker', 'rm', '-f', agent], stdout=sp.DEVNULL, timeout=10)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('clients', type=Path)
    parser.add_argument('--model', choices=PLAN_MODELS, default=MODEL)
    args = parser.parse_args()
    for name in SHELL:
        print(json.dumps(trial(name, args.clients.resolve(strict=True), model=args.model)), flush=True)
