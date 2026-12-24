#!/usr/bin/env python3
"""The lab's install.111.network and its site mirror: read-only files over HTTP, one log line per request.

``install.111.network`` serves what the release host serves: ``/install.sh``, ``/v<calver>/…``, ``/stable/…`` (the
channel's current release, with its artifacts by hash under ``/stable/blob/``) and ``/204``. ``mirror.lab111`` serves the
distro packages and the wheels a machine without internet installs from. Which release is stable is one line in
``STABLE_FILE`` (``lab111.world`` writes it), read per request, so a scenario publishes a release while the nodes run.
"""

from __future__ import annotations

import html
import re
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import unquote, urlsplit

RELEASES = Path("/srv/releases")
MIRROR = Path("/srv/mirror")
STABLE_FILE = Path("/run/lab111/stable")
MANIFEST = "channel-111-stable.toml"
CHUNK = 1 << 16


def beneath(root: Path, rel: str) -> Path | None:
    """The regular file ``rel`` below ``root``, or None (absent, a directory, or a path that leaves the root)."""
    path = (root / rel).resolve()
    return path if path.is_relative_to(root.resolve()) and path.is_file() else None


def blob(release: Path, sha: str) -> Path | None:
    """The artifact of ``release`` with this SHA-256 (``blobs``: the ``sha256sum`` lines ``lab.py release`` wrote)."""
    listing = release / "blobs"
    if not re.fullmatch(r"[0-9a-f]{64}", sha) or not listing.is_file():
        return None
    for line in listing.read_text().splitlines():
        if line.startswith(sha):
            return beneath(release, line[66:])
    return None


def resolve(host: str, path: str) -> Path | None:
    """The file a request names, or None."""
    rel = path.lstrip("/")
    if host == "mirror.lab111":
        return beneath(MIRROR, rel)
    if re.fullmatch(r"v[0-9.]+/[^/]+", rel):
        return beneath(RELEASES, rel)
    if not STABLE_FILE.is_file():
        return None
    release = RELEASES / f"v{STABLE_FILE.read_text().strip()}"
    if rel == "install.sh":
        return beneath(release, rel)
    if rel in (f"stable/{MANIFEST}", f"stable/{MANIFEST}.minisig"):
        return beneath(release, rel.removeprefix("stable/"))
    if rel.startswith("stable/blob/"):
        return blob(release, rel.removeprefix("stable/blob/"))
    return None


def simple_index(path: str) -> str | None:
    """The PEP 503 page of ``/pypi/simple/<project>/``, or None."""
    m = re.fullmatch(r"/pypi/simple/([a-z0-9-]+)/", path)
    if not m:
        return None
    files = sorted(p.name for p in (MIRROR / "pypi").iterdir()
                   if re.sub(r"[-_.]+", "-", re.split(r"-\d", p.name)[0]).lower() == m[1])
    links = "".join(f'<a href="/pypi/{html.escape(n)}">{html.escape(n)}</a>\n' for n in files)
    return f"<!DOCTYPE html>\n{links}" if files else None


class Handler(BaseHTTPRequestHandler):
    """GET and HEAD; everything else is http.server's 501."""

    protocol_version = "HTTP/1.1"
    server_version = "lab111"
    sys_version = ""
    timeout = 30

    def do_GET(self) -> None:  # noqa: N802 (http.server's name)
        path = unquote(urlsplit(self.path).path)
        host = self.headers.get("Host", "").split(":")[0]
        if path == "/204":
            self._head(204, 0)
            return
        page = simple_index(path) if host == "mirror.lab111" else None
        if page is not None:
            body = page.encode()
            self._head(200, len(body), "text/html")
            if self.command == "GET":
                self.wfile.write(body)
            return
        file = resolve(host, path)
        if file is None:
            self._head(404, 0)
            return
        self._head(200, file.stat().st_size)
        if self.command == "GET":
            with file.open("rb") as f:
                while chunk := f.read(CHUNK):
                    self.wfile.write(chunk)

    do_HEAD = do_GET  # noqa: N815

    def _head(self, status: int, length: int, kind: str = "application/octet-stream") -> None:
        self.send_response(status)
        if status != 204:
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(length))
        self.end_headers()


if __name__ == "__main__":
    print("lab111 channel up", file=sys.stderr)
    ThreadingHTTPServer(("0.0.0.0", 80), Handler).serve_forever()
