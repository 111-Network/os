#!/usr/bin/env python3
"""8-storage/verify/stub-child.py: the stdlib-only stand-in for kiwix-serve in G16 part A (spec 8-storage/README.md
section 18 "Gate homes"). A test fixture, never shipped; a debug 111 daemon runs it through NODE111_STUB_CHILD.

Plain HTTP on the declared loopback port (--port, default 11250; --address must be loopback). It takes kiwix-serve's
command line and ignores what it does not need. SIGHUP (a library reload, section 9.2) is logged and survived.
  any request           200, JSON {"method", "path", "headers": [[name, value], ...], "body_len"}: the headers as
                        they arrived, so a gate sees which cookies the panel proxy stripped
  GET /search           200, a small OpenSearch XML body
  a WebSocket upgrade   101, then the connection is closed (a gate asserts none ever arrives)

One JSON line per request ({"t", "m", "p", "s", "upgrade", "headers"}) and per SIGHUP ({"t", "signal"}) goes to the
file --log or $STUB_CHILD_LOG names, else to stderr (the component's log). Stops on SIGTERM or SIGINT.
"""

import argparse
import base64
import hashlib
import http.client
import http.server
import ipaddress
import json
import os
import signal
import sys
import tempfile
import threading
import time
import urllib.parse
from xml.sax.saxutils import escape

MAX_BODY = 1024 * 1024
WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"


def loopback(host):
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


class Server(http.server.ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, address, log=None):
        super().__init__(address, Handler)
        self.log = log

    def record(self, entry):
        record(self.log, entry)


LOG_LOCK = threading.RLock()  # reentrant: a signal may arrive while a line is written


def record(log, entry):
    entry = {"t": round(time.monotonic(), 3), **entry}
    with LOG_LOCK:
        if log:
            with open(log, "a") as f:
                f.write(json.dumps(entry) + "\n")
        else:
            sys.stderr.write(json.dumps(entry) + "\n")
            sys.stderr.flush()


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "stub-child"
    sys_version = ""
    timeout = 30

    def log_message(self, fmt, *args):  # the JSON log is the record
        pass

    def answer(self, status, headers, body=b""):
        upgrade = self.headers.get("Upgrade", "").lower() == "websocket"
        self.server.record(
            {"m": self.command, "p": self.path, "s": status, "upgrade": upgrade, "headers": self.headers.items()}
        )
        self.send_response(status)
        for key, value in headers:
            self.send_header(key, value)
        if status != 101:
            self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def handle_any(self):
        if self.headers.get("Upgrade", "").lower() == "websocket":
            key = self.headers.get("Sec-WebSocket-Key", "")
            accept = base64.b64encode(hashlib.sha1((key + WS_GUID).encode()).digest()).decode()
            self.close_connection = True
            self.answer(101, [("Upgrade", "websocket"), ("Connection", "Upgrade"), ("Sec-WebSocket-Accept", accept)])
            return
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            length = -1
        if not 0 <= length <= MAX_BODY or "Transfer-Encoding" in self.headers:
            self.close_connection = True
            self.answer(413, [("Connection", "close")])
            return
        self.rfile.read(length)
        url = urllib.parse.urlsplit(self.path)
        if url.path == "/search":
            pattern = urllib.parse.parse_qs(url.query).get("pattern", [""])[0]
            body = '<?xml version="1.0" encoding="UTF-8"?>\n<rss version="2.0"><channel><title>Search: %s</title></channel></rss>\n' % escape(pattern)
            self.answer(200, [("Content-Type", "application/xml; charset=utf-8")], body.encode("utf-8", "replace"))
            return
        echo = {"method": self.command, "path": self.path, "headers": self.headers.items(), "body_len": length}
        self.answer(200, [("Content-Type", "application/json")], json.dumps(echo).encode())

    do_GET = do_HEAD = do_POST = do_PUT = do_PATCH = do_DELETE = do_OPTIONS = handle_any


def check(cond, what):
    if not cond:
        raise SystemExit("selftest FAIL: " + what)


def selftest():
    with tempfile.TemporaryDirectory(prefix="stub-child.") as tmp:
        log = os.path.join(tmp, "log")
        signals = (signal.SIGHUP, signal.SIGTERM, signal.SIGINT)
        previous = [signal.getsignal(s) for s in signals]
        early, ready = [], []
        for s in signals:
            signal.signal(s, lambda n, _f: early.append(n))
        caught = list(map(signal.getsignal, signals))
        listen = Server.server_activate

        def listen_and_hang_up(server):
            listen(server)
            ready.extend(signal.getsignal(s) is not c for s, c in zip(signals, caught))
            os.kill(os.getpid(), signal.SIGHUP)

        Server.server_activate = listen_and_hang_up
        try:
            server = start("127.0.0.1", 0, log)
        finally:
            Server.server_activate = listen
        thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05})
        thread.start()

        def get(path, method="GET", body=None, headers=()):
            c = http.client.HTTPConnection("127.0.0.1", server.server_address[1], timeout=5)
            try:
                c.request(method, path, body=body, headers=dict(headers))
                r = c.getresponse()
                return r.status, dict(r.getheaders()), r.read() if r.status != 101 else b""
            finally:
                c.close()

        try:
            s, _, b = get("/a?x=1", headers={"Cookie": "k=v", "X-Mark": "7"})
            echo = json.loads(b)
            check(s == 200 and echo["path"] == "/a?x=1" and ["Cookie", "k=v"] in echo["headers"], "echo")
            check(["X-Mark", "7"] in echo["headers"], "echo: every header")
            check(json.loads(get("/p", "POST", b"abc")[2])["body_len"] == 3, "POST body")
            s, h, b = get("/search?pattern=%3Cx%3E&format=xml")
            check(s == 200 and "xml" in h["Content-Type"] and b"Search: &lt;x&gt;" in b, "search")
            s, h, _ = get("/ws", headers={"Upgrade": "websocket", "Connection": "Upgrade", "Sec-WebSocket-Key": "dGhlIHNhbXBsZSBub25jZQ=="})
            check(s == 101 and h["Sec-WebSocket-Accept"] == "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=", "101")
            os.kill(os.getpid(), signal.SIGHUP)
            check(get("/after")[0] == 200, "serves after SIGHUP")
            with open(log) as f:
                lines = [json.loads(x) for x in f]
            check(ready == [True] * 3 and not early, "handlers installed before the port listens")
            check(lines[0].get("signal") == "SIGHUP", "a SIGHUP at the listen is logged")
            lines = lines[1:]
            check([e.get("p") for e in lines][:4] == ["/a?x=1", "/p", "/search?pattern=%3Cx%3E&format=xml", "/ws"], "log")
            check(lines[3]["s"] == 101 and lines[3]["upgrade"] and not lines[0]["upgrade"], "log upgrade")
            check(any(e.get("signal") == "SIGHUP" for e in lines), "log SIGHUP")
            check(loopback("127.0.0.1") and not loopback("0.0.0.0") and not loopback("10.111.86.11"), "loopback only")
        finally:
            for s, handler in zip(signals, previous):
                signal.signal(s, handler)
            server.shutdown()
            server.server_close()
            thread.join()
    print("stub-child selftest ok")


def stop(_signum, _frame):
    raise SystemExit(0)


def start(address, port, log):
    """The listening server, its signal handlers installed first: the daemon may signal it once the port accepts."""
    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    signal.signal(signal.SIGHUP, lambda _s, _f: record(log, {"signal": "SIGHUP"}))
    return Server((address, port), log)


def main():
    ap = argparse.ArgumentParser(description="the stub child of G16", allow_abbrev=False)
    ap.add_argument("--address", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=11250)
    ap.add_argument("--log", default=os.environ.get("STUB_CHILD_LOG", ""))
    ap.add_argument("--selftest", action="store_true")
    args, _ignored = ap.parse_known_args()
    if args.selftest:
        selftest()
        return
    if not loopback(args.address):
        ap.error("--address must be loopback")
    server = start(args.address, args.port, args.log)
    print(server.server_address[1], flush=True)
    try:
        server.serve_forever(poll_interval=3600)
    finally:
        server.server_close()


if __name__ == "__main__":
    main()
