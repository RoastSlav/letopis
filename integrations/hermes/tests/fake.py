"""A local fake Letopis server on a thread, recording every request."""

import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class FakeLetopis:
    def __init__(self):
        self.requests = []  # (method, path, headers, body)
        self.replies = {}  # (method, path-without-query) -> list of (status, body), last repeats
        self.delay = {}  # path -> seconds to hold the reply
        self.release = threading.Event()
        self.gates = {}  # path -> list of Events; each request takes the next and waits on it
        self._lock = threading.Lock()
        fake = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def _handle(self):
                length = int(self.headers.get("Content-Length") or 0)
                raw = self.rfile.read(length) if length else b""
                body = json.loads(raw) if raw else None
                bare = self.path.split("?")[0]
                with fake._lock:
                    fake.requests.append((self.command, self.path, dict(self.headers), body))
                    queue = fake.replies.get((self.command, bare), [])
                    if len(queue) > 1:
                        status, answer = queue.pop(0)
                    elif queue:
                        status, answer = queue[0]
                    else:
                        status, answer = 200, {}
                with fake._lock:
                    gates = fake.gates.get(bare)
                    gate = gates.pop(0) if gates else None
                if gate is not None:
                    gate.wait(10)
                wait = fake.delay.get(bare)
                if wait:
                    fake.release.wait(wait)
                data = json.dumps(answer).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                try:
                    self.wfile.write(data)
                except OSError:
                    pass

            do_GET = do_POST = _handle

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True
        self.port = self.server.server_address[1]
        self.url = f"http://127.0.0.1:{self.port}"
        self._thread = threading.Thread(target=self.server.serve_forever, kwargs={"poll_interval": 0.01}, daemon=True)
        self._thread.start()

    def reply(self, method, path, *answers):
        self.replies[(method, path)] = list(answers)

    def seen(self, method, path):
        with self._lock:
            return [r for r in self.requests if r[0] == method and r[1].split("?")[0] == path]

    def close(self):
        self.release.set()
        for gates in self.gates.values():
            for gate in gates:
                gate.set()
        self.server.shutdown()
        self.server.server_close()
        self._thread.join(timeout=2)


def wait_for(predicate, timeout=3.0):
    """Poll a condition on a short tick; True once it holds."""
    import time

    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if predicate():
            return True
        time.sleep(0.005)
    return predicate()
