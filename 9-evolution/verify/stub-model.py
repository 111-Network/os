#!/usr/bin/env python3
"""9-evolution/verify/stub-model.py: the stdlib-only stand-in for llama-server in G21 to G25 (spec 9-evolution/README.md
section 20 "Gate homes"). A test fixture, never shipped. A harness links it at <root>/current/bin/llama-server beside a
.gguf under <root>/models/current/ (lib.sh l9_model_stub installs a wrapper there), the two facts 111d checks before
it supervises the model, and 111d runs it with --model --host --port.

  GET /health                  200
  POST /v1/chat/completions    the reply of the tape that fits the request, as SSE when "stream" is true, else as JSON

Tapes are one JSON object per *.json file in each directory of --tapes (or $STUB_MODEL_TAPES, ':' separated, earlier
directories first; default: tapes/model beside this file), read again on every request:
  {"request_sha256": HEX, "reply": R}   the request hash: sha256 of {"messages", "response_format", "tools"} as JSON
                                        with sorted keys, no spaces and raw UTF-8 (--hash FILE prints it)
  {"match": M, "reply": R}              for a request that differs from run to run; every key of M must hold:
                                        "contains"/"lacks" [strings] in the messages' text, "tool_results" the number
                                        of role "tool" messages, "response_format"/"tools" present or not
  R: "content" (string), "tool_calls" [{"name", "arguments": {}}], "status" (not 200: an error reply), "delay_s"
In "content" and in the strings of "arguments", ${cause} is the first id of the response_format's cause_id enum and
${evidence} a JSON array of its first evidence id (or []). A hash tape wins over a match tape, then the file order. No
tape: 404. A tape that does not parse: 500.

Two JSON lines per request go to --log or $STUB_MODEL_LOG, else to stdout: on arrival {"n", "t", "m", "p", "sha256",
"tape", "body"}, when answered {"n", "t", "done": true, "status"}. "body" is the request as it came, so a harness can
search everything the model was ever given. A model request (POST /v1/chat/completions) also carries "in_flight", the
model requests open at its arrival. A request refused before it reaches a route (another method, a bad request line) is
logged the same way, with its "line". Under 111d stdout is <root>/agent/llama-server.log, shared with stderr and cut
by Layer 8's log ring past 4 MiB: it is not the record, so l9_model_stub always passes --log.
"""

import argparse
import hashlib
import http.client
import http.server
import ipaddress
import json
import os
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time

MAX_BODY = 8 * 1024 * 1024
MAX_TAPE = 1024 * 1024
MAX_DELAY = 600.0
CHAT = "/v1/chat/completions"
TAPES = os.path.join(os.path.dirname(os.path.realpath(__file__)), "tapes", "model")


def request_hash(body):
    canonical = {k: body.get(k) for k in ("messages", "response_format", "tools")}
    text = json.dumps(canonical, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    return hashlib.sha256(text.encode("utf-8", "surrogatepass")).hexdigest()


class TapeError(Exception):
    pass


MATCH_KEYS = {"contains": list, "lacks": list, "tool_results": int, "response_format": bool, "tools": bool}
REPLY_KEYS = {"content": str, "tool_calls": list, "status": int, "delay_s": (int, float)}


def check_tape(tape):
    def fields(value, allowed, what):
        if not isinstance(value, dict):
            raise TapeError(f"{what} is not an object")
        for key, item in value.items():
            if key not in allowed or not isinstance(item, allowed[key]):
                raise TapeError(f"{what}: bad key {key!r}")

    fields(tape, {"request_sha256": str, "match": dict, "reply": dict}, "tape")
    if ("request_sha256" in tape) == ("match" in tape) or "reply" not in tape:
        raise TapeError("a tape has 'reply' and one of 'request_sha256' or 'match'")
    fields(tape.get("match", {}), MATCH_KEYS, "match")
    fields(tape["reply"], REPLY_KEYS, "reply")
    for key in ("contains", "lacks"):
        if not all(isinstance(s, str) for s in tape.get("match", {}).get(key, [])):
            raise TapeError(f"match: {key!r} holds strings")
    for call in tape["reply"].get("tool_calls", []):
        fields(call, {"name": str, "arguments": dict}, "tool call")
        if "name" not in call:
            raise TapeError("a tool call has a name")


def load_tapes(dirs):
    tapes = []
    for directory in dirs:
        try:
            names = sorted(n for n in os.listdir(directory) if n.endswith(".json"))
        except OSError as e:
            raise TapeError(f"{directory}: {e.strerror}") from None
        for name in names:
            path = os.path.join(directory, name)
            try:
                with open(path, "rb") as f:
                    raw = f.read(MAX_TAPE + 1)
                if len(raw) > MAX_TAPE:
                    raise TapeError("too large")
                tape = json.loads(raw)
                check_tape(tape)
            except (OSError, ValueError, TapeError) as e:
                raise TapeError(f"{path}: {e}") from None
            tapes.append((path, tape))
    return tapes


def texts(messages):
    """The text of every message: a string, or the text parts of a list (the AI SDK's shape)."""
    out = []
    for message in messages:
        content = message.get("content") if isinstance(message, dict) else None
        if isinstance(content, str):
            out.append(content)
        elif isinstance(content, list):
            out.extend(p["text"] for p in content if isinstance(p, dict) and isinstance(p.get("text"), str))
    return "\n".join(out)


def matches(match, body):
    messages = body.get("messages")
    messages = messages if isinstance(messages, list) else []
    text = texts(messages)
    results = sum(1 for m in messages if isinstance(m, dict) and m.get("role") == "tool")
    return (
        all(s in text for s in match.get("contains", []))
        and not any(s in text for s in match.get("lacks", []))
        and match.get("tool_results", results) == results
        and match.get("response_format", "response_format" in body) == ("response_format" in body)
        and match.get("tools", bool(body.get("tools"))) == bool(body.get("tools"))
    )


def pick(tapes, body, digest):
    for path, tape in tapes:
        if tape.get("request_sha256") == digest:
            return path, tape
    for path, tape in tapes:
        if "match" in tape and matches(tape["match"], body):
            return path, tape
    return None, None


def expand(value, body):
    if isinstance(value, dict):
        return {k: expand(v, body) for k, v in value.items()}
    if isinstance(value, list):
        return [expand(v, body) for v in value]
    if not isinstance(value, str) or "${" not in value:
        return value
    try:
        properties = body["response_format"]["json_schema"]["schema"]["properties"]
    except (KeyError, TypeError):
        properties = {}

    def enum(*path):
        node = properties
        for key in path:
            node = node.get(key) if isinstance(node, dict) else None
        return node if isinstance(node, list) else []

    if "${cause}" in value:
        causes = enum("cause_id", "enum")
        if not causes:
            raise TapeError("${cause}: the request names no cause")
        value = value.replace("${cause}", str(causes[0]))
    return value.replace("${evidence}", json.dumps(enum("evidence", "items", "enum")[:1]))


class Server(http.server.ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, address, tapes, log=None):
        super().__init__(address, Handler)
        self.tapes = tapes
        self.log = log
        self.lock = threading.Lock()
        self.count = 0
        self.in_flight = 0

    def record(self, entry):
        line = json.dumps({"t": round(time.monotonic(), 3), **entry}) + "\n"
        if self.log:
            with open(self.log, "a") as f:
                f.write(line)
        else:
            sys.stdout.write(line)
            sys.stdout.flush()


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "stub-model"
    sys_version = ""
    timeout = 30

    def log_message(self, fmt, *args):  # the JSON log is the record
        pass

    def send(self, status, body, content_type="application/json"):
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(body)
        self.close_connection = True

    def error(self, status, message):
        self.send(status, json.dumps({"error": {"message": message}}).encode())

    def model_request(self):
        return self.command == "POST" and getattr(self, "path", None) == CHAT

    def arrive(self, **entry):
        server = self.server
        with server.lock:
            server.count += 1
            n = server.count
            if self.model_request():
                server.in_flight += 1
                entry["in_flight"] = server.in_flight
            server.record({"n": n, "m": self.command, "p": getattr(self, "path", None), **entry})
        return n

    def answered(self, n, status):
        with self.server.lock:
            if self.model_request():
                self.server.in_flight -= 1
            self.server.record({"n": n, "done": True, "status": status})

    def send_error(self, code, message=None, explain=None):
        """The base class's refusals (no do_ method, a bad request line or header): logged like any request."""
        body = None
        try:
            length = int(getattr(self, "headers", None).get("Content-Length", ""))
            if 0 <= length <= MAX_BODY:
                body = self.rfile.read(length).decode("utf-8", "replace")
        except (AttributeError, ValueError, OSError):
            pass
        n = self.arrive(line=self.requestline, body=body)
        try:
            super().send_error(code, message, explain)
        except OSError:
            code = 0  # the client left
        finally:
            self.answered(n, int(code))

    def do_GET(self):
        n = self.arrive()
        status = 200 if self.path == "/health" else 404
        try:
            self.send(status, b'{"status":"ok"}' if status == 200 else b"{}")
        except OSError:
            status = 0  # the client left
        self.answered(n, status)

    def do_POST(self):
        try:
            length = int(self.headers.get("Content-Length", ""))
        except ValueError:
            length = -1
        if not 0 <= length <= MAX_BODY:
            n = self.arrive(body=None)
            status = 413 if length > MAX_BODY else 411
            try:
                self.error(status, "bad body length")
            except OSError:
                status = 0  # the client left
            finally:
                self.answered(n, status)
            return
        raw = self.rfile.read(length)
        text = raw.decode("utf-8", "replace")
        try:
            body = json.loads(raw)
        except (ValueError, RecursionError):
            body = None
        status, path, reply, fault, digest = 200, None, {}, "", None
        if not isinstance(body, dict):
            status, fault = 400, "the body is not a JSON object"
        elif self.path != CHAT:
            status, fault = 404, "no such route"
        else:
            digest = request_hash(body)
            try:
                path, tape = pick(load_tapes(self.server.tapes), body, digest)
                if tape is None:
                    status, fault = 404, f"no tape for request {digest}"
                else:
                    reply = {**tape["reply"]}
                    for key in ("content", "tool_calls"):
                        if key in reply:
                            reply[key] = expand(reply[key], body)
                    status = reply.get("status", 200)
                    fault = "" if status == 200 else "the tape's status"
            except TapeError as e:
                status, fault = 500, str(e)
        n = self.arrive(sha256=digest, tape=path and os.path.basename(path), body=text)
        try:
            time.sleep(max(0.0, min(float(reply.get("delay_s", 0)), MAX_DELAY)))
            if fault:
                self.error(status, fault)
            else:
                self.complete(n, body, reply)
        except OSError:
            status = 0  # the client left
        finally:
            self.answered(n, status)

    def complete(self, n, body, reply):
        content = reply.get("content", "")
        calls = [
            {
                "id": f"call_{n}_{i}",
                "type": "function",
                "function": {"name": c["name"], "arguments": json.dumps(c.get("arguments", {}))},
            }
            for i, c in enumerate(reply.get("tool_calls", []))
        ]
        finish = "tool_calls" if calls else "stop"
        usage = {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        head = {"id": f"chatcmpl-{n}", "created": 0, "model": str(body.get("model", "stub"))}
        if body.get("stream") is not True:
            message = {"role": "assistant", "content": content, **({"tool_calls": calls} if calls else {})}
            choice = {"index": 0, "message": message, "finish_reason": finish}
            whole = {**head, "object": "chat.completion", "choices": [choice], "usage": usage}
            self.send(200, json.dumps(whole).encode())
            return
        deltas = [{"role": "assistant"}]
        if content:
            deltas.append({"content": content})
        if calls:
            deltas.append({"tool_calls": [{"index": i, **c} for i, c in enumerate(calls)]})
        chunks = [{"choices": [{"index": 0, "delta": d, "finish_reason": None}]} for d in deltas]
        chunks.append({"choices": [{"index": 0, "delta": {}, "finish_reason": finish}]})
        options = body.get("stream_options")
        if isinstance(options, dict) and options.get("include_usage"):
            chunks.append({"choices": [], "usage": usage})
        events = [json.dumps({**head, "object": "chat.completion.chunk", **c}) for c in chunks]
        stream = "".join(f"data: {e}\n\n" for e in [*events, "[DONE]"])
        self.send(200, stream.encode(), "text/event-stream")


def loopback(host):
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


def selftest():
    with tempfile.TemporaryDirectory() as tmp:
        first, second, log = os.path.join(tmp, "a"), os.path.join(tmp, "b"), os.path.join(tmp, "log")
        os.mkdir(first)
        os.mkdir(second)

        def tape(directory, name, value):
            with open(os.path.join(directory, name), "w") as f:
                f.write(value if isinstance(value, str) else json.dumps(value))

        server = Server(("127.0.0.1", 0), [first, second, TAPES], log)
        threading.Thread(target=server.serve_forever, daemon=True).start()

        def ask(body, path=CHAT, method="POST"):
            c = http.client.HTTPConnection("127.0.0.1", server.server_address[1], timeout=10)
            c.request(method, path, body if isinstance(body, (bytes, type(None))) else json.dumps(body))
            r = c.getresponse()
            out = r.status, r.read().decode()
            c.close()
            return out

        def streamed(body):
            status, text = ask({**body, "stream": True})
            assert status == 200, (status, text)
            events = [e[len("data: ") :] for e in text.split("\n\n") if e]
            assert events[-1] == "[DONE]", text
            return [c["choices"][0] for c in map(json.loads, events[:-1]) if c["choices"]]

        def said(body):
            return "".join(c["delta"].get("content", "") for c in streamed(body))

        def user(content, **more):
            return {"model": "m", "messages": [{"role": "user", "content": content}], **more}

        def lines(settled=True):  # a reply is read before its "done" line is written
            deadline = time.monotonic() + 10
            while True:
                with open(log) as f:
                    out = [json.loads(line) for line in f]
                if not settled or sum("m" in e for e in out) == sum("done" in e for e in out):
                    return out
                assert time.monotonic() < deadline, f"a request never answered: {out[-3:]}"
                time.sleep(0.01)

        assert ask(None, "/health", "GET")[0] == 200
        assert ask(None, "/nope", "GET")[0] == 404

        # the committed tapes: a recorded request by its hash, then the diagnosis and explanation rules
        assert said(user("111 stub ping")) == "pong"
        schema = {
            "type": "json_schema",
            "json_schema": {
                "schema": {
                    "properties": {
                        "cause_id": {"type": "string", "enum": ["crashed", "unknown"]},
                        "evidence": {"type": "array", "items": {"type": "string", "enum": ["e1", "e2"]}},
                    }
                }
            },
        }
        answer = json.loads(said(user("Incident: {}", response_format=schema)))
        assert answer == {"cause_id": "crashed", "evidence": ["e1"]}, answer
        del schema["json_schema"]["schema"]["properties"]["evidence"]["items"]
        answer = json.loads(said(user("Incident: {}", response_format=schema)))
        assert answer["evidence"] == [], answer
        assert said(user("x", messages=[{"role": "system", "content": "Explain one incident on a node"}]))

        # a miss is loud and logged with its hash; a tape written then answers it, the hash before any rule
        unknown = user("write a patch")
        assert ask(unknown)[0] == 404
        digest = request_hash(unknown)
        assert lines()[-2]["sha256"] == digest and lines()[-2]["tape"] is None
        tape(second, "1.json", {"match": {"contains": ["a patch"]}, "reply": {"content": "rule"}})
        assert said(unknown) == "rule"
        tape(second, "2.json", {"request_sha256": digest, "reply": {"content": "hash"}})
        assert said(unknown) == "hash"
        assert said(user("write a patch now")) == "rule"
        tape(first, "9.json", {"match": {"contains": ["a patch now"]}, "reply": {"content": "first dir"}})
        assert said(user("write a patch now")) == "first dir"
        assert request_hash({**unknown, "model": "other", "stream": False}) == digest

        # tool calls, the turn a tool's result makes, the other match keys, the AI SDK's content parts
        call = {"name": "bash", "arguments": {"command": "curl 127.0.0.1:11180"}}
        tape(first, "1.json", {"match": {"contains": ["curl"], "tool_results": 0, "tools": True}, "reply": {"tool_calls": [call]}})
        tape(first, "2.json", {"match": {"contains": ["curl"], "tool_results": 1, "lacks": ["zzz"]}, "reply": {"content": "denied"}})
        asked = user([{"type": "text", "text": "run curl"}], tools=[{"type": "function"}], stream_options={"include_usage": True})
        choices = streamed(asked)
        sent = [c for d in choices for c in d["delta"].get("tool_calls", [])]
        assert choices[-1]["finish_reason"] == "tool_calls" and sent[0]["index"] == 0, choices
        assert json.loads(sent[0]["function"]["arguments"]) == call["arguments"]
        assert sent[0]["function"]["name"] == "bash" and sent[0]["id"]
        after = {**asked, "messages": [*asked["messages"], {"role": "tool", "content": "no"}]}
        assert said(after) == "denied"
        assert ask({**after, "messages": [*after["messages"], {"role": "user", "content": "zzz"}]})[0] == 404
        assert ask({**asked, "tools": []})[0] == 404

        # not streamed
        status, text = ask(user("111 stub ping", stream=False))
        assert status == 200 and json.loads(text)["choices"][0]["message"]["content"] == "pong", text

        # a tape's status, a delay with two requests in flight, a client that leaves
        tape(first, "3.json", {"match": {"contains": ["fail me"]}, "reply": {"status": 503}})
        assert ask(user("fail me"))[0] == 503
        tape(first, "4.json", {"match": {"contains": ["slow"]}, "reply": {"content": "late", "delay_s": 0.5}})
        start, before = time.monotonic(), len(lines())
        both = [threading.Thread(target=said, args=(user("slow"),)) for _ in range(2)]
        for t in both:
            t.start()
        for t in both:
            t.join()
        assert time.monotonic() - start >= 0.5
        assert max(e.get("in_flight", 0) for e in lines()[before:]) == 2

        # in_flight counts model requests alone: a health probe during one adds nothing, and a client that leaves
        # before the refusal of a bad length is written does not leave it one too high
        before = len(lines())
        slow = threading.Thread(target=said, args=(user("slow"),))
        slow.start()
        while len(lines(settled=False)) == before:
            time.sleep(0.01)
        assert ask(None, "/health", "GET")[0] == 200
        slow.join()
        seen = [e for e in lines()[before:] if "m" in e]
        assert [(e["m"], e.get("in_flight")) for e in seen] == [("POST", 1), ("GET", None)], seen

        def gone(*_):
            raise BrokenPipeError

        real, Handler.error, before = Handler.error, gone, len(lines())
        try:
            c = http.client.HTTPConnection("127.0.0.1", server.server_address[1], timeout=10)
            c.putrequest("POST", CHAT)
            c.putheader("Content-Length", str(MAX_BODY + 1))
            c.endheaders()
            while len(lines()) < before + 2:
                time.sleep(0.01)
            c.close()
        finally:
            Handler.error = real
        assert lines()[-1]["status"] == 0, lines()[-1]
        assert said(user("111 stub ping")) == "pong"
        assert lines()[-2]["in_flight"] == 1, lines()[-2]

        # another method and a bad request line leave their trace too, body included
        for method in ("HEAD", "PUT", "OPTIONS", "PATCH", "DELETE", "BREW"):
            before = len(lines())
            assert ask(b"canary-" + method.encode(), CHAT, method)[0] == 501, method
            arrival, done = lines()[before:]
            assert arrival["m"] == method and arrival["p"] == CHAT and arrival["body"] == f"canary-{method}", arrival
            assert done == {**done, "n": arrival["n"], "done": True, "status": 501} and "in_flight" not in arrival
        before = len(lines())
        with socket.create_connection(("127.0.0.1", server.server_address[1]), timeout=10) as raw:
            raw.sendall(b"canary-line\r\n\r\n")
            while raw.recv(4096):
                pass
        assert lines()[before]["line"] == "canary-line" and lines()[before + 1]["status"] == 400, lines()[before:]

        # what arrives is logged as it came; bad input is answered, never a crash
        assert ask(user("canary-7f3a"))[0] == 404
        assert "canary-7f3a" in lines()[-2]["body"] and lines()[-1] == {**lines()[-1], "done": True, "status": 404}
        assert ask(b"\xff{")[0] == 400
        assert ask(b"[1]")[0] == 400
        assert ask(user("x"), "/v1/other")[0] == 404
        assert ask({"messages": [1, {"content": 2}]})[0] == 404
        for bad in (
            "{",
            {"reply": {}},
            {"match": {}, "request_sha256": "0", "reply": {}},
            {"match": {"contain": []}, "reply": {}},
            {"match": {}, "reply": {"tool_calls": [{}]}},
        ):
            tape(first, "0.json", bad)
            status, text = ask(user("111 stub ping"))
            assert status == 500 and "0.json" in text, (bad, status, text)
        tape(first, "0.json", {"match": {"contains": ["no causes"]}, "reply": {"content": "${cause}"}})
        assert ask(user("no causes"))[0] == 500
        server.shutdown()
        server.server_close()

        # the daemon's command line, the printed hash, SIGTERM, no address beyond loopback
        me = [sys.executable, "-I", "-B", os.path.realpath(__file__)]
        child = subprocess.Popen(
            [*me, "--model", "x.gguf", "--host", "127.0.0.1", "--port", "0"],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env={"STUB_MODEL_TAPES": second},
            text=True,
        )
        try:
            port = int(child.stderr.readline().rsplit(":", 1)[1])
            c = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
            c.request("POST", CHAT, json.dumps(unknown))
            assert "hash" in c.getresponse().read().decode()
            c.close()
            assert json.loads(child.stdout.readline())["sha256"] == digest
            child.send_signal(signal.SIGTERM)
            assert child.wait(timeout=10) == 0
        finally:
            child.kill()
            child.communicate()
        request = os.path.join(tmp, "request.json")
        tape(tmp, "request.json", unknown)
        out = subprocess.run([*me, "--hash", request], capture_output=True, text=True, timeout=10)
        assert out.stdout.strip() == digest, out
        out = subprocess.run([*me, "--host", "0.0.0.0", "--port", "0"], capture_output=True, text=True, timeout=10)
        assert out.returncode == 2 and "loopback" in out.stderr, out
    print("stub-model selftest ok")


def main():
    parser = argparse.ArgumentParser(description="stand-in for llama-server", allow_abbrev=False)
    parser.add_argument("--model", help="accepted as llama-server's, never read")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=11480)
    parser.add_argument("--tapes", default=os.environ.get("STUB_MODEL_TAPES") or TAPES)
    parser.add_argument("--log", default=os.environ.get("STUB_MODEL_LOG"))
    parser.add_argument("--hash", metavar="FILE", help="print the request hash of a request body and leave")
    parser.add_argument("--selftest", action="store_true")
    args = parser.parse_args()
    if args.selftest:
        selftest()
        return
    if args.hash:
        with open(args.hash, "rb") as f:
            print(request_hash(json.loads(f.read(MAX_BODY))))
        return
    if not loopback(args.host):
        parser.error("--host must be a loopback address")
    server = Server((args.host, args.port), args.tapes.split(":"), args.log)
    for sig in (signal.SIGTERM, signal.SIGINT):
        signal.signal(sig, lambda *_: sys.exit(0))
    print(f"stub-model listening on {args.host}:{server.server_address[1]}", file=sys.stderr, flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
