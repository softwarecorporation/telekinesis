"""Host-only OpenAI transport. Reserve before sending; keep unknown charges reserved."""
import base64
import http.client
import json
import os
from pathlib import Path
import sqlite3

ASTRA = os.environ.get('TK_BENCH_ASTRA') == '1'
ROOT = Path(os.environ.get('TK_BENCH_ROOT', Path('.amp/in/luna').resolve()))
MODEL = 'gpt-6.3-astra' if ASTRA else 'gpt-6-luna'
EFFORT = 'medium' if ASTRA else 'none'
LUNA_CAP = 25_000_000  # microdollars
# Even charging Astra's full 1,050,000 context as writes plus 8192 output
# tokens at long rates costs at most $21.49152.
RESERVE = 22_000_000 if ASTRA else 500_000


def ledger_path(root):
    if not root.is_absolute() or (ASTRA and 'TK_BENCH_ROOT' not in os.environ):
        raise ValueError('TK_BENCH_ROOT must be an absolute ledger directory')
    ledger = root / 'usage.db'
    if ASTRA and not ledger.is_file():
        raise FileNotFoundError(ledger)
    return ledger


def has_breakpoint(value):
    if isinstance(value, dict):
        return 'prompt_cache_breakpoint' in value or any(map(has_breakpoint, value.values()))
    return isinstance(value, list) and any(map(has_breakpoint, value))


def usage_of(data, stream):
    events = (json.loads(line[6:]) for line in data.splitlines()
              if line.startswith(b'data: ') and line[6:].strip() != b'[DONE]') if stream else [json.loads(data)]
    for event in events:
        response = event.get('response', event)
        usage = response.get('usage')
        if usage:
            n = usage.get('input_tokens', usage.get('prompt_tokens'))
            out = usage.get('output_tokens', usage.get('completion_tokens'))
            cached = usage.get('input_tokens_details', usage.get('prompt_tokens_details')) or {}
            return n, out, cached.get('cached_tokens', 0)
    raise ValueError('missing upstream usage')


def responses_request(body):
    items = []
    for msg in body['messages']:
        role, text = msg['role'], msg.get('content')
        if isinstance(text, list):
            if any(part['type'] != 'text' for part in text):
                raise ValueError('non-text chat input')
            text = ''.join(part['text'] for part in text)
        if role == 'tool':
            items.append(dict(type='function_call_output', call_id=msg['tool_call_id'], output=text))
        elif text:
            items.append(dict(role=role, content=text))
        for call in msg.get('tool_calls') or []:
            fn = call['function']
            items.append(dict(type='function_call', call_id=call['id'], name=fn['name'], arguments=fn['arguments']))
    tools = []
    for tool in body.get('tools', []):
        fn = tool['function']
        tools.append(dict(type='function', name=fn['name'], description=fn.get('description', ''),
                          parameters=fn.get('parameters', {'type':'object'}), strict=fn.get('strict', False)))
    choice = body.get('tool_choice', 'auto')
    if isinstance(choice, dict):
        choice = dict(type='function', name=choice['function']['name'])
    return dict(model=MODEL, input=items, tools=tools, tool_choice=choice, stream=False,
                parallel_tool_calls=body.get('parallel_tool_calls', True), service_tier='default')


def chat_reply(response, stream):
    calls, text = [], []
    for item in response['output']:
        if item['type'] == 'function_call':
            calls.append(dict(id=item['call_id'], type='function',
                              function=dict(name=item['name'], arguments=item['arguments'])))
        elif item['type'] == 'message':
            text.extend(part.get('text', part.get('refusal', '')) for part in item['content'])
    msg = dict(role='assistant', content=''.join(text) or None)
    if calls:
        msg['tool_calls'] = calls
    finish = 'length' if response['status'] == 'incomplete' else 'tool_calls' if calls else 'stop'
    u = response['usage']
    usage = dict(prompt_tokens=u['input_tokens'], completion_tokens=u['output_tokens'], total_tokens=u['total_tokens'],
                 prompt_tokens_details=u.get('input_tokens_details', {}), completion_tokens_details=u.get('output_tokens_details', {}))
    base = dict(id=response['id'], model=response['model'], created=response['created_at'])
    if not stream:
        return 'application/json', json.dumps(dict(**base, object='chat.completion', usage=usage,
            choices=[dict(index=0, message=msg, finish_reason=finish)])).encode()
    for index, call in enumerate(calls):
        call['index'] = index
    chunks = [dict(choices=[dict(index=0, delta=msg, finish_reason=None)]),
              dict(choices=[dict(index=0, delta={}, finish_reason=finish)]), dict(choices=[], usage=usage)]
    lines = ['data: ' + json.dumps(dict(**base, object='chat.completion.chunk', **chunk)) for chunk in chunks]
    return 'text/event-stream', ('\n\n'.join(lines) + '\n\ndata: [DONE]\n\n').encode()


def forward(db, trial, path, body, log):
    if path not in ('/v1/chat/completions', '/v1/responses') or body.get('model') != MODEL:
        raise ValueError('unexpected endpoint/model')
    chat = path.endswith('completions')
    allowed = {'function'} if chat else {'function', 'custom', 'namespace'}
    if any(t.get('type') not in allowed for t in body.get('tools', [])) or body.get('n', 1) != 1:
        raise ValueError('unsupported tools or multiple completions')
    for field in ('service_tier', 'prompt_cache_retention', 'previous_response_id', 'conversation',
                  'background', 'max_tokens', 'temperature', 'top_p', 'prompt', 'audio', 'modalities'):
        body.pop(field, None)
    if ASTRA:
        body['service_tier'] = 'default'  # Don't inherit a project's Fast tier.
        for field in ('prompt_cache_options', 'speed', 'web_search_options', 'prediction',
                      'reasoning', 'reasoning_effort', 'max_output_tokens', 'max_completion_tokens'):
            body.pop(field, None)
        # Explicit breakpoints can override the default 30-minute cache lifetime.
        if has_breakpoint(body):
            raise ValueError('unsupported cache breakpoint')
        for tool in body.get('tools', []):
            if tool['type'] == 'namespace' and any(t.get('type') not in ('function', 'custom')
                                                   for t in tool.get('tools', [])):
                raise ValueError('unsupported namespace tool')
    convert = ASTRA and chat
    if convert:
        stream = body.get('stream', False)
        path, body = '/v1/responses', responses_request(body)
    body['store'] = False
    if chat and not convert:
        body['reasoning_effort'] = EFFORT
        body['max_completion_tokens'] = 8192
        if body.get('stream'):
            body['stream_options'] = {'include_usage': True}
    else:
        body['reasoning'] = {'effort': EFFORT}
        body['max_output_tokens'] = 8192
    with db:
        db.execute('BEGIN IMMEDIATE')
        if not ASTRA and db.execute('SELECT coalesce(sum(charge),0) FROM calls').fetchone()[0] + RESERVE > LUNA_CAP:
            raise RuntimeError('budget exhausted')
        row = db.execute('INSERT INTO calls(trial,charge) VALUES (?,?)', (trial, RESERVE)).lastrowid
    conn = http.client.HTTPSConnection('api.openai.com', timeout=100)
    try:
        conn.request('POST', path, json.dumps(body).encode(), {
            'Authorization': 'Bearer ' + os.environ['TK_BENCH_OPENAI_API_KEY'],
            'Content-Type': 'application/json'})
        response = conn.getresponse()
        data = response.read()
        mime = response.getheader('Content-Type', 'application/json')
        if response.status == 200:
            n, out, cached = usage_of(data, 'event-stream' in mime)
            # Bound every uncached token at the 30-minute write rate. Long
            # pricing applies to the whole request above 272k input tokens.
            if ASTRA:
                if not (all(type(x) is int for x in (n, out, cached)) and 0 <= cached <= n and out >= 0):
                    raise ValueError('invalid upstream usage')
                write, read, generated = (20_000, 800, 60_000) if n > 272_000 else (10_000, 400, 40_000)
            else:
                write, read, generated = (250, 20, 750) if n > 272_000 else (125, 10, 500)
            charge = ((n - cached) * write + cached * read + out * generated + 999) // 1000
        elif response.status in (400, 401, 403, 404, 422, 429):
            n = out = cached = charge = 0
        else:
            raise RuntimeError(f'provider status {response.status}')
        with db:
            db.execute('UPDATE calls SET charge=?,input=?,output=?,cached=?,status=? WHERE rowid=?',
                       (charge, n, out, cached, response.status, row))
        log.write(json.dumps([path, body, response.status, data.decode()]) + '\n')
        log.flush()
        if convert and response.status == 200:
            mime, data = chat_reply(json.loads(data), stream)
        return response.status, mime, base64.b64encode(data).decode()
    finally:
        conn.close()


def serve(proc, trial, directory):
    ledger = ledger_path(ROOT)
    if ASTRA:
        db = sqlite3.connect(ledger.as_uri() + '?mode=rw', uri=True, timeout=30)
    else:
        db = sqlite3.connect(ledger, timeout=30)
        db.execute('CREATE TABLE IF NOT EXISTS calls(trial, charge INTEGER, input, output, cached, status)')
    attempts = 0
    with proc.stdin, (directory / 'private.jsonl').open('x') as log:
        for attempts, line in enumerate(proc.stdout, 1):
            if not ASTRA and attempts > 50:
                error = b'{"error":{"message":"Trial request budget exhausted"}}'
                reply = 400, 'application/json', base64.b64encode(error).decode()
            else:
                path, body = json.loads(line)
                reply = forward(db, trial, path, body, log)
            try:
                proc.stdin.write(json.dumps(reply).encode() + b'\n')
                proc.stdin.flush()
            except BrokenPipeError:
                # A timed-out CLI can exit while the host settles its last request.
                # The ledger already contains the charge. Still grade its files.
                try:
                    proc.stdin.close()
                except BrokenPipeError:
                    pass
                break
    db.close()
    return attempts
