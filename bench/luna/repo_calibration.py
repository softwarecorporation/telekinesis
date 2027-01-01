"""Calibrate the native shell bridge, never a held-out score. Offline by default."""

import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
import subprocess as sp
import time
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener

from repo_preflight import MODEL, PLAN_MODELS, SHELL, InvalidCall, OutputLimit, trial

ENDPOINT = 'https://api.z.ai/api/coding/paas/v4/chat/completions'
TOOL = dict(type='function', function=dict(
    name='shell', description='Run a shell command in the repository and return its output.',
    parameters=dict(type='object', required=['command'], additionalProperties=False,
                    properties=dict(command=dict(type='string')))))


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def history(client, body):
    messages = []
    if body.get('instructions'):
        messages.append(dict(role='system', content=body['instructions']))
    for item in body['input' if client == 'codex' else 'messages']:
        kind = item.get('type')
        if kind == 'function_call_output':
            messages.append(dict(role='tool', tool_call_id=item['call_id'], content=item['output']))
        elif kind == 'function_call' or item.get('tool_calls'):
            if kind == 'function_call':
                fn, call_id = item, item['call_id']
            else:
                call, = item['tool_calls']
                fn, call_id = call['function'], call['id']
            if fn['name'] != SHELL[client]:
                raise ValueError('unexpected tool history')
            cmd = json.loads(fn['arguments'])['cmd' if client == 'codex' else 'command']
            common = dict(name='shell', arguments=json.dumps(dict(command=cmd)))
            messages.append(dict(role='assistant', content=None, tool_calls=[
                dict(type='function', id=call_id, function=common)]))
        elif item.get('role') == 'tool':
            messages.append(dict(role='tool', tool_call_id=item['tool_call_id'], content=item['content']))
        else:
            role, content = item['role'], item['content']
            if isinstance(content, list):
                content = ''.join(part['text'] for part in content)
            messages.append(dict(role='system' if role == 'developer' else role, content=content))
    messages.insert(0, dict(role='system', content=(
        'Only shell(command) is available. Only the first call per turn will run. '
        'You have at most 10 responses including your final answer.')))
    return messages


class Calibration:
    prompt = ('In loader.py change only the order of the three existing arguments to merge in load '
              'so that explicit overrides win over environment, then defaults. Use the merge contract '
              'in layers.py. Leave preview unchanged, preserve all other bytes and commit the fix.')
    files = {
        'layers.py': 'def merge(*layers):\n    return {k: v for layer in reversed(layers) for k, v in layer.items()}\n',
        'loader.py': ('from layers import merge\n\ndef load(defaults, env, overrides):\n'
                      '    return merge(defaults, env, overrides)\n\n'
                      'def preview(defaults, env, overrides):\n    return merge(defaults, env, overrides)\n'),
    }

    def __init__(self, key, model=MODEL):
        self.key = key
        self.model = model
        self.finished = False
        self.usage = []
        self.turns = []
        self.command_ids = {}

    def next_command(self, client, body):
        if body.get('model', self.model) != self.model:
            raise ValueError('unexpected client model')
        messages = history(client, body)
        if len(self.usage) >= 10 or self.finished:
            raise ValueError('request budget exhausted')
        data = json.dumps(dict(model=self.model, messages=messages, tools=[TOOL], temperature=0,
                               stream=False, thinking={'type': 'disabled'}, max_tokens=2048)).encode()
        if self.key.encode() in data or b'/Users/' in data or len(data) > 512 * 1024:
            raise ValueError('unexpected request content')
        request = Request(ENDPOINT, data=data, headers={
            'Authorization': 'Bearer ' + self.key, 'Content-Type': 'application/json'})
        start = time.monotonic()
        with build_opener(ProxyHandler({}), NoRedirect()).open(request, timeout=45) as response:
            result = json.loads(response.read(256 * 1024))
        plan_s = time.monotonic() - start
        if result['model'] != self.model:
            raise ValueError('unexpected plan model')
        choice, = result['choices']
        usage = result['usage']
        counts = [usage['prompt_tokens'], usage['completion_tokens']]
        if not all(type(n) is int and n > 0 for n in counts):
            raise ValueError('invalid usage')
        self.usage.append(counts)
        turn = dict(plan_s=plan_s, finish=choice['finish_reason'])
        self.turns.append(turn)
        if choice['finish_reason'] == 'length':
            raise OutputLimit
        calls = choice['message'].get('tool_calls') or []
        if not calls and choice['finish_reason'] == 'stop':
            self.answer = choice['message']['content']
            if not isinstance(self.answer, str) or not self.answer.strip():
                raise ValueError('missing final answer')
            self.finished = True
            return None
        if choice['finish_reason'] != 'tool_calls' or not calls or calls[0]['function']['name'] != 'shell':
            raise ValueError('unexpected model response')
        if len(calls) > 1:
            turn['extra_calls'] = len(calls) - 1
        try:
            args = json.loads(calls[0]['function'].get('arguments'))
        except (json.JSONDecodeError, TypeError) as error:
            raise InvalidCall from error
        if not isinstance(args, dict) or set(args) != {'command'}:
            raise InvalidCall
        cmd = args['command']
        if not isinstance(cmd, str) or not cmd.strip() or len(cmd) > 8192 or '\x00' in cmd:
            raise InvalidCall
        turn['command_id'] = self.command_ids.setdefault(cmd, len(self.command_ids) + 1)
        turn['command_sha256'] = sha256(cmd.encode()).hexdigest()
        return cmd

    def grade(self, execute):
        def git(*args):
            return sp.check_output([*execute, 'git', *args], timeout=10)

        expected = dict(self.files)
        expected['loader.py'] = expected['loader.py'].replace(
            'merge(defaults, env, overrides)', 'merge(overrides, env, defaults)', 1)
        return (git('ls-tree', '--name-only', 'HEAD') == b'layers.py\nloader.py\n'
                and all(git('show', 'HEAD:' + name) == text.encode() for name, text in expected.items())
                and not git('status', '--porcelain'))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('clients', type=Path)
    parser.add_argument('--model', choices=PLAN_MODELS, default=MODEL)
    parser.add_argument('--live', action='store_true', help='use up to 40 Coding Plan requests')
    args = parser.parse_args()
    root = args.clients.resolve(strict=True)
    for client in SHELL:
        print(json.dumps(trial(client, root, model=args.model)), flush=True)
    if args.live:
        key = os.getenv('ZAI_CODING_PLAN_KEY')
        if not key:
            parser.error('missing ZAI_CODING_PLAN_KEY')
        for client in SHELL:
            print(json.dumps(trial(client, root, Calibration(key, args.model), model=args.model)), flush=True)
