"""Run inside the container. Only the host process sees a provider key."""
import base64
import json
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer

MODEL = sys.argv[1] if len(sys.argv) > 1 else 'gpt-6-luna'


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path != '/v1/models':
            return self.send_error(404)
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.end_headers()
        self.wfile.write(json.dumps({'object': 'list', 'data': [{'id': MODEL, 'object': 'model'}]}).encode())

    def do_POST(self):
        size = int(self.headers.get('Content-Length', 0))
        if not 0 < size <= 4_000_000:
            return self.send_error(413)
        print(json.dumps([self.path, json.loads(self.rfile.read(size))]), flush=True)
        reply = sys.stdin.readline()
        if not reply:
            return self.send_error(400, 'Trial request budget exhausted')
        status, mime, payload = json.loads(reply)
        data = base64.b64decode(payload)
        self.send_response(status)
        self.send_header('Content-Type', mime)
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)


if __name__ == '__main__':
    server = HTTPServer(('127.0.0.1', 8181), Handler)
    print('ready', flush=True)
    server.serve_forever()
