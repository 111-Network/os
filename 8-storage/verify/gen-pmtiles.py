#!/usr/bin/env python3
"""8-storage/verify/gen-pmtiles.py OUT: the map fixture of G17 (spec 8-storage/README.md section 18 "Gate homes").

Writes a small PMTiles v3 archive: Mapbox Vector Tiles for zooms 0-2 (21 tiles) of shapes this script draws (an
"earth" square, a "water" triangle, a "roads" line; no third-party data). Directory, metadata and tiles are gzip.
The bytes are the same on every run with one zlib. OUT is a new file outside the repository (the harness's scratch
root); its sha256 and size are printed.
"""

import argparse
import gzip
import hashlib
import json
import os
import struct
import sys
import tempfile

MAX_ZOOM = 2
EXTENT = 4096
HEADER = struct.Struct("<7sB11Q6B4iB2i")  # 127 bytes
GZIP, MVT = 2, 1
LAYERS = (  # name, geometry type (2 line, 3 polygon), points
    ("earth", 3, ((128, 128), (3968, 128), (3968, 3968), (128, 3968))),
    ("water", 3, ((600, 600), (2200, 900), (900, 2400))),
    ("roads", 2, ((0, 2048), (1400, 1800), (2600, 2900), (4096, 2500))),
)


def varint(n):
    out = bytearray()
    while n > 0x7F:
        out.append(n & 0x7F | 0x80)
        n >>= 7
    out.append(n)
    return bytes(out)


def field(number, value):
    """One protobuf field: an int as a varint, bytes length-delimited."""
    if isinstance(value, int):
        return varint(number << 3) + varint(value)
    return varint(number << 3 | 2) + varint(len(value)) + value


def zigzag(n):
    return n << 1 if n >= 0 else (-n << 1) - 1


def geometry(kind, points, shift):
    """MoveTo, LineTo and (polygons, wound clockwise on screen) ClosePath, as packed varints."""
    pts = [(x + shift, y) for x, y in points]
    cmds, px, py = [], 0, 0
    for i, (x, y) in enumerate(pts):
        if i == 0:
            cmds.append(1 << 3 | 1)
        elif i == 1:
            cmds.append((len(pts) - 1) << 3 | 2)
        cmds += [zigzag(x - px), zigzag(y - py)]
        px, py = x, y
    if kind == 3:
        cmds.append(1 << 3 | 7)
    return b"".join(map(varint, cmds))


def tile(z, x, y):
    out = b""
    shift = (z * 7 + x * 3 + y) % 64  # each tile differs a little
    for name, kind, points in LAYERS:
        feature = field(3, kind) + field(4, geometry(kind, points, shift))
        layer = field(15, 2) + field(1, name.encode()) + field(2, feature) + field(5, EXTENT)
        out += field(3, layer)
    return out


def tile_id(z, x, y):
    """The v3 tile id: the tiles of all lower zooms, then the Hilbert index."""
    d, s, tx, ty = 0, (1 << z) >> 1, x, y
    while s:
        rx, ry = 1 if tx & s else 0, 1 if ty & s else 0
        d += s * s * ((3 * rx) ^ ry)
        if not ry:
            if rx:
                tx, ty = s - 1 - tx, s - 1 - ty
            tx, ty = ty, tx
        s >>= 1
    return (4**z - 1) // 3 + d


def pack(data):
    return gzip.compress(data, 9, mtime=0)


def build():
    tiles = sorted(
        (tile_id(z, x, y), pack(tile(z, x, y)))
        for z in range(MAX_ZOOM + 1)
        for x in range(1 << z)
        for y in range(1 << z)
    )
    n = len(tiles)
    ids = [i for i, _ in tiles]
    directory = varint(n)
    directory += b"".join(varint(i - p) for i, p in zip(ids, [0] + ids))
    directory += varint(1) * n  # run lengths
    directory += b"".join(varint(len(t)) for _, t in tiles)
    directory += varint(1) + varint(0) * (n - 1)  # offsets: the first is 0+1, the rest follow on
    root = pack(directory)
    meta = pack(
        json.dumps(
            {
                "name": "111 gate fixture",
                "attribution": "Drawn by gen-pmtiles.py",
                "vector_layers": [{"id": name, "fields": {}} for name, _, _ in LAYERS],
            },
            sort_keys=True,
        ).encode()
    )
    data = b"".join(t for _, t in tiles)
    root_at = HEADER.size
    meta_at = root_at + len(root)
    data_at = meta_at + len(meta)
    header = HEADER.pack(
        b"PMTiles", 3,
        root_at, len(root), meta_at, len(meta), data_at, 0, data_at, len(data), n, n, n,
        1, GZIP, GZIP, MVT, 0, MAX_ZOOM,
        -1800000000, -850511280, 1800000000, 850511280,
        0, 0, 0,
    )  # fmt: skip
    return header + root + meta + data


def check(cond, what):
    if not cond:
        raise SystemExit("selftest FAIL: " + what)


def read_varint(buf, at):
    n = shift = 0
    while True:
        byte = buf[at]
        at += 1
        n |= (byte & 0x7F) << shift
        shift += 7
        if byte < 0x80:
            return n, at


def fields(buf):
    at = 0
    while at < len(buf):
        key, at = read_varint(buf, at)
        value, at = read_varint(buf, at)
        if key & 7 == 2:
            value, at = buf[at : at + value], at + value
        else:
            check(key & 7 == 0, "wire type")
        yield key >> 3, value


def outside_repo(path):
    repo = os.path.realpath(os.path.join(os.path.dirname(__file__), "..", ".."))
    return os.path.commonpath([repo, os.path.realpath(path)]) != repo


def write(path, blob):
    """A new file only: never over an existing one or through a symlink."""
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o644)
    with os.fdopen(fd, "wb") as f:
        f.write(blob)


def selftest():
    # the specification's own tile ids
    known = {(0, 0, 0): 0, (1, 0, 0): 1, (1, 0, 1): 2, (1, 1, 1): 3, (1, 1, 0): 4, (2, 0, 0): 5}
    known.update({(2, 1, 0): 6, (2, 0, 1): 8, (2, 3, 0): 20})  # the Hilbert turns of zoom 2
    check(all(tile_id(*k) == v for k, v in known.items()), "tile ids")
    for z in range(5):
        got = sorted(tile_id(z, x, y) for x in range(1 << z) for y in range(1 << z))
        check(got == list(range((4**z - 1) // 3, (4 ** (z + 1) - 1) // 3)), "tile ids cover zoom %d" % z)
    blob = build()
    check(blob == build(), "deterministic")
    check(len(blob) < 16384, "small")
    check(pack(b"x")[4:8] == bytes(4), "no gzip timestamp")
    h = HEADER.unpack_from(blob)
    check(HEADER.size == 127 and h[:2] == (b"PMTiles", 3), "magic")
    root_at, root_len, meta_at, meta_len, leaf_at, leaf_len, data_at, data_len = h[2:10]
    check(root_at == 127 and meta_at == root_at + root_len and data_at == meta_at + meta_len, "sections")
    check(leaf_len == 0 and leaf_at == data_at and data_at + data_len == len(blob), "extent")
    check(h[10:13] == (21, 21, 21) and h[13:19] == (1, GZIP, GZIP, MVT, 0, MAX_ZOOM), "counts and types")
    meta = json.loads(gzip.decompress(blob[meta_at : meta_at + meta_len]))
    check([v["id"] for v in meta["vector_layers"]] == ["earth", "water", "roads"], "metadata")
    d = gzip.decompress(blob[root_at : root_at + root_len])
    at, columns = 0, []
    n, at = read_varint(d, at)
    for _ in range(4):
        column = []
        for _ in range(n):
            v, at = read_varint(d, at)
            column.append(v)
        columns.append(column)
    check(at == len(d) and columns[0] == [0] + [1] * 20 and columns[1] == [1] * 21, "directory ids")
    offset = 0
    for i, (length, raw) in enumerate(zip(columns[2], columns[3])):
        offset = raw - 1 if raw else offset
        body = gzip.decompress(blob[data_at + offset : data_at + offset + length])
        offset += length
        layers = [dict(fields(v)) for k, v in fields(body) if k == 3]
        check([x[1] for x in layers] == [b"earth", b"water", b"roads"], "tile %d layers" % i)
        check(all(x[15] == 2 and x[5] == EXTENT for x in layers), "tile %d version" % i)
        for layer, (_, kind, points) in zip(layers, LAYERS):
            feature = dict(fields(layer[2]))
            cmds, c = [], 0
            while c < len(feature[4]):
                v, c = read_varint(feature[4], c)
                cmds.append(v)
            want = 1 + 2 + 1 + 2 * (len(points) - 1) + (kind == 3)
            check(feature[3] == kind and len(cmds) == want and cmds[0] == 9, "tile %d geometry" % i)
    check(offset == data_len, "tile data is all named")
    with tempfile.TemporaryDirectory(prefix="gen-pmtiles.") as tmp:
        out = os.path.join(tmp, "a.pmtiles")
        write(out, blob)
        for taken in (out, os.path.join(tmp, "link")):
            if taken != out:
                os.symlink(os.path.join(tmp, "target"), taken)
            try:
                write(taken, b"")
                check(False, "writes over " + taken)
            except OSError:
                pass
        check(outside_repo(out) and not outside_repo(__file__ + ".out"), "never into the tree")
    print("gen-pmtiles selftest ok")


def main():
    ap = argparse.ArgumentParser(description="the PMTiles fixture of G17")
    ap.add_argument("out", nargs="?")
    ap.add_argument("--selftest", action="store_true")
    args = ap.parse_args()
    if args.selftest:
        selftest()
        return
    if not args.out:
        ap.error("OUT is required")
    if not outside_repo(args.out):
        sys.exit("gen-pmtiles: OUT is inside the repository; give a path in the harness's scratch root")
    blob = build()
    write(args.out, blob)
    print("%s %d" % (hashlib.sha256(blob).hexdigest(), len(blob)))


if __name__ == "__main__":
    main()
