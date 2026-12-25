# Third-party notices

The 111network OS includes the third-party components listed below. Each keeps its own license; the licenses are reproduced here
so that their notice and attribution requirements are met. 111network's own license is in `LICENSE.md` (GPL-3.0-or-later). The reasoning behind
this list is in `LICENSING.md`.

**Release requirements (follow-ups for the lead, not done by this file):**

1. This file must ship inside the release payload, as a Layer 1 manifest item, so every installed node carries it.
2. It must be reachable from the dashboard: Settings, Essentials, a "Licenses" link.

## Scope and how this file is generated

- **Rust:** all normal dependencies of `111` (crate `node111`, which includes `id111`) and `111-agent` (crate `agent111`) for the Linux musl
  targets `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl`, excluding our own crates. It includes compile-time proc-macro crates.
  Source: `cargo metadata` and `cargo tree -e normal --target <triple>` in `os/1-bootstrap` and `os/3-intelligence`.
- **JavaScript:** the production dependencies of the dashboard, from `pnpm licenses list --prod --json` in `os/4-interface/ui`.
- **Go (Layer 5):** the module closure of `meshmud`, the Meshtastic multiplexer, built in CI from a pinned upstream tarball into static
  binaries. Source: a snapshot of the tag's `go.mod` / `go.sum` and the hand-maintained `1-bootstrap/scripts/notices/go-licenses.txt`; the CI build
  fails when the real binary links a module that list does not cover. Go is a CI-only toolchain, so this generator never runs `go`.
- **Python (Layer 5):** the packages locked for the `meshtastic-presence` venv (`5-messaging/sidecars/meshtastic-presence/meshtastic-presence-lock.txt`),
  with the hand-maintained `1-bootstrap/scripts/notices/python-licenses.txt`. Every locked package needs a row at its locked version.
- **Web client bundle (Layer 5):** the Meshtastic web client, tag and commit from `1-bootstrap/scripts/meshtastic-web-build.sh`.
- **Optional components (Layer 6):** `1-bootstrap/crates/node111/assets/components/*.toml` and their pip locks (`*.lock.txt`) are recorded below,
  so a changed per-target payload pin or lock line makes `--check` stale. Their programs are separate and downloaded by the user (`LICENSING.md`);
  they are not covered by this file.
- **Fonts, vendored code, embedded data:** see their sections.
- **Copyright lines** are taken from each component's license files (Rust: the unpacked crate in the cargo registry; JS: the installed package, or for a package without one the upstream file named beside it). Where
  a component's license files have no copyright line, its `authors` metadata is shown instead.
- **Choice of license.** Where a component offers a choice (`OR`), the text of any one offered license suffices. This file reproduces the MIT or Apache-2.0
  option wherever one is offered.
- Not covered here: separate programs that run next to our code and are not linked (Reticulum, `meshtasticd` and the Meshtastic firmware, Termux
  and its packages, llama.cpp, opencode, RNode firmware). See `LICENSING.md` section 3. Their texts and source offers are added when a release carries them.

Inputs at generation time (SHA-256):

```
ecc041b2f735a1b5c824b1b6df1ecccda8b8b0da707ed9ad81b36d05803a8127  1-bootstrap/Cargo.lock
03e97226a2d7160f662fd72777b999c4d328134d11a89e300e44aa540c540ca6  3-intelligence/Cargo.lock
f95c9ce03d5f37906809b66ec6e9c3508b53e36d17593cd8816c68f2f82d64d1  4-interface/ui/pnpm-lock.yaml
cf48326b784772c17f4528dc6739cf2678503e094f1b3aff09e4cbf91530eaaa  1-bootstrap/scripts/meshmud-build.sh#pins
400cb0b51eeea71a1a14af6103fe79a87fc4aa0783a917aa28a694bb614e5c82  1-bootstrap/scripts/meshtastic-web-build.sh#pins
b077e56d26a629af7093ffeb32862f9d31381c672030a7d66e1dcdea1fcdc4a1  1-bootstrap/scripts/notices/meshmud-v1.0.0.go.mod
04da60cb82ff98f912b9efc2db6d65639f0f3be1086f4f201a93d050df68f083  1-bootstrap/scripts/notices/meshmud-v1.0.0.go.sum
75faf944fe67ae2df2b3d8fe3e5fc31ee730b1e580680dc2745e926e4b973133  1-bootstrap/scripts/notices/go-licenses.txt
66486fd5c7055d2abdf0f6f896c101d4f723fa50a88d059b0373392810dca8ad  1-bootstrap/scripts/notices/python-licenses.txt
0a513cf7ec63a48fd2a4ae54a1a6eb184eddc21a76fa524803c15f7666907e21  1-bootstrap/scripts/notices/js-licenses.txt
6606833e36e9b3e9fd13b1a98ee210fd482008cfa3ed85c12f8f589a070d2ca3  5-messaging/sidecars/meshtastic-presence/meshtastic-presence-lock.txt
3972dc9744f6499f0f9b2dbf76696f2ae7ad8af9b23dde66d6af86c9dfb36986  5-messaging/sidecars/meshtastic-presence/LICENSE
d94c702b8fe1510baa927f092408367d50b043c423a413238c50a1733c9eb73a  1-bootstrap/crates/node111/assets/components/deltachat.toml
d06cff514fa25e35e65b87d1aab9acf7aa70475346796e308b9d8af3178103aa  1-bootstrap/crates/node111/assets/components/lxmf.lock.txt
4abba173f6c1eb0d4f9e9675daf2537cf04021dbc84a93a22da9538fc88fa998  1-bootstrap/crates/node111/assets/components/lxmf.toml
5fae6ffe7d0118a4b54aaaec940fc3dcc649d34bb4b7a2f49c6072eff2a823fa  1-bootstrap/crates/node111/assets/components/madmail.toml
2d933a1ff2033bcb2e9c9370ea7da5c23c6230cc00288acccffa6343768a0c73  1-bootstrap/crates/node111/assets/components/simplex.toml
```

Regenerate with `python3 -I os/1-bootstrap/scripts/gen-notices.py` whenever an input above changes (a `#pins` entry is a hash of the pin lines of that build script). `--check` (run by `os/1-bootstrap/scripts/check.sh`) fails when the hashes above no longer match or a Go or Python license list no longer covers its lock.
The output is sorted and contains no timestamps, so identical inputs give identical output.

## Summary

| Group | Components |
|---|---|
| Rust crates | 234 |
| JavaScript packages | 25 |
| Go modules (meshmud closure, CI-built binary) | 14 + meshmud + the Go standard library |
| Python packages (presence venv) | 16 |
| Web client bundle | 1 (Meshtastic web client, GPL-3.0-only, served unmodified) |
| Fonts | 4 files, 3 families |
| Vendored source | 1 (Monocypher) |
| Embedded data | 1 (Mozilla CA roots, via `webpki-roots`, also counted under Rust crates) |

## Rust crates

234 crates, grouped by the license expression in their `Cargo.toml`. The last field says which binary links the crate:
`111`, `111-agent` or `both`.


### (MIT OR Apache-2.0) AND Unicode-3.0 (1)

- `unicode-ident` 1.0.27 — https://github.com/dtolnay/unicode-ident — Copyright © 1991-2023 Unicode, Inc — both

### 0BSD OR Apache-2.0 OR MIT (1)

- `adler2` 2.0.1 — https://github.com/oyvindln/adler2 — Copyright (C) Jonas Schievink — 111

### Apache-2.0 (6)

- `ciborium` 0.2.2 — https://github.com/enarx/ciborium — authors: Nathaniel McCallum — 111
- `ciborium-io` 0.2.2 — https://github.com/enarx/ciborium — authors: Nathaniel McCallum — 111
- `ciborium-ll` 0.2.2 — https://github.com/enarx/ciborium — authors: Nathaniel McCallum — 111
- `prost` 0.14.4 — https://github.com/tokio-rs/prost — authors: Dan Burkert, Lucio Franco, Casper Meijn ... — 111
- `prost-derive` 0.14.4 — https://github.com/tokio-rs/prost — authors: Dan Burkert, Lucio Franco, Casper Meijn ... — 111
- `sync_wrapper` 1.0.2 — https://github.com/Actyx/sync_wrapper — authors: Actyx AG — both

### Apache-2.0 AND ISC (1)

- `ring` 0.17.14 — https://github.com/briansmith/ring — Copyright 2015-2025 Brian Smith — 111

### Apache-2.0 OR Apache-2.0 WITH LLVM-exception OR CC0-1.0 (1)

- `blake3` 1.8.7 — https://github.com/BLAKE3-team/BLAKE3 — Copyright 2019 Jack O'Connor and Samuel Neves — 111

### Apache-2.0 OR Apache-2.0 WITH LLVM-exception OR MIT (4)

- `linux-raw-sys` 0.12.1 — https://github.com/sunfishcode/linux-raw-sys — Copyrights in the `linux-raw-sys` project are retained by their contributors — 111
- `linux-raw-sys` 0.4.15 — https://github.com/sunfishcode/linux-raw-sys — Copyrights in the `linux-raw-sys` project are retained by their contributors — 111
- `rustix` 0.38.44 — https://github.com/bytecodealliance/rustix — Copyrights in the `rustix` project are retained by their contributors — 111
- `rustix` 1.1.5 — https://github.com/bytecodealliance/rustix — Copyrights in the `rustix` project are retained by their contributors — 111

### Apache-2.0 OR BSD-2-Clause OR MIT (2)

- `zerocopy` 0.8.63 — https://github.com/google/zerocopy — Copyright 2023 The Fuchsia Authors; Copyright 2019 The Fuchsia Authors — 111
- `zerocopy-derive` 0.8.63 — https://github.com/google/zerocopy — Copyright 2023 The Fuchsia Authors; Copyright 2019 The Fuchsia Authors — 111

### Apache-2.0 OR BSL-1.0 (1)

- `ryu` 1.0.23 — https://github.com/dtolnay/ryu — authors: David Tolnay — both

### Apache-2.0 OR CC0-1.0 OR MIT-0 (1)

- `constant_time_eq` 0.4.2 — https://github.com/cesarb/constant_time_eq — authors: Cesar Eduardo Barros — 111

### Apache-2.0 OR GPL-2.0-only (1)

- `self_cell` 1.3.0 — https://github.com/Voultapher/self_cell — authors: Lukas Bergdoll — 111

### Apache-2.0 OR ISC OR MIT (1)

- `rustls` 0.23.45 — https://github.com/rustls/rustls — Copyright (c) 2016, Joseph Birr-Pixton; Copyright (c) 2016 Joseph Birr-Pixton — 111

### Apache-2.0 OR MIT (147)

- `aead` 0.6.1 — https://github.com/RustCrypto/traits — Copyright (c) 2019-2026 The RustCrypto Project Developers; Copyright (c) 2019 MobileCoin, LLC — 111
- `anyhow` 1.0.104 — https://github.com/dtolnay/anyhow — authors: David Tolnay — both
- `arrayvec` 0.7.8 — https://github.com/bluss/arrayvec — Copyright (c) Ulrik Sverdrup "bluss" 2015-2023 — 111
- `atomic-waker` 1.1.2 — https://github.com/smol-rs/atomic-waker — Copyright (c) 2016 Alex Crichton; Copyright (c) 2017 The Tokio Authors — both
- `bao-tree` 0.16.1 — https://github.com/n0-computer/bao-tree — Copyright [2025] [N0, INC]; Copyright 2025 N0, INC — 111
- `base64` 0.23.1 — https://github.com/marshallpierce/rust-base64 — Copyright (c) 2025 Alice Maz, Marshall Pierce — both
- `binary-merge` 0.1.2 — https://github.com/rklaehn/binary-merge — authors: Rüdiger Klaehn — 111
- `bitflags` 2.13.2 — https://github.com/bitflags/bitflags — Copyright (c) 2014 The Rust Project Developers — 111
- `blake2` 0.11.0 — https://github.com/RustCrypto/hashes — Copyright (c) 2017-2026 The RustCrypto Project Developers; Copyright (c) 2017 Artyom Pavlov; Copyright (c) 2015-2016 The blake2-rfc Developers, Cesar Barros — 111
- `block-buffer` 0.10.4 — https://github.com/RustCrypto/utils — Copyright (c) 2018-2019 The RustCrypto Project Developers — 111
- `block-buffer` 0.12.1 — https://github.com/RustCrypto/utils — Copyright (c) 2018-2025 The RustCrypto Project Developers — 111
- `cfg-if` 1.0.5 — https://github.com/rust-lang/cfg-if — Copyright (c) 2014 Alex Crichton — 111
- `chacha20` 0.10.2 — https://github.com/RustCrypto/stream-ciphers — Copyright (c) 2019-2026 The RustCrypto Project Developers — 111
- `chacha20poly1305` 0.11.0 — https://github.com/RustCrypto/AEADs — Copyright (c) 2019-2026 The RustCrypto Project Developers — 111
- `cipher` 0.5.2 — https://github.com/RustCrypto/traits — Copyright (c) 2016-2025 RustCrypto Developers — 111
- `cmov` 0.5.4 — https://github.com/RustCrypto/utils — Copyright (c) 2022-2026 The RustCrypto Project Developers — 111
- `const-oid` 0.10.2 — https://github.com/RustCrypto/formats — Copyright (c) 2020-2026 The RustCrypto Project Developers — 111
- `cpufeatures` 0.2.17 — https://github.com/RustCrypto/utils — Copyright (c) 2020-2025 The RustCrypto Project Developers — 111
- `cpufeatures` 0.3.1 — https://github.com/RustCrypto/utils — Copyright (c) 2020-2026 The RustCrypto Project Developers — 111
- `crc32fast` 1.5.2 — https://github.com/srijs/rust-crc32fast — Copyright (c) 2018 Sam Rijs, Alex Crichton and contributors — 111
- `crossbeam-deque` 0.8.8 — https://github.com/crossbeam-rs/crossbeam — Copyright (c) 2019 The Crossbeam Project Developers — 111
- `crossbeam-epoch` 0.9.21 — https://github.com/crossbeam-rs/crossbeam — Copyright (c) 2019 The Crossbeam Project Developers — 111
- `crossbeam-utils` 0.8.23 — https://github.com/crossbeam-rs/crossbeam — Copyright (c) 2019 The Crossbeam Project Developers — 111
- `crypto-common` 0.1.7 — https://github.com/RustCrypto/traits — Copyright (c) 2021 RustCrypto Developers — 111
- `crypto-common` 0.2.2 — https://github.com/RustCrypto/traits — Copyright (c) 2021-2026 RustCrypto Developers — 111
- `ctutils` 0.4.3 — https://github.com/RustCrypto/utils — Copyright (c) 2025-2026 The RustCrypto Project Developers — 111
- `curve25519-dalek-derive` 0.1.1 — https://github.com/dalek-cryptography/curve25519-dalek — no copyright line in package; see repository — 111
- `deranged` 0.5.8 — https://github.com/jhpratt/deranged — Copyright 2024 Jacob Pratt et al; Copyright (c) 2024 Jacob Pratt et al — both
- `diffy` 0.5.2 — https://github.com/bmwill/diffy — authors: Brandon Williams — 111-agent
- `digest` 0.10.7 — https://github.com/RustCrypto/traits — Copyright (c) 2017 Artyom Pavlov — 111
- `digest` 0.11.3 — https://github.com/RustCrypto/traits — Copyright (c) 2017-2025 RustCrypto Developers; Copyright (c) 2017 Artyom Pavlov — 111
- `ed25519` 2.2.3 — https://github.com/RustCrypto/signatures/tree/master/ed25519 — Copyright 2018-2022 RustCrypto Developers; Copyright (c) 2018-2023 RustCrypto Developers — 111
- `either` 1.19.0 — https://github.com/rayon-rs/either — Copyright (c) 2015 — 111
- `equivalent` 1.0.2 — https://github.com/indexmap-rs/equivalent — Copyright (c) 2016--2023 — 111
- `errno` 0.3.14 — https://github.com/lambda-fairy/rust-errno — Copyright (c) 2014 Chris Wong — both
- `fallible-iterator` 0.3.0 — https://github.com/sfackler/rust-fallible-iterator — Copyright (c) 2015 The rust-openssl-verify Developers — 111
- `fallible-streaming-iterator` 0.1.9 — https://github.com/sfackler/fallible-streaming-iterator — Copyright (c) 2016 The fallible-streaming-iterator Developers — 111
- `fastrand` 2.5.0 — https://github.com/smol-rs/fastrand — authors: Stjepan Glavina — 111
- `filetime` 0.2.29 — https://github.com/alexcrichton/filetime — Copyright (c) 2014 Alex Crichton — 111
- `flate2` 1.1.10 — https://github.com/rust-lang/flate2-rs — Copyright (c) 2014-2026 Alex Crichton — 111
- `flume` 0.12.0 — https://github.com/zesterer/flume — authors: Joshua Barretto — 111
- `form_urlencoded` 1.2.2 — https://github.com/servo/rust-url — Copyright (c) 2013-2016 The rust-url developers — both
- `futures` 0.3.34 — https://github.com/rust-lang/futures-rs — Copyright (c) 2016 Alex Crichton; Copyright (c) 2017 The Tokio Authors — 111
- `futures-channel` 0.3.34 — https://github.com/rust-lang/futures-rs — Copyright (c) 2016 Alex Crichton; Copyright (c) 2017 The Tokio Authors — 111
- `futures-core` 0.3.34 — https://github.com/rust-lang/futures-rs — Copyright (c) 2016 Alex Crichton; Copyright (c) 2017 The Tokio Authors — both
- `futures-executor` 0.3.34 — https://github.com/rust-lang/futures-rs — Copyright (c) 2016 Alex Crichton; Copyright (c) 2017 The Tokio Authors — 111
- `futures-io` 0.3.34 — https://github.com/rust-lang/futures-rs — Copyright (c) 2016 Alex Crichton; Copyright (c) 2017 The Tokio Authors — 111
- `futures-lite` 2.6.1 — https://github.com/smol-rs/futures-lite — Copyright (c) 2016 Alex Crichton; Copyright (c) 2017 The Tokio Authors — 111
- `futures-macro` 0.3.34 — https://github.com/rust-lang/futures-rs — Copyright (c) 2016 Alex Crichton; Copyright (c) 2017 The Tokio Authors — 111
- `futures-sink` 0.3.34 — https://github.com/rust-lang/futures-rs — Copyright (c) 2016 Alex Crichton; Copyright (c) 2017 The Tokio Authors — both
- `futures-task` 0.3.34 — https://github.com/rust-lang/futures-rs — Copyright (c) 2016 Alex Crichton; Copyright (c) 2017 The Tokio Authors — both
- `futures-util` 0.3.34 — https://github.com/rust-lang/futures-rs — Copyright (c) 2016 Alex Crichton; Copyright (c) 2017 The Tokio Authors — both
- `genawaiter-macro` 0.99.1 — https://github.com/whatisaphone/genawaiter — authors: Devin R — 111
- `genawaiter-proc-macro` 0.99.1 — https://github.com/whatisaphone/genawaiter — authors: Devin R — 111
- `getrandom` 0.2.17 — https://github.com/rust-random/getrandom — Copyright (c) 2018-2024 The rust-random Project Developers; Copyright (c) 2014 The Rust Project Developers — 111
- `getrandom` 0.3.4 — https://github.com/rust-random/getrandom — Copyright (c) 2018-2025 The rust-random Project Developers; Copyright (c) 2014 The Rust Project Developers — 111
- `getrandom` 0.4.3 — https://github.com/rust-random/getrandom — Copyright (c) 2018-2026 The rust-random Project Developers; Copyright (c) 2014 The Rust Project Developers — 111
- `half` 2.7.1 — https://github.com/VoidStarKat/half-rs — authors: Kathryn Long — 111
- `hashbrown` 0.17.1 — https://github.com/rust-lang/hashbrown — Copyright (c) 2016 Amanieu d'Antras — both
- `hashlink` 0.12.2 — https://github.com/djc/hashlink — no copyright line in package; see repository — 111
- `hmac` 0.13.0 — https://github.com/RustCrypto/MACs — Copyright (c) 2017 Artyom Pavlov — 111
- `http` 1.5.0 — https://github.com/hyperium/http — Copyright 2017 http-rs authors; Copyright (c) 2017 http-rs authors — both
- `httparse` 1.10.1 — https://github.com/seanmonstar/httparse — Copyright (c) 2015-2025 Sean McArthur — both
- `httpdate` 1.0.3 — https://github.com/pyfisch/httpdate — Copyright (c) 2016 Pyfisch — both
- `hybrid-array` 0.4.15 — https://github.com/RustCrypto/hybrid-array — Copyright (c) 2022-2026 The RustCrypto Project Developers — 111
- `indexmap` 2.14.2 — https://github.com/indexmap-rs/indexmap — Copyright (c) 2016--2017 — 111
- `inout` 0.2.2 — https://github.com/RustCrypto/utils — Copyright (c) 2022-2025 The RustCrypto Project Developers; Copyright (c) 2022 Artyom Pavlov — 111
- `inplace-vec-builder` 0.1.1 — https://github.com/rklaehn/inplace-vec-builder — authors: Rüdiger Klaehn — 111
- `iroh-io` 0.6.2 — https://github.com/n0-computer/iroh — Copyright (c) 2023 — 111
- `itertools` 0.14.0 — https://github.com/rust-itertools/itertools — Copyright (c) 2015 — 111
- `itoa` 1.0.18 — https://github.com/dtolnay/itoa — authors: David Tolnay — both
- `libc` 0.2.190 — https://github.com/rust-lang/libc — Copyright (c) The Rust Project Developers — both
- `lock_api` 0.4.14 — https://github.com/Amanieu/parking_lot — Copyright (c) 2016 The Rust Project Developers — 111
- `log` 0.4.34 — https://github.com/rust-lang/log — Copyright (c) 2014 The Rust Project Developers — both
- `mdns-sd` 0.21.5 — https://github.com/keepsimple1/mdns-sd — Copyright [2021-2022] [Han Xu, keepsimple@gmail.com]; Copyright (c) 2021-2022, Han Xu, keepsimple@gmail.com — 111
- `mime` 0.3.17 — https://github.com/hyperium/mime — Copyright (c) 2014 Sean McArthur — both
- `num-conv` 0.2.2 — https://github.com/jhpratt/num-conv — Copyright (c) Jacob Pratt — both
- `nusb` 0.1.14 — https://github.com/kevinmehall/nusb — authors: Kevin Mehall — 111
- `once_cell` 1.21.4 — https://github.com/matklad/once_cell — authors: Aleksey Kladov — both
- `parking` 2.2.1 — https://github.com/smol-rs/parking — Copyright 2014-2020 The Rust Project Developers — 111
- `paste` 1.0.15 — https://github.com/dtolnay/paste — authors: David Tolnay — 111
- `pbkdf2` 0.13.0 — https://github.com/RustCrypto/password-hashes — Copyright (c) 2017 Artyom Pavlov; Copyright (c) 2018-2023 The RustCrypto Project Developers — 111
- `percent-encoding` 2.3.2 — https://github.com/servo/rust-url/ — Copyright (c) 2013-2025 The rust-url developers — both
- `pin-project` 1.1.13 — https://github.com/taiki-e/pin-project — no copyright line in package; see repository — 111
- `pin-project-internal` 1.1.13 — https://github.com/taiki-e/pin-project — no copyright line in package; see repository — 111
- `pin-project-lite` 0.2.17 — https://github.com/taiki-e/pin-project-lite — no copyright line in package; see repository — both
- `poly1305` 0.9.1 — https://github.com/RustCrypto/universal-hashes — Copyright (c) 2015-2026 The RustCrypto Project Developers — 111
- `powerfmt` 0.2.1 — https://github.com/jhpratt/powerfmt — Copyright 2023 Jacob Pratt et al; Copyright (c) 2023 Jacob Pratt et al — both
- `ppv-lite86` 0.2.21 — https://github.com/cryptocorrosion/cryptocorrosion — Copyright 2019 The CryptoCorrosion Contributors; Copyright (c) 2019 The CryptoCorrosion Contributors — 111
- `proc-macro-error` 0.4.12 — https://gitlab.com/CreepySkeleton/proc-macro-error — Copyright 2019 CreepySkeleton; Copyright (c) 2019 CreepySkeleton — 111
- `proc-macro-error-attr` 0.4.12 — https://gitlab.com/CreepySkeleton/proc-macro-error — Copyright 2019-2020 CreepySkeleton; Copyright (c) 2019-2020 CreepySkeleton — 111
- `proc-macro-hack` 0.5.20+deprecated — https://github.com/dtolnay/proc-macro-hack — Copyright (c) 2018 David Tolnay — 111
- `proc-macro2` 1.0.107 — https://github.com/dtolnay/proc-macro2 — authors: David Tolnay, Alex Crichton — both
- `qrcode` 0.14.1 — https://github.com/kennytm/qrcode-rust — Copyright (c) 2016 kennytm — 111
- `quote` 1.0.47 — https://github.com/dtolnay/quote — authors: David Tolnay — both
- `rand` 0.9.5 — https://github.com/rust-random/rand — Copyrights in the Rand project are retained by their contributors. No; Copyright 2018 Developers of the Rand project; Copyright (c) 2014 The Rust Project Developers — 111
- `rand_chacha` 0.9.0 — https://github.com/rust-random/rand — Copyrights in the Rand project are retained by their contributors. No; Copyright 2018 Developers of the Rand project; Copyright (c) 2014 The Rust Project Developers — 111
- `rand_core` 0.6.4 — https://github.com/rust-random/rand — Copyrights in the Rand project are retained by their contributors. No; Copyright 2018 Developers of the Rand project; Copyright (c) 2014 The Rust Project Developers — 111
- `rand_core` 0.9.5 — https://github.com/rust-random/rand — Copyrights in the Rand project are retained by their contributors. No; Copyright 2018 Developers of the Rand project; Copyright (c) 2014 The Rust Project Developers — 111
- `range-collections` 0.4.6 — https://github.com/rklaehn/range-collections — Copyright (c) 2019 Rüdiger Klaehn — 111
- `rayon` 1.12.0 — https://github.com/rayon-rs/rayon — Copyright (c) 2010 The Rust Project Developers — 111
- `rayon-core` 1.13.0 — https://github.com/rayon-rs/rayon — Copyright (c) 2010 The Rust Project Developers — 111
- `ref-cast` 1.0.27 — https://github.com/dtolnay/ref-cast — authors: David Tolnay — 111
- `ref-cast-impl` 1.0.27 — https://github.com/dtolnay/ref-cast — authors: David Tolnay — 111
- `rustls-pki-types` 1.15.1 — https://github.com/rustls/pki-types — Copyright 2023 Dirkjan Ochtman; Copyright (c) 2023 Dirkjan Ochtman — 111
- `scopeguard` 1.2.0 — https://github.com/bluss/scopeguard — Copyright (c) 2016-2019 Ulrik Sverdrup "bluss" and scopeguard developers — 111
- `sd-notify` 0.4.5 — https://github.com/lnicola/sd-notify — Copyright (c) 2019 Laurențiu Nicola — 111
- `serde` 1.0.229 — https://github.com/serde-rs/serde — authors: Erick Tryzelaar, David Tolnay — both
- `serde_core` 1.0.229 — https://github.com/serde-rs/serde — authors: Erick Tryzelaar, David Tolnay — both
- `serde_derive` 1.0.229 — https://github.com/serde-rs/serde — authors: Erick Tryzelaar, David Tolnay — both
- `serde_json` 1.0.154 — https://github.com/serde-rs/json — no copyright line in package; see repository — both
- `serde_path_to_error` 0.1.20 — https://github.com/dtolnay/path-to-error — authors: David Tolnay — both
- `serde_spanned` 0.6.9 — https://github.com/toml-rs/toml — Copyright (c) Individual contributors — 111
- `serde_urlencoded` 0.7.1 — https://github.com/nox/serde_urlencoded — Copyright (c) 2016 Anthony Ramine — both
- `sha2` 0.10.9 — https://github.com/RustCrypto/hashes — Copyright (c) 2006-2009 Graydon Hoare; Copyright (c) 2009-2013 Mozilla Foundation; Copyright (c) 2016 Artyom Pavlov — 111
- `sha2` 0.11.1 — https://github.com/RustCrypto/hashes — Copyright (c) 2016-2026 The RustCrypto Project Developers; Copyright (c) 2016 Artyom Pavlov; Copyright (c) 2009-2013 Mozilla Foundation ... — 111
- `signal-hook-registry` 1.4.8 — https://github.com/vorner/signal-hook — Copyright (c) 2017 tokio-jsonrpc developers — both
- `signature` 2.2.0 — https://github.com/RustCrypto/traits/tree/master/signature — Copyright (c) 2018-2023 RustCrypto Developers — 111
- `smallvec` 1.16.3 — https://github.com/servo/rust-smallvec — Copyright (c) 2018 The Servo Project Developers — both
- `socket2` 0.6.5 — https://github.com/rust-lang/socket2 — Copyright (c) 2014 Alex Crichton — both
- `syn` 1.0.109 — https://github.com/dtolnay/syn — authors: David Tolnay — 111
- `syn` 2.0.119 — https://github.com/dtolnay/syn — authors: David Tolnay — 111
- `syn` 3.0.8 — https://github.com/dtolnay/syn — authors: David Tolnay — both
- `syn-mid` 0.5.4 — https://github.com/taiki-e/syn-mid — no copyright line in package; see repository — 111
- `tar` 0.4.46 — https://github.com/composefs/tar-rs — Copyright (c) The tar-rs Project Contributors — 111
- `tempfile` 3.27.0 — https://github.com/Stebalien/tempfile — Copyright (c) 2015 Steven Allen — 111
- `thiserror` 1.0.69 — https://github.com/dtolnay/thiserror — authors: David Tolnay — 111
- `thiserror` 2.0.21 — https://github.com/dtolnay/thiserror — authors: David Tolnay — 111
- `thiserror-impl` 1.0.69 — https://github.com/dtolnay/thiserror — authors: David Tolnay — 111
- `thiserror-impl` 2.0.21 — https://github.com/dtolnay/thiserror — authors: David Tolnay — 111
- `time` 0.3.55 — https://github.com/time-rs/time — Copyright (c) Jacob Pratt et al — both
- `time-core` 0.1.9 — https://github.com/time-rs/time — Copyright (c) Jacob Pratt et al — both
- `tokio-rustls` 0.26.6 — https://github.com/rustls/tokio-rustls — Copyright 2017 quininer kel; Copyright (c) 2017 quininer kel — 111
- `toml` 0.8.23 — https://github.com/toml-rs/toml — Copyright (c) Individual contributors — 111
- `toml_datetime` 0.6.11 — https://github.com/toml-rs/toml — Copyright (c) Individual contributors — 111
- `toml_edit` 0.22.27 — https://github.com/toml-rs/toml — Copyright (c) Individual contributors — 111
- `toml_write` 0.1.2 — https://github.com/toml-rs/toml — Copyright (c) Individual contributors — 111
- `typenum` 1.20.1 — https://github.com/paholg/typenum — Copyright 2014 Paho Lurie-Gregg; Copyright (c) 2014 Paho Lurie-Gregg — 111
- `unicase` 2.10.0 — https://github.com/seanmonstar/unicase — Copyright (c) 2014-2026 Sean McArthur — 111
- `unicode-normalization` 0.1.25 — https://github.com/unicode-rs/unicode-normalization — Copyright (c) 2015 The Rust Project Developers — 111
- `universal-hash` 0.6.1 — https://github.com/RustCrypto/traits — Copyright (c) 2019-2025 RustCrypto Developers — 111
- `ureq` 3.4.2 — https://github.com/algesten/ureq — Copyright (c) 2019 Martin Algesten — both
- `ureq-proto` 0.6.4 — https://github.com/algesten/ureq-proto — Copyright 2022 Martin Algesten — both
- `utf8-zero` 0.8.1 — https://github.com/algesten/utf8-zero — authors: Simon Sapin, Martin Algesten — both
- `xattr` 1.6.1 — https://github.com/Stebalien/xattr — Copyright (c) 2015 Steven Allen — 111
- `zeroize` 1.9.1 — https://github.com/RustCrypto/utils — Copyright (c) 2018-2026 The RustCrypto Project Developers — 111
- `zeroize_derive` 1.5.0 — https://github.com/RustCrypto/utils — Copyright (c) 2019-2026 The RustCrypto Project Developers — 111

### Apache-2.0 OR MIT OR Zlib (2)

- `miniz_oxide` 0.9.1 — https://github.com/Frommi/miniz_oxide/tree/master/miniz_oxide — Copyright 2013-2014 RAD Game Tools and Valve Software; Copyright 2010-2014 Rich Geldreich and Tenacious Software LLC; Copyright (c) 2017 Frommi ... — 111
- `tinyvec` 1.13.3 — https://github.com/Lokathor/tinyvec — Copyright (c) 2019 Daniel "Lokathor" Gee — 111

### BSD-3-Clause (4)

- `curve25519-dalek` 4.1.3 — https://github.com/dalek-cryptography/curve25519-dalek/tree/main/curve25519-dalek — Copyright (c) 2016-2021 isis agora lovecruft.; Copyright (c) 2016-2021 Henry de Valence.; Copyright (c) 2012 The Go Authors. — 111
- `ed25519-dalek` 2.2.0 — https://github.com/dalek-cryptography/curve25519-dalek/tree/main/ed25519-dalek — Copyright (c) 2017-2019 isis agora lovecruft. — 111
- `subtle` 2.6.1 — https://github.com/dalek-cryptography/subtle — Copyright (c) 2016-2017 Isis Agora Lovecruft, Henry de Valence.; Copyright (c) 2016-2024 Isis Agora Lovecruft. — 111
- `x25519-dalek` 2.0.1 — https://github.com/dalek-cryptography/curve25519-dalek/tree/main/x25519-dalek — Copyright (c) 2017-2021 isis agora lovecruft.; Copyright (c) 2019-2021 DebugSteven. — 111

### BSD-3-Clause OR MIT (1)

- `if-addrs` 0.15.0 — https://github.com/messense/if-addrs — Copyright 2018 MaidSafe.net limited; Copyright 2020 messense — 111

### CC0-1.0 (3)

- `bip39` 3.0.0 — https://github.com/rust-bitcoin/rust-bip39/ — authors: Steven Roose — 111
- `bitcoin_hashes` 0.14.101 — https://github.com/rust-bitcoin/rust-bitcoin — authors: Andrew Poelstra — 111
- `hex-conservative` 0.2.3 — https://github.com/rust-bitcoin/hex-conservative — authors: Martin Habovštiak, Andrew Poelstra — 111

### CDLA-Permissive-2.0 (1)

- `webpki-roots` 1.0.9 — https://github.com/rustls/webpki-roots — no copyright line in package; see repository — 111

### GPL-3.0 (1)

- `meshtastic` 0.1.9 — https://github.com/meshtastic/rust — authors: Adam McQuilkin — 111

### ISC (2)

- `rustls-webpki` 0.103.15 — https://github.com/rustls/webpki — Copyright 2015 Brian Smith — 111
- `untrusted` 0.9.0 — https://github.com/briansmith/untrusted — authors: Brian Smith — 111

### MIT (47)

- `axum` 0.8.9 — https://github.com/tokio-rs/axum — Copyright (c) 2019 axum Contributors — both
- `axum-core` 0.5.6 — https://github.com/tokio-rs/axum — Copyright (c) 2019–2025 axum Contributors — both
- `bech32` 0.12.0 — https://github.com/rust-bitcoin/rust-bech32 — Copyright (c) 2017 Clark Moody — 111
- `bytes` 1.12.1 — https://github.com/tokio-rs/bytes — Copyright (c) 2018 Carl Lerche — both
- `genawaiter` 0.99.1 — https://github.com/whatisaphone/genawaiter — authors: John Simon — 111
- `generic-array` 0.14.7 — https://github.com/fizyk20/generic-array.git — Copyright (c) 2015 Bartłomiej Kamiński — 111
- `http-body` 1.1.0 — https://github.com/hyperium/http-body — Copyright (c) 2019-2026 Sean McArthur & Hyper Contributors — both
- `http-body-util` 0.1.5 — https://github.com/hyperium/http-body — Copyright (c) 2019-2026 Sean McArthur & Hyper Contributors — both
- `hyper` 1.12.0 — https://github.com/hyperium/hyper — Copyright (c) 2014-2026 Sean McArthur — both
- `hyper-util` 0.1.21 — https://github.com/hyperium/hyper-util — Copyright (c) 2023-2025 Sean McArthur — both
- `libsqlite3-sys` 0.38.2 — https://github.com/rusqlite/rusqlite — Copyright (c) 2014 The rusqlite developers — 111
- `mime_guess` 2.0.5 — https://github.com/abonander/mime_guess — Copyright (c) 2015 Austin Bonander — 111
- `minisign-verify` 0.2.5 — https://github.com/jedisct1/rust-minisign-verify — Copyright (c) 2019-2025 Frank Denis; Copyright (c) 2006-2009 Graydon Hoare; Copyright (c) 2009-2013 Mozilla Foundation — 111
- `mio` 1.2.4 — https://github.com/tokio-rs/mio — Copyright (c) 2014 Carl Lerche and other MIO contributors — both
- `netlink-packet-core` 0.7.0 — https://github.com/rust-netlink/netlink-packet-core — authors: Corentin Henry — 111
- `netlink-packet-route` 0.19.0 — https://github.com/rust-netlink/netlink-packet-route — authors: Corentin Henry — 111
- `netlink-packet-utils` 0.5.2 — https://github.com/rust-netlink/netlink-packet-utils — authors: Corentin Henry — 111
- `netlink-proto` 0.11.5 — https://github.com/rust-netlink/netlink-proto — authors: Corentin Henry — 111
- `netlink-sys` 0.8.8 — https://github.com/rust-netlink/netlink-sys — authors: Corentin Henry — 111
- `nix` 0.27.1 — https://github.com/nix-rust/nix — Copyright (c) 2015 Carl Lerche + nix-rust Authors — 111
- `nix` 0.31.3 — https://github.com/nix-rust/nix — Copyright (c) 2015 Carl Lerche + nix-rust Authors — 111
- `openssl-sys` 0.9.117 — https://github.com/rust-openssl/rust-openssl — Copyright (c) 2014 Alex Crichton — 111
- `os_info` 3.15.0 — https://github.com/stanislav-tkach/os_info — Copyright (c) 2017 Stanislav Tkach — 111
- `positioned-io` 0.3.5 — https://github.com/vasi/positioned-io — Copyright (c) 2016 Dave Vasilevsky — 111
- `rtnetlink` 0.14.1 — https://github.com/rust-netlink/rtnetlink — authors: Corentin Henry — 111
- `rusqlite` 0.40.2 — https://github.com/rusqlite/rusqlite — Copyright (c) 2014 The rusqlite developers — 111
- `rust-embed` 8.13.0 — https://pyrossh.dev/repos/rust-embed — Copyright (c) 2018 pyros2097 — 111
- `rust-embed-impl` 8.13.0 — https://pyrossh.dev/repos/rust-embed — Copyright (c) 2018 pyros2097 — 111
- `rust-embed-utils` 8.13.0 — https://pyrossh.dev/repos/rust-embed — Copyright (c) 2018 pyros2097 — 111
- `simd-adler32` 0.3.10 — https://github.com/mcountryman/simd-adler32 — Copyright (c) [2021] [Marvin Countryman] — 111
- `slab` 0.4.12 — https://github.com/tokio-rs/slab — Copyright (c) 2019 Carl Lerche — both
- `socket-pktinfo` 0.4.1 — https://github.com/pixsper/socket-pktinfo — Copyright (c) 2025 Pixsper — 111
- `spin` 0.9.9 — https://github.com/mvdnes/spin-rs.git — Copyright (c) 2014 Mathijs van de Nes — 111
- `sysinfo` 0.33.1 — https://github.com/GuillaumeGomez/sysinfo — Copyright (c) 2015 Guillaume Gomez — 111
- `tokio` 1.53.2 — https://github.com/tokio-rs/tokio — Copyright (c) Tokio Contributors — both
- `tokio-macros` 2.7.2 — https://github.com/tokio-rs/tokio — Copyright (c) 2019 Yoshua Wuyts; Copyright (c) Tokio Contributors — both
- `tokio-stream` 0.1.19 — https://github.com/tokio-rs/tokio — Copyright (c) Tokio Contributors — 111-agent
- `tokio-util` 0.7.20 — https://github.com/tokio-rs/tokio — Copyright (c) Tokio Contributors — 111-agent
- `tower` 0.5.3 — https://github.com/tower-rs/tower — Copyright (c) 2019 Tower Contributors — both
- `tower-layer` 0.3.3 — https://github.com/tower-rs/tower — Copyright (c) 2019 Tower Contributors — both
- `tower-service` 0.3.3 — https://github.com/tower-rs/tower — Copyright (c) 2019 Tower Contributors — both
- `tracing` 0.1.44 — https://github.com/tokio-rs/tracing — Copyright (c) 2019 Tokio Contributors — both
- `tracing-core` 0.1.36 — https://github.com/tokio-rs/tracing — Copyright (c) 2019 Tokio Contributors — both
- `try-lock` 0.2.5 — https://github.com/seanmonstar/try-lock — Copyright (c) 2018-2023 Sean McArthur; Copyright (c) 2016 Alex Crichton — 111
- `want` 0.3.2 — https://github.com/seanmonstar/want — Copyright (c) 2018-2019 Sean McArthur — 111
- `winnow` 0.7.15 — https://github.com/winnow-rs/winnow — no copyright line in package; see repository — 111
- `zmij` 1.0.23 — https://github.com/dtolnay/zmij — authors: David Tolnay — both

### MIT AND BSD-3-Clause (1)

- `matchit` 0.8.4 — https://github.com/ibraheemdev/matchit — Copyright (c) 2022 Ibraheem Ahmed; Copyright (c) 2013, Julien Schmidt — both

### MIT OR Unlicense (4)

- `byteorder` 1.5.0 — https://github.com/BurntSushi/byteorder — Copyright (c) 2015 Andrew Gallant — 111
- `memchr` 2.8.3 — https://github.com/BurntSushi/memchr — Copyright (c) 2015 Andrew Gallant — both
- `same-file` 1.0.6 — https://github.com/BurntSushi/same-file — Copyright (c) 2017 Andrew Gallant — 111
- `walkdir` 2.5.0 — https://github.com/BurntSushi/walkdir — Copyright (c) 2015 Andrew Gallant — 111

### Zlib (1)

- `foldhash` 0.2.0 — https://github.com/orlp/foldhash — Copyright (c) 2024 Orson Peters — both

Notes:

- `ring` 0.17.14 (Apache-2.0 AND ISC): its own code is ISC (Copyright 2015-2025 Brian Smith). Code taken from BoringSSL is under Apache-2.0 or ISC as stated at the top of each file.
  Its `LICENSE-BoringSSL` also lists licenses for test-suite code that is not compiled into the library.
- `matchit` 0.8.4 (MIT AND BSD-3-Clause): the BSD-3-Clause part is code from `julienschmidt/httprouter` (its `LICENSE.httprouter`).
- `unicode-ident` 1.0.27 ((MIT OR Apache-2.0) AND Unicode-3.0): the Unicode-3.0 part covers data files from Unicode, Inc.
- `webpki-roots` 1.0.9 (CDLA-Permissive-2.0): Mozilla's CA root certificates, embedded as data in the `111` binary for TLS. The agreement text is reproduced below, as its section 2.1 requires.
- `libsqlite3-sys` 0.38.2 (MIT): compiles native sources bundled in the crate. With the `bundled-sqlcipher` features that is SQLCipher 4.14.0 community on SQLite 3.51.3 (Copyright (c) 2008-2020 Zetetic LLC; SQLite itself is public domain). SQLCipher's own license, a BSD-3-Clause-style text naming Zetetic LLC, is reproduced verbatim under License texts, as its binary-redistribution clause requires.
- `openssl-src` 300.6.1+3.6.3 (MIT OR Apache-2.0; a build-dependency, so not in the crate list above): bundles the OpenSSL 3.6.3 sources and compiles them into the static `111` binary as SQLCipher's crypto provider (`bundled-sqlcipher-vendored-openssl`); no system libcrypto is linked.
  OpenSSL 3.6.3 — Copyright 1995-2026 The OpenSSL Project Authors. All Rights Reserved. Apache License 2.0 (https://github.com/openssl/openssl/blob/openssl-3.6.3/LICENSE.txt); the Apache License 2.0 text below covers it (the OpenSSL source tree carries no NOTICE file).
- Options named in expressions but not elected, so not reproduced: 0BSD, BSL-1.0, GPL-2.0-only, MIT-0, Zlib.

## JavaScript packages (dashboard bundle)

25 production packages from `4-interface/ui`.

- `jsqr` 1.4.0 — Apache-2.0 — https://github.com/cozmo/jsQR — no copyright line found
- `leaflet` 1.9.4 — BSD-2-Clause — git://github.com/Leaflet/Leaflet.git — Copyright (c) 2010-2023, Volodymyr Agafonkin; Copyright (c) 2010-2011, CloudMade
- `@mapbox/vector-tile` 2.0.5 — BSD-3-Clause — https://github.com/mapbox/vector-tile-js.git — Copyright (c) 2024, Mapbox
- `@protomaps/basemaps` 5.7.2 — BSD-3-Clause — https://github.com/protomaps/basemaps.git — Copyright 2019-2023 Protomaps LLC, Kelso Cartography (no license file in the package; line from https://github.com/protomaps/basemaps/blob/3ea8293a28131c3dc63f1bb20827bdb8a76df06f/LICENSE.md). Also for its tile schema, adapted from Tilezen (MIT, text below): Copyright (c) 2015-2018 Mapzen; Copyright (c) 2019 Linux Foundation
- `pbf` 4.0.2 — BSD-3-Clause — ssh://git@github.com/mapbox/pbf.git — Copyright (c) 2024, Mapbox
- `pmtiles` 3.2.1 — BSD-3-Clause — https://github.com/protomaps/pmtiles — Copyright 2021 Protomaps LLC (no license file in the package; line from https://github.com/protomaps/PMTiles/blob/d7357088c5b971b6d756a43b798182bb6777043d/LICENSE)
- `protomaps-leaflet` 5.1.0 — BSD-3-Clause — git://github.com/protomaps/protomaps-leaflet.git — Copyright 2021-2024 Protomaps LLC
- `@mapbox/point-geometry` 1.1.0 — ISC — git@github.com:mapbox/point-geometry.git — Copyright (c) 2024, Mapbox
- `potpack` 1.0.2 — ISC — https://github.com/mapbox/potpack.git — Copyright (c) 2018, Mapbox
- `quickselect` 2.0.0 — ISC — https://www.npmjs.com/package/quickselect — Copyright (c) 2018, Vladimir Agafonkin
- `@types/css-font-loading-module` 0.0.7 — MIT — https://github.com/DefinitelyTyped/DefinitelyTyped.git — Copyright (c) Microsoft Corporation
- `@types/geojson` 7946.0.16 — MIT — https://github.com/DefinitelyTyped/DefinitelyTyped.git — Copyright (c) Microsoft Corporation
- `@types/leaflet` 1.9.23 — MIT — https://github.com/DefinitelyTyped/DefinitelyTyped.git — Copyright (c) Microsoft Corporation
- `@types/rbush` 3.0.4 — MIT — https://github.com/DefinitelyTyped/DefinitelyTyped.git — Copyright (c) Microsoft Corporation
- `color2k` 2.2.0 — MIT — https://github.com/ricokahler/color2k.git — Copyright (c) 2020 Rico Kahler
- `fflate` 0.8.4 — MIT — https://github.com/101arrowz/fflate — Copyright (c) 2026 Arjun Barrett
- `protocol-buffers-schema` 3.6.1 — MIT — https://github.com/mafintosh/protocol-buffers-schema — Copyright (c) 2014 Mathias Buus
- `rbush` 3.0.1 — MIT — git://github.com/mourner/rbush.git — Copyright (c) 2016 Vladimir Agafonkin
- `react` 19.3.0 — MIT — https://github.com/react/react.git — Copyright (c) Meta Platforms, Inc. and affiliates
- `react-dom` 19.3.0 — MIT — https://github.com/react/react.git — Copyright (c) Meta Platforms, Inc. and affiliates
- `regexparam` 3.0.0 — MIT — https://github.com/lukeed/regexparam — Copyright (c) Luke Edwards (lukeed.com)
- `resolve-protobuf-schema` 2.1.0 — MIT — https://github.com/mafintosh/resolve-protobuf-schema.git — Copyright (c) 2014 Mathias Buus
- `scheduler` 0.28.0 — MIT — https://github.com/react/react.git — Copyright (c) Meta Platforms, Inc. and affiliates
- `use-sync-external-store` 1.7.0 — MIT — https://github.com/react/react.git — Copyright (c) Meta Platforms, Inc. and affiliates
- `wouter` 3.13.0 — Unlicense — https://github.com/molefrog/wouter.git — none in package; license from package.json

A package that publishes no license file has its license from `package.json`; where that license asks for a copyright line, the line is taken from the
upstream license file named beside it (`1-bootstrap/scripts/notices/js-licenses.txt`). Dev-only tooling is not shipped and is not listed.

## Go modules (meshmud, CI-built)

`meshmud` v1.0.0 (https://github.com/Rikonardo/meshmud), the Meshtastic multiplexer, is built in CI from the pinned upstream tarball (sha256 `bb05a46cab567899c6cf71a03cdd61438b8bec52f761db64fd8cea96a9b47c2d`,
commit `6d08378cf09c90e867babd4184546cbaaf11f679`) into static linux/amd64 and linux/arm64 binaries and runs as a separate supervised process. Its source is never copied into this repository.
The closure is the `require` list of the tag's go.mod (14 modules; snapshots in `1-bootstrap/scripts/notices/`); `meshmud-build.sh` fails the CI build when the built binary
links a module that is not listed here.

- **meshmud** v1.0.0 — MIT — https://github.com/Rikonardo/meshmud — Copyright (c) 2026 Kai Shimizu (the main module; its own code is MIT)
- **Go standard library and runtime** — BSD-3-Clause — https://go.dev — Copyright 2009 The Go Authors (linked statically into every Go binary; the toolchain version is recorded in the build's `.buildinfo`)
- `github.com/godbus/dbus/v5` v5.2.2 — BSD-2-Clause — https://github.com/godbus/dbus — Copyright (c) 2013, Georg Reinke, Google
- `github.com/miekg/dns` v1.1.27 — BSD-3-Clause — https://github.com/miekg/dns — Copyright (c) 2009 The Go Authors; Copyright (c) 2011 Miek Gieben
- `go.bug.st/serial` v1.6.4 — BSD-3-Clause — https://github.com/bugst/go-serial — Copyright (c) 2014-2024, Cristian Maglie
- `golang.org/x/crypto` v0.12.0 — BSD-3-Clause — https://pkg.go.dev/golang.org/x/crypto — Copyright (c) 2009 The Go Authors
- `golang.org/x/net` v0.10.0 — BSD-3-Clause — https://pkg.go.dev/golang.org/x/net — Copyright (c) 2009 The Go Authors
- `golang.org/x/sys` v0.27.0 — BSD-3-Clause — https://pkg.go.dev/golang.org/x/sys — Copyright 2009 The Go Authors
- `golang.org/x/text` v0.22.0 — BSD-3-Clause — https://pkg.go.dev/golang.org/x/text — Copyright 2009 The Go Authors
- `github.com/BurntSushi/toml` v1.6.0 — MIT — https://github.com/BurntSushi/toml — Copyright (c) 2013 TOML authors
- `github.com/cenkalti/backoff` v2.2.1+incompatible — MIT — https://github.com/cenkalti/backoff — Copyright (c) 2014 Cenk Altı
- `github.com/creack/goselect` v0.1.2 — MIT — https://github.com/creack/goselect — Copyright (c) 2014 Guillaume J. Charmes
- `github.com/grandcat/zeroconf` v1.0.0 — MIT — https://github.com/grandcat/zeroconf — Copyright (c) 2016 Stefan Smarzly; Copyright (c) 2014 Oleksandr Lobunets
- `github.com/holoplot/go-avahi` v1.0.1 — MIT — https://github.com/holoplot/go-avahi — Copyright (c) 2019 Holoplot GmbH
- `github.com/samber/lo` v1.53.0 — MIT — https://github.com/samber/lo — Copyright (c) 2022-2025 Samuel Berthe
- `gopkg.in/fifo.v0` v0.0.1 — MIT — https://pkg.go.dev/gopkg.in/fifo.v0 — Copyright (c) 2024 The Aloha Authors

The go.mod snapshot lists no Meshtastic module, so no Meshtastic Go protobufs are linked at this pin (the source decodes the few frame fields it needs with its own wire parser).
`meshmud-build.sh` repeats the check on the built binary and writes a verdict file. If a future pin ever links them, the binary is conveyed under GPL-3.0 and the source offer below applies.

## Python packages (meshtastic-presence venv)

16 packages locked in `5-messaging/sidecars/meshtastic-presence/meshtastic-presence-lock.txt` (every published file of each version hashed). The venv is built on the node by
`pip install --require-hashes`; we ship the lock and the reader's own source, not these packages. They are listed so the GPL source offer and the licenses are in one place.

- `async-timeout` 5.0.1 — Apache-2.0 — https://github.com/aio-libs/async-timeout — Copyright 2016-2020 aio-libs collaboration — only when `python_full_version < '3.11'`
- `requests` 2.34.2 — Apache-2.0 — https://github.com/psf/requests — Copyright 2019 Kenneth Reitz
- `packaging` 26.3 — Apache-2.0 OR BSD-2-Clause — https://github.com/pypa/packaging — Copyright (c) Donald Stufft and individual contributors
- `pypubsub` 4.0.7 — BSD-2-Clause — https://github.com/schollii/pypubsub — Copyright (c) since 2006, Oliver Schoenborn
- `idna` 3.20 — BSD-3-Clause — https://github.com/kjd/idna — Copyright (c) 2013-2026, Kim Davies and contributors
- `protobuf` 7.36.2 — BSD-3-Clause — https://github.com/protocolbuffers/protobuf — Copyright 2008 Google Inc.
- `pyserial` 3.5 — BSD-3-Clause — https://github.com/pyserial/pyserial — Copyright (c) 2001-2020 Chris Liechti
- `meshtastic` 2.7.11 — GPL-3.0-only — https://github.com/meshtastic/python — authors: Meshtastic Developers
- `bleak` 3.0.2 — MIT — https://github.com/hbldh/bleak — Copyright (c) 2020, Henrik Blidh
- `charset-normalizer` 3.5.2 — MIT — https://github.com/jawah/charset_normalizer — Copyright (c) 2025 TAHRI Ahmed R.
- `dbus-fast` 5.0.26 — MIT — https://github.com/bluetooth-devices/dbus-fast — Copyright (c) 2022 Bluetooth Devices Authors — only when `sys_platform == 'linux'`
- `pyyaml` 6.0.3 — MIT — https://github.com/yaml/pyyaml — Copyright (c) 2017-2021 Ingy döt Net; Copyright (c) 2006-2016 Kirill Simonov
- `tabulate` 0.9.0 — MIT — https://github.com/astanin/python-tabulate — Copyright (c) 2011-2020 Sergey Astanin and contributors
- `urllib3` 2.8.0 — MIT — https://github.com/urllib3/urllib3 — Copyright (c) 2008-2020 Andrey Petrov and contributors
- `certifi` 2026.7.22 — MPL-2.0 — https://github.com/certifi/python-certifi — authors: Kenneth Reitz
- `typing-extensions` 4.16.0 — PSF-2.0 — https://github.com/python/typing_extensions — authors: Guido van Rossum, Jukka Lehtosalo, Łukasz Langa, Michael Lee — only when `python_full_version < '3.12'`

`certifi` (MPL-2.0) and `typing-extensions` (PSF-2.0) are installed unmodified; their full license texts are in each package's `*.dist-info/licenses/` on the node and are not copied here.
Canonical texts: https://www.mozilla.org/MPL/2.0/ and https://docs.python.org/3/license.html

## Meshtastic web client bundle

- **Meshtastic web client** v2.7.2 — GPL-3.0-only — https://github.com/meshtastic/web/tree/v2.7.2 (commit `ee5243a2059126ecd799927d21e052b5f5745974`)
  Hosted by the dashboard as a panel from its own directory, **served unmodified** and never embedded in the `111` binary. The bundle comes from the upstream release asset when it is complete,
  otherwise from a build of the pinned tag (`1-bootstrap/scripts/meshtastic-web-build.sh`); both are the same bytes where they overlap. Release asset `build.tar` sha256 `62657b85b4c24af4d44da2932b64143abdbf6e65a79fcb51fd0801d9540616e2`.
  Pinned bundle tree hash (`sha256` of the sorted `sha256  path` list): `39f54e5eb79ecd398c17ef66a48b58f38cbe72102ab8980641f660d01f46e28b`.
  The bundle contains minified third-party JavaScript (React, Radix UI, maplibre-gl, sqlite-wasm and others, mostly MIT/ISC/BSD/Apache-2.0) that keeps its own licenses;
  `meshtastic-web-build.sh --licenses FILE` writes the `pnpm licenses` list of the tagged workspace for review (open item in `LICENSING.md` section 9).

## Fonts

Self-hosted woff2 files in the dashboard, unmodified copies (provenance in `4-interface/FONTS.md`). All four are under the SIL Open Font License 1.1.

| Font | File | SHA-256 | Copyright | Source |
|---|---|---|---|---|
| Geist Mono | `GeistMono-Variable.woff2` | `5f687a5dd4c87da13deaff9f6b9503d5e62249ff501265a96b134565f9aa8c87` | Copyright (c) 2023 Vercel, in collaboration with basement.studio | https://github.com/vercel/geist-font (npm package `geist` 1.7.0) |
| Geist Pixel Line | `GeistPixel-Line.woff2` | `3a22f02388d8b30780ec260eb064e9701f75a1f9bac7f9e79d5efdf96f8d4259` | Copyright (c) 2023 Vercel, in collaboration with basement.studio | https://github.com/vercel/geist-font (npm package `geist` 1.7.0) |
| Silkscreen 400 | `Silkscreen-400-latin.woff2` | `e6c72ea4702249202bcdd79d3343057e4e25ef1f04e3fcffd8602ab53b40b4cc` | Copyright 2001 The Silkscreen Project Authors (https://github.com/googlefonts/silkscreen) | https://github.com/googlefonts/silkscreen (served by Google Fonts) |
| Silkscreen 700 | `Silkscreen-700-latin.woff2` | `5741b7f01a127f40ed70281fa2f686e8fc2cfe241930a120e4d1a1cebe78f995` | Copyright 2001 The Silkscreen Project Authors (https://github.com/googlefonts/silkscreen) | https://github.com/googlefonts/silkscreen (served by Google Fonts) |

The OFL text reproduced below is Geist's. Silkscreen's `LICENSE-silkscreen.txt` is the same license with the Silkscreen copyright line above and minor typographic differences.
The fonts may be bundled with software under any license but may not be sold on their own.

## Vendored source

- **Monocypher** 4.0.3 — `BSD-2-Clause OR CC0-1.0` — https://monocypher.org — Copyright (c) 2017-2023 Loup Vaillant; Copyright (c) 2017-2019 Michael Savage; Copyright (c) 2017-2023 Fabio Scotoni.
  Files: `2-identity/monocypher-harness/vendor/monocypher.{c,h}` and `optional/monocypher-ed25519.{c,h}`, hash-pinned in `SHA256SUMS`. It is used only by a host-side test harness and is not linked into any
  shipped binary. Its full dual license is `2-identity/monocypher-harness/vendor/LICENCE.md`; the BSD-2-Clause and CC0-1.0 texts are reproduced below.

## Source offers (GPL-3.0 components)

The GPL-3.0 programs below are conveyed or installed next to our code as separate programs; none is linked into the `111` or `111-agent` binaries. The corresponding source of each
is the pinned upstream source named here, plus our own reader source in this repository. The GPL-3.0 text is reproduced under License texts. (A lawyer's read of the offer
form is an open item, `LICENSING.md` section 9.)

- **Meshtastic web client** v2.7.2: https://github.com/meshtastic/web/tree/v2.7.2 (commit `ee5243a2059126ecd799927d21e052b5f5745974`). Build recipe: `1-bootstrap/scripts/meshtastic-web-build.sh`.
- **meshmud** v1.0.0 (courtesy source pointer — its own code is MIT and its Go closure is permissive, so it is conveyed under MIT with the notices above; this entry becomes a GPL-3.0 source offer only if the build-time scan in `meshmud-build.sh` ever finds a Meshtastic protobuf module linked, recorded in the `.verdict` file): https://github.com/Rikonardo/meshmud/tree/v1.0.0 (commit `6d08378cf09c90e867babd4184546cbaaf11f679`, tarball sha256 `bb05a46cab567899c6cf71a03cdd61438b8bec52f761db64fd8cea96a9b47c2d`). Build recipe: `1-bootstrap/scripts/meshmud-build.sh`; module sources via the Go module proxy at the versions in `go.sum`.
- **meshtastic-python** 2.7.11 and its pip closure: https://pypi.org/project/meshtastic/2.7.11/ and https://github.com/meshtastic/python ; the exact files are pinned by hash in the lock.
- **meshtastic-presence** (our own reader, GPL-3.0-or-later): `os/5-messaging/sidecars/meshtastic-presence/` in this repository, at the same release tag as the binary that conveys it.

## License texts

### MIT

Canonical: https://spdx.org/licenses/MIT.html. Source of this copy: template body from a local copy (`byteorder` 1.5.0 `LICENSE-MIT`); the copyright line is generic and each component's own line is listed above.

```text
MIT License

Copyright (c) <year> <copyright holders: see the per-component lines above>

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
THE SOFTWARE.
```

### Apache-2.0

Canonical: https://www.apache.org/licenses/LICENSE-2.0. Source of this copy: full text from a local copy (`ring` 0.17.14 `LICENSE-BoringSSL`, which carries the unmodified Apache License 2.0).

```text
                                 Apache License
                           Version 2.0, January 2004
                        http://www.apache.org/licenses/

   TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION

   1. Definitions.

      "License" shall mean the terms and conditions for use, reproduction,
      and distribution as defined by Sections 1 through 9 of this document.

      "Licensor" shall mean the copyright owner or entity authorized by
      the copyright owner that is granting the License.

      "Legal Entity" shall mean the union of the acting entity and all
      other entities that control, are controlled by, or are under common
      control with that entity. For the purposes of this definition,
      "control" means (i) the power, direct or indirect, to cause the
      direction or management of such entity, whether by contract or
      otherwise, or (ii) ownership of fifty percent (50%) or more of the
      outstanding shares, or (iii) beneficial ownership of such entity.

      "You" (or "Your") shall mean an individual or Legal Entity
      exercising permissions granted by this License.

      "Source" form shall mean the preferred form for making modifications,
      including but not limited to software source code, documentation
      source, and configuration files.

      "Object" form shall mean any form resulting from mechanical
      transformation or translation of a Source form, including but
      not limited to compiled object code, generated documentation,
      and conversions to other media types.

      "Work" shall mean the work of authorship, whether in Source or
      Object form, made available under the License, as indicated by a
      copyright notice that is included in or attached to the work
      (an example is provided in the Appendix below).

      "Derivative Works" shall mean any work, whether in Source or Object
      form, that is based on (or derived from) the Work and for which the
      editorial revisions, annotations, elaborations, or other modifications
      represent, as a whole, an original work of authorship. For the purposes
      of this License, Derivative Works shall not include works that remain
      separable from, or merely link (or bind by name) to the interfaces of,
      the Work and Derivative Works thereof.

      "Contribution" shall mean any work of authorship, including
      the original version of the Work and any modifications or additions
      to that Work or Derivative Works thereof, that is intentionally
      submitted to Licensor for inclusion in the Work by the copyright owner
      or by an individual or Legal Entity authorized to submit on behalf of
      the copyright owner. For the purposes of this definition, "submitted"
      means any form of electronic, verbal, or written communication sent
      to the Licensor or its representatives, including but not limited to
      communication on electronic mailing lists, source code control systems,
      and issue tracking systems that are managed by, or on behalf of, the
      Licensor for the purpose of discussing and improving the Work, but
      excluding communication that is conspicuously marked or otherwise
      designated in writing by the copyright owner as "Not a Contribution."

      "Contributor" shall mean Licensor and any individual or Legal Entity
      on behalf of whom a Contribution has been received by Licensor and
      subsequently incorporated within the Work.

   2. Grant of Copyright License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      copyright license to reproduce, prepare Derivative Works of,
      publicly display, publicly perform, sublicense, and distribute the
      Work and such Derivative Works in Source or Object form.

   3. Grant of Patent License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      (except as stated in this section) patent license to make, have made,
      use, offer to sell, sell, import, and otherwise transfer the Work,
      where such license applies only to those patent claims licensable
      by such Contributor that are necessarily infringed by their
      Contribution(s) alone or by combination of their Contribution(s)
      with the Work to which such Contribution(s) was submitted. If You
      institute patent litigation against any entity (including a
      cross-claim or counterclaim in a lawsuit) alleging that the Work
      or a Contribution incorporated within the Work constitutes direct
      or contributory patent infringement, then any patent licenses
      granted to You under this License for that Work shall terminate
      as of the date such litigation is filed.

   4. Redistribution. You may reproduce and distribute copies of the
      Work or Derivative Works thereof in any medium, with or without
      modifications, and in Source or Object form, provided that You
      meet the following conditions:

      (a) You must give any other recipients of the Work or
          Derivative Works a copy of this License; and

      (b) You must cause any modified files to carry prominent notices
          stating that You changed the files; and

      (c) You must retain, in the Source form of any Derivative Works
          that You distribute, all copyright, patent, trademark, and
          attribution notices from the Source form of the Work,
          excluding those notices that do not pertain to any part of
          the Derivative Works; and

      (d) If the Work includes a "NOTICE" text file as part of its
          distribution, then any Derivative Works that You distribute must
          include a readable copy of the attribution notices contained
          within such NOTICE file, excluding those notices that do not
          pertain to any part of the Derivative Works, in at least one
          of the following places: within a NOTICE text file distributed
          as part of the Derivative Works; within the Source form or
          documentation, if provided along with the Derivative Works; or,
          within a display generated by the Derivative Works, if and
          wherever such third-party notices normally appear. The contents
          of the NOTICE file are for informational purposes only and
          do not modify the License. You may add Your own attribution
          notices within Derivative Works that You distribute, alongside
          or as an addendum to the NOTICE text from the Work, provided
          that such additional attribution notices cannot be construed
          as modifying the License.

      You may add Your own copyright statement to Your modifications and
      may provide additional or different license terms and conditions
      for use, reproduction, or distribution of Your modifications, or
      for any such Derivative Works as a whole, provided Your use,
      reproduction, and distribution of the Work otherwise complies with
      the conditions stated in this License.

   5. Submission of Contributions. Unless You explicitly state otherwise,
      any Contribution intentionally submitted for inclusion in the Work
      by You to the Licensor shall be under the terms and conditions of
      this License, without any additional terms or conditions.
      Notwithstanding the above, nothing herein shall supersede or modify
      the terms of any separate license agreement you may have executed
      with Licensor regarding such Contributions.

   6. Trademarks. This License does not grant permission to use the trade
      names, trademarks, service marks, or product names of the Licensor,
      except as required for reasonable and customary use in describing the
      origin of the Work and reproducing the content of the NOTICE file.

   7. Disclaimer of Warranty. Unless required by applicable law or
      agreed to in writing, Licensor provides the Work (and each
      Contributor provides its Contributions) on an "AS IS" BASIS,
      WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or
      implied, including, without limitation, any warranties or conditions
      of TITLE, NON-INFRINGEMENT, MERCHANTABILITY, or FITNESS FOR A
      PARTICULAR PURPOSE. You are solely responsible for determining the
      appropriateness of using or redistributing the Work and assume any
      risks associated with Your exercise of permissions under this License.

   8. Limitation of Liability. In no event and under no legal theory,
      whether in tort (including negligence), contract, or otherwise,
      unless required by applicable law (such as deliberate and grossly
      negligent acts) or agreed to in writing, shall any Contributor be
      liable to You for damages, including any direct, indirect, special,
      incidental, or consequential damages of any character arising as a
      result of this License or out of the use or inability to use the
      Work (including but not limited to damages for loss of goodwill,
      work stoppage, computer failure or malfunction, or any and all
      other commercial damages or losses), even if such Contributor
      has been advised of the possibility of such damages.

   9. Accepting Warranty or Additional Liability. While redistributing
      the Work or Derivative Works thereof, You may choose to offer,
      and charge a fee for, acceptance of support, warranty, indemnity,
      or other liability obligations and/or rights consistent with this
      License. However, in accepting such obligations, You may act only
      on Your own behalf and on Your sole responsibility, not on behalf
      of any other Contributor, and only if You agree to indemnify,
      defend, and hold each Contributor harmless for any liability
      incurred by, or claims asserted against, such Contributor by reason
      of your accepting any such warranty or additional liability.

   END OF TERMS AND CONDITIONS

   APPENDIX: How to apply the Apache License to your work.

      To apply the Apache License to your work, attach the following
      boilerplate notice, with the fields enclosed by brackets "[]"
      replaced with your own identifying information. (Don't include
      the brackets!)  The text should be enclosed in the appropriate
      comment syntax for the file format. We also recommend that a
      file or class name and description of purpose be included on the
      same "printed page" as the copyright notice for easier
      identification within third-party archives.

   Copyright [yyyy] [name of copyright owner]

   Licensed under the Apache License, Version 2.0 (the "License");
   you may not use this file except in compliance with the License.
   You may obtain a copy of the License at

       http://www.apache.org/licenses/LICENSE-2.0

   Unless required by applicable law or agreed to in writing, software
   distributed under the License is distributed on an "AS IS" BASIS,
   WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
   See the License for the specific language governing permissions and
   limitations under the License.
```

### BSD-3-Clause

Canonical: https://spdx.org/licenses/BSD-3-Clause.html. Source of this copy: body from a local copy (`curve25519-dalek` 4.1.3 `LICENSE`); generic copyright line.

```text
Copyright (c) <year> <copyright holders: see the per-component lines above>

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

1. Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright
notice, this list of conditions and the following disclaimer in the
documentation and/or other materials provided with the distribution.

3. Neither the name of the copyright holder nor the names of its
contributors may be used to endorse or promote products derived from
this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS
IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED
TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A
PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED
TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE. 

========================================================================

Portions of curve25519-dalek were originally derived from Adam Langley's
Go ed25519 implementation, found at <https://github.com/agl/ed25519/>,
under the following licence:

========================================================================

Copyright (c) 2012 The Go Authors. All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

   * Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.
   * Redistributions in binary form must reproduce the above
copyright notice, this list of conditions and the following disclaimer
in the documentation and/or other materials provided with the
distribution.
   * Neither the name of Google Inc. nor the names of its
contributors may be used to endorse or promote products derived from
this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS
IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED
TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A
PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT OWNER
OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL,
EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO,
PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

### BSD-2-Clause

Canonical: https://spdx.org/licenses/BSD-2-Clause.html. Source of this copy: body from the vendored Monocypher `LICENCE.md`; generic copyright line (Monocypher's own lines are in its entry).

```text
Copyright (c) <year> <copyright holders: see the per-component lines above>
All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

1. Redistributions of source code must retain the above copyright
   notice, this list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright
   notice, this list of conditions and the following disclaimer in the
   documentation and/or other materials provided with the
   distribution.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

### ISC

Canonical: https://spdx.org/licenses/ISC.html. Source of this copy: body from a local copy (`ring` 0.17.14 `LICENSE-other-bits`); generic copyright line.

```text
Copyright (c) <year> <copyright holders: see the per-component lines above>

Permission to use, copy, modify, and/or distribute this software for any
purpose with or without fee is hereby granted, provided that the above
copyright notice and this permission notice appear in all copies.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR ANY
SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN ACTION
OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF OR IN
CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
```

### CC0-1.0

Canonical: https://creativecommons.org/publicdomain/zero/1.0/legalcode. Source of this copy: full text from a local copy (`bip39` 3.0.0 `LICENSE`).

```text
Creative Commons Legal Code

CC0 1.0 Universal

    CREATIVE COMMONS CORPORATION IS NOT A LAW FIRM AND DOES NOT PROVIDE
    LEGAL SERVICES. DISTRIBUTION OF THIS DOCUMENT DOES NOT CREATE AN
    ATTORNEY-CLIENT RELATIONSHIP. CREATIVE COMMONS PROVIDES THIS
    INFORMATION ON AN "AS-IS" BASIS. CREATIVE COMMONS MAKES NO WARRANTIES
    REGARDING THE USE OF THIS DOCUMENT OR THE INFORMATION OR WORKS
    PROVIDED HEREUNDER, AND DISCLAIMS LIABILITY FOR DAMAGES RESULTING FROM
    THE USE OF THIS DOCUMENT OR THE INFORMATION OR WORKS PROVIDED
    HEREUNDER.

Statement of Purpose

The laws of most jurisdictions throughout the world automatically confer
exclusive Copyright and Related Rights (defined below) upon the creator
and subsequent owner(s) (each and all, an "owner") of an original work of
authorship and/or a database (each, a "Work").

Certain owners wish to permanently relinquish those rights to a Work for
the purpose of contributing to a commons of creative, cultural and
scientific works ("Commons") that the public can reliably and without fear
of later claims of infringement build upon, modify, incorporate in other
works, reuse and redistribute as freely as possible in any form whatsoever
and for any purposes, including without limitation commercial purposes.
These owners may contribute to the Commons to promote the ideal of a free
culture and the further production of creative, cultural and scientific
works, or to gain reputation or greater distribution for their Work in
part through the use and efforts of others.

For these and/or other purposes and motivations, and without any
expectation of additional consideration or compensation, the person
associating CC0 with a Work (the "Affirmer"), to the extent that he or she
is an owner of Copyright and Related Rights in the Work, voluntarily
elects to apply CC0 to the Work and publicly distribute the Work under its
terms, with knowledge of his or her Copyright and Related Rights in the
Work and the meaning and intended legal effect of CC0 on those rights.

1. Copyright and Related Rights. A Work made available under CC0 may be
protected by copyright and related or neighboring rights ("Copyright and
Related Rights"). Copyright and Related Rights include, but are not
limited to, the following:

  i. the right to reproduce, adapt, distribute, perform, display,
     communicate, and translate a Work;
 ii. moral rights retained by the original author(s) and/or performer(s);
iii. publicity and privacy rights pertaining to a person's image or
     likeness depicted in a Work;
 iv. rights protecting against unfair competition in regards to a Work,
     subject to the limitations in paragraph 4(a), below;
  v. rights protecting the extraction, dissemination, use and reuse of data
     in a Work;
 vi. database rights (such as those arising under Directive 96/9/EC of the
     European Parliament and of the Council of 11 March 1996 on the legal
     protection of databases, and under any national implementation
     thereof, including any amended or successor version of such
     directive); and
vii. other similar, equivalent or corresponding rights throughout the
     world based on applicable law or treaty, and any national
     implementations thereof.

2. Waiver. To the greatest extent permitted by, but not in contravention
of, applicable law, Affirmer hereby overtly, fully, permanently,
irrevocably and unconditionally waives, abandons, and surrenders all of
Affirmer's Copyright and Related Rights and associated claims and causes
of action, whether now known or unknown (including existing as well as
future claims and causes of action), in the Work (i) in all territories
worldwide, (ii) for the maximum duration provided by applicable law or
treaty (including future time extensions), (iii) in any current or future
medium and for any number of copies, and (iv) for any purpose whatsoever,
including without limitation commercial, advertising or promotional
purposes (the "Waiver"). Affirmer makes the Waiver for the benefit of each
member of the public at large and to the detriment of Affirmer's heirs and
successors, fully intending that such Waiver shall not be subject to
revocation, rescission, cancellation, termination, or any other legal or
equitable action to disrupt the quiet enjoyment of the Work by the public
as contemplated by Affirmer's express Statement of Purpose.

3. Public License Fallback. Should any part of the Waiver for any reason
be judged legally invalid or ineffective under applicable law, then the
Waiver shall be preserved to the maximum extent permitted taking into
account Affirmer's express Statement of Purpose. In addition, to the
extent the Waiver is so judged Affirmer hereby grants to each affected
person a royalty-free, non transferable, non sublicensable, non exclusive,
irrevocable and unconditional license to exercise Affirmer's Copyright and
Related Rights in the Work (i) in all territories worldwide, (ii) for the
maximum duration provided by applicable law or treaty (including future
time extensions), (iii) in any current or future medium and for any number
of copies, and (iv) for any purpose whatsoever, including without
limitation commercial, advertising or promotional purposes (the
"License"). The License shall be deemed effective as of the date CC0 was
applied by Affirmer to the Work. Should any part of the License for any
reason be judged legally invalid or ineffective under applicable law, such
partial invalidity or ineffectiveness shall not invalidate the remainder
of the License, and in such case Affirmer hereby affirms that he or she
will not (i) exercise any of his or her remaining Copyright and Related
Rights in the Work or (ii) assert any associated claims and causes of
action with respect to the Work, in either case contrary to Affirmer's
express Statement of Purpose.

4. Limitations and Disclaimers.

 a. No trademark or patent rights held by Affirmer are waived, abandoned,
    surrendered, licensed or otherwise affected by this document.
 b. Affirmer offers the Work as-is and makes no representations or
    warranties of any kind concerning the Work, express, implied,
    statutory or otherwise, including without limitation warranties of
    title, merchantability, fitness for a particular purpose, non
    infringement, or the absence of latent or other defects, accuracy, or
    the present or absence of errors, whether or not discoverable, all to
    the greatest extent permissible under applicable law.
 c. Affirmer disclaims responsibility for clearing rights of other persons
    that may apply to the Work or any use thereof, including without
    limitation any person's Copyright and Related Rights in the Work.
    Further, Affirmer disclaims responsibility for obtaining any necessary
    consents, permissions or other rights required for any use of the
    Work.
 d. Affirmer understands and acknowledges that Creative Commons is not a
    party to this document and has no duty or obligation with respect to
    this CC0 or use of the Work.
```

### Unlicense

Canonical: https://unlicense.org/. Source of this copy: full text from a local copy (`byteorder` 1.5.0 `UNLICENSE`).

```text
This is free and unencumbered software released into the public domain.

Anyone is free to copy, modify, publish, use, compile, sell, or
distribute this software, either in source code form or as a compiled
binary, for any purpose, commercial or non-commercial, and by any
means.

In jurisdictions that recognize copyright laws, the author or authors
of this software dedicate any and all copyright interest in the
software to the public domain. We make this dedication for the benefit
of the public at large and to the detriment of our heirs and
successors. We intend this dedication to be an overt act of
relinquishment in perpetuity of all present and future rights to this
software under copyright law.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
IN NO EVENT SHALL THE AUTHORS BE LIABLE FOR ANY CLAIM, DAMAGES OR
OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE,
ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR
OTHER DEALINGS IN THE SOFTWARE.

For more information, please refer to <http://unlicense.org/>
```

### Unicode-3.0

Canonical: https://www.unicode.org/license.txt. Source of this copy: full text from a local copy (`unicode-ident` 1.0.27 `LICENSE-UNICODE`).

```text
UNICODE LICENSE V3

COPYRIGHT AND PERMISSION NOTICE

Copyright © 1991-2023 Unicode, Inc.

NOTICE TO USER: Carefully read the following legal agreement. BY
DOWNLOADING, INSTALLING, COPYING OR OTHERWISE USING DATA FILES, AND/OR
SOFTWARE, YOU UNEQUIVOCALLY ACCEPT, AND AGREE TO BE BOUND BY, ALL OF THE
TERMS AND CONDITIONS OF THIS AGREEMENT. IF YOU DO NOT AGREE, DO NOT
DOWNLOAD, INSTALL, COPY, DISTRIBUTE OR USE THE DATA FILES OR SOFTWARE.

Permission is hereby granted, free of charge, to any person obtaining a
copy of data files and any associated documentation (the "Data Files") or
software and any associated documentation (the "Software") to deal in the
Data Files or Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, and/or sell
copies of the Data Files or Software, and to permit persons to whom the
Data Files or Software are furnished to do so, provided that either (a)
this copyright and permission notice appear with all copies of the Data
Files or Software, or (b) this copyright and permission notice appear in
associated Documentation.

THE DATA FILES AND SOFTWARE ARE PROVIDED "AS IS", WITHOUT WARRANTY OF ANY
KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT OF
THIRD PARTY RIGHTS.

IN NO EVENT SHALL THE COPYRIGHT HOLDER OR HOLDERS INCLUDED IN THIS NOTICE
BE LIABLE FOR ANY CLAIM, OR ANY SPECIAL INDIRECT OR CONSEQUENTIAL DAMAGES,
OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS,
WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION,
ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THE DATA
FILES OR SOFTWARE.

Except as contained in this notice, the name of a copyright holder shall
not be used in advertising or otherwise to promote the sale, use or other
dealings in these Data Files or Software without prior written
authorization of the copyright holder.
```

### OFL-1.1

Canonical: https://openfontlicense.org/open-font-license-official-text/. Source of this copy: full text as shipped with Geist (`4-interface/ui/public/fonts/LICENSE-geist.txt`). The Silkscreen file differs only in its copyright line and trivial typography, shown under Fonts.

```text
Copyright (c) 2023 Vercel, in collaboration with basement.studio

This Font Software is licensed under the SIL Open Font License, Version 1.1.
This license is copied below, and is also available with a FAQ at:
http://scripts.sil.org/OFL

-----------------------------------------------------------
SIL OPEN FONT LICENSE Version 1.1 - 26 February 2007
-----------------------------------------------------------

PREAMBLE
The goals of the Open Font License (OFL) are to stimulate worldwide
development of collaborative font projects, to support the font creation
efforts of academic and linguistic communities, and to provide a free and
open framework in which fonts may be shared and improved in partnership
with others.

The OFL allows the licensed fonts to be used, studied, modified and
redistributed freely as long as they are not sold by themselves. The
fonts, including any derivative works, can be bundled, embedded,
redistributed and/or sold with any software provided that any reserved
names are not used by derivative works. The fonts and derivatives,
however, cannot be released under any other type of license. The
requirement for fonts to remain under this license does not apply
to any document created using the fonts or their derivatives.

DEFINITIONS
"Font Software" refers to the set of files released by the Copyright
Holder(s) under this license and clearly marked as such. This may
include source files, build scripts and documentation.

"Reserved Font Name" refers to any names specified as such after the
copyright statement(s).

"Original Version" refers to the collection of Font Software components as
distributed by the Copyright Holder(s).

"Modified Version" refers to any derivative made by adding to, deleting,
or substituting -- in part or in whole -- any of the components of the
Original Version, by changing formats or by porting the Font Software to a
new environment.

"Author" refers to any designer, engineer, programmer, technical
writer or other person who contributed to the Font Software.

PERMISSION AND CONDITIONS
Permission is hereby granted, free of charge, to any person obtaining
a copy of the Font Software, to use, study, copy, merge, embed, modify,
redistribute, and sell modified and unmodified copies of the Font
Software, subject to the following conditions:

1) Neither the Font Software nor any of its individual components,
in Original or Modified Versions, may be sold by itself.

2) Original or Modified Versions of the Font Software may be bundled,
redistributed and/or sold with any software, provided that each copy
contains the above copyright notice and this license. These can be
included either as stand-alone text files, human-readable headers or
in the appropriate machine-readable metadata fields within text or
binary files as long as those fields can be easily viewed by the user.

3) No Modified Version of the Font Software may use the Reserved Font
Name(s) unless explicit written permission is granted by the corresponding
Copyright Holder. This restriction only applies to the primary font name as
presented to the users.

4) The name(s) of the Copyright Holder(s) or the Author(s) of the Font
Software shall not be used to promote, endorse or advertise any
Modified Version, except to acknowledge the contribution(s) of the
Copyright Holder(s) and the Author(s) or with their explicit written
permission.

5) The Font Software, modified or unmodified, in part or in whole,
must be distributed entirely under this license, and must not be
distributed under any other license. The requirement for fonts to
remain under this license does not apply to any document created
using the Font Software.

TERMINATION
This license becomes null and void if any of the above conditions are
not met.

DISCLAIMER
THE FONT SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO ANY WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT
OF COPYRIGHT, PATENT, TRADEMARK, OR OTHER RIGHT. IN NO EVENT SHALL THE
COPYRIGHT HOLDER BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,
INCLUDING ANY GENERAL, SPECIAL, INDIRECT, INCIDENTAL, OR CONSEQUENTIAL
DAMAGES, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF THE USE OR INABILITY TO USE THE FONT SOFTWARE OR FROM
OTHER DEALINGS IN THE FONT SOFTWARE.
```

### CDLA-Permissive-2.0

Canonical: https://cdla.dev/permissive-2-0/. Source of this copy: full text from a local copy (`webpki-roots` 1.0.9 `LICENSE`). Applies to the embedded Mozilla CA root data.

```text
# Community Data License Agreement - Permissive - Version 2.0

This is the Community Data License Agreement - Permissive, Version
2.0 (the "agreement"). Data Provider(s) and Data Recipient(s) agree
as follows:

## 1. Provision of the Data

1.1. A Data Recipient may use, modify, and share the Data made
available by Data Provider(s) under this agreement if that Data
Recipient follows the terms of this agreement.

1.2. This agreement does not impose any restriction on a Data
Recipient's use, modification, or sharing of any portions of the
Data that are in the public domain or that may be used, modified,
or shared under any other legal exception or limitation.

## 2. Conditions for Sharing Data

2.1. A Data Recipient may share Data, with or without modifications, so
long as the Data Recipient makes available the text of this agreement
with the shared Data.

## 3. No Restrictions on Results

3.1. This agreement does not impose any restriction or obligations
with respect to the use, modification, or sharing of Results.

## 4. No Warranty; Limitation of Liability

4.1. All Data Recipients receive the Data subject to the following
terms:

THE DATA IS PROVIDED ON AN "AS IS" BASIS, WITHOUT REPRESENTATIONS,
WARRANTIES OR CONDITIONS OF ANY KIND, EITHER EXPRESS OR IMPLIED
INCLUDING, WITHOUT LIMITATION, ANY WARRANTIES OR CONDITIONS OF TITLE,
NON-INFRINGEMENT, MERCHANTABILITY OR FITNESS FOR A PARTICULAR PURPOSE.

NO DATA PROVIDER SHALL HAVE ANY LIABILITY FOR ANY DIRECT, INDIRECT,
INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING
WITHOUT LIMITATION LOST PROFITS), HOWEVER CAUSED AND ON ANY THEORY OF
LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE DATA OR RESULTS,
EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGES.

## 5. Definitions

5.1. "Data" means the material received by a Data Recipient under
this agreement.

5.2. "Data Provider" means any person who is the source of Data
provided under this agreement and in reliance on a Data Recipient's
agreement to its terms.

5.3. "Data Recipient" means any person who receives Data directly
or indirectly from a Data Provider and agrees to the terms of this
agreement.

5.4. "Results" means any outcome obtained by computational analysis
of Data, including for example machine learning models and models'
insights.
```

### GPL-3.0

Canonical: https://www.gnu.org/licenses/gpl-3.0.txt. Source of this copy: full text, unmodified, from `5-messaging/sidecars/meshtastic-presence/LICENSE` (the same text as the LICENSE of the pinned Meshtastic web client). Applies to the GPL-3.0-only and GPL-3.0-or-later components under Source offers.

```text
                    GNU GENERAL PUBLIC LICENSE
                       Version 3, 29 June 2007

 Copyright (C) 2007 Free Software Foundation, Inc. <https://fsf.org/>
 Everyone is permitted to copy and distribute verbatim copies
 of this license document, but changing it is not allowed.

                            Preamble

  The GNU General Public License is a free, copyleft license for
software and other kinds of works.

  The licenses for most software and other practical works are designed
to take away your freedom to share and change the works.  By contrast,
the GNU General Public License is intended to guarantee your freedom to
share and change all versions of a program--to make sure it remains free
software for all its users.  We, the Free Software Foundation, use the
GNU General Public License for most of our software; it applies also to
any other work released this way by its authors.  You can apply it to
your programs, too.

  When we speak of free software, we are referring to freedom, not
price.  Our General Public Licenses are designed to make sure that you
have the freedom to distribute copies of free software (and charge for
them if you wish), that you receive source code or can get it if you
want it, that you can change the software or use pieces of it in new
free programs, and that you know you can do these things.

  To protect your rights, we need to prevent others from denying you
these rights or asking you to surrender the rights.  Therefore, you have
certain responsibilities if you distribute copies of the software, or if
you modify it: responsibilities to respect the freedom of others.

  For example, if you distribute copies of such a program, whether
gratis or for a fee, you must pass on to the recipients the same
freedoms that you received.  You must make sure that they, too, receive
or can get the source code.  And you must show them these terms so they
know their rights.

  Developers that use the GNU GPL protect your rights with two steps:
(1) assert copyright on the software, and (2) offer you this License
giving you legal permission to copy, distribute and/or modify it.

  For the developers' and authors' protection, the GPL clearly explains
that there is no warranty for this free software.  For both users' and
authors' sake, the GPL requires that modified versions be marked as
changed, so that their problems will not be attributed erroneously to
authors of previous versions.

  Some devices are designed to deny users access to install or run
modified versions of the software inside them, although the manufacturer
can do so.  This is fundamentally incompatible with the aim of
protecting users' freedom to change the software.  The systematic
pattern of such abuse occurs in the area of products for individuals to
use, which is precisely where it is most unacceptable.  Therefore, we
have designed this version of the GPL to prohibit the practice for those
products.  If such problems arise substantially in other domains, we
stand ready to extend this provision to those domains in future versions
of the GPL, as needed to protect the freedom of users.

  Finally, every program is threatened constantly by software patents.
States should not allow patents to restrict development and use of
software on general-purpose computers, but in those that do, we wish to
avoid the special danger that patents applied to a free program could
make it effectively proprietary.  To prevent this, the GPL assures that
patents cannot be used to render the program non-free.

  The precise terms and conditions for copying, distribution and
modification follow.

                       TERMS AND CONDITIONS

  0. Definitions.

  "This License" refers to version 3 of the GNU General Public License.

  "Copyright" also means copyright-like laws that apply to other kinds of
works, such as semiconductor masks.

  "The Program" refers to any copyrightable work licensed under this
License.  Each licensee is addressed as "you".  "Licensees" and
"recipients" may be individuals or organizations.

  To "modify" a work means to copy from or adapt all or part of the work
in a fashion requiring copyright permission, other than the making of an
exact copy.  The resulting work is called a "modified version" of the
earlier work or a work "based on" the earlier work.

  A "covered work" means either the unmodified Program or a work based
on the Program.

  To "propagate" a work means to do anything with it that, without
permission, would make you directly or secondarily liable for
infringement under applicable copyright law, except executing it on a
computer or modifying a private copy.  Propagation includes copying,
distribution (with or without modification), making available to the
public, and in some countries other activities as well.

  To "convey" a work means any kind of propagation that enables other
parties to make or receive copies.  Mere interaction with a user through
a computer network, with no transfer of a copy, is not conveying.

  An interactive user interface displays "Appropriate Legal Notices"
to the extent that it includes a convenient and prominently visible
feature that (1) displays an appropriate copyright notice, and (2)
tells the user that there is no warranty for the work (except to the
extent that warranties are provided), that licensees may convey the
work under this License, and how to view a copy of this License.  If
the interface presents a list of user commands or options, such as a
menu, a prominent item in the list meets this criterion.

  1. Source Code.

  The "source code" for a work means the preferred form of the work
for making modifications to it.  "Object code" means any non-source
form of a work.

  A "Standard Interface" means an interface that either is an official
standard defined by a recognized standards body, or, in the case of
interfaces specified for a particular programming language, one that
is widely used among developers working in that language.

  The "System Libraries" of an executable work include anything, other
than the work as a whole, that (a) is included in the normal form of
packaging a Major Component, but which is not part of that Major
Component, and (b) serves only to enable use of the work with that
Major Component, or to implement a Standard Interface for which an
implementation is available to the public in source code form.  A
"Major Component", in this context, means a major essential component
(kernel, window system, and so on) of the specific operating system
(if any) on which the executable work runs, or a compiler used to
produce the work, or an object code interpreter used to run it.

  The "Corresponding Source" for a work in object code form means all
the source code needed to generate, install, and (for an executable
work) run the object code and to modify the work, including scripts to
control those activities.  However, it does not include the work's
System Libraries, or general-purpose tools or generally available free
programs which are used unmodified in performing those activities but
which are not part of the work.  For example, Corresponding Source
includes interface definition files associated with source files for
the work, and the source code for shared libraries and dynamically
linked subprograms that the work is specifically designed to require,
such as by intimate data communication or control flow between those
subprograms and other parts of the work.

  The Corresponding Source need not include anything that users
can regenerate automatically from other parts of the Corresponding
Source.

  The Corresponding Source for a work in source code form is that
same work.

  2. Basic Permissions.

  All rights granted under this License are granted for the term of
copyright on the Program, and are irrevocable provided the stated
conditions are met.  This License explicitly affirms your unlimited
permission to run the unmodified Program.  The output from running a
covered work is covered by this License only if the output, given its
content, constitutes a covered work.  This License acknowledges your
rights of fair use or other equivalent, as provided by copyright law.

  You may make, run and propagate covered works that you do not
convey, without conditions so long as your license otherwise remains
in force.  You may convey covered works to others for the sole purpose
of having them make modifications exclusively for you, or provide you
with facilities for running those works, provided that you comply with
the terms of this License in conveying all material for which you do
not control copyright.  Those thus making or running the covered works
for you must do so exclusively on your behalf, under your direction
and control, on terms that prohibit them from making any copies of
your copyrighted material outside their relationship with you.

  Conveying under any other circumstances is permitted solely under
the conditions stated below.  Sublicensing is not allowed; section 10
makes it unnecessary.

  3. Protecting Users' Legal Rights From Anti-Circumvention Law.

  No covered work shall be deemed part of an effective technological
measure under any applicable law fulfilling obligations under article
11 of the WIPO copyright treaty adopted on 20 December 1996, or
similar laws prohibiting or restricting circumvention of such
measures.

  When you convey a covered work, you waive any legal power to forbid
circumvention of technological measures to the extent such circumvention
is effected by exercising rights under this License with respect to
the covered work, and you disclaim any intention to limit operation or
modification of the work as a means of enforcing, against the work's
users, your or third parties' legal rights to forbid circumvention of
technological measures.

  4. Conveying Verbatim Copies.

  You may convey verbatim copies of the Program's source code as you
receive it, in any medium, provided that you conspicuously and
appropriately publish on each copy an appropriate copyright notice;
keep intact all notices stating that this License and any
non-permissive terms added in accord with section 7 apply to the code;
keep intact all notices of the absence of any warranty; and give all
recipients a copy of this License along with the Program.

  You may charge any price or no price for each copy that you convey,
and you may offer support or warranty protection for a fee.

  5. Conveying Modified Source Versions.

  You may convey a work based on the Program, or the modifications to
produce it from the Program, in the form of source code under the
terms of section 4, provided that you also meet all of these conditions:

    a) The work must carry prominent notices stating that you modified
    it, and giving a relevant date.

    b) The work must carry prominent notices stating that it is
    released under this License and any conditions added under section
    7.  This requirement modifies the requirement in section 4 to
    "keep intact all notices".

    c) You must license the entire work, as a whole, under this
    License to anyone who comes into possession of a copy.  This
    License will therefore apply, along with any applicable section 7
    additional terms, to the whole of the work, and all its parts,
    regardless of how they are packaged.  This License gives no
    permission to license the work in any other way, but it does not
    invalidate such permission if you have separately received it.

    d) If the work has interactive user interfaces, each must display
    Appropriate Legal Notices; however, if the Program has interactive
    interfaces that do not display Appropriate Legal Notices, your
    work need not make them do so.

  A compilation of a covered work with other separate and independent
works, which are not by their nature extensions of the covered work,
and which are not combined with it such as to form a larger program,
in or on a volume of a storage or distribution medium, is called an
"aggregate" if the compilation and its resulting copyright are not
used to limit the access or legal rights of the compilation's users
beyond what the individual works permit.  Inclusion of a covered work
in an aggregate does not cause this License to apply to the other
parts of the aggregate.

  6. Conveying Non-Source Forms.

  You may convey a covered work in object code form under the terms
of sections 4 and 5, provided that you also convey the
machine-readable Corresponding Source under the terms of this License,
in one of these ways:

    a) Convey the object code in, or embodied in, a physical product
    (including a physical distribution medium), accompanied by the
    Corresponding Source fixed on a durable physical medium
    customarily used for software interchange.

    b) Convey the object code in, or embodied in, a physical product
    (including a physical distribution medium), accompanied by a
    written offer, valid for at least three years and valid for as
    long as you offer spare parts or customer support for that product
    model, to give anyone who possesses the object code either (1) a
    copy of the Corresponding Source for all the software in the
    product that is covered by this License, on a durable physical
    medium customarily used for software interchange, for a price no
    more than your reasonable cost of physically performing this
    conveying of source, or (2) access to copy the
    Corresponding Source from a network server at no charge.

    c) Convey individual copies of the object code with a copy of the
    written offer to provide the Corresponding Source.  This
    alternative is allowed only occasionally and noncommercially, and
    only if you received the object code with such an offer, in accord
    with subsection 6b.

    d) Convey the object code by offering access from a designated
    place (gratis or for a charge), and offer equivalent access to the
    Corresponding Source in the same way through the same place at no
    further charge.  You need not require recipients to copy the
    Corresponding Source along with the object code.  If the place to
    copy the object code is a network server, the Corresponding Source
    may be on a different server (operated by you or a third party)
    that supports equivalent copying facilities, provided you maintain
    clear directions next to the object code saying where to find the
    Corresponding Source.  Regardless of what server hosts the
    Corresponding Source, you remain obligated to ensure that it is
    available for as long as needed to satisfy these requirements.

    e) Convey the object code using peer-to-peer transmission, provided
    you inform other peers where the object code and Corresponding
    Source of the work are being offered to the general public at no
    charge under subsection 6d.

  A separable portion of the object code, whose source code is excluded
from the Corresponding Source as a System Library, need not be
included in conveying the object code work.

  A "User Product" is either (1) a "consumer product", which means any
tangible personal property which is normally used for personal, family,
or household purposes, or (2) anything designed or sold for incorporation
into a dwelling.  In determining whether a product is a consumer product,
doubtful cases shall be resolved in favor of coverage.  For a particular
product received by a particular user, "normally used" refers to a
typical or common use of that class of product, regardless of the status
of the particular user or of the way in which the particular user
actually uses, or expects or is expected to use, the product.  A product
is a consumer product regardless of whether the product has substantial
commercial, industrial or non-consumer uses, unless such uses represent
the only significant mode of use of the product.

  "Installation Information" for a User Product means any methods,
procedures, authorization keys, or other information required to install
and execute modified versions of a covered work in that User Product from
a modified version of its Corresponding Source.  The information must
suffice to ensure that the continued functioning of the modified object
code is in no case prevented or interfered with solely because
modification has been made.

  If you convey an object code work under this section in, or with, or
specifically for use in, a User Product, and the conveying occurs as
part of a transaction in which the right of possession and use of the
User Product is transferred to the recipient in perpetuity or for a
fixed term (regardless of how the transaction is characterized), the
Corresponding Source conveyed under this section must be accompanied
by the Installation Information.  But this requirement does not apply
if neither you nor any third party retains the ability to install
modified object code on the User Product (for example, the work has
been installed in ROM).

  The requirement to provide Installation Information does not include a
requirement to continue to provide support service, warranty, or updates
for a work that has been modified or installed by the recipient, or for
the User Product in which it has been modified or installed.  Access to a
network may be denied when the modification itself materially and
adversely affects the operation of the network or violates the rules and
protocols for communication across the network.

  Corresponding Source conveyed, and Installation Information provided,
in accord with this section must be in a format that is publicly
documented (and with an implementation available to the public in
source code form), and must require no special password or key for
unpacking, reading or copying.

  7. Additional Terms.

  "Additional permissions" are terms that supplement the terms of this
License by making exceptions from one or more of its conditions.
Additional permissions that are applicable to the entire Program shall
be treated as though they were included in this License, to the extent
that they are valid under applicable law.  If additional permissions
apply only to part of the Program, that part may be used separately
under those permissions, but the entire Program remains governed by
this License without regard to the additional permissions.

  When you convey a copy of a covered work, you may at your option
remove any additional permissions from that copy, or from any part of
it.  (Additional permissions may be written to require their own
removal in certain cases when you modify the work.)  You may place
additional permissions on material, added by you to a covered work,
for which you have or can give appropriate copyright permission.

  Notwithstanding any other provision of this License, for material you
add to a covered work, you may (if authorized by the copyright holders of
that material) supplement the terms of this License with terms:

    a) Disclaiming warranty or limiting liability differently from the
    terms of sections 15 and 16 of this License; or

    b) Requiring preservation of specified reasonable legal notices or
    author attributions in that material or in the Appropriate Legal
    Notices displayed by works containing it; or

    c) Prohibiting misrepresentation of the origin of that material, or
    requiring that modified versions of such material be marked in
    reasonable ways as different from the original version; or

    d) Limiting the use for publicity purposes of names of licensors or
    authors of the material; or

    e) Declining to grant rights under trademark law for use of some
    trade names, trademarks, or service marks; or

    f) Requiring indemnification of licensors and authors of that
    material by anyone who conveys the material (or modified versions of
    it) with contractual assumptions of liability to the recipient, for
    any liability that these contractual assumptions directly impose on
    those licensors and authors.

  All other non-permissive additional terms are considered "further
restrictions" within the meaning of section 10.  If the Program as you
received it, or any part of it, contains a notice stating that it is
governed by this License along with a term that is a further
restriction, you may remove that term.  If a license document contains
a further restriction but permits relicensing or conveying under this
License, you may add to a covered work material governed by the terms
of that license document, provided that the further restriction does
not survive such relicensing or conveying.

  If you add terms to a covered work in accord with this section, you
must place, in the relevant source files, a statement of the
additional terms that apply to those files, or a notice indicating
where to find the applicable terms.

  Additional terms, permissive or non-permissive, may be stated in the
form of a separately written license, or stated as exceptions;
the above requirements apply either way.

  8. Termination.

  You may not propagate or modify a covered work except as expressly
provided under this License.  Any attempt otherwise to propagate or
modify it is void, and will automatically terminate your rights under
this License (including any patent licenses granted under the third
paragraph of section 11).

  However, if you cease all violation of this License, then your
license from a particular copyright holder is reinstated (a)
provisionally, unless and until the copyright holder explicitly and
finally terminates your license, and (b) permanently, if the copyright
holder fails to notify you of the violation by some reasonable means
prior to 60 days after the cessation.

  Moreover, your license from a particular copyright holder is
reinstated permanently if the copyright holder notifies you of the
violation by some reasonable means, this is the first time you have
received notice of violation of this License (for any work) from that
copyright holder, and you cure the violation prior to 30 days after
your receipt of the notice.

  Termination of your rights under this section does not terminate the
licenses of parties who have received copies or rights from you under
this License.  If your rights have been terminated and not permanently
reinstated, you do not qualify to receive new licenses for the same
material under section 10.

  9. Acceptance Not Required for Having Copies.

  You are not required to accept this License in order to receive or
run a copy of the Program.  Ancillary propagation of a covered work
occurring solely as a consequence of using peer-to-peer transmission
to receive a copy likewise does not require acceptance.  However,
nothing other than this License grants you permission to propagate or
modify any covered work.  These actions infringe copyright if you do
not accept this License.  Therefore, by modifying or propagating a
covered work, you indicate your acceptance of this License to do so.

  10. Automatic Licensing of Downstream Recipients.

  Each time you convey a covered work, the recipient automatically
receives a license from the original licensors, to run, modify and
propagate that work, subject to this License.  You are not responsible
for enforcing compliance by third parties with this License.

  An "entity transaction" is a transaction transferring control of an
organization, or substantially all assets of one, or subdividing an
organization, or merging organizations.  If propagation of a covered
work results from an entity transaction, each party to that
transaction who receives a copy of the work also receives whatever
licenses to the work the party's predecessor in interest had or could
give under the previous paragraph, plus a right to possession of the
Corresponding Source of the work from the predecessor in interest, if
the predecessor has it or can get it with reasonable efforts.

  You may not impose any further restrictions on the exercise of the
rights granted or affirmed under this License.  For example, you may
not impose a license fee, royalty, or other charge for exercise of
rights granted under this License, and you may not initiate litigation
(including a cross-claim or counterclaim in a lawsuit) alleging that
any patent claim is infringed by making, using, selling, offering for
sale, or importing the Program or any portion of it.

  11. Patents.

  A "contributor" is a copyright holder who authorizes use under this
License of the Program or a work on which the Program is based.  The
work thus licensed is called the contributor's "contributor version".

  A contributor's "essential patent claims" are all patent claims
owned or controlled by the contributor, whether already acquired or
hereafter acquired, that would be infringed by some manner, permitted
by this License, of making, using, or selling its contributor version,
but do not include claims that would be infringed only as a
consequence of further modification of the contributor version.  For
purposes of this definition, "control" includes the right to grant
patent sublicenses in a manner consistent with the requirements of
this License.

  Each contributor grants you a non-exclusive, worldwide, royalty-free
patent license under the contributor's essential patent claims, to
make, use, sell, offer for sale, import and otherwise run, modify and
propagate the contents of its contributor version.

  In the following three paragraphs, a "patent license" is any express
agreement or commitment, however denominated, not to enforce a patent
(such as an express permission to practice a patent or covenant not to
sue for patent infringement).  To "grant" such a patent license to a
party means to make such an agreement or commitment not to enforce a
patent against the party.

  If you convey a covered work, knowingly relying on a patent license,
and the Corresponding Source of the work is not available for anyone
to copy, free of charge and under the terms of this License, through a
publicly available network server or other readily accessible means,
then you must either (1) cause the Corresponding Source to be so
available, or (2) arrange to deprive yourself of the benefit of the
patent license for this particular work, or (3) arrange, in a manner
consistent with the requirements of this License, to extend the patent
license to downstream recipients.  "Knowingly relying" means you have
actual knowledge that, but for the patent license, your conveying the
covered work in a country, or your recipient's use of the covered work
in a country, would infringe one or more identifiable patents in that
country that you have reason to believe are valid.

  If, pursuant to or in connection with a single transaction or
arrangement, you convey, or propagate by procuring conveyance of, a
covered work, and grant a patent license to some of the parties
receiving the covered work authorizing them to use, propagate, modify
or convey a specific copy of the covered work, then the patent license
you grant is automatically extended to all recipients of the covered
work and works based on it.

  A patent license is "discriminatory" if it does not include within
the scope of its coverage, prohibits the exercise of, or is
conditioned on the non-exercise of one or more of the rights that are
specifically granted under this License.  You may not convey a covered
work if you are a party to an arrangement with a third party that is
in the business of distributing software, under which you make payment
to the third party based on the extent of your activity of conveying
the work, and under which the third party grants, to any of the
parties who would receive the covered work from you, a discriminatory
patent license (a) in connection with copies of the covered work
conveyed by you (or copies made from those copies), or (b) primarily
for and in connection with specific products or compilations that
contain the covered work, unless you entered into that arrangement,
or that patent license was granted, prior to 28 March 2007.

  Nothing in this License shall be construed as excluding or limiting
any implied license or other defenses to infringement that may
otherwise be available to you under applicable patent law.

  12. No Surrender of Others' Freedom.

  If conditions are imposed on you (whether by court order, agreement or
otherwise) that contradict the conditions of this License, they do not
excuse you from the conditions of this License.  If you cannot convey a
covered work so as to satisfy simultaneously your obligations under this
License and any other pertinent obligations, then as a consequence you may
not convey it at all.  For example, if you agree to terms that obligate you
to collect a royalty for further conveying from those to whom you convey
the Program, the only way you could satisfy both those terms and this
License would be to refrain entirely from conveying the Program.

  13. Use with the GNU Affero General Public License.

  Notwithstanding any other provision of this License, you have
permission to link or combine any covered work with a work licensed
under version 3 of the GNU Affero General Public License into a single
combined work, and to convey the resulting work.  The terms of this
License will continue to apply to the part which is the covered work,
but the special requirements of the GNU Affero General Public License,
section 13, concerning interaction through a network will apply to the
combination as such.

  14. Revised Versions of this License.

  The Free Software Foundation may publish revised and/or new versions of
the GNU General Public License from time to time.  Such new versions will
be similar in spirit to the present version, but may differ in detail to
address new problems or concerns.

  Each version is given a distinguishing version number.  If the
Program specifies that a certain numbered version of the GNU General
Public License "or any later version" applies to it, you have the
option of following the terms and conditions either of that numbered
version or of any later version published by the Free Software
Foundation.  If the Program does not specify a version number of the
GNU General Public License, you may choose any version ever published
by the Free Software Foundation.

  If the Program specifies that a proxy can decide which future
versions of the GNU General Public License can be used, that proxy's
public statement of acceptance of a version permanently authorizes you
to choose that version for the Program.

  Later license versions may give you additional or different
permissions.  However, no additional obligations are imposed on any
author or copyright holder as a result of your choosing to follow a
later version.

  15. Disclaimer of Warranty.

  THERE IS NO WARRANTY FOR THE PROGRAM, TO THE EXTENT PERMITTED BY
APPLICABLE LAW.  EXCEPT WHEN OTHERWISE STATED IN WRITING THE COPYRIGHT
HOLDERS AND/OR OTHER PARTIES PROVIDE THE PROGRAM "AS IS" WITHOUT WARRANTY
OF ANY KIND, EITHER EXPRESSED OR IMPLIED, INCLUDING, BUT NOT LIMITED TO,
THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR
PURPOSE.  THE ENTIRE RISK AS TO THE QUALITY AND PERFORMANCE OF THE PROGRAM
IS WITH YOU.  SHOULD THE PROGRAM PROVE DEFECTIVE, YOU ASSUME THE COST OF
ALL NECESSARY SERVICING, REPAIR OR CORRECTION.

  16. Limitation of Liability.

  IN NO EVENT UNLESS REQUIRED BY APPLICABLE LAW OR AGREED TO IN WRITING
WILL ANY COPYRIGHT HOLDER, OR ANY OTHER PARTY WHO MODIFIES AND/OR CONVEYS
THE PROGRAM AS PERMITTED ABOVE, BE LIABLE TO YOU FOR DAMAGES, INCLUDING ANY
GENERAL, SPECIAL, INCIDENTAL OR CONSEQUENTIAL DAMAGES ARISING OUT OF THE
USE OR INABILITY TO USE THE PROGRAM (INCLUDING BUT NOT LIMITED TO LOSS OF
DATA OR DATA BEING RENDERED INACCURATE OR LOSSES SUSTAINED BY YOU OR THIRD
PARTIES OR A FAILURE OF THE PROGRAM TO OPERATE WITH ANY OTHER PROGRAMS),
EVEN IF SUCH HOLDER OR OTHER PARTY HAS BEEN ADVISED OF THE POSSIBILITY OF
SUCH DAMAGES.

  17. Interpretation of Sections 15 and 16.

  If the disclaimer of warranty and limitation of liability provided
above cannot be given local legal effect according to their terms,
reviewing courts shall apply local law that most closely approximates
an absolute waiver of all civil liability in connection with the
Program, unless a warranty or assumption of liability accompanies a
copy of the Program in return for a fee.

                     END OF TERMS AND CONDITIONS

            How to Apply These Terms to Your New Programs

  If you develop a new program, and you want it to be of the greatest
possible use to the public, the best way to achieve this is to make it
free software which everyone can redistribute and change under these terms.

  To do so, attach the following notices to the program.  It is safest
to attach them to the start of each source file to most effectively
state the exclusion of warranty; and each file should have at least
the "copyright" line and a pointer to where the full notice is found.

    <one line to give the program's name and a brief idea of what it does.>
    Copyright (C) <year>  <name of author>

    This program is free software: you can redistribute it and/or modify
    it under the terms of the GNU General Public License as published by
    the Free Software Foundation, either version 3 of the License, or
    (at your option) any later version.

    This program is distributed in the hope that it will be useful,
    but WITHOUT ANY WARRANTY; without even the implied warranty of
    MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
    GNU General Public License for more details.

    You should have received a copy of the GNU General Public License
    along with this program.  If not, see <https://www.gnu.org/licenses/>.

Also add information on how to contact you by electronic and paper mail.

  If the program does terminal interaction, make it output a short
notice like this when it starts in an interactive mode:

    <program>  Copyright (C) <year>  <name of author>
    This program comes with ABSOLUTELY NO WARRANTY; for details type `show w'.
    This is free software, and you are welcome to redistribute it
    under certain conditions; type `show c' for details.

The hypothetical commands `show w' and `show c' should show the appropriate
parts of the General Public License.  Of course, your program's commands
might be different; for a GUI interface, you would use an "about box".

  You should also get your employer (if you work as a programmer) or school,
if any, to sign a "copyright disclaimer" for the program, if necessary.
For more information on this, and how to apply and follow the GNU GPL, see
<https://www.gnu.org/licenses/>.

  The GNU General Public License does not permit incorporating your program
into proprietary programs.  If your program is a subroutine library, you
may consider it more useful to permit linking proprietary applications with
the library.  If this is what you want to do, use the GNU Lesser General
Public License instead of this License.  But first, please read
<https://www.gnu.org/licenses/why-not-lgpl.html>.
```

### SQLCipher license (BSD-3-Clause style, Zetetic LLC)

Verbatim copy of `libsqlite3-sys` 0.38.2 `sqlcipher/LICENSE`. Applies to SQLCipher 4.14.0 community on SQLite 3.51.3, compiled into the `111` binary.

```text
Copyright (c) 2008-2020 Zetetic LLC
All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:
    * Redistributions of source code must retain the above copyright
      notice, this list of conditions and the following disclaimer.
    * Redistributions in binary form must reproduce the above copyright
      notice, this list of conditions and the following disclaimer in the
      documentation and/or other materials provided with the distribution.
    * Neither the name of the ZETETIC LLC nor the
      names of its contributors may be used to endorse or promote products
      derived from this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY ZETETIC LLC ''AS IS'' AND ANY
EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED
WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL ZETETIC LLC BE LIABLE FOR ANY
DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES
(INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES;
LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND
ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

### Silkscreen copyright line (OFL-1.1)

```text
Copyright 2001 The Silkscreen Project Authors (https://github.com/googlefonts/silkscreen)
```
