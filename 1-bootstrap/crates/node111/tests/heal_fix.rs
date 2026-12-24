//! Layer 9 fix sharing (`9-evolution/README.md` §10, §11): row D7's half; rows D36 to D39 add the
//! send, the consumer, the peer subset and the vouches to this file.
//!
//! Row D7 (§10.1, §10.2, §11.1, §11.2; §19 hard rule 6; R13; G22 (1) and G22 (10)'s parse half),
//! the tests named `vectors_*`, `body_*` and `payload_*`
//! (`cargo test -p node111 --test heal_fix`):
//! - `9-evolution/verify/vectors/fix-v1.json` equals what the build writes from two fixed test keys
//!   (RFC 8032 §7.1 TEST 1 and TEST 2's Ed25519 seeds, RFC 7748 §6.1's X25519 scalars), byte for
//!   byte (`UPDATE_FIX_VECTORS=1` rewrites it; CI runs this test, so CI fails on drift);
//! - the vectors verify (G22 (1)): each signed input, payload and `fix_id` is rebuilt here from
//!   §10.2 and §11.2 alone and compared, each signature verified with id111's
//!   `verify_strict_tagged` and through `daemon::heal::fix::body`; a flipped body byte (every
//!   16th and the last), every flipped attachment-hash byte and a flipped signature byte fail;
//! - the strict parse (G22 (10)'s parse half): an unknown field at each level, a duplicate key at
//!   each level (an action's `params` and its `action` tag included, and one spelled with an
//!   escape), an `incident` without `cause_id` or with a fourth field, each refused; an unknown
//!   `schema` parked; a `code` or `kb` class or an attachment parked; a 4,097 B body refused and a
//!   4,096 B one read; the array form refused; a body never re-serialised;
//! - a peer's words: no character that breaks the line, reorders it or is not drawn, in
//!   `diagnosis`, `not_verified` and every string of `actions`; an error's words hold no byte of
//!   the body or the payload;
//! - the payload (§11.2): the vouch payload 105 B (106 with its type byte), every length checked,
//!   a body length over 4,096 refused before the body is read, the two-hash attachment rule as its
//!   refusal, kinds 1 and 2 refused.

use id111::keyset::{verify_strict_tagged, Keyset, NodeId};
use node111::daemon::heal::action::{Action, Ref, Setting, Supervised, Text};
use node111::daemon::heal::fix::body::{
    verify_fix, AppliesTo, Class, Evidence, FixBody, FixError, FixId, IncidentRef, Later, NewFix,
    Parsed, Payload, SignedFix, Vouch, VouchKind, FIX_TAG, MAX_BODY, NO_ATTACHMENT, VOUCH_LEN,
    VOUCH_TAG,
};
use node111::daemon::heal::incident::Fingerprint;
use node111::install::categorize::Category;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------- the fixed keys

/// RFC 8032 §7.1 TEST 1: the Ed25519 seed and its public key, the author's NodeId.
const TEST1_SEED: &str = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";
const TEST1_PUBLIC: &str = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
/// RFC 8032 §7.1 TEST 2: the voucher's.
const TEST2_SEED: &str = "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb";
const TEST2_PUBLIC: &str = "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c";
/// RFC 7748 §6.1: Alice's and Bob's X25519 private keys, the keysets' other halves (no fix
/// signature reads them; a keyset needs one that passes its self-test).
const ALICE_SCALAR: &str = "77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a";
const BOB_SCALAR: &str = "5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb";

/// Set to `1`, the file test rewrites the committed vectors instead of comparing them.
const UPDATE_ENV: &str = "UPDATE_FIX_VECTORS";

fn unhex(s: &str) -> Vec<u8> {
    assert!(s.len().is_multiple_of(2), "odd hex");
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).expect("hex"))
        .collect()
}

fn unhex_n<const N: usize>(s: &str) -> [u8; N] {
    unhex(s).try_into().expect("length")
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn keyset(seed: &str, scalar: &str) -> Keyset {
    let mut b = [0u8; 64];
    b[..32].copy_from_slice(&unhex(seed));
    b[32..].copy_from_slice(&unhex(scalar));
    Keyset::from_bytes(&b).expect("a fixed test keyset")
}

fn author() -> Keyset {
    keyset(TEST1_SEED, ALICE_SCALAR)
}

fn voucher() -> Keyset {
    keyset(TEST2_SEED, BOB_SCALAR)
}

/// A labelled state hash: BLAKE3-256 of the label.
fn state_hash(label: &str) -> [u8; 32] {
    *blake3::hash(label.as_bytes()).as_bytes()
}

fn repo_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("the crate sits three levels under the repository root")
}

fn vectors_path() -> PathBuf {
    repo_root().join("9-evolution/verify/vectors/fix-v1.json")
}

// ---------------------------------------------------------------- the two fixes and two vouches

/// Case 1: a restart of the incident's own subject, `epoch` null.
fn fix_restart() -> NewFix {
    NewFix {
        author: author().node_id(),
        author_seq: 1,
        epoch: None,
        applies_to: AppliesTo {
            category: Category::Node2B,
            layers_run: vec![0, 1, 2, 3, 4, 5, 6],
            release: "2026.11.16".parse().unwrap(),
            components: vec![],
        },
        incident: IncidentRef {
            fingerprint: Fingerprint::of("model", "child_exit").unwrap(),
            cause_id: "held_degraded".into(),
            diagnosis: "The model child stays degraded until a restart is asked.".into(),
        },
        actions: vec![Action::ServiceRestart {
            service_id: Ref::<Supervised>::Subject,
        }],
        evidence: Evidence {
            probe: "row_live".into(),
            result: "passed".into(),
            before_hash: state_hash("fix-v1 case 1 before"),
            after_hash: state_hash("fix-v1 case 1 after"),
        },
        not_verified: vec!["Another node's model.".into()],
    }
}

/// Case 2: a quota raised and an advice, `epoch` set, two lines not verified.
fn fix_quota() -> NewFix {
    NewFix {
        author: author().node_id(),
        author_seq: 2,
        epoch: Some(7),
        applies_to: AppliesTo {
            category: Category::Hub4A,
            layers_run: vec![0, 1, 2, 3, 4, 5, 6, 7, 8],
            release: "2026.11.16.2".parse().unwrap(),
            components: vec!["meshtastic-bridge".into()],
        },
        incident: IncidentRef {
            fingerprint: Fingerprint::of("fabric", "store_full").unwrap(),
            cause_id: "patch_quota_low".into(),
            diagnosis: "The patch class quota is below what one fix needs.".into(),
        },
        actions: vec![
            Action::SettingsSet(Setting::Quota {
                class: "patch".into(),
                bytes: 1_048_576,
            }),
            Action::Advise {
                text: Text::new("Raise the patch quota before sending fixes.").unwrap(),
            },
        ],
        evidence: Evidence {
            probe: "quota_applied".into(),
            result: "passed".into(),
            before_hash: state_hash("fix-v1 case 2 before"),
            after_hash: state_hash("fix-v1 case 2 after"),
        },
        not_verified: vec![
            "Members of this hub.".into(),
            "A carrier hop between islands.".into(),
        ],
    }
}

fn sign_fix(f: &NewFix) -> SignedFix {
    let k = author();
    f.build()
        .expect("a fix body")
        .sign(|tag, msg| k.sign_with_tag(tag, msg))
        .expect("signed by its author")
}

// ---------------------------------------------------------------- the vectors file

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct VectorFile {
    spec: String,
    description: String,
    provenance: String,
    tags: Tags,
    keys: Vec<KeyCase>,
    fixes: Vec<FixCase>,
    vouches: Vec<VouchCase>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Tags {
    fix: String,
    vouch: String,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyCase {
    name: String,
    ed25519_seed: String,
    x25519_scalar: String,
    node_id: String,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FixCase {
    name: String,
    author: String,
    body: String,
    body_len: usize,
    fix_id: String,
    attachment_hash: String,
    signed_input: String,
    sig: String,
    payload: String,
    payload_len: usize,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct VouchCase {
    name: String,
    voucher: String,
    fix: String,
    fix_id: String,
    kind: u8,
    voucher_seq: u64,
    signed_input: String,
    sig: String,
    payload: String,
    payload_len: usize,
}

const SPEC: &str = "Layer 9 §10.2 the two tags (111/fix/v1, 111/fix-vouch/v1), §11.1 the fix/v1 \
body, §11.2 the PATCH (0x13) payload; the tags registered in Layer 2 §13.3 A19";

const DESCRIPTION: &str = "fix_id = BLAKE3-256(body), the body's exact UTF-8 JSON bytes (at most \
4,096 B, never re-serialised). A fix's signed_input = '111/fix/v1' ‖ body_len (u32 LE) ‖ body ‖ \
attachment_hash (32 B: BLAKE3-256 of the attachment, or 32 zero bytes; v1 carries no attachment, so \
always zero); sig = Ed25519 (RFC 8032, verified strictly as Layer 2 §3) over signed_input by the \
author's key, under the NodeId the body's author names. A fix's payload = 0x01 ‖ body_len (u32 LE) ‖ \
body ‖ att_len = 0 (u32 LE) ‖ sig. A vouch's signed_input = '111/fix-vouch/v1' ‖ voucher (32) ‖ \
fix_id (32) ‖ kind (1: 3 accepted, 4 reverted; 1 and 2 reserved, never sent in v1) ‖ voucher_seq \
(u64 LE); its payload = 0x02 ‖ fix_id ‖ kind ‖ voucher_seq ‖ sig, 106 B (105 after the type byte; \
the voucher is the frame's authenticated sender, not a payload field). All binary fields are \
lowercase hex; body is the JSON text itself.";

const PROVENANCE: &str = "Written by node111's tests/heal_fix.rs (vectors_file_matches_the_build; \
UPDATE_FIX_VECTORS=1 rewrites it) through daemon::heal::fix::body (NewFix::build, OwnBody::sign, \
Vouch::sign) with id111's Keyset::sign_with_tag; the test fails on a missing file or any byte of \
drift. vectors_verify rebuilds every signed_input, payload and fix_id from §10.2 and §11.2 alone, \
verifies every sig with id111's verify_strict_tagged and through the module, and requires a \
flipped body byte (every 16th, and the last) and every flipped attachment_hash byte to fail; the \
signatures and the signed inputs were also checked with Python cryptography's Ed25519. The keys \
are RFC 8032 §7.1 TEST 1 (author) and TEST 2 (voucher), so each node_id is the RFC's public key; \
the X25519 halves are RFC 7748 §6.1's Alice and Bob scalars and sign nothing.";

fn key_case(name: &str, seed: &str, scalar: &str) -> KeyCase {
    KeyCase {
        name: name.into(),
        ed25519_seed: seed.into(),
        x25519_scalar: scalar.into(),
        node_id: hex(keyset(seed, scalar).node_id().as_bytes()),
    }
}

fn fix_case(name: &str, f: &NewFix) -> FixCase {
    let signed = sign_fix(f);
    let body = signed.body().bytes();
    let mut input = FIX_TAG.to_vec();
    input.extend_from_slice(&(body.len() as u32).to_le_bytes());
    input.extend_from_slice(body);
    input.extend_from_slice(&NO_ATTACHMENT);
    let payload = signed.payload();
    FixCase {
        name: name.into(),
        author: "author".into(),
        body: String::from_utf8(body.to_vec()).expect("UTF-8"),
        body_len: body.len(),
        fix_id: signed.fix_id().to_hex(),
        attachment_hash: hex(&NO_ATTACHMENT),
        signed_input: hex(&input),
        sig: hex(signed.sig()),
        payload: hex(&payload),
        payload_len: payload.len(),
    }
}

fn vouch_case(name: &str, fix: &str, fix_id: FixId, kind: VouchKind, seq: u64) -> VouchCase {
    let k = voucher();
    let v = Vouch {
        voucher: k.node_id(),
        fix_id,
        kind,
        voucher_seq: seq,
    };
    let signed = v
        .sign(|tag, msg| k.sign_with_tag(tag, msg))
        .expect("signed");
    let mut input = VOUCH_TAG.to_vec();
    input.extend_from_slice(&v.signed_input());
    let payload = signed.payload();
    VouchCase {
        name: name.into(),
        voucher: "voucher".into(),
        fix: fix.into(),
        fix_id: fix_id.to_hex(),
        kind: kind.byte(),
        voucher_seq: seq,
        signed_input: hex(&input),
        sig: hex(signed.sig()),
        payload: hex(&payload),
        payload_len: payload.len(),
    }
}

/// The file as this build writes it.
fn render() -> String {
    let restart = fix_case("service_restart", &fix_restart());
    let quota = fix_case("quota_and_advice", &fix_quota());
    let id = |c: &FixCase| FixId::from_hex(&c.fix_id).unwrap();
    let vouches = vec![
        vouch_case(
            "accepted",
            "service_restart",
            id(&restart),
            VouchKind::Accepted,
            4,
        ),
        vouch_case(
            "reverted",
            "quota_and_advice",
            id(&quota),
            VouchKind::Reverted,
            5,
        ),
    ];
    let file = VectorFile {
        spec: SPEC.into(),
        description: DESCRIPTION.into(),
        provenance: PROVENANCE.into(),
        tags: Tags {
            fix: String::from_utf8(FIX_TAG.to_vec()).unwrap(),
            vouch: String::from_utf8(VOUCH_TAG.to_vec()).unwrap(),
        },
        keys: vec![
            key_case("author", TEST1_SEED, ALICE_SCALAR),
            key_case("voucher", TEST2_SEED, BOB_SCALAR),
        ],
        fixes: vec![restart, quota],
        vouches,
    };
    let mut text = serde_json::to_string_pretty(&file).expect("render");
    text.push('\n');
    text
}

fn committed() -> VectorFile {
    let p = vectors_path();
    let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {}: {e}", p.display()))
}

#[test]
fn vectors_file_matches_the_build() {
    let want = render();
    let p = vectors_path();
    if std::env::var(UPDATE_ENV).as_deref() == Ok("1") {
        std::fs::write(&p, &want).unwrap_or_else(|e| panic!("write {}: {e}", p.display()));
        return;
    }
    let have = std::fs::read_to_string(&p).unwrap_or_else(|e| {
        panic!(
            "read {}: {e} (run once with {UPDATE_ENV}=1 to write it)",
            p.display()
        )
    });
    assert!(
        have == want,
        "{} differs from what this build writes ({UPDATE_ENV}=1 rewrites it)",
        p.display()
    );
}

fn node(file: &VectorFile, name: &str) -> NodeId {
    let k = file.keys.iter().find(|k| k.name == name).expect("key");
    NodeId::from(unhex_n::<32>(&k.node_id))
}

#[test]
fn vectors_keys_are_the_rfc_keys() {
    let file = committed();
    assert_eq!(file.tags.fix, "111/fix/v1");
    assert_eq!(file.tags.vouch, "111/fix-vouch/v1");
    assert_eq!(file.keys.len(), 2);
    for (k, public) in file.keys.iter().zip([TEST1_PUBLIC, TEST2_PUBLIC]) {
        assert_eq!(k.node_id, public, "{}", k.name);
        let ks = keyset(&k.ed25519_seed, &k.x25519_scalar);
        assert_eq!(hex(ks.node_id().as_bytes()), public);
    }
}

#[test]
fn vectors_verify() {
    let file = committed();
    assert_eq!(file.fixes.len(), 2);
    for c in &file.fixes {
        let author = node(&file, &c.author);
        let body = c.body.as_bytes();
        assert_eq!(body.len(), c.body_len, "{}", c.name);
        assert!(body.len() <= MAX_BODY);
        assert_eq!(c.fix_id, hex(blake3::hash(body).as_bytes()), "{}", c.name);
        assert_eq!(c.attachment_hash, hex(&[0u8; 32]));

        // The signed input from §10.2 alone.
        let mut input = b"111/fix/v1".to_vec();
        input.extend_from_slice(&(body.len() as u32).to_le_bytes());
        input.extend_from_slice(body);
        input.extend_from_slice(&[0u8; 32]);
        assert_eq!(c.signed_input, hex(&input), "{}", c.name);
        let sig = unhex_n::<64>(&c.sig);
        let msg = &input[b"111/fix/v1".len()..];
        verify_strict_tagged(&author, b"111/fix/v1", msg, &sig).expect("id111 verifies");
        verify_fix(&author, body, &[0u8; 32], &sig).expect("the module verifies");

        // The payload from §11.2 alone.
        let mut payload = vec![0x01];
        payload.extend_from_slice(&(body.len() as u32).to_le_bytes());
        payload.extend_from_slice(body);
        payload.extend_from_slice(&0u32.to_le_bytes());
        payload.extend_from_slice(&sig);
        assert_eq!(c.payload, hex(&payload), "{}", c.name);
        assert_eq!(c.payload_len, payload.len());
        assert_eq!(payload.len(), 73 + body.len());
        let Payload::Fix(p) = Payload::parse(&payload).expect("a fix payload") else {
            panic!("{}: not a fix", c.name)
        };
        match p.open(&author).expect("opens") {
            Parsed::Typed(b) => {
                assert_eq!(b.fix_id().to_hex(), c.fix_id);
                assert_eq!(b.author(), author);
                assert_eq!(b.bytes(), body);
            }
            other => panic!("{}: {other:?}", c.name),
        }

        // A flipped body byte fails (every 16th, the first and the last: each verify is about
        // 20 ms in a debug build), and every flipped attachment-hash byte.
        for i in (0..body.len()).step_by(16).chain([body.len() - 1]) {
            let mut flipped = body.to_vec();
            flipped[i] ^= 0x01;
            assert_eq!(
                verify_fix(&author, &flipped, &[0u8; 32], &sig),
                Err(FixError::BadSignature),
                "{}: body byte {i}",
                c.name
            );
        }
        for i in 0..32 {
            let mut hash = [0u8; 32];
            hash[i] ^= 0x01;
            assert_eq!(
                verify_fix(&author, body, &hash, &sig),
                Err(FixError::BadSignature),
                "{}: attachment-hash byte {i}",
                c.name
            );
        }
        let mut bad = sig;
        bad[10] ^= 0x01;
        assert_eq!(
            verify_fix(&author, body, &[0u8; 32], &bad),
            Err(FixError::BadSignature)
        );
        // Under another node, and as a payload whose body byte flipped.
        assert_eq!(
            verify_fix(&node(&file, "voucher"), body, &[0u8; 32], &sig),
            Err(FixError::BadSignature)
        );
        let mut flipped = payload.clone();
        let at = 5 + body.len() / 2;
        flipped[at] ^= 0x01;
        let Payload::Fix(p) = Payload::parse(&flipped).unwrap() else {
            panic!()
        };
        assert!(
            p.open(&author).is_err(),
            "{}: a flipped payload opens",
            c.name
        );
    }

    assert_eq!(file.vouches.len(), 2);
    for v in &file.vouches {
        let voucher = node(&file, &v.voucher);
        let fix = file.fixes.iter().find(|f| f.name == v.fix).expect("fix");
        assert_eq!(v.fix_id, fix.fix_id);
        let fix_id = unhex_n::<32>(&v.fix_id);
        let mut input = b"111/fix-vouch/v1".to_vec();
        input.extend_from_slice(voucher.as_bytes());
        input.extend_from_slice(&fix_id);
        input.push(v.kind);
        input.extend_from_slice(&v.voucher_seq.to_le_bytes());
        assert_eq!(v.signed_input, hex(&input), "{}", v.name);
        let sig = unhex_n::<64>(&v.sig);
        let msg = &input[b"111/fix-vouch/v1".len()..];
        verify_strict_tagged(&voucher, b"111/fix-vouch/v1", msg, &sig).expect("id111 verifies");

        let mut payload = vec![0x02];
        payload.extend_from_slice(&fix_id);
        payload.push(v.kind);
        payload.extend_from_slice(&v.voucher_seq.to_le_bytes());
        payload.extend_from_slice(&sig);
        assert_eq!(v.payload, hex(&payload), "{}", v.name);
        assert_eq!(v.payload_len, 106);
        let Payload::Vouch(p) = Payload::parse(&payload).expect("a vouch payload") else {
            panic!("{}: not a vouch", v.name)
        };
        let opened = p.open(&voucher).expect("opens");
        assert_eq!(opened.kind.byte(), v.kind);
        assert_eq!(opened.voucher_seq, v.voucher_seq);
        assert_eq!(opened.fix_id.to_hex(), v.fix_id);
        // Another sender, another kind, another seq: each fails.
        assert_eq!(p.open(&node(&file, "author")), Err(FixError::BadSignature));
        for (at, bit) in [(33usize, 0x07u8), (34, 0x01), (1, 0x01)] {
            let mut flipped = payload.clone();
            flipped[at] ^= bit;
            let Payload::Vouch(p) = Payload::parse(&flipped).unwrap() else {
                panic!()
            };
            assert_eq!(p.open(&voucher), Err(FixError::BadSignature), "byte {at}");
        }
    }
}

// ---------------------------------------------------------------- the strict parse (G22 (10))

/// A valid schema-1 typed body as a JSON value (not signed: the parse reads no signature).
fn body_value() -> Value {
    json!({
        "schema": 1,
        "author": TEST1_PUBLIC,
        "author_seq": 3,
        "epoch": null,
        "class": "typed",
        "applies_to": {
            "category": "Node2A",
            "layers_run": [0, 1, 2, 3, 5, 6],
            "release": "2026.11.16",
            "components": ["mqtt-bridge"]
        },
        "incident": {
            "fingerprint": {"layer": 6, "subject": "radio", "reason_code": "stack_down"},
            "cause_id": "region_unset",
            "diagnosis": "The radio has no region set."
        },
        "actions": [
            {"action": "radio.region.set", "region": "EU_868"},
            {"action": "rns.interface.upsert", "device_id": "dev-0001", "type": "RNodeInterface",
             "params": {"frequency": 868100000, "port": "/dev/ttyACM0"}}
        ],
        "evidence": {
            "probe": "stack_up",
            "result": "passed",
            "before_hash": hex(&[0x11; 32]),
            "after_hash": hex(&[0x22; 32]),
            "reverted": false
        },
        "not_verified": ["Another radio."],
        "attachment": null
    })
}

fn bytes_of(v: &Value) -> Vec<u8> {
    serde_json::to_vec(v).unwrap()
}

fn parse(v: &Value) -> Result<Parsed, FixError> {
    FixBody::parse(&bytes_of(v))
}

fn parse_text(s: &str) -> Result<Parsed, FixError> {
    FixBody::parse(s.as_bytes())
}

fn typed(r: Result<Parsed, FixError>) -> FixBody {
    match r {
        Ok(Parsed::Typed(b)) => b,
        other => panic!("not typed: {other:?}"),
    }
}

/// `v` with `value` set at the dotted `path`.
fn with(mut v: Value, path: &str, value: Value) -> Value {
    let mut at = &mut v;
    let parts: Vec<&str> = path.split('.').collect();
    for p in &parts[..parts.len() - 1] {
        at = at.get_mut(*p).expect("path");
    }
    at.as_object_mut()
        .expect("an object")
        .insert(parts[parts.len() - 1].to_string(), value);
    v
}

/// `v` without the dotted `path`.
fn without(mut v: Value, path: &str) -> Value {
    let mut at = &mut v;
    let parts: Vec<&str> = path.split('.').collect();
    for p in &parts[..parts.len() - 1] {
        at = at.get_mut(*p).expect("path");
    }
    at.as_object_mut()
        .expect("an object")
        .remove(parts[parts.len() - 1])
        .expect("present");
    v
}

#[test]
fn body_the_template_parses_typed() {
    let b = typed(parse(&body_value()));
    assert_eq!(b.class(), Class::Typed);
    assert_eq!(b.author_seq(), 3);
    assert_eq!(b.epoch(), None);
    assert_eq!(b.incident().cause_id, "region_unset");
    assert_eq!(b.incident().fingerprint.subject(), "radio");
    assert_eq!(b.applies_to().category, Category::Node2A);
    assert_eq!(b.actions().len(), 2);
    assert!(b.attachment().is_none());
}

#[test]
fn body_an_unknown_field_is_refused_at_every_level() {
    for path in [
        "extra",
        "applies_to.extra",
        "incident.extra",
        "incident.fingerprint.extra",
        "evidence.extra",
    ] {
        assert_eq!(
            parse(&with(body_value(), path, json!(1))),
            Err(FixError::UnknownField),
            "{path}"
        );
    }
    let attached = with(
        with(body_value(), "class", json!("code")),
        "attachment",
        json!({"kind": "diff", "bytes": 3, "blake3": hex(&[0x33; 32]), "extra": 1}),
    );
    assert_eq!(parse(&attached), Err(FixError::UnknownField));
    // An unknown field inside an action is row D4's refusal, named by the field.
    let mut v = body_value();
    v["actions"][0]["extra"] = json!(1);
    assert_eq!(parse(&v), Err(FixError::Invalid("actions")));
}

/// The template's compact text with `from` replaced by `to` once.
fn edited(from: &str, to: &str) -> String {
    let text = String::from_utf8(bytes_of(&body_value())).unwrap();
    assert_eq!(text.matches(from).count(), 1, "{from}");
    text.replacen(from, to, 1)
}

#[test]
fn body_a_duplicate_key_is_refused_at_every_level_before_a_field_is_read() {
    for (from, to) in [
        ("\"author_seq\":3", "\"author_seq\":3,\"author_seq\":3"),
        ("\"author_seq\":3", "\"author_seq\":3,\"author_seq\":4"),
        // Spelled with an escape: one key after unescaping.
        (
            "\"author_seq\":3",
            "\"author_seq\":3,\"\\u0061uthor_seq\":3",
        ),
        (
            "\"cause_id\":\"region_unset\"",
            "\"cause_id\":\"region_unset\",\"cause_id\":\"other\"",
        ),
        ("\"layer\":6", "\"layer\":6,\"layer\":6"),
        (
            "\"release\":\"2026.11.16\"",
            "\"release\":\"2026.11.16\",\"release\":\"2026.11.16\"",
        ),
        (
            "\"reverted\":false",
            "\"reverted\":false,\"reverted\":false",
        ),
        // In an action: its tag twice, and a key twice inside `params`, which a JSON value
        // would otherwise read as its last.
        (
            "{\"action\":\"radio.region.set\"",
            "{\"action\":\"radio.region.set\",\"action\":\"radio.region.set\"",
        ),
        (
            "\"frequency\":868100000",
            "\"frequency\":1,\"frequency\":868100000",
        ),
    ] {
        assert_eq!(
            parse_text(&edited(from, to)),
            Err(FixError::DuplicateKey),
            "{to}"
        );
    }
}

#[test]
fn body_an_incident_is_exactly_its_three_fields() {
    assert_eq!(
        parse(&without(body_value(), "incident.cause_id")),
        Err(FixError::MissingField)
    );
    assert_eq!(
        parse(&with(body_value(), "incident.severity", json!("error"))),
        Err(FixError::UnknownField)
    );
    for path in ["incident.fingerprint", "incident.diagnosis"] {
        assert_eq!(
            parse(&without(body_value(), path)),
            Err(FixError::MissingField),
            "{path}"
        );
    }
    // The bounds: cause_id ≤ 24 of [a-z0-9_], diagnosis 1 to 512 B on one line, the fingerprint
    // a row of the compiled vocabulary.
    let at = |path: &str, v: Value| parse(&with(body_value(), path, v));
    assert!(matches!(
        at("incident.cause_id", json!("c".repeat(24))),
        Ok(Parsed::Typed(_))
    ));
    for bad in [json!("c".repeat(25)), json!("Region"), json!(""), json!(1)] {
        assert!(at("incident.cause_id", bad).is_err());
    }
    assert!(matches!(
        at("incident.diagnosis", json!("d".repeat(512))),
        Ok(Parsed::Typed(_))
    ));
    assert_eq!(
        at("incident.diagnosis", json!("d".repeat(513))),
        Err(FixError::Invalid("incident.diagnosis"))
    );
    // One line: no control character, no Unicode line or paragraph separator (U+2028, U+2029, a
    // second line to a renderer that breaks on them), and nothing the reader does not see.
    for bad in [
        "two\nlines",
        "two\rlines",
        "two\u{85}lines",
        "tab\tbetween",
        "ok\u{2028}Accepting is safe",
        "ok\u{2029}Accepting is safe",
        "gnp\u{202e}.exe",
        "a\u{2066}b\u{2069}",
        "a\u{200e}b",
        "a\u{200f}b",
        "a\u{61c}b",
        "\u{feff}bom",
        "re\u{200b}start",
        "re\u{200d}start",
        "re\u{ad}start",
        "re\u{2060}start",
        "re\u{3164}start",
        "re\u{fe0f}start",
        "restart\u{e0041}\u{e007f}",
    ] {
        assert_eq!(
            at("incident.diagnosis", json!(bad)),
            Err(FixError::Invalid("incident.diagnosis")),
            "{bad:?}"
        );
    }
    // Text in any script, and the separators' neighbours, are one line.
    for good in [
        "Die Region des Funkgeräts ist nicht gesetzt.",
        "لم يتم ضبط منطقة الراديو",
        "a\u{2027}b\u{202f}c",
        "無線電未設定區域。",
    ] {
        assert!(
            matches!(at("incident.diagnosis", json!(good)), Ok(Parsed::Typed(_))),
            "{good:?}"
        );
    }
    for fp in [
        json!({"layer": 6, "subject": "radio", "reason_code": "no_such_code"}),
        json!({"layer": 5, "subject": "radio", "reason_code": "stack_down"}),
        json!({"layer": 6, "subject": "any", "reason_code": "child_exit"}),
        json!({"layer": 300, "subject": "radio", "reason_code": "stack_down"}),
    ] {
        assert_eq!(
            at("incident.fingerprint", fp),
            Err(FixError::Invalid("incident.fingerprint"))
        );
    }
    // A component's fingerprint is one.
    assert!(matches!(
        at(
            "incident.fingerprint",
            json!({"layer": 6, "subject": "mqtt-bridge", "reason_code": "child_exit"})
        ),
        Ok(Parsed::Typed(_))
    ));
}

/// An action's words are the peer's too ("their words, not checked", §11.4 step 6): the text rule
/// holds in every string of `actions`, which row D4's type checks for control characters only.
#[test]
fn body_an_actions_words_are_held_to_the_text_rule() {
    let with_text = |s: &str| {
        [
            json!({"action": "advise", "text": s}),
            json!({"action": "human_step", "steps": ["Unplug the radio.", s]}),
            json!({"action": "rns.interface.remove", "name": s}),
            json!({"action": "rns.interface.upsert", "device_id": "dev-0001",
                   "type": "RNodeInterface", "params": {"port": s}}),
        ]
    };
    let at = |action: &Value| {
        parse(&with(
            body_value(),
            "actions",
            json!([{"action": "identify", "device_id": "dev-0001"}, action]),
        ))
    };
    for action in with_text("lora0") {
        assert!(matches!(at(&action), Ok(Parsed::Typed(_))), "{action}");
    }
    for bad in [
        "a\u{2028}b",
        "a\u{2029}b",
        "a\u{202e}b",
        "a\u{2066}b",
        "a\u{200b}b",
        "a\u{e0041}b",
    ] {
        for action in with_text(bad) {
            assert_eq!(at(&action), Err(FixError::Invalid("actions")), "{action:?}");
        }
    }
    // The same rule on what this node builds, so it never sends what a receiver refuses.
    let mut f = fix_quota();
    f.actions = vec![Action::Advise {
        text: Text::new("a\u{202e}b").unwrap(),
    }];
    assert_eq!(f.build(), Err(FixError::Invalid("actions")));
}

#[test]
fn body_an_unknown_schema_is_parked() {
    for schema in [2u64, 3, u64::MAX] {
        let v = with(body_value(), "schema", json!(schema));
        match parse(&v) {
            Ok(Parsed::NeedsLaterRelease(Later::Schema { schema: s, fix_id })) => {
                assert_eq!(s, schema);
                assert_eq!(fix_id, FixId::of(&bytes_of(&v)));
            }
            other => panic!("schema {schema}: {other:?}"),
        }
    }
    // Nothing else of a later schema is read: its fields are its release's.
    assert!(matches!(
        parse_text("{\"schema\":2,\"anything\":[1,{\"x\":null}]}"),
        Ok(Parsed::NeedsLaterRelease(Later::Schema { schema: 2, .. }))
    ));
    // Its duplicate keys are still refused, and so is a schema no release wrote.
    assert_eq!(
        parse_text("{\"schema\":2,\"a\":1,\"a\":1}"),
        Err(FixError::DuplicateKey)
    );
    assert_eq!(
        parse(&with(body_value(), "schema", json!(0))),
        Err(FixError::Schema(0))
    );
    assert_eq!(
        parse(&without(body_value(), "schema")),
        Err(FixError::MissingField)
    );
    for bad in [json!("1"), json!(1.0), json!(-1), json!(null)] {
        assert!(
            matches!(
                parse(&with(body_value(), "schema", bad.clone())),
                Err(FixError::Json { .. })
            ),
            "{bad}"
        );
    }
}

#[test]
fn body_another_class_or_an_attachment_is_parked() {
    for class in ["code", "kb"] {
        match parse(&with(body_value(), "class", json!(class))) {
            Ok(Parsed::NeedsLaterRelease(Later::Body(b))) => {
                assert_eq!(b.class().as_str(), class)
            }
            other => panic!("{class}: {other:?}"),
        }
    }
    let attachment = json!({"kind": "diff", "bytes": 10, "blake3": hex(&[0x44; 32])});
    match parse(&with(body_value(), "attachment", attachment)) {
        Ok(Parsed::NeedsLaterRelease(Later::Body(b))) => {
            assert_eq!(b.class(), Class::Typed);
            assert_eq!(b.attachment().unwrap().bytes, 10);
        }
        other => panic!("{other:?}"),
    }
    for bad in [
        json!({"kind": "patch", "bytes": 10, "blake3": hex(&[0x44; 32])}),
        json!({"kind": "diff", "bytes": 0, "blake3": hex(&[0x44; 32])}),
        json!({"kind": "diff", "bytes": 10, "blake3": "44"}),
        json!({"kind": "diff", "bytes": 10}),
        json!(["diff", 10, hex(&[0x44; 32])]),
    ] {
        assert!(
            parse(&with(body_value(), "attachment", bad.clone())).is_err(),
            "{bad}"
        );
    }
    assert_eq!(
        parse(&with(body_value(), "class", json!("draft"))),
        Err(FixError::Invalid("class"))
    );
}

#[test]
fn body_over_4096_bytes_is_refused_before_it_is_read() {
    // Valid JSON padded with spaces after the object: the size is the only rule it breaks.
    let base = bytes_of(&body_value());
    let pad = |n: usize| {
        let mut b = base.clone();
        b.resize(n, b' ');
        b
    };
    let at_bound = pad(MAX_BODY);
    assert_eq!(at_bound.len(), 4096);
    let b = typed(FixBody::parse(&at_bound));
    assert_eq!(b.bytes(), &at_bound[..]);
    assert_eq!(FixBody::parse(&pad(4097)), Err(FixError::TooLarge(4097)));
    // Not even UTF-8 is looked at past the bound.
    let mut junk = vec![0xffu8; 4097];
    junk[0] = b'{';
    assert_eq!(FixBody::parse(&junk), Err(FixError::TooLarge(4097)));
    assert_eq!(FixBody::parse(b""), Err(FixError::Empty));
    assert_eq!(FixBody::parse(b"{\xff}"), Err(FixError::NotUtf8));
}

#[test]
fn body_is_read_from_objects_only_and_every_field_is_present() {
    // The array form serde's derive would take for a struct, its fields in declaration order,
    // at the top and inside: each refused.
    assert!(matches!(parse_text("[1]"), Err(FixError::Json { .. })));
    let v = body_value();
    let in_order =
        |o: &Value, keys: &[&str]| Value::Array(keys.iter().map(|k| o[*k].clone()).collect());
    let top = in_order(
        &v,
        &[
            "schema",
            "author",
            "author_seq",
            "epoch",
            "class",
            "applies_to",
            "incident",
            "actions",
            "evidence",
            "not_verified",
            "attachment",
        ],
    );
    assert!(matches!(parse(&top), Err(FixError::Json { .. })));
    for (path, keys) in [
        (
            "applies_to",
            &["category", "layers_run", "release", "components"][..],
        ),
        ("incident", &["fingerprint", "cause_id", "diagnosis"][..]),
        (
            "evidence",
            &["probe", "result", "before_hash", "after_hash", "reverted"][..],
        ),
    ] {
        let array = in_order(&v[path], keys);
        assert!(
            matches!(
                parse(&with(v.clone(), path, array)),
                Err(FixError::Json { .. })
            ),
            "{path}"
        );
    }
    let fingerprint = in_order(
        &v["incident"]["fingerprint"],
        &["layer", "subject", "reason_code"],
    );
    assert!(matches!(
        parse(&with(v.clone(), "incident.fingerprint", fingerprint)),
        Err(FixError::Json { .. })
    ));
    // `epoch` and `attachment` are null or a value, never absent.
    for path in ["epoch", "attachment", "not_verified", "evidence.reverted"] {
        assert_eq!(
            parse(&without(body_value(), path)),
            Err(FixError::MissingField),
            "{path}"
        );
    }
    let b = typed(parse(&with(body_value(), "epoch", json!(42))));
    assert_eq!(b.epoch(), Some(42));
    // A kept change only: `reverted` is false.
    assert_eq!(
        parse(&with(body_value(), "evidence.reverted", json!(true))),
        Err(FixError::Invalid("evidence.reverted"))
    );
    // Trailing bytes after the object.
    let mut text = String::from_utf8(bytes_of(&body_value())).unwrap();
    text.push_str(" {}");
    assert!(matches!(parse_text(&text), Err(FixError::Json { .. })));
}

#[test]
fn body_fields_are_held_to_their_bounds() {
    let at = |path: &str, v: Value| parse(&with(body_value(), path, v));
    for (path, bad, field) in [
        ("author", json!(TEST1_PUBLIC.to_uppercase()), "author"),
        ("author", json!(&TEST1_PUBLIC[..62]), "author"),
        ("applies_to.category", json!("2A"), "applies_to.category"),
        ("applies_to.layers_run", json!([]), "applies_to.layers_run"),
        (
            "applies_to.layers_run",
            json!([1, 0]),
            "applies_to.layers_run",
        ),
        (
            "applies_to.layers_run",
            json!([1, 1]),
            "applies_to.layers_run",
        ),
        (
            "applies_to.layers_run",
            json!([10]),
            "applies_to.layers_run",
        ),
        (
            "applies_to.release",
            json!("2026.1.16"),
            "applies_to.release",
        ),
        (
            "applies_to.release",
            json!("v2026.11.16"),
            "applies_to.release",
        ),
        (
            "applies_to.components",
            json!(["Bad"]),
            "applies_to.components",
        ),
        (
            "applies_to.components",
            json!(["a", "a"]),
            "applies_to.components",
        ),
        ("actions", json!([]), "actions"),
        ("actions", json!([{"action": "firmware.flash"}]), "actions"),
        ("actions", json!([["service.restart", "model"]]), "actions"),
        ("evidence.probe", json!(""), "evidence.probe"),
        ("evidence.result", json!("p".repeat(65)), "evidence.result"),
        ("evidence.before_hash", json!("00"), "evidence.before_hash"),
        (
            "evidence.after_hash",
            json!(hex(&[0xAB; 32]).to_uppercase()),
            "evidence.after_hash",
        ),
        ("not_verified", json!(["x\u{7}"]), "not_verified"),
        ("not_verified", json!(["ok\u{2028}two"]), "not_verified"),
        ("not_verified", json!(["ok\u{2029}two"]), "not_verified"),
        ("not_verified", json!(["x\u{202e}y"]), "not_verified"),
        ("not_verified", json!(vec!["n"; 9]), "not_verified"),
    ] {
        assert_eq!(
            at(path, bad.clone()),
            Err(FixError::Invalid(field)),
            "{path} {bad}"
        );
    }
    let many: Vec<Value> = (0..9)
        .map(|_| json!({"action": "identify", "device_id": "dev-0001"}))
        .collect();
    assert_eq!(
        at("actions", Value::Array(many)),
        Err(FixError::Invalid("actions"))
    );
    for category in ["Relay1", "Node2A", "Node2B", "Bridge3", "Hub4A", "Hub4B"] {
        assert!(matches!(
            at("applies_to.category", json!(category)),
            Ok(Parsed::Typed(_))
        ));
    }
}

#[test]
fn body_is_never_re_serialised() {
    // Another key order and whitespace: the bytes are kept as they came, and the id is theirs.
    let text = format!(
        "{{ \"attachment\" : null , \"schema\" : 1 , \"author\" : \"{TEST1_PUBLIC}\" ,\n\
         \"author_seq\" : 3, \"epoch\":null, \"class\":\"typed\",\n\
         \"applies_to\":{{\"components\":[],\"release\":\"2026.11.16\",\"layers_run\":[1],\"category\":\"Hub4B\"}},\n\
         \"incident\":{{\"diagnosis\":\"d\",\"cause_id\":\"c\",\"fingerprint\":{{\"reason_code\":\"child_exit\",\"subject\":\"model\",\"layer\":3}}}},\n\
         \"actions\":[{{\"service_id\":\"model\",\"action\":\"service.restart\"}}],\n\
         \"evidence\":{{\"reverted\":false,\"after_hash\":\"{h}\",\"before_hash\":\"{h}\",\"result\":\"r\",\"probe\":\"p\"}},\n\
         \"not_verified\":[] }}\n",
        h = hex(&[0x55; 32])
    );
    let b = typed(parse_text(&text));
    assert_eq!(b.bytes(), text.as_bytes());
    assert_eq!(b.fix_id(), FixId::of(text.as_bytes()));
    let compact = serde_json::to_vec(&serde_json::from_str::<Value>(&text).unwrap()).unwrap();
    assert_ne!(FixId::of(&compact), b.fix_id());
    // Signed over those exact bytes, it opens as them.
    let k = author();
    let mut msg = (text.len() as u32).to_le_bytes().to_vec();
    msg.extend_from_slice(text.as_bytes());
    msg.extend_from_slice(&[0u8; 32]);
    let sig = k.sign_with_tag(FIX_TAG, &msg);
    let payload = fix_payload(text.as_bytes(), &[], &sig);
    let Payload::Fix(p) = Payload::parse(&payload).unwrap() else {
        panic!()
    };
    assert_eq!(p.body(), text.as_bytes());
    assert!(matches!(p.open(&k.node_id()), Ok(Parsed::Typed(_))));
}

// ---------------------------------------------------------------- the payload (§11.2)

fn fix_payload(body: &[u8], attachment: &[u8], sig: &[u8; 64]) -> Vec<u8> {
    let mut p = vec![0x01];
    p.extend_from_slice(&(body.len() as u32).to_le_bytes());
    p.extend_from_slice(body);
    p.extend_from_slice(&(attachment.len() as u32).to_le_bytes());
    p.extend_from_slice(attachment);
    p.extend_from_slice(sig);
    p
}

/// `body` signed by the test author over `attachment_hash`, as another process would.
fn foreign_sig(body: &[u8], attachment_hash: &[u8; 32]) -> [u8; 64] {
    let mut msg = (body.len() as u32).to_le_bytes().to_vec();
    msg.extend_from_slice(body);
    msg.extend_from_slice(attachment_hash);
    author().sign_with_tag(b"111/fix/v1", &msg)
}

#[test]
fn payload_the_vouch_is_105_bytes() {
    assert_eq!(VOUCH_LEN, 105);
    let k = voucher();
    let v = Vouch {
        voucher: k.node_id(),
        fix_id: FixId::of(b"a body"),
        kind: VouchKind::Accepted,
        voucher_seq: 1,
    };
    let signed = v.sign(|t, m| k.sign_with_tag(t, m)).unwrap();
    let payload = signed.payload();
    assert_eq!(payload.len(), 106);
    assert_eq!(payload[0], 0x02);
    assert_eq!(payload[1..].len(), 105);
    let Payload::Vouch(p) = Payload::parse(&payload).unwrap() else {
        panic!()
    };
    assert_eq!(p.open(&k.node_id()), Ok(v));
    // One byte short or long.
    assert_eq!(
        Payload::parse(&payload[..105]),
        Err(FixError::PayloadLength)
    );
    let mut long = payload.to_vec();
    long.push(0);
    assert_eq!(Payload::parse(&long), Err(FixError::PayloadLength));
}

#[test]
fn payload_vouch_kinds_1_and_2_are_refused() {
    let k = voucher();
    let fix_id = FixId::of(b"a body");
    for kind in [0u8, 1, 2, 5, 255] {
        // Well signed over that kind, as another process would.
        let mut msg = k.node_id().as_bytes().to_vec();
        msg.extend_from_slice(fix_id.as_bytes());
        msg.push(kind);
        msg.extend_from_slice(&9u64.to_le_bytes());
        let sig = k.sign_with_tag(VOUCH_TAG, &msg);
        let mut payload = vec![0x02];
        payload.extend_from_slice(fix_id.as_bytes());
        payload.push(kind);
        payload.extend_from_slice(&9u64.to_le_bytes());
        payload.extend_from_slice(&sig);
        let Payload::Vouch(p) = Payload::parse(&payload).unwrap() else {
            panic!()
        };
        assert_eq!(
            p.open(&k.node_id()),
            Err(FixError::VouchKind(kind)),
            "{kind}"
        );
    }
}

#[test]
fn payload_a_fix_round_trips_and_its_lengths_are_checked() {
    let signed = sign_fix(&fix_restart());
    let payload = signed.payload();
    let body = signed.body().bytes();
    assert_eq!(payload, fix_payload(body, &[], signed.sig()));
    let Payload::Fix(p) = Payload::parse(&payload).unwrap() else {
        panic!()
    };
    assert_eq!(p.body(), body);
    assert!(p.attachment().is_empty());
    assert_eq!(p.attachment_hash(), NO_ATTACHMENT);

    assert_eq!(Payload::parse(&[]), Err(FixError::PayloadLength));
    assert_eq!(
        Payload::parse(&[0x03, 0, 0]),
        Err(FixError::PayloadType(0x03))
    );
    assert_eq!(Payload::parse(&[0x13]), Err(FixError::PayloadType(0x13)));
    assert_eq!(
        Payload::parse(&payload[..payload.len() - 1]),
        Err(FixError::PayloadLength)
    );
    let mut long = payload.clone();
    long.push(0);
    assert_eq!(Payload::parse(&long), Err(FixError::PayloadLength));
    // A body length over 4,096 is refused before the body is read: five bytes are enough.
    let mut over = vec![0x01];
    over.extend_from_slice(&4097u32.to_le_bytes());
    assert_eq!(Payload::parse(&over), Err(FixError::TooLarge(4097)));
    over = vec![0x01];
    over.extend_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(
        Payload::parse(&over),
        Err(FixError::TooLarge(u32::MAX as usize))
    );
    // An attachment length past the bytes there are.
    let mut att = vec![0x01];
    att.extend_from_slice(&(body.len() as u32).to_le_bytes());
    att.extend_from_slice(body);
    att.extend_from_slice(&u32::MAX.to_le_bytes());
    att.extend_from_slice(signed.sig());
    assert_eq!(Payload::parse(&att), Err(FixError::PayloadLength));
    // One frame at most.
    let frame = vec![0x01; mesh111::envelope::MAX_PACKET_LEN + 1];
    assert_eq!(
        Payload::parse(&frame),
        Err(FixError::PayloadTooLarge(
            mesh111::envelope::MAX_PACKET_LEN + 1
        ))
    );
}

#[test]
fn payload_the_two_hash_attachment_rule() {
    let attachment = b"--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n".to_vec();
    let hash = *blake3::hash(&attachment).as_bytes();
    let named = |blake3: [u8; 32], bytes: usize| {
        bytes_of(&with(
            with(body_value(), "class", json!("code")),
            "attachment",
            json!({"kind": "diff", "bytes": bytes, "blake3": hex(&blake3)}),
        ))
    };
    let author = author().node_id();
    let open = |body: &[u8], att: &[u8], sig: &[u8; 64]| {
        let Payload::Fix(p) = Payload::parse(&fix_payload(body, att, sig)).unwrap() else {
            panic!()
        };
        p.open(&author)
    };

    // Both hashes equal: parked, never applied.
    let body = named(hash, attachment.len());
    match open(&body, &attachment, &foreign_sig(&body, &hash)) {
        Ok(Parsed::NeedsLaterRelease(Later::Body(b))) => assert_eq!(b.class(), Class::Code),
        other => panic!("{other:?}"),
    }
    // The attachment differs from the body's `attachment.blake3`: dropped.
    let mut other = attachment.clone();
    other[0] ^= 0x01;
    assert_eq!(
        open(&body, &other, &foreign_sig(&body, &hash)),
        Err(FixError::AttachmentHash)
    );
    // The body's hash is the attachment's, the signed one is not: dropped.
    assert_eq!(
        open(&body, &attachment, &foreign_sig(&body, &NO_ATTACHMENT)),
        Err(FixError::BadSignature)
    );
    // The length the body names differs.
    let short = named(hash, attachment.len() - 1);
    assert_eq!(
        open(&short, &attachment, &foreign_sig(&short, &hash)),
        Err(FixError::AttachmentHash)
    );
    // The body names an attachment that is not there.
    assert_eq!(
        open(&body, &[], &foreign_sig(&body, &NO_ATTACHMENT)),
        Err(FixError::AttachmentHash)
    );
    // A typed body with `attachment: null` and attachment bytes beside it.
    let typed_body = bytes_of(&body_value());
    assert_eq!(
        open(&typed_body, &attachment, &foreign_sig(&typed_body, &hash)),
        Err(FixError::AttachmentHash)
    );
    // And without: typed, signed over 32 zero bytes.
    assert!(matches!(
        open(&typed_body, &[], &foreign_sig(&typed_body, &NO_ATTACHMENT)),
        Ok(Parsed::Typed(_))
    ));
}

#[test]
fn payload_a_later_schema_is_checked_as_the_senders() {
    let body = b"{\"schema\":2,\"author\":\"anyone\"}";
    let sig = foreign_sig(body, &NO_ATTACHMENT);
    let Payload::Fix(p) = Payload::parse(&fix_payload(body, &[], &sig)).unwrap() else {
        panic!()
    };
    assert!(matches!(
        p.open(&author().node_id()),
        Ok(Parsed::NeedsLaterRelease(Later::Schema { schema: 2, .. }))
    ));
    assert_eq!(p.open(&voucher().node_id()), Err(FixError::BadSignature));
}

/// A refusal is logged as its `Display`: the rule, a field's name, a position or a length, and no
/// byte of what was refused.
#[test]
fn payload_and_body_errors_print_no_byte_of_them() {
    let k = voucher();
    let vouch_of_kind = |kind: u8| {
        let mut p = vec![0x02];
        p.extend_from_slice(&[7; 32]);
        p.push(kind);
        p.extend_from_slice(&[0; 8 + 64]);
        let Payload::Vouch(p) = Payload::parse(&p).unwrap() else {
            panic!()
        };
        p.open(&k.node_id()).unwrap_err()
    };
    assert_eq!(
        vouch_of_kind(0xc9).to_string(),
        vouch_of_kind(0xca).to_string()
    );
    assert_eq!(
        Payload::parse(&[0xc9]).unwrap_err().to_string(),
        Payload::parse(&[0xca]).unwrap_err().to_string()
    );
    // Every refusal of a body whose offending text is a marker.
    let mark = "zq7zq7";
    let marked = json!(mark);
    let mut bodies: Vec<Vec<u8>> = [
        "author",
        "author_seq",
        "class",
        mark,
        "applies_to.category",
        "applies_to.release",
        "applies_to.layers_run",
        "applies_to.zq7zq7",
        "incident.zq7zq7",
        "incident.fingerprint",
        "incident.fingerprint.subject",
        "evidence.before_hash",
        "evidence.reverted",
        "attachment",
        "actions",
        "schema",
    ]
    .iter()
    .map(|path| bytes_of(&with(body_value(), path, marked.clone())))
    .collect();
    bodies.push(bytes_of(&with(
        body_value(),
        "actions",
        json!([{"action": mark}]),
    )));
    bodies.push(bytes_of(&with(
        body_value(),
        "not_verified",
        json!([format!("{mark}\u{2028}")]),
    )));
    bodies.push(format!("{{\"{mark}\":1,\"{mark}\":1}}").into_bytes());
    bodies.push(mark.as_bytes().to_vec());
    for b in bodies {
        let shown = FixBody::parse(&b).unwrap_err().to_string();
        assert!(!shown.contains("zq7"), "{shown}");
    }
}

#[test]
fn payload_a_parsed_body_is_signed_by_its_named_author_only() {
    // A typed body naming the test author but signed by the voucher's key: refused, whoever sent
    // it (the sender is not what a schema-1 body is verified under).
    let body = bytes_of(&body_value());
    let mut msg = (body.len() as u32).to_le_bytes().to_vec();
    msg.extend_from_slice(&body);
    msg.extend_from_slice(&NO_ATTACHMENT);
    let k = voucher();
    let sig = k.sign_with_tag(FIX_TAG, &msg);
    let Payload::Fix(p) = Payload::parse(&fix_payload(&body, &[], &sig)).unwrap() else {
        panic!()
    };
    assert_eq!(p.open(&k.node_id()), Err(FixError::BadSignature));
    assert_eq!(p.open(&author().node_id()), Err(FixError::BadSignature));
}
