#!/usr/bin/env python3
"""8-storage/verify/stub-mirror.py: the stdlib-only stub mirror of G15 (spec 8-storage/README.md section 18 "Gate
homes"). A test fixture, never shipped.

It serves the regular files under --root over HTTP GET and HEAD, with the Range arm of section 7.1 (one range: 206;
past the end or two ranges: 416; If-Range mismatch: 200; If-None-Match of the ETag: 304; ETag, Accept-Ranges,
Content-Length). The harness lays the
tree out as an origin (origin/v1/blob/<sha256>, origin/v1/catalogue/<hex>.toml and .toml.sig). It follows no symlink
and no path leaves the root. It binds loopback or the harness's own 10.111.0.0/16 only.

Faults, on request: --mode-file FILE is read at every request (absent or empty: none), one line:
  ok
  503             every request (narrow it with match=) answers 503 with no body
  ignore-range    a range that starts above byte 0 answers 200 with the whole file
  corrupt         one byte of the body is inverted: the byte at at=N when the body covers it, else (no at=) its first
  stall           the headers and half the body are sent, then nothing until the client leaves (at=N: only a body
                  that covers byte N)
                  a HEAD or a 304 has no body: corrupt and stall leave it alone and do not count it
  options         at=N (a byte offset in the file) · times=N (the fault applies N times, then none; counted per
                  line of the mode file, so rewriting the same line does not start it again) · match=TEXT (only a
                  path holding TEXT)

--log FILE appends one JSON line per request, before the answer is sent: {"t" (monotonic s), "ip", "m", "p",
"range", "if_range", "if_none_match", "s" (status), "len" (body bytes announced), "fault"}.

The bound port is printed on stdout as one line (--port 0 for an ephemeral one). Stops on SIGTERM or SIGINT.
"""

import argparse
import http.client
import http.server
import ipaddress
import json
import os
import re
import select
import signal
import stat
import sys
import tempfile
import threading
import time
import urllib.parse

CHUNK = 64 * 1024
RANGE_RE = re.compile(r"^bytes=(\d{0,19})-(\d{0,19})$")
MODES = ("ok", "503", "ignore-range", "corrupt", "stall")


def bind_ok(host):
    """Loopback or the harness ranges; nothing a real network reaches."""
    try:
        ip = ipaddress.ip_address(host)
    except ValueError:
        return False
    return ip.is_loopback or ip in ipaddress.ip_network("10.111.0.0/16")


def parse_mode(line):
    words = line.split()
    if not words:
        return {"mode": "ok"}
    if words[0] not in MODES:
        raise ValueError("unknown mode %r" % words[0])
    out = {"mode": words[0]}
    for word in words[1:]:
        key, sep, value = word.partition("=")
        if sep and key == "match":
            out[key] = value
        elif sep and key in ("at", "times"):
            out[key] = int(value)
        else:
            raise ValueError("unknown option %r" % word)
    return out


def span_of(header, size):
    """(status, first, length) for a Range header over a file of `size` bytes."""
    whole = (200, 0, size)
    if header is None:
        return whole
    if header.startswith("bytes=") and "," in header:
        return (416, 0, 0)
    m = RANGE_RE.match(header.strip())
    if not m or m.group(1) == m.group(2) == "":
        return whole
    if m.group(1) == "":
        n = min(int(m.group(2)), size)
        return (206, size - n, n) if n else (416, 0, 0)
    first = int(m.group(1))
    last = int(m.group(2)) if m.group(2) else size - 1
    if m.group(2) and last < first:
        return whole
    if first >= size:
        return (416, 0, 0)
    return (206, first, min(last, size - 1) - first + 1)


class Server(http.server.ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, address, root, mode_file=None, log=None):
        super().__init__(address, Handler)
        self.root = os.path.realpath(root)
        self.mode_file = mode_file
        self.log = log
        self.lock = threading.Lock()
        self.used = {}  # mode line -> times applied
        self.stopping = threading.Event()

    def fault(self, method, path, first, length):
        """The fault this request gets (a parsed mode, or {"mode": "ok"}); counts it against times=."""
        line = ""
        if self.mode_file:
            try:
                with open(self.mode_file) as f:
                    line = f.read(4096).strip()
            except FileNotFoundError:
                pass
        mode = parse_mode(line)
        none = {"mode": "ok"}
        name, at = mode["mode"], mode.get("at")
        if mode.get("match", "") not in path:
            return none
        if name == "ignore-range" and first == 0:
            return none
        if name in ("corrupt", "stall"):
            if method == "HEAD" or length == 0 or (at is not None and not first <= at < first + length):
                return none
        with self.lock:
            if "times" in mode and self.used.get(line, 0) >= mode["times"]:
                return none
            self.used[line] = self.used.get(line, 0) + 1
        return mode

    def record(self, entry):
        if not self.log:
            return
        with self.lock, open(self.log, "a") as f:
            f.write(json.dumps(entry) + "\n")


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "stub-mirror"
    sys_version = ""

    def log_message(self, fmt, *args):  # the JSON log is the record
        pass

    def open_file(self):
        """A file descriptor for the request's path, or None: no "..", no symlink, a regular file."""
        path = urllib.parse.unquote(urllib.parse.urlsplit(self.path).path)
        parts = [p for p in path.split("/") if p]
        if not parts or any(p in (".", "..") or "\0" in p or "\\" in p for p in parts):
            return None
        full = os.path.join(self.server.root, *parts)
        if os.path.realpath(full) != full:
            return None
        try:
            fd = os.open(full, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        except OSError:
            return None
        if stat.S_ISREG(os.fstat(fd).st_mode):
            return fd
        os.close(fd)
        return None

    def head(self, status, length, headers=(), fault="ok"):
        self.server.record(
            {
                "t": round(time.monotonic(), 3),
                "ip": self.client_address[0],
                "m": self.command,
                "p": self.path,
                "range": self.headers.get("Range"),
                "if_range": self.headers.get("If-Range"),
                "if_none_match": self.headers.get("If-None-Match"),
                "s": status,
                "len": length,
                "fault": fault,
            }
        )
        self.send_response(status)
        for key, value in headers:
            self.send_header(key, value)
        self.send_header("Content-Length", str(length))
        self.end_headers()

    def refuse(self):
        self.close_connection = True
        self.head(405, 0, [("Allow", "GET, HEAD"), ("Connection", "close")])

    do_POST = do_PUT = do_DELETE = do_PATCH = refuse

    def do_HEAD(self):  # noqa: N802
        self.do_GET()

    def do_GET(self):  # noqa: N802 (http.server's name)
        fd = self.open_file()
        try:
            self.serve(fd)
        except (BrokenPipeError, ConnectionResetError):
            self.close_connection = True
        except ValueError as e:  # a mode file the harness got wrong
            sys.stderr.write("stub-mirror: mode file: %s\n" % e)
            self.close_connection = True
            self.head(500, 0, fault="bad-mode")
        finally:
            if fd is not None:
                os.close(fd)

    def serve(self, fd):
        status, first, length, size, etag = 404, 0, 0, 0, ""
        if fd is not None:
            st = os.fstat(fd)
            size = st.st_size
            etag = '"%x-%x-%x"' % (st.st_ino, st.st_mtime_ns, size)
            header = self.headers.get("Range")
            if self.headers.get("If-Range") not in (None, etag):
                header = None
            status, first, length = span_of(header, size)
            tags = ",".join(self.headers.get_all("If-None-Match", [])).split(",")
            if any(t.strip() in (etag, "*") for t in tags):
                status, first, length = 304, 0, 0
        fault = self.server.fault(self.command, self.path, first, length)
        name = fault["mode"]
        if name == "503":
            self.head(503, 0, fault=name)
            return
        if fd is None:
            self.head(404, 0)
            return
        if status == 304:
            self.head(304, 0, [("ETag", etag)])
            return
        if name == "ignore-range":
            if status != 206:
                name = "ok"
            else:
                status, first, length = 200, 0, size
        headers = [("Accept-Ranges", "bytes"), ("ETag", etag)]
        if status == 206:
            headers.append(("Content-Range", "bytes %d-%d/%d" % (first, first + length - 1, size)))
        elif status == 416:
            headers.append(("Content-Range", "bytes */%d" % size))
        headers.append(("Content-Type", "application/octet-stream"))
        self.head(status, length, headers, name)
        if self.command == "HEAD":
            return
        bad = fault.get("at", first) if name == "corrupt" else None
        send = length // 2 if name == "stall" else length
        done = 0
        while done < send:
            data = os.pread(fd, min(CHUNK, send - done), first + done)
            if not data:
                self.close_connection = True
                return
            if bad is not None and first + done <= bad < first + done + len(data):
                data = bytearray(data)
                data[bad - first - done] ^= 0xFF
            self.wfile.write(data)
            done += len(data)
        if name == "stall":
            self.hold()

    def hold(self):
        """Send nothing more until the client closes or the server stops."""
        self.wfile.flush()
        self.close_connection = True
        while not self.server.stopping.is_set():
            if select.select([self.connection], [], [], 0.5)[0] and not self.connection.recv(CHUNK):
                return


def check(cond, what):
    if not cond:
        raise SystemExit("selftest FAIL: " + what)


def selftest():
    with tempfile.TemporaryDirectory(prefix="stub-mirror.") as tmp:
        root, mode, log = (os.path.join(tmp, n) for n in ("root", "mode", "log"))
        os.makedirs(os.path.join(root, "origin/v1/blob"))
        data = os.urandom(3 * CHUNK + 17)
        size = len(data)
        with open(os.path.join(root, "origin/v1/blob/abc"), "wb") as f:
            f.write(data)
        with open(os.path.join(tmp, "secret"), "w") as f:
            f.write("outside")
        os.symlink(os.path.join(tmp, "secret"), os.path.join(root, "link"))
        os.symlink(tmp, os.path.join(root, "up"))
        server = Server(("127.0.0.1", 0), root, mode, log)
        thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05})
        thread.start()

        def get(path="/origin/v1/blob/abc", method="GET", **headers):
            c = http.client.HTTPConnection("127.0.0.1", server.server_address[1], timeout=5)
            try:
                c.request(method, path, headers={k.replace("_", "-"): v for k, v in headers.items()})
                r = c.getresponse()
                return r.status, dict(r.getheaders()), r.read()
            finally:
                c.close()

        def set_mode(line):
            with open(mode, "w") as f:
                f.write(line + "\n")

        try:
            s, h, b = get()
            check(s == 200 and b == data and h["Accept-Ranges"] == "bytes", "whole file")
            etag = h["ETag"]
            s, h, b = get(method="HEAD")
            check(s == 200 and b == b"" and h["Content-Length"] == str(size), "HEAD")
            for spec, part in (("bytes=10-19", data[10:20]), ("bytes=%d-" % CHUNK, data[CHUNK:]), ("bytes=-7", data[-7:])):
                s, h, b = get(Range=spec)
                check(s == 206 and b == part and h["Content-Range"].endswith("/%d" % size), "range " + spec)
            for spec in ("bytes=%d-" % size, "bytes=0-1,3-4", "bytes=-0"):
                s, h, b = get(Range=spec)
                check(s == 416 and b == b"" and h["Content-Range"] == "bytes */%d" % size, "416 " + spec)
            for method in ("GET", "HEAD"):
                s, h, b = get(method=method, Range="bytes=0-9", If_None_Match='"old", ' + etag)
                check(s == 304 and b == b"" and h["ETag"] == etag, "304 " + method)
            check(get(If_None_Match='"old"')[::2] == (200, data), "If-None-Match mismatch")
            check(get(Range="bytes=0-0", If_Range=etag)[0] == 206, "If-Range match")
            check(get(Range="bytes=0-0", If_Range='"old"')[::2] == (200, data), "If-Range mismatch")
            for bad in ("/link", "/up/secret", "/../secret", "/%2e%2e/secret", "/origin", "/nope"):
                check(get(bad)[0] == 404, "404 " + bad)
            check(get(method="POST")[0] == 405, "405")

            set_mode("503")
            check(get()[::2] == (503, b""), "503")
            check(get("/nope")[0] == 503, "503 on any path")
            set_mode("503 match=catalogue")
            check(get()[0] == 200, "match= narrows")
            set_mode("ignore-range")
            check(get(Range="bytes=100-199")[::2] == (200, data), "200 to a range")
            check(get(Range="bytes=0-99")[::2] == (206, data[:100]), "a range at 0 is served")
            set_mode("corrupt at=%d times=1" % (CHUNK + 5))
            check(get(Range="bytes=0-9")[2] == data[:10], "corrupt: a body not covering at=")
            b = get(Range="bytes=%d-%d" % (CHUNK, 2 * CHUNK - 1))[2]
            diff = [i for i in range(len(b)) if b[i] != data[CHUNK + i]]
            check(len(b) == CHUNK and diff == [5], "corrupt: one byte")
            check(get()[2] == data, "corrupt: times=1 is spent")
            for i, kind in enumerate(("corrupt", "stall")):
                set_mode("%s times=1 match=abc at=%d" % (kind, i))
                get(method="HEAD")
                get(If_None_Match=etag)
                with open(log) as f:
                    check([json.loads(x)["fault"] for x in f][-2:] == ["ok", "ok"], kind + ": no body, no fault")
                check(not server.used.get("%s times=1 match=abc at=%d" % (kind, i)), kind + ": times= unspent")
            set_mode("corrupt")
            check(get(Range="bytes=8-9")[2] == bytes([data[8] ^ 0xFF, data[9]]), "corrupt: first byte")
            set_mode("stall")
            c = http.client.HTTPConnection("127.0.0.1", server.server_address[1], timeout=0.5)
            c.request("GET", "/origin/v1/blob/abc", headers={"Range": "bytes=0-99"})
            r = c.getresponse()
            got = r.read(50)
            try:
                r.read(1)
                stalled = False
            except TimeoutError:
                stalled = True
            c.close()
            check(r.status == 206 and r.length is not None and got == data[:50] and stalled, "stall mid-body")
            set_mode("melt")
            check(get()[0] == 500, "a bad mode file is loud")
            with open(log) as f:
                lines = [json.loads(x) for x in f]
            check(any(e["range"] == "bytes=10-19" and e["s"] == 206 and e["len"] == 10 for e in lines), "log range")
            check(any(e["fault"] == "stall" for e in lines), "log fault")
            check(bind_ok("127.0.0.1") and bind_ok("10.111.85.20"), "harness addresses bind")
            check(not any(map(bind_ok, ("0.0.0.0", "::", "192.168.1.2", "name"))), "other addresses refused")
        finally:
            server.stopping.set()
            server.shutdown()
            server.server_close()
            thread.join()
    print("stub-mirror selftest ok")


def main():
    ap = argparse.ArgumentParser(description="the stub mirror of G15")
    ap.add_argument("--root", help="the directory served")
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=0)
    ap.add_argument("--mode-file")
    ap.add_argument("--log")
    ap.add_argument("--selftest", action="store_true")
    args = ap.parse_args()
    if args.selftest:
        selftest()
        return
    if not args.root or not os.path.isdir(args.root):
        ap.error("--root must name a directory")
    if not bind_ok(args.host):
        ap.error("--host must be loopback or in the harness's 10.111.0.0/16")
    server = Server((args.host, args.port), args.root, args.mode_file, args.log)

    def stop(_signum, _frame):
        raise SystemExit(0)

    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    print(server.server_address[1], flush=True)
    try:
        server.serve_forever(poll_interval=3600)
    finally:
        server.server_close()


if __name__ == "__main__":
    main()
