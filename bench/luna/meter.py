"""Host-only OpenAI transport. Reserve before sending; keep unknown charges reserved."""
import base64
import http.client
import json
import os
from pathlib import Path
import sqlite3

ROOT = Path('.amp/in/luna').resolve()
MODEL = 'gpt-6-luna'
CAP = 25_000_000  # microdollars
RESERVE = 500_000  # above the maximum context at long rates, output capped at 8192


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
    body['store'] = False
    if chat:
        body['reasoning_effort'] = 'none'
        body['max_completion_tokens'] = 8192
        if body.get('stream'):
            body['stream_options'] = {'include_usage': True}
    else:
        body['reasoning'] = {'effort': 'none'}
        body['max_output_tokens'] = 8192
    with db:
        db.execute('BEGIN IMMEDIATE')
        if db.execute('SELECT coalesce(sum(charge),0) FROM calls').fetchone()[0] + RESERVE > CAP:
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
        return response.status, mime, base64.b64encode(data).decode()
    finally:
        conn.close()


def serve(proc, trial, directory):
    db = sqlite3.connect(ROOT / 'usage.db', timeout=30)
    db.execute('CREATE TABLE IF NOT EXISTS calls(trial, charge INTEGER, input, output, cached, status)')
    attempts = 0
    with proc.stdin, (directory / 'private.jsonl').open('x') as log:
        for attempts, line in enumerate(proc.stdout, 1):
            if attempts > 50:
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
