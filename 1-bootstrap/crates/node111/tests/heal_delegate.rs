//! Layer 9 delegation (`9-evolution/README.md` §12): the home-hub `AGENT_OP` pair. Row D8 builds
//! the codec; rows D42 (the member), D43 and D54 (the hub) add their tests to this file.
//!
//! Row D8 (§12.1 the payload, the three ops, the map keys and their caps; §24 D30; G23 (9)'s codec
//! half), the tests named `codec_*` (`cargo test -p node111 --test heal_delegate codec`):
//! - `ciborium`'s encoding of a request (and of a reply and a refusal) equals its deterministic
//!   encoding (RFC 8949 §4.2.1), written here by hand with no CBOR library: shortest heads,
//!   definite lengths, keys in the bytewise order of their encodings (an argument map's `zz`
//!   before `aaa`); the refusal byte for byte against a literal vector;
//! - each non-deterministic form, at the top and in a nested map or array (keys out of order, a
//!   duplicate key, an indefinite length, a non-shortest integer or length), is refused as that
//!   form, which the consumer counts and never answers, though `ciborium` alone reads every one
//!   of them: the refusal is the codec's walk, and nothing is re-encoded;
//! - an unknown schema or op, a cut payload and a payload over 1,024 B are refused before the map
//!   is read; what no op holds (a float, a negative, `null`, a tag, an unknown or missing key,
//!   bytes after the map) is refused;
//! - each cap holds at its value and is refused one over, by the encoder and by the decoder (the
//!   decoder reading the hand encoding); a literal holding a line break is no literal;
//! - a respin's release (`YYYY.MM.DD.N`) travels in a request and in a reply;
//! - a literal or a narrative holding a second line, a bidi or an invisible character (the rule
//!   `fix::body::misleads` holds a peer's fix to) is refused by both, other scripts' text is not;
//! - what an incident record can hold and the wire cannot (a component id over 24 B, more than 8
//!   ruled-out causes) is refused by name, never cut;
//! - `req_id` is 8 bytes from the OS random source;
//! - the size of a full `diagnose` (every key at its cap) and of a typical one is printed: the
//!   figure G23 (1) compares with R07g2 F4's 450-600 B estimate.

use ciborium::value::Value;
use node111::daemon::heal::delegate::cbor::{
    AgentOp, ArgValue, CheckResult, DecodeError, Diagnose, Diagnosis, EncodeError, Form, Op,
    Refuse, RefuseReason, ReqId, WireAction, WireFingerprint, MAX_ACTION, MAX_ACTIONS,
    MAX_CATEGORY, MAX_CAUSE_ID, MAX_CHECKS, MAX_CHECK_ID, MAX_LAYER, MAX_LITERAL, MAX_LITERALS,
    MAX_NARRATIVE, MAX_PAYLOAD, MAX_PER_MILLE, MAX_REASON, MAX_REFUSE, MAX_RELEASE, MAX_RULED_OUT,
    MAX_SUBJECT, MAX_TRIPLE, REQ_ID_LEN, SCHEMA, UNKNOWN_CAUSE,
};
use node111::daemon::heal::incident::{Fingerprint, Severity, MAX_CAUSES};
use std::collections::BTreeMap;

// ---------------------------------------------------------------- a hand encoder (RFC 8949)

/// A head in its shortest form (§4.2.1).
fn head(major: u8, arg: u64) -> Vec<u8> {
    let m = major << 5;
    if arg < 24 {
        vec![m | arg as u8]
    } else if arg <= 0xff {
        vec![m | 24, arg as u8]
    } else if arg <= 0xffff {
        [&[m | 25][..], &(arg as u16).to_be_bytes()].concat()
    } else if arg <= 0xffff_ffff {
        [&[m | 26][..], &(arg as u32).to_be_bytes()].concat()
    } else {
        [&[m | 27][..], &arg.to_be_bytes()].concat()
    }
}

fn u(n: u64) -> Vec<u8> {
    head(0, n)
}

fn bs(b: &[u8]) -> Vec<u8> {
    [head(2, b.len() as u64), b.to_vec()].concat()
}

fn t(s: &str) -> Vec<u8> {
    [head(3, s.len() as u64), s.as_bytes().to_vec()].concat()
}

fn tf(b: bool) -> Vec<u8> {
    vec![if b { 0xf5 } else { 0xf4 }]
}

fn arr(items: Vec<Vec<u8>>) -> Vec<u8> {
    [head(4, items.len() as u64), items.concat()].concat()
}

/// A map of these pairs, in the order given.
fn map_of(pairs: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let body: Vec<u8> = pairs
        .iter()
        .flat_map(|(k, v)| [k.clone(), v.clone()].concat())
        .collect();
    [head(5, pairs.len() as u64), body].concat()
}

/// Keys 0, 1, 2… for these values.
fn int_pairs(values: Vec<Vec<u8>>) -> Vec<(Vec<u8>, Vec<u8>)> {
    (0u64..).zip(values).map(|(k, v)| (u(k), v)).collect()
}

fn payload(op: u8, map: Vec<u8>) -> Vec<u8> {
    [vec![SCHEMA, op], map].concat()
}

fn diagnose_pairs(d: &Diagnose) -> Vec<(Vec<u8>, Vec<u8>)> {
    let severity = match d.severity {
        Severity::Warning => 0,
        Severity::Error => 1,
        Severity::Critical => 2,
    };
    let fp = &d.fingerprint;
    int_pairs(vec![
        bs(d.req_id.as_bytes()),
        arr(vec![u(u64::from(fp.layer)), t(&fp.subject), t(&fp.reason)]),
        u(severity),
        u(d.count),
        t(&d.release),
        t(&d.triple),
        t(&d.category),
        arr(d
            .checks
            .iter()
            .map(|c| arr(vec![t(&c.id), tf(c.value)]))
            .collect()),
        arr(d.ruled_out.iter().map(|s| t(s)).collect()),
        arr(d.literals.iter().map(|s| t(s)).collect()),
    ])
}

fn hand_diagnose(d: &Diagnose) -> Vec<u8> {
    payload(0x01, map_of(&diagnose_pairs(d)))
}

fn arg_pairs(a: &WireAction) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut pairs: Vec<(Vec<u8>, Vec<u8>)> = a
        .args
        .iter()
        .map(|(name, value)| {
            let value = match value {
                ArgValue::Word(w) => t(w),
                ArgValue::Uint(n) => u(*n),
                ArgValue::Bool(b) => tf(*b),
            };
            (t(name), value)
        })
        .collect();
    // §4.2.1 itself: the bytewise order of the keys' encodings.
    pairs.sort();
    pairs
}

fn hand_action(a: &WireAction) -> Vec<u8> {
    map_of(&int_pairs(vec![
        t(&a.action),
        t(&a.target),
        map_of(&arg_pairs(a)),
    ]))
}

fn diagnosis_pairs(d: &Diagnosis) -> Vec<(Vec<u8>, Vec<u8>)> {
    int_pairs(vec![
        bs(d.req_id.as_bytes()),
        t(&d.release),
        t(&d.cause_id),
        u(u64::from(d.checks_satisfied)),
        u(u64::from(d.agreement)),
        arr(d.actions.iter().map(hand_action).collect()),
        t(&d.narrative),
    ])
}

fn hand_diagnosis(d: &Diagnosis) -> Vec<u8> {
    payload(0x02, map_of(&diagnosis_pairs(d)))
}

fn hand_refuse(r: &Refuse) -> Vec<u8> {
    payload(
        0x03,
        map_of(&int_pairs(vec![
            bs(r.req_id.as_bytes()),
            u(u64::from(r.reason.code())),
        ])),
    )
}

// ---------------------------------------------------------------- the requests

const REQ: [u8; REQ_ID_LEN] = [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef];

fn s(n: usize, c: char) -> String {
    c.to_string().repeat(n)
}

/// An id of `n` bytes, distinct per `i`: `[a-z0-9_]` only.
fn id(i: usize, n: usize) -> String {
    let mut out = format!("c{i:02}_");
    while out.len() < n {
        out.push('x');
    }
    out.truncate(n);
    out
}

/// An agent that stopped answering on a Pi: the checks of a shipped playbook's size.
fn typical() -> Diagnose {
    Diagnose {
        req_id: ReqId::from_bytes(REQ),
        fingerprint: WireFingerprint {
            layer: 3,
            subject: "agent".into(),
            reason: "health_unreachable".into(),
        },
        severity: Severity::Error,
        count: 5,
        release: "2026.11.15".into(),
        triple: "aarch64-unknown-linux-musl".into(),
        category: "2A".into(),
        checks: [
            ("port_bound", false),
            ("child_running", true),
            ("disk_low", false),
            ("model_loaded", true),
            ("oom_killed", false),
            ("log_bind_err", true),
        ]
        .into_iter()
        .map(|(id, value)| CheckResult {
            id: id.into(),
            value,
        })
        .collect(),
        ruled_out: vec!["disk_full".into(), "port_conflict".into()],
        literals: vec!["address already in use".into()],
    }
}

/// Every key at its cap.
fn full() -> Diagnose {
    Diagnose {
        req_id: ReqId::from_bytes(REQ),
        fingerprint: WireFingerprint {
            layer: MAX_LAYER,
            subject: s(MAX_SUBJECT, 's'),
            reason: s(MAX_REASON, 'r'),
        },
        severity: Severity::Critical,
        count: u64::MAX,
        release: "2026.11.15.999".into(),
        triple: s(MAX_TRIPLE, 't'),
        category: "2AB".into(),
        checks: (0..MAX_CHECKS)
            .map(|i| CheckResult {
                id: id(i, MAX_CHECK_ID),
                value: i % 2 == 0,
            })
            .collect(),
        ruled_out: (0..MAX_RULED_OUT).map(|i| id(i, MAX_CAUSE_ID)).collect(),
        literals: (0..MAX_LITERALS)
            .map(|i| format!("{i}{}", s(MAX_LITERAL - 1, 'l')))
            .collect(),
    }
}

fn restart(service: &str) -> WireAction {
    WireAction {
        action: "service.restart".into(),
        target: service.into(),
        args: BTreeMap::from([("service_id".into(), ArgValue::Word(service.into()))]),
    }
}

/// A reply with three actions; the third's argument names sort differently as strings (`aaa`
/// first) and as encodings (`zz` first).
fn reply() -> Diagnosis {
    Diagnosis {
        req_id: ReqId::from_bytes(REQ),
        release: "2026.11.20".into(),
        cause_id: "port_conflict".into(),
        checks_satisfied: 833,
        agreement: 2,
        actions: vec![
            restart("@subject"),
            WireAction {
                action: "settings.set".into(),
                target: String::new(),
                args: BTreeMap::from([
                    ("key".into(), ArgValue::Word("fabric.listen_lan".into())),
                    ("value".into(), ArgValue::Bool(true)),
                ]),
            },
            WireAction {
                action: "advise".into(),
                target: String::new(),
                args: BTreeMap::from([
                    ("aaa".into(), ArgValue::Uint(300)),
                    ("zz".into(), ArgValue::Uint(1)),
                ]),
            },
        ],
        narrative: "Another program holds the agent's port; the agent cannot bind it.".into(),
    }
}

/// A `service.restart` whose one argument is `n` bytes: 80 B at `n` = 45, one more a byte more.
fn sized(n: usize) -> WireAction {
    WireAction {
        action: "service.restart".into(),
        target: String::new(),
        args: BTreeMap::from([("service_id".into(), ArgValue::Word(s(n, 'a')))]),
    }
}

fn refuse(reason: RefuseReason) -> Refuse {
    Refuse {
        req_id: ReqId::from_bytes(REQ),
        reason,
    }
}

fn enc(op: AgentOp) -> Vec<u8> {
    op.encode().expect("a request within its caps encodes")
}

/// `ciborium` alone reads these bytes (the refusal is the codec's, not the library's).
fn ciborium_reads(bytes: &[u8]) -> bool {
    ciborium::de::from_reader::<Value, _>(&bytes[2..]).is_ok()
}

fn assert_form(bytes: &[u8], form: Form, case: &str) {
    assert!(ciborium_reads(bytes), "{case}: ciborium reads it");
    let e = AgentOp::decode(bytes).expect_err(case);
    assert_eq!(e, DecodeError::NotDeterministic(form), "{case}");
    assert!(e.is_non_deterministic(), "{case}");
    assert_eq!(e.code(), form.name(), "{case}");
}

// ---------------------------------------------------------------- G23 (9): the encoding

#[test]
fn codec_ciborium_encoding_equals_the_deterministic_encoding() {
    for d in [typical(), full()] {
        assert_eq!(enc(AgentOp::Diagnose(d.clone())), hand_diagnose(&d));
    }
    let r = reply();
    let bytes = enc(AgentOp::Diagnosis(r.clone()));
    assert_eq!(bytes, hand_diagnosis(&r));
    // `zz` (0x62 …) before `aaa` (0x63 …), whatever the string order says.
    let zz = [t("zz"), u(1)].concat();
    let aaa = [t("aaa"), u(300)].concat();
    let at = |needle: &[u8]| bytes.windows(needle.len()).position(|w| w == needle);
    assert!(at(&zz).expect("zz") < at(&aaa).expect("aaa"));
    // A refusal, byte for byte: 01 03 a2 00 48 <req_id> 01 03.
    let busy = enc(AgentOp::Refuse(refuse(RefuseReason::Busy)));
    let mut want = vec![0x01, 0x03, 0xa2, 0x00, 0x48];
    want.extend_from_slice(&REQ);
    want.extend_from_slice(&[0x01, 0x03]);
    assert_eq!(busy, want);
    for reason in [
        RefuseReason::NotServing,
        RefuseReason::NotEnrolled,
        RefuseReason::Busy,
        RefuseReason::NothingToSay,
        RefuseReason::Unsupported,
        RefuseReason::RequestChanged,
    ] {
        let bytes = enc(AgentOp::Refuse(refuse(reason)));
        assert_eq!(bytes, hand_refuse(&refuse(reason)));
        assert!(bytes.len() <= MAX_REFUSE, "{} B", bytes.len());
    }
}

#[test]
fn codec_round_trips_each_op() {
    let ops = [
        AgentOp::Diagnose(typical()),
        AgentOp::Diagnose(full()),
        AgentOp::Diagnosis(reply()),
        AgentOp::Diagnosis(Diagnosis {
            cause_id: UNKNOWN_CAUSE.into(),
            actions: Vec::new(),
            narrative: String::new(),
            ..reply()
        }),
        AgentOp::Refuse(refuse(RefuseReason::RequestChanged)),
    ];
    for op in ops {
        let bytes = enc(op.clone());
        assert_eq!(bytes[0], SCHEMA);
        assert_eq!(bytes[1], op.op().byte());
        assert_eq!(AgentOp::decode(&bytes), Ok(op.clone()));
        assert_eq!(op.req_id(), &ReqId::from_bytes(REQ));
    }
}

// ---------------------------------------------------------------- G23 (9): the four forms

#[test]
fn codec_refuses_keys_out_of_order() {
    let mut pairs = diagnose_pairs(&typical());
    pairs.swap(0, 1);
    assert_form(
        &payload(0x01, map_of(&pairs)),
        Form::KeysOutOfOrder,
        "keys 1, 0",
    );
    let mut pairs = diagnose_pairs(&typical());
    pairs.swap(8, 9);
    assert_form(
        &payload(0x01, map_of(&pairs)),
        Form::KeysOutOfOrder,
        "keys …, 9, 8",
    );
    // An argument map in string order (`aaa` then `zz`) instead of the encodings' order.
    let r = reply();
    let mut pairs = diagnosis_pairs(&r);
    let mut third = arg_pairs(&r.actions[2]);
    third.reverse();
    let action = map_of(&int_pairs(vec![t("advise"), t(""), map_of(&third)]));
    pairs[5].1 = arr(vec![
        hand_action(&r.actions[0]),
        hand_action(&r.actions[1]),
        action,
    ]);
    assert_form(
        &payload(0x02, map_of(&pairs)),
        Form::KeysOutOfOrder,
        "args aaa, zz",
    );
    // An action's own keys reversed.
    let mut pairs = diagnosis_pairs(&r);
    let mut inner = int_pairs(vec![t("service.restart"), t("agent"), map_of(&[])]);
    inner.reverse();
    pairs[5].1 = arr(vec![map_of(&inner)]);
    assert_form(
        &payload(0x02, map_of(&pairs)),
        Form::KeysOutOfOrder,
        "action 2, 1, 0",
    );
}

#[test]
fn codec_refuses_a_duplicate_key() {
    let mut pairs = diagnose_pairs(&typical());
    pairs.insert(1, pairs[0].clone());
    assert_form(
        &payload(0x01, map_of(&pairs)),
        Form::DuplicateKey,
        "key 0 twice",
    );
    let mut pairs = diagnose_pairs(&typical());
    pairs.push(pairs[3].clone());
    assert_form(
        &payload(0x01, map_of(&pairs)),
        Form::DuplicateKey,
        "key 3 again last",
    );
    let r = reply();
    let mut pairs = diagnosis_pairs(&r);
    let twice = [(t("service_id"), t("agent")), (t("service_id"), t("model"))];
    let action = map_of(&int_pairs(vec![
        t("service.restart"),
        t(""),
        map_of(&twice),
    ]));
    pairs[5].1 = arr(vec![action]);
    assert_form(
        &payload(0x02, map_of(&pairs)),
        Form::DuplicateKey,
        "an argument twice",
    );
    let refusal = map_of(&[(u(0), bs(&REQ)), (u(1), u(3)), (u(1), u(3))]);
    assert_form(
        &payload(0x03, refusal),
        Form::DuplicateKey,
        "a refusal's reason twice",
    );
}

#[test]
fn codec_refuses_an_indefinite_length() {
    let d = typical();
    let pairs = diagnose_pairs(&d);
    let body: Vec<u8> = pairs
        .iter()
        .flat_map(|(k, v)| [k.clone(), v.clone()].concat())
        .collect();
    let map = [vec![0xbf], body, vec![0xff]].concat();
    assert_form(&payload(0x01, map), Form::IndefiniteLength, "the map");
    let mut pairs = diagnose_pairs(&d);
    let checks: Vec<u8> = d
        .checks
        .iter()
        .flat_map(|c| arr(vec![t(&c.id), tf(c.value)]))
        .collect();
    pairs[7].1 = [vec![0x9f], checks, vec![0xff]].concat();
    assert_form(
        &payload(0x01, map_of(&pairs)),
        Form::IndefiniteLength,
        "key 7's array",
    );
    let mut pairs = diagnose_pairs(&d);
    pairs[4].1 = [vec![0x7f], t("2026."), t("11.15"), vec![0xff]].concat();
    assert_form(
        &payload(0x01, map_of(&pairs)),
        Form::IndefiniteLength,
        "key 4 in chunks",
    );
    let mut pairs = diagnose_pairs(&d);
    pairs[0].1 = [vec![0x5f], bs(&REQ[..4]), bs(&REQ[4..]), vec![0xff]].concat();
    assert_form(
        &payload(0x01, map_of(&pairs)),
        Form::IndefiniteLength,
        "key 0 in chunks",
    );
    let r = reply();
    let mut pairs = diagnosis_pairs(&r);
    let action = [
        vec![0xbf],
        u(0),
        t("advise"),
        u(1),
        t(""),
        u(2),
        map_of(&[]),
        vec![0xff],
    ]
    .concat();
    pairs[5].1 = arr(vec![action]);
    assert_form(
        &payload(0x02, map_of(&pairs)),
        Form::IndefiniteLength,
        "an action",
    );
}

#[test]
fn codec_refuses_a_non_shortest_integer() {
    let d = typical();
    let mut pairs = diagnose_pairs(&d);
    pairs[3].1 = [vec![0x1b], 5u64.to_be_bytes().to_vec()].concat();
    assert_form(
        &payload(0x01, map_of(&pairs)),
        Form::NonShortestInteger,
        "count in 8 B",
    );
    let mut pairs = diagnose_pairs(&d);
    pairs[2].1 = vec![0x18, 0x01];
    assert_form(
        &payload(0x01, map_of(&pairs)),
        Form::NonShortestInteger,
        "severity in 2 B",
    );
    let mut pairs = diagnose_pairs(&d);
    pairs[0].0 = vec![0x18, 0x00];
    assert_form(
        &payload(0x01, map_of(&pairs)),
        Form::NonShortestInteger,
        "key 0 in 2 B",
    );
    let mut pairs = diagnose_pairs(&d);
    pairs[4].1 = [vec![0x78, 10], d.release.as_bytes().to_vec()].concat();
    assert_form(
        &payload(0x01, map_of(&pairs)),
        Form::NonShortestInteger,
        "a text length",
    );
    let pairs = diagnose_pairs(&d);
    let body: Vec<u8> = pairs
        .iter()
        .flat_map(|(k, v)| [k.clone(), v.clone()].concat())
        .collect();
    let map = [vec![0xb8, 10], body].concat();
    assert_form(
        &payload(0x01, map),
        Form::NonShortestInteger,
        "the map's count",
    );
    let mut pairs = diagnosis_pairs(&reply());
    pairs[3].1 = vec![0x1a, 0x00, 0x00, 0x03, 0x41];
    assert_form(
        &payload(0x02, map_of(&pairs)),
        Form::NonShortestInteger,
        "per-mille in 5 B",
    );
}

// ---------------------------------------------------------------- schema, op, shape

#[test]
fn codec_refuses_an_unknown_schema_or_op_and_what_no_op_holds() {
    let good = enc(AgentOp::Refuse(refuse(RefuseReason::Busy)));
    for schema in [0x00, 0x02, 0xff] {
        let mut bytes = good.clone();
        bytes[0] = schema;
        assert_eq!(AgentOp::decode(&bytes), Err(DecodeError::Schema(schema)));
    }
    for op in [0x00, 0x04, 0x10, 0xff] {
        let mut bytes = good.clone();
        bytes[1] = op;
        assert_eq!(AgentOp::decode(&bytes), Err(DecodeError::Op(op)));
    }
    assert_eq!(Op::from_byte(0x04), None);
    for cut in [&[][..], &[SCHEMA], &good[..good.len() - 1]] {
        assert_eq!(AgentOp::decode(cut), Err(DecodeError::Truncated));
    }
    // Over the bound: refused before a byte of it is parsed, whatever it holds.
    let big = vec![0xffu8; MAX_PAYLOAD + 1];
    assert_eq!(
        AgentOp::decode(&big),
        Err(DecodeError::TooLarge(MAX_PAYLOAD + 1))
    );

    let d = typical();
    let mut cases: Vec<(&str, Vec<u8>)> = Vec::new();
    let mut set = |case, key: usize, value: Vec<u8>| {
        let mut pairs = diagnose_pairs(&d);
        pairs[key].1 = value;
        cases.push((case, payload(0x01, map_of(&pairs))));
    };
    set("a float count", 3, vec![0xf9, 0x45, 0x00]);
    set("a negative count", 3, vec![0x24]);
    set("a null severity", 2, vec![0xf6]);
    set(
        "a tagged release",
        4,
        [vec![0xc0], t("2026.11.15")].concat(),
    );
    set("req_id as text", 0, t("01234567"));
    set("a text not UTF-8", 5, vec![0x62, 0xc3, 0x28]);
    set(
        "a pair of three",
        7,
        arr(vec![arr(vec![t("a"), tf(true), tf(true)])]),
    );
    let mut pairs = diagnose_pairs(&d);
    pairs.push((u(10), u(0)));
    cases.push(("an unknown key 10", payload(0x01, map_of(&pairs))));
    let mut pairs = diagnose_pairs(&d);
    pairs.pop();
    cases.push(("key 9 missing", payload(0x01, map_of(&pairs))));
    let mut pairs = diagnose_pairs(&d);
    pairs.remove(4);
    cases.push(("key 4 missing", payload(0x01, map_of(&pairs))));
    cases.push((
        "bytes after the map",
        [hand_diagnose(&d), vec![0x00]].concat(),
    ));
    cases.push(("not a map", payload(0x01, arr(vec![u(0)]))));
    cases.push((
        "a diagnose under the refuse op",
        payload(0x03, map_of(&diagnose_pairs(&d))),
    ));
    cases.push((
        "an argument that is an array",
        payload(
            0x02,
            map_of(&{
                let mut p = diagnosis_pairs(&reply());
                let args = map_of(&[(t("steps"), arr(vec![t("one")]))]);
                p[5].1 = arr(vec![map_of(&int_pairs(vec![t("human_step"), t(""), args]))]);
                p
            }),
        ),
    ));
    for (case, bytes) in cases {
        let e = AgentOp::decode(&bytes).expect_err(case);
        assert!(!e.is_non_deterministic(), "{case}: {e:?}");
        assert!(
            matches!(e, DecodeError::Malformed(_) | DecodeError::Field(_)),
            "{case}: {e:?}"
        );
    }
}

// ---------------------------------------------------------------- the caps

/// `ok` encodes and reads back; `over` is refused by the encoder and, written by hand, by the
/// decoder.
fn diagnose_cap(case: &str, ok: Diagnose, over: Diagnose) {
    assert_eq!(
        AgentOp::decode(&enc(AgentOp::Diagnose(ok.clone()))),
        Ok(AgentOp::Diagnose(ok)),
        "{case} at its cap"
    );
    assert!(
        matches!(
            AgentOp::Diagnose(over.clone()).encode(),
            Err(EncodeError::Field(_))
        ),
        "{case} + 1: encoded"
    );
    assert!(
        matches!(
            AgentOp::decode(&hand_diagnose(&over)),
            Err(DecodeError::Field(_))
        ),
        "{case} + 1: decoded"
    );
}

fn diagnosis_cap(case: &str, ok: Diagnosis, over: Diagnosis) {
    assert_eq!(
        AgentOp::decode(&enc(AgentOp::Diagnosis(ok.clone()))),
        Ok(AgentOp::Diagnosis(ok)),
        "{case} at its cap"
    );
    assert!(
        matches!(
            AgentOp::Diagnosis(over.clone()).encode(),
            Err(EncodeError::Field(_))
        ),
        "{case} + 1: encoded"
    );
    assert!(
        matches!(
            AgentOp::decode(&hand_diagnosis(&over)),
            Err(DecodeError::Field(_))
        ),
        "{case} + 1: decoded"
    );
}

fn with(f: impl FnOnce(&mut Diagnose)) -> Diagnose {
    let mut d = typical();
    f(&mut d);
    d
}

fn with_reply(f: impl FnOnce(&mut Diagnosis)) -> Diagnosis {
    let mut d = reply();
    f(&mut d);
    d
}

#[test]
fn codec_refuses_each_cap_plus_one() {
    diagnose_cap(
        "layer",
        with(|d| d.fingerprint.layer = MAX_LAYER),
        with(|d| d.fingerprint.layer = MAX_LAYER + 1),
    );
    diagnose_cap(
        "subject",
        with(|d| d.fingerprint.subject = s(MAX_SUBJECT, 'a')),
        with(|d| d.fingerprint.subject = s(MAX_SUBJECT + 1, 'a')),
    );
    diagnose_cap(
        "reason (32 B, the lead's default over §12.1's 24)",
        with(|d| d.fingerprint.reason = s(MAX_REASON, 'a')),
        with(|d| d.fingerprint.reason = s(MAX_REASON + 1, 'a')),
    );
    diagnose_cap(
        "release",
        with(|d| d.release = s(MAX_RELEASE, '1')),
        with(|d| d.release = s(MAX_RELEASE + 1, '1')),
    );
    diagnose_cap(
        "target triple",
        with(|d| d.triple = s(MAX_TRIPLE, 'x')),
        with(|d| d.triple = s(MAX_TRIPLE + 1, 'x')),
    );
    diagnose_cap(
        "category",
        with(|d| d.category = s(MAX_CATEGORY, '2')),
        with(|d| d.category = s(MAX_CATEGORY + 1, '2')),
    );
    let checks = |n: usize| -> Vec<CheckResult> {
        (0..n)
            .map(|i| CheckResult {
                id: id(i, 6),
                value: true,
            })
            .collect()
    };
    diagnose_cap(
        "checks",
        with(|d| d.checks = checks(MAX_CHECKS)),
        with(|d| d.checks = checks(MAX_CHECKS + 1)),
    );
    diagnose_cap(
        "check id",
        with(|d| d.checks[0].id = s(MAX_CHECK_ID, 'k')),
        with(|d| d.checks[0].id = s(MAX_CHECK_ID + 1, 'k')),
    );
    diagnose_cap(
        "ruled-out ids",
        with(|d| d.ruled_out = (0..MAX_RULED_OUT).map(|i| id(i, 8)).collect()),
        with(|d| d.ruled_out = (0..=MAX_RULED_OUT).map(|i| id(i, 8)).collect()),
    );
    diagnose_cap(
        "ruled-out id",
        with(|d| d.ruled_out[0] = s(MAX_CAUSE_ID, 'c')),
        with(|d| d.ruled_out[0] = s(MAX_CAUSE_ID + 1, 'c')),
    );
    diagnose_cap(
        "matched literals",
        with(|d| d.literals = (0..MAX_LITERALS).map(|i| format!("lit {i}")).collect()),
        with(|d| d.literals = (0..=MAX_LITERALS).map(|i| format!("lit {i}")).collect()),
    );
    diagnose_cap(
        "matched literal",
        with(|d| d.literals[0] = s(MAX_LITERAL, 'l')),
        with(|d| d.literals[0] = s(MAX_LITERAL + 1, 'l')),
    );
    // A log line is no literal: a line break, an empty literal, the same literal twice.
    for bad in [
        with(|d| d.literals[0] = "bind failed\n".into()),
        with(|d| d.literals[0] = String::new()),
        with(|d| d.literals = vec!["x".into(), "x".into()]),
        with(|d| d.checks[1].id = d.checks[0].id.clone()),
        with(|d| d.ruled_out[1] = d.ruled_out[0].clone()),
        with(|d| d.fingerprint.subject = "Agent".into()),
    ] {
        assert!(AgentOp::Diagnose(bad.clone()).encode().is_err(), "{bad:?}");
        assert!(AgentOp::decode(&hand_diagnose(&bad)).is_err(), "{bad:?}");
    }
    // The fixed-width keys, by hand: req_id of 7 and 9 bytes, severity 3.
    let d = typical();
    for (key, value) in [
        (0, bs(&REQ[..7])),
        (0, bs(&[REQ.to_vec(), vec![0]].concat())),
        (2, u(3)),
    ] {
        let mut pairs = diagnose_pairs(&d);
        pairs[key].1 = value;
        assert!(matches!(
            AgentOp::decode(&payload(0x01, map_of(&pairs))),
            Err(DecodeError::Field(_))
        ));
    }

    diagnosis_cap(
        "hub release",
        with_reply(|d| d.release = s(MAX_RELEASE, '2')),
        with_reply(|d| d.release = s(MAX_RELEASE + 1, '2')),
    );
    diagnosis_cap(
        "cause_id",
        with_reply(|d| d.cause_id = s(MAX_CAUSE_ID, 'c')),
        with_reply(|d| d.cause_id = s(MAX_CAUSE_ID + 1, 'c')),
    );
    diagnosis_cap(
        "checks_satisfied",
        with_reply(|d| d.checks_satisfied = MAX_PER_MILLE),
        with_reply(|d| d.checks_satisfied = MAX_PER_MILLE + 1),
    );
    diagnosis_cap(
        "agreement",
        with_reply(|d| d.agreement = 3),
        with_reply(|d| d.agreement = 4),
    );
    diagnosis_cap(
        "actions",
        with_reply(|d| d.actions = vec![restart("agent"); MAX_ACTIONS]),
        with_reply(|d| d.actions = vec![restart("agent"); MAX_ACTIONS + 1]),
    );
    // One action of exactly 80 B, then 81 B.
    assert_eq!(hand_action(&sized(45)).len(), MAX_ACTION);
    assert_eq!(hand_action(&sized(46)).len(), MAX_ACTION + 1);
    diagnosis_cap(
        "an action's size",
        with_reply(|d| d.actions = vec![sized(45)]),
        with_reply(|d| d.actions = vec![sized(46)]),
    );
    diagnosis_cap(
        "narrative",
        with_reply(|d| d.narrative = s(MAX_NARRATIVE, 'n')),
        with_reply(|d| d.narrative = s(MAX_NARRATIVE + 1, 'n')),
    );
    // Never free text in an argument; the narrative is one line.
    for bad in [
        with_reply(|d| {
            d.actions = vec![WireAction {
                action: "advise".into(),
                target: String::new(),
                args: BTreeMap::from([("text".into(), ArgValue::Word("restart it".into()))]),
            }]
        }),
        with_reply(|d| d.actions[0].target = "the agent".into()),
        with_reply(|d| d.narrative = "one\ntwo".into()),
    ] {
        assert!(AgentOp::Diagnosis(bad.clone()).encode().is_err(), "{bad:?}");
        assert!(AgentOp::decode(&hand_diagnosis(&bad)).is_err(), "{bad:?}");
    }

    // A refusal's reason: 1 to 6.
    for n in [0, 7] {
        let bytes = payload(0x03, map_of(&int_pairs(vec![bs(&REQ), u(n)])));
        assert!(matches!(
            AgentOp::decode(&bytes),
            Err(DecodeError::Field(_))
        ));
    }
}

#[test]
fn codec_carries_a_respins_release_both_ways() {
    for release in ["2026.12.24", "2026.12.24.2", "2026.12.24.999"] {
        let calver: node111::calver::Calver = release.parse().expect("a calver");
        assert_eq!(calver.canonical(), release);
        for op in [
            AgentOp::Diagnose(with(|d| d.release = calver.canonical())),
            AgentOp::Diagnosis(with_reply(|d| d.release = calver.canonical())),
        ] {
            let bytes = op.encode().unwrap_or_else(|e| panic!("{release}: {e}"));
            assert_eq!(AgentOp::decode(&bytes), Ok(op), "{release}");
        }
    }
}

#[test]
fn codec_refuses_a_line_that_misleads() {
    // A second line, a terminal's escape, a reordering, a character drawn as nothing.
    let hidden = "\u{1b}\u{85}\u{ad}\u{200b}\u{200f}\u{2028}\u{2029}\u{202e}\u{2066}\u{2069}\u{feff}\u{e0041}";
    for c in hidden.chars() {
        let line = format!("port{c}taken");
        let ask = with(|d| d.literals[0] = line.clone());
        let answer = with_reply(|d| d.narrative = line.clone());
        let case = c.escape_unicode();
        assert!(
            matches!(
                AgentOp::Diagnose(ask.clone()).encode(),
                Err(EncodeError::Field(_))
            ),
            "{case}: a literal encoded"
        );
        assert!(
            matches!(
                AgentOp::decode(&hand_diagnose(&ask)),
                Err(DecodeError::Field(_))
            ),
            "{case}: a literal decoded"
        );
        assert!(
            matches!(
                AgentOp::Diagnosis(answer.clone()).encode(),
                Err(EncodeError::Field(_))
            ),
            "{case}: a narrative encoded"
        );
        assert!(
            matches!(
                AgentOp::decode(&hand_diagnosis(&answer)),
                Err(DecodeError::Field(_))
            ),
            "{case}: a narrative decoded"
        );
    }
    // Text is not ASCII only: accents, right-to-left letters, an ideograph.
    let line = "Le port est déjà pris: المنفذ مشغول, 端口被占用.";
    for op in [
        AgentOp::Diagnose(with(|d| d.literals[0] = "déjà pris".into())),
        AgentOp::Diagnosis(with_reply(|d| d.narrative = line.into())),
    ] {
        assert_eq!(AgentOp::decode(&enc(op.clone())), Ok(op));
    }
}

#[test]
fn codec_refuses_what_a_record_holds_and_the_wire_cannot() {
    let of_component = |n: usize| {
        let id = s(n, 'c');
        let fp = Fingerprint::component(&id, "child_exit").expect("a component's fingerprint");
        let wire = WireFingerprint::of(&fp);
        assert_eq!(wire.subject, id, "copied whole");
        AgentOp::Diagnose(with(|d| d.fingerprint = wire))
    };
    let at_cap = of_component(MAX_SUBJECT);
    assert_eq!(AgentOp::decode(&enc(at_cap.clone())), Ok(at_cap));
    for n in [MAX_SUBJECT + 1, 40] {
        let Err(EncodeError::Field(what)) = of_component(n).encode() else {
            panic!("a component id of {n} B encoded");
        };
        assert!(what.starts_with("diagnose key 1: a subject"), "{what}");
    }
    // A record's 16 ruled-out causes: the sender picks 8, the codec never does.
    let ids: Vec<String> = (0..MAX_CAUSES).map(|i| id(i, 8)).collect();
    let Err(EncodeError::Field(what)) =
        AgentOp::Diagnose(with(|d| d.ruled_out = ids.clone())).encode()
    else {
        panic!("{MAX_CAUSES} ruled-out ids encoded");
    };
    assert!(what.starts_with("diagnose key 8"), "{what}");
    enc(AgentOp::Diagnose(with(|d| {
        d.ruled_out = ids[..MAX_RULED_OUT].to_vec()
    })));
}

// ---------------------------------------------------------------- req_id and the size

#[test]
fn codec_req_id_is_eight_bytes_from_the_os_random_source() {
    let a = ReqId::mint().expect("the OS random source");
    let b = ReqId::mint().expect("the OS random source");
    assert_eq!(a.as_bytes().len(), REQ_ID_LEN);
    assert_ne!(a, b, "two ids from the OS random source");
    let request = Diagnose {
        req_id: a,
        ..typical()
    };
    let bytes = enc(AgentOp::Diagnose(request));
    assert_eq!(&bytes[3..5], &[0x00, 0x48], "key 0, a byte string of 8");
    assert_eq!(&bytes[5..13], a.as_bytes());
    assert_eq!(AgentOp::decode(&bytes).expect("reads").req_id(), &a);
}

#[test]
fn codec_full_diagnose_size() {
    let full_len = enc(AgentOp::Diagnose(full())).len();
    let typical_len = enc(AgentOp::Diagnose(typical())).len();
    let reply_full = enc(AgentOp::Diagnosis(Diagnosis {
        release: s(MAX_RELEASE, '9'),
        cause_id: s(MAX_CAUSE_ID, 'c'),
        checks_satisfied: MAX_PER_MILLE,
        actions: vec![sized(45); MAX_ACTIONS],
        narrative: s(MAX_NARRATIVE, 'n'),
        ..reply()
    }))
    .len();
    let reply_typical = enc(AgentOp::Diagnosis(reply())).len();
    let refusal = enc(AgentOp::Refuse(refuse(RefuseReason::Busy))).len();
    println!(
        "G23 (1) sizes: diagnose full (every key at its cap) {full_len} B, typical {typical_len} B \
         (R07g2 F4 estimate 450-600 B); diagnosis full {reply_full} B, typical {reply_typical} B \
         (estimate 400-600 B); refuse {refusal} B (cap {MAX_REFUSE} B)"
    );
    assert_eq!(
        full_len, 860,
        "every cap of §12.1, the reason at 32 B and the release at 14 B"
    );
    assert!(full_len <= MAX_PAYLOAD);
    assert!(reply_full <= MAX_PAYLOAD);
    assert_eq!(refusal, 15);
}
