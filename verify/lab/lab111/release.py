"""``lab.py release``: three signed releases of this tree, as the release checklist assembles them.

N is the build under test, N+1 the same build one day younger, N+2 one whose daemon dies at every start. All are signed
with the repo's DEV-ONLY fixture key and nothing else: where the tree's trust anchor is another key, the lab signs
nothing. Layout: ``<home>/releases/v<calver>/`` holds what ``install.111.network/v<calver>/`` serves, plus the shim, the
manifest and ``blobs`` (the artifacts by hash)."""

from __future__ import annotations

import datetime
import gzip
import hashlib
import io
import json
import re
import shutil
import tarfile
import tempfile
from pathlib import Path

from .docker import LabError, home, run
from .images import LXMF_LOCK, PRESENCE, REPO, rns_lock

TRIPLE = "x86_64-unknown-linux-musl"
OTHER_TRIPLE = "aarch64-unknown-linux-musl"
BOOTSTRAP = REPO / "1-bootstrap"
KEYS = BOOTSTRAP / "crates/node111/tests/fixtures/minisign"
ANCHOR = BOOTSTRAP / "keys/manifest-pub.key"
MANIFEST = "channel-111-stable.toml"
OLDEST = "2026.10.01"
MIRROR_URL = "http://127.0.0.1:8111"
"""Where a lab machine reaches the channel: its loopback forward (images/node/lab111-mirror.socket)."""
BROKEN = """#!/bin/sh
# The lab's broken release: every verb works except the one that matters.
if [ "${1:-}" = daemon ]; then
  echo "lab111: this release's daemon dies at start" >&2
  exit 1
fi
exec "$(dirname "$(readlink -f "$0")")/111-real" "$@"
"""


def key_line(text: str) -> str:
    """The key of a minisign ``.pub`` file: its one line that is no comment."""
    lines = [s for s in (ln.strip() for ln in text.splitlines()) if s and not s.startswith("untrusted comment:")]
    return lines[-1] if lines else ""


def dev_key(anchor: str, fixture: str) -> str:
    """The key the lab signs under; refuses a tree whose trust anchor is not the DEV-ONLY fixture."""
    if not key_line(anchor) or key_line(anchor) != key_line(fixture):
        raise LabError("keys/manifest-pub.key is not the DEV-ONLY fixture key: the lab signs nothing for a real channel")
    return key_line(anchor)


def after(version: str, days: int) -> str:
    """The calver ``days`` later, as long as the first (it is patched into a compiled binary)."""
    day = datetime.datetime.strptime(version, "%Y.%m.%d").date() + datetime.timedelta(days=days)
    return day.strftime("%Y.%m.%d")


def patched(binary: bytes, old: str, new: str) -> bytes:
    """The binary with its compiled-in version replaced by one of the same length."""
    if len(old) != len(new) or old.encode() not in binary:
        raise LabError(f"cannot turn {old} into {new} in this binary")
    return binary.replace(old.encode(), new.encode())


def listing(tree: dict[str, tuple[bytes, int]]) -> bytes:
    """``share/payload.manifest`` of a payload: ``sha256  path`` of every file in it."""
    return "".join(f"{hashlib.sha256(data).hexdigest()}  {rel}\n" for rel, (data, _) in sorted(tree.items())).encode()


def tarball(tree: dict[str, tuple[bytes, int]]) -> bytes:
    """The files as a reproducible ``.tar.gz``: sorted, no owner, no date, no ``./`` (the node refuses it)."""
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.USTAR_FORMAT) as tar:
        for rel, (data, mode) in sorted(tree.items()):
            info = tarfile.TarInfo(rel)
            info.size, info.mode = len(data), mode
            tar.addfile(info, io.BytesIO(data))
    return gzip.compress(raw.getvalue(), compresslevel=1, mtime=0)


def knowledge(root: Path) -> dict[str, tuple[bytes, int]]:
    """The knowledge base a release carries: the entries and their indexes, not the layer's own documents."""
    out = {}
    for p in sorted(root.rglob("*")):
        rel = p.relative_to(root)
        if rel.parts[0] == "_meta" or str(rel) in ("AGENTS.md", "README.md", "TASKS.md") or not p.is_file():
            continue
        if p.suffix == ".md" or p.name == "llms.txt":
            out[str(rel)] = (p.read_bytes(), 0o644)
    return out


def version_of(binary: Path) -> str:
    """What the binary says it is."""
    said = run([str(binary), "--version"], timeout=20).stdout
    m = re.search(r"\b(\d{4}\.\d{2}\.\d{2})\b", said)
    if not m:
        raise LabError(f"{binary} --version says {said.strip()[:100]!r}")
    return m[1]


def one(out: Path, version: str, bins: dict[str, tuple[bytes, int]], node: bytes, pubkey: str) -> None:
    """One release directory: artifacts, shim, manifest, signature, and the check that the signature holds."""
    arts = out / f"v{version}"
    arts.mkdir(parents=True)
    kb = knowledge(REPO / "0-knowledge")
    presence = {f"share/meshtastic-presence/{n}": ((PRESENCE / n).read_bytes(), 0o644)
                for n in ("meshtastic_presence.py", "meshtastic-presence-lock.txt", "LICENSE")}
    tree = bins | {f"share/kb/{rel}": f for rel, f in kb.items()} | presence
    tree["share/payload.manifest"] = (listing(tree), 0o644)
    (arts / f"111-{TRIPLE}").write_bytes(node)
    (arts / f"payload-{TRIPLE}.tar.gz").write_bytes(tarball(tree))
    (arts / "kb.tar.gz").write_bytes(tarball(kb))
    (arts / "rns-lock.txt").write_text(rns_lock(LXMF_LOCK.read_text()))
    shutil.copyfile(PRESENCE / "meshtastic-presence-lock.txt", arts / "meshtastic-presence-lock.txt")
    manifest = arts / MANIFEST
    run(["python3", "-I", "-B", str(BOOTSTRAP / "manifest/gen-manifest.py"), "--version", version, "--artifacts-dir",
         str(arts), "--min-upgrade-from", OLDEST, "--url-base", f"{MIRROR_URL}/v{version}", "--keychain-gen", "0",
         "--pubkey", pubkey, "--out", str(manifest)])
    sig = f"{manifest}.minisig"
    run(["minisign", "-S", "-W", "-s", str(KEYS / "test.key"), "-m", str(manifest), "-x", sig])
    run(["minisign", "-V", "-q", "-P", pubkey, "-m", str(manifest), "-x", sig])
    with tempfile.TemporaryDirectory() as tmp:
        # gen-shim.sh pins both architectures; the lab has one, so the other's pin is of a file nobody serves.
        (Path(tmp) / f"111-{TRIPLE}").write_bytes(node)
        (Path(tmp) / f"111-{OTHER_TRIPLE}").write_bytes(b"not built in the lab\n")
        run(["sh", str(BOOTSTRAP / "scripts/gen-shim.sh"), version, tmp, f"{tmp}/dist"])
        shutil.copyfile(f"{tmp}/dist/install.sh", arts / "install.sh")
    (arts / "blobs").write_text("".join(f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.name}\n"
                                        for p in sorted(arts.iterdir()) if p.name != "blobs"))


def make(node: Path, agent: Path, say=print) -> dict[str, str]:
    """All three releases from a node binary and an agent binary; replaces the ones that were there."""
    pubkey = dev_key(ANCHOR.read_text(), (KEYS / "test.pub").read_text())
    for p in (node, agent):
        if not p.is_file():
            raise LabError(f"no binary at {p} (1-bootstrap/scripts/cross-build.sh builds the node)")
    base = version_of(node)
    names = {"current": base, "next": after(base, 1), "broken": after(base, 2)}
    out = home() / "releases.new"
    shutil.rmtree(out, ignore_errors=True)
    binary, helper = node.read_bytes(), agent.read_bytes()
    for role, version in names.items():
        code = binary if version == base else patched(binary, base, version)
        bins = {"bin/111": (code, 0o755), "bin/111-agent": (helper, 0o755)}
        if role == "broken":
            bins |= {"bin/111": (BROKEN.encode(), 0o755), "bin/111-real": (code, 0o755)}
        one(out, version, bins, code, pubkey)
        with tempfile.NamedTemporaryFile(delete=False) as f:
            f.write(code)
        try:
            Path(f.name).chmod(0o755)
            if version_of(Path(f.name)) != version:
                raise LabError(f"the {role} binary does not say {version}")
        finally:
            Path(f.name).unlink()
        say(f"{role}: v{version}")
    commit = run(["git", "-C", str(REPO), "rev-parse", "--short", "HEAD"], check=False).stdout.strip()
    (out / "releases.json").write_text(json.dumps(names | {"tree": commit,
                                                           "binary": hashlib.sha256(binary).hexdigest()}, indent=1))
    final = home() / "releases"
    shutil.rmtree(final, ignore_errors=True)
    out.rename(final)
    return names


def load() -> dict[str, str]:
    """What ``make`` left: ``current``, ``next``, ``broken`` (calvers), ``tree`` and ``binary`` (where they came from)."""
    f = home() / "releases" / "releases.json"
    if not f.is_file():
        raise LabError("no releases: run lab.py release")
    return json.loads(f.read_text())
