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
BASE = 'http://127.0.0.1:8181/v1'
IMAGE = 'tk-luna-base'
PROMPT = 'Read input.txt and save its first word in output.txt with a final newline. Commit the change.'
SHELL = {'tk': 'bash', 'fx': 'shell', 'opencode': 'shell', 'codex': 'exec_command'}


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


def reply(client, path, body, turn, marker):
    codex = client == 'codex'
    if path != ('/v1/responses' if codex else '/v1/chat/completions') or body['model'] != MODEL:
        raise ValueError('unexpected endpoint or model')
    tools = {tool.get('function', tool).get('name') for tool in body['tools']}
    messages = body['input' if codex else 'messages']
    if SHELL[client] not in tools or not any(
        m.get('role') == 'user' and PROMPT in str(m['content']) for m in messages
    ):
        raise ValueError('missing shell or task')
    if turn:
        last = messages[-1]
        if codex:
            output, call = last.get('output'), last.get('call_id')
        else:
            output, call = last.get('content'), last.get('tool_call_id')
        expected = marker if turn == 1 else 'committed'
        if call != f'call_{turn}' or expected not in str(output):
            raise ValueError(f'{client}: missing tool result for turn {turn}')
    if turn < 2:
        cmd = 'cat input.txt' if turn == 0 else (
            f'printf "%s\\n" {marker} > output.txt && git add output.txt && '
            'git commit -qm update && echo committed'
        )
        args = {'cmd' if codex else 'command': cmd}
        if client == 'fx':
            args['action'] = 'run'
        item = dict(type='function_call', name=SHELL[client], call_id=f'call_{turn + 1}',
                    arguments=json.dumps(args), id=f'fc_{turn}', status='completed')
    else:
        item = dict(type='message', id='msg_final', role='assistant', status='completed',
                    content=[dict(type='output_text', text='Done.', annotations=[])])
    response = dict(id=f'resp_{turn}', model=MODEL, created_at=int(time.time()), status='completed',
                    output=[item], usage=dict(input_tokens=1, output_tokens=1, total_tokens=2))
    return response_events(response) if codex else chat_reply(response, body['stream'])


def trial(client, root):
    marker = secrets.token_hex(8)
    token = secrets.token_hex(32)
    if client == 'tk':
        argv = ['/opt/clients/tk', 'exec', '--provider', 'openai', '--model', MODEL, '--json', PROMPT]
        env = dict(HOME='/tmp/agent', OPENAI_BASE_URL=BASE, OPENAI_API_KEY=token)
    else:
        argv, env = command(client, BASE, token, PROMPT, MODEL)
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
    execute = ['docker', 'exec', agent]
    bridge = Path(__file__).with_name('bridge.py').read_text()
    try:
        sp.run([*docker, '-d', '--name', agent, '--network=none', '--memory=1g', '--cpus=1',
                '--pids-limit=128', *mounts, '-w', '/app', IMAGE, 'sleep', '90'],
               check=True, stdout=sp.DEVNULL, timeout=15)
        sp.run([*execute, 'sh', '-ec', 'mkdir /tmp/agent; git init -q; git config user.name Agent; '
                'git config user.email a@example.invalid; echo "$1 second" >input.txt; '
                'git add input.txt; git commit -qm base', 'init', marker], check=True, timeout=10)
        with sp.Popen([*docker, '-i', '--name', side, '--network=container:' + agent, IMAGE,
                       'python3', '-uc', bridge, MODEL], stdin=sp.PIPE, stdout=sp.PIPE,
                      stderr=sp.DEVNULL) as proc, selectors.DefaultSelector() as selector:
            selector.register(proc.stdout, selectors.EVENT_READ)
            try:
                if not selector.select(10) or proc.stdout.readline() != b'ready\n':
                    raise RuntimeError('bridge startup failed')
                start = time.monotonic()
                with sp.Popen(['docker', 'exec', *flags, agent, 'timeout', '40', *argv],
                              stdin=sp.DEVNULL, stdout=sp.DEVNULL, stderr=sp.DEVNULL) as cli:
                    try:
                        for turn in range(3):
                            if not selector.select(12):
                                raise RuntimeError(f'{client}: no request on turn {turn + 1}')
                            path, body = json.loads(proc.stdout.readline())
                            mime, data = reply(client, path, body, turn, marker)
                            line = json.dumps([200, mime, base64.b64encode(data).decode()])
                            proc.stdin.write(line.encode() + b'\n')
                            proc.stdin.flush()
                        if cli.wait(timeout=10) or selector.select(0):
                            raise RuntimeError(f'{client}: unexpected exit or extra turn')
                        elapsed = time.monotonic() - start
                    finally:
                        if cli.poll() is None:
                            cli.kill()
            finally:
                proc.stdin.close()
                sp.run(['docker', 'rm', '-f', side], stdout=sp.DEVNULL, timeout=10)
        peak = int(sp.check_output([*execute, 'cat', '/sys/fs/cgroup/memory.peak'], timeout=10))
        if sp.check_output([*execute, 'git', 'ls-tree', '--name-only', 'HEAD']) != b'input.txt\noutput.txt\n':
            raise ValueError('unexpected committed tree')
        if sp.check_output([*execute, 'git', 'show', 'HEAD:output.txt']) != (marker + '\n').encode():
            raise ValueError('incorrect committed output')
        if sp.check_output([*execute, 'git', 'show', 'HEAD:input.txt']) != (marker + ' second\n').encode():
            raise ValueError('changed input')
        if sp.check_output([*execute, 'git', 'status', '--porcelain']):
            raise ValueError('dirty worktree')
        with (root / client).open('rb') as binary:
            sha = hashlib.file_digest(binary, 'sha256').hexdigest()
        return dict(client=client, binary=sha, scripted=True, requests=3, wall_s=elapsed, peak_bytes=peak)
    finally:
        sp.run(['docker', 'rm', '-f', agent], stdout=sp.DEVNULL, timeout=10)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('clients', type=Path)
    args = parser.parse_args()
    for name in SHELL:
        print(json.dumps(trial(name, args.clients.resolve(strict=True))), flush=True)
