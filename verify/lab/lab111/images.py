"""``lab.py images``: the one step that uses the network. Pulls by digest, builds the machines and the site mirror, all of it
with the box's docker; ``deliver`` brings the result to the lab's own daemon, which has no network."""

from __future__ import annotations

import os
import re
import shutil
import subprocess
from pathlib import Path

import tomllib

from .docker import LABEL, LabError, clean_env, docker, exists, home, run

IMAGES = Path(__file__).resolve().parents[1] / "images"
REPO = IMAGES.parents[2]
PINS = IMAGES / "pins.toml"
DISTROS = ("debian", "fedora", "arch")
COMPANIONS = ("ntfy", "llama", "meshtastic")
LXMF_LOCK = REPO / "1-bootstrap/crates/node111/assets/components/lxmf.lock.txt"
PRESENCE = REPO / "5-messaging/sidecars/meshtastic-presence"
PROXY_VARS = ("HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY", "http_proxy", "https_proxy", "no_proxy")


def tag(name: str) -> str:
    """The name of a lab image."""
    return f"111lab/{name}:latest"


def pins(text: str) -> dict[str, str]:
    """``pins.toml`` as name to ``repo@sha256:…``; a pin without a digest is refused."""
    out = {}
    for name, pin in tomllib.loads(text).items():
        if not re.fullmatch(r"sha256:[0-9a-f]{64}", pin.get("digest", "")):
            raise LabError(f"pins.toml [{name}] has no sha256 digest")
        out[name] = f"{pin['ref'].rsplit(':', 1)[0]}@{pin['digest']}"
    return out


def rns_lock(lxmf_lock: str) -> str:
    """The release's ``rns-lock.txt``: the LXMF helper's lock without LXMF itself.

    The repo has no source for that release file, only the rule that both name the same rns
    (6-transport/sidecars/lxmf-sidecar/requirements.in), so the lab derives it from the lock that exists."""
    blocks = re.split(r"(?m)^(?=[A-Za-z0-9][\w.-]*==)", lxmf_lock)
    kept = [re.sub(r"(?m)^#.*\n", "", b) for b in blocks[1:] if not b.startswith("lxmf==")]
    if not any(b.startswith("rns==") for b in kept):
        raise LabError("the LXMF lock names no rns")
    return "".join(kept)


def build(name: str, dockerfile: str, base: str, *extra: str, target: str = "", say=print) -> None:
    """One ``docker build``. The proxy variables are build arguments (docker keeps them out of the image) and the
    box's CA bundle is a build secret; nothing else of the environment goes in."""
    say(f"build {name}")
    ca = os.environ.get("SSL_CERT_FILE", "")
    if not ca or not Path(ca).is_file():
        ca = "/dev/null"
    cmd = ["docker", "build", "--quiet", "--network", "host", "--label", f"{LABEL}=images",
           "--build-arg", f"BASE={base}", "--secret", f"id=ca,src={ca}", "-f", str(IMAGES / dockerfile)]
    for var in PROXY_VARS:
        if os.environ.get(var):
            cmd += ["--build-arg", f"{var}={os.environ[var]}"]
    cmd += ["--target", target] if target else []
    run([*cmd, *extra, str(IMAGES)], timeout=1500)


def pull(ref: str, say=print) -> None:
    """The image, by digest, unless it is here."""
    if not exists("image", ref):
        say(f"pull {ref}")
        docker("pull", "-q", ref, timeout=1500)


def fetch(only: list[str], say=print) -> None:
    """Every image a run needs. ``only`` narrows it to the named distros and companions."""
    pinned = pins(PINS.read_text())
    unknown = set(only) - set(DISTROS) - set(COMPANIONS) - {"channel"}
    if unknown:
        raise LabError(f"no such image: {', '.join(sorted(unknown))}")
    wanted = [n for n in (*DISTROS, *COMPANIONS, "channel") if not only or n in only]
    locks, mirror = home() / "locks", home() / "mirror"
    locks.mkdir(parents=True, exist_ok=True)
    (locks / "rns-lock.txt").write_text(rns_lock(LXMF_LOCK.read_text()))
    shutil.copyfile(LXMF_LOCK, locks / "lxmf-lock.txt")
    shutil.copyfile(PRESENCE / "meshtastic-presence-lock.txt", locks / "presence-lock.txt")
    shutil.copyfile(IMAGES / "wheels", locks / "wheels")
    context = ["--build-context", f"locks={locks}"]
    for name in wanted:
        if name in COMPANIONS:
            pull(pinned[name], say)
            docker("tag", pinned[name], tag(name))
    for name in wanted:
        if name in DISTROS:
            pull(pinned[name], say)
            build(name, f"{name}.Dockerfile", pinned[name], *context, "-t", tag(name), target="node", say=say)
            shutil.rmtree(mirror / name, ignore_errors=True)
            build(f"{name}'s packages and wheels", f"{name}.Dockerfile", pinned[name], *context,
                  "--output", f"type=local,dest={mirror / name}", target="packages", say=say)
    if "channel" in wanted:
        merged = merge_mirror(mirror)
        pull(pinned["alpine"], say)
        build("python", "python.Dockerfile", pinned["alpine"], "-t", tag("python"), say=say)
        build("channel", "channel.Dockerfile", tag("python"), "--build-context", f"mirror={merged}",
              "-t", tag("channel"), say=say)


def merge_mirror(mirror: Path) -> Path:
    """The distros' package folders side by side and their wheels in one ``pypi`` folder, as the channel serves them."""
    merged = mirror / "merged"
    shutil.rmtree(merged, ignore_errors=True)
    (merged / "pypi").mkdir(parents=True)
    for name in DISTROS:
        if not (mirror / name / name).is_dir():
            raise LabError(f"no packages for {name}: run lab.py images {name}")
        shutil.copytree(mirror / name / name, merged / name, copy_function=os.link)
        for wheel in (mirror / name / "pypi").iterdir():
            target = merged / "pypi" / wheel.name
            if not target.exists():
                os.link(wheel, target)
    return merged


def move_pins(say=print) -> None:
    """Looks each tag up again and rewrites the digests: a deliberate act, reviewed as a diff."""
    text = PINS.read_text()
    for name, pin in tomllib.loads(text).items():
        got = run(["docker", "buildx", "imagetools", "inspect", pin["ref"], "--format", "{{.Manifest.Digest}}"],
                  timeout=120, env=clean_env() | {v: os.environ[v] for v in PROXY_VARS if v in os.environ}
                  ).stdout.strip()
        if not re.fullmatch(r"sha256:[0-9a-f]{64}", got):
            raise LabError(f"no digest for {pin['ref']}: {got[:200]}")
        say(f"{name}: {'unchanged' if got == pin['digest'] else got}")
        text = text.replace(pin["digest"], got)
    PINS.write_text(text)


def deliver(names: list[str], say=print) -> None:
    """Copies what the box's docker built (or built again since) into the lab's own daemon. Without the box's docker the lab
    goes on with what it has."""
    for ref in (tag(n) for n in names):
        built = docker("image", "inspect", "-f", "{{.Created}}", ref, box=True, check=False).stdout
        if not built or built == docker("image", "inspect", "-f", "{{.Created}}", ref, check=False).stdout:
            continue
        say(f"note: copying {ref} into the lab's docker", flush=True)
        with subprocess.Popen(["docker", "save", ref], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                              env=clean_env(box=True), start_new_session=True) as save:
            got = subprocess.run(["docker", "load", "-q"], stdin=save.stdout, capture_output=True, env=clean_env(),
                                 check=False, start_new_session=True)
        if got.returncode or save.returncode:
            raise LabError(f"{ref} did not get into the lab's docker: {got.stderr.decode('utf-8', 'replace')[-400:]}")
        docker("image", "prune", "-f")  # the one it replaces; every image in this daemon is the lab's


def missing(names: list[str]) -> list[str]:
    """Which of these lab images are not built."""
    return [n for n in names if not exists("image", tag(n))]
