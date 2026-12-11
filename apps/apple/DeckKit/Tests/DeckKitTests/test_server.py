"""TransportTests が使う試験用のサーバー。引数は JSON の見本のフォルダ。"""

import gzip
import json
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

FIXTURES = Path(sys.argv[1])


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        if self.path.startswith("/v2/state"):
            self.state()
        elif self.path.startswith("/v2/events"):
            self.events()
        else:
            self.send_error(404)

    def state(self):
        if self.headers.get("If-None-Match") == '"1204"':
            self.send_response(304)
            self.end_headers()
            return
        # クライアントが gzip を受けると言わなければ、テストを落とす。
        if "gzip" not in self.headers.get("Accept-Encoding", ""):
            self.send_error(406)
            return
        body = gzip.compress((FIXTURES / "state_snapshot.json").read_bytes())
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Encoding", "gzip")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("ETag", '"1204"')
        self.end_headers()
        self.wfile.write(body)

    def events(self):
        event = json.dumps(json.loads((FIXTURES / "event_work_updated.json").read_text()) | {"rev": 1212})
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        self.wfile.write(b": keep-alive\n\n")
        self.wfile.write(f"id: 1212\ndata: {event}\n\n".encode())
        self.wfile.flush()
        # 接続は閉じない。テストは出来事を受けたら読むのをやめる。
        time.sleep(30)


server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
server.daemon_threads = True
print(server.server_address[1], flush=True)
server.serve_forever()
