//! What the stub `111d`s of `daemon_tools.rs`, `layer6_tools.rs`,
//! `layer7_tools.rs`, `task_engine.rs` and `chat_loop.rs` answer, and the
//! proposals the agent files, one body a file.
//! `4-interface/ui/test/agent-fixtures.test.ts` holds every file to
//! `4-interface/api/openapi.yaml`, so what is on disk is what `111d` may
//! answer. The name says what a file is held to: `<operationId>[.<case>]` that
//! operation's response, `<operationId>.<status>` and `Problem.<status>` a
//! refusal, `Proposal.<kind>` a proposal as it stands on disk, `health` the
//! body of `GET /health`, the one route outside `/api/v1`.
//!
//! Free text holds injection text wherever a stranger could have written it.
//! A test derives its own case from a file, and nothing holds that one to the
//! contract again: [`set`] keeps every key and JSON type as they were, and
//! whatever else `111d` would not send (a key, a type, a word outside a closed
//! vocabulary) goes in through [`off_contract`], by that name. A `200` typed
//! by hand is one the agent must refuse; the test above lists them.
#![allow(dead_code)]

use std::net::TcpStream;

use serde_json::Value;

use crate::common::respond;

macro_rules! files {
    ($($name:literal),+ $(,)?) => {
        &[$((
            $name,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/daemon/",
                $name,
                ".json"
            )),
        )),+]
    };
}

const FILES: &[(&str, &str)] = files![
    "Problem.401",
    "Problem.404",
    "Proposal.bridge_edge",
    "Proposal.bridge_message",
    "Proposal.chat",
    "Proposal.device",
    "Proposal.diagnose",
    "Proposal.message",
    "Proposal.patch",
    "Proposal.propose",
    "Proposal.relay",
    "Proposal.storage",
    "getContact.404",
    "getDevice.404",
    "getFabric",
    "getForeignConversation",
    "getForeignConversation.404",
    "getRelay",
    "getRepairIncident.404",
    "getServiceLog",
    "getServiceLog.none",
    "getThread",
    "getThread.404",
    "getTransport",
    "health",
    "listBridgeEdges",
    "listContacts",
    "listDevices",
    "listForeignConversations.404",
    "listForeignConversations.deltachat",
    "listForeignConversations.lxmf",
    "listForeignConversations.meshtastic",
    "listNearby",
    "listNearby.hub",
    "listNetworks",
    "listRepairIncidents",
    "listThreads",
];

/// The body in `<name>.json`.
pub fn body(name: &str) -> Value {
    let (_, text) = FILES
        .iter()
        .find(|(n, _)| *n == name)
        .unwrap_or_else(|| panic!("no fixture {name}"));
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// The row of `body(name)[list]` whose `key` is `id`: what the operation that
/// reads one record answers, with the schema of the list's rows.
pub fn row(name: &str, list: &str, key: &str, id: &str) -> Option<Value> {
    let mut v = body(name);
    let rows = v[list].as_array_mut().expect("a list");
    let at = rows.iter().position(|r| r[key] == id)?;
    Some(rows.remove(at))
}

/// Puts `value` at `pointer`, in the shape of what the fixture has there: the
/// same JSON type and, at every depth, the same keys (an item of a list those
/// of one of the items that were in it). So it renames no key, adds none and
/// leaves none out. It cannot see a closed vocabulary.
pub fn set(v: &mut Value, pointer: &str, value: impl Into<Value>) {
    let (at, value) = (v.pointer_mut(pointer), value.into());
    let at = at.unwrap_or_else(|| panic!("the fixture has no {pointer}"));
    assert!(
        same_shape(at, &value),
        "{pointer} of the fixture is {at}: {value} has another shape"
    );
    *at = value;
}

fn same_shape(was: &Value, now: &Value) -> bool {
    match (was, now) {
        (Value::Object(was), Value::Object(now)) => {
            was.len() == now.len()
                && now
                    .iter()
                    .all(|(k, v)| was.get(k).is_some_and(|was| same_shape(was, v)))
        }
        (Value::Array(was), Value::Array(now)) => now.iter().all(|v| {
            // An empty list says as much of its items as a null of its value.
            was.iter().any(|was| same_shape(was, v))
                || was.is_empty() && same_shape(&Value::Null, v)
        }),
        // A null may stand for any one word or number.
        (Value::Null, now) => !now.is_object() && !now.is_array(),
        _ => std::mem::discriminant(was) == std::mem::discriminant(now),
    }
}

/// Puts into the object or the list at `pointer` what [`set`] refuses: `key`
/// with `value`, or `value` as the last item. For what a tool must hold
/// against although no `111d` of ours sends it, and for the keys of an object
/// the contract leaves open.
pub fn off_contract(v: &mut Value, pointer: &str, key: &str, value: impl Into<Value>) {
    match v.pointer_mut(pointer) {
        Some(Value::Object(o)) => drop(o.insert(key.to_string(), value.into())),
        Some(Value::Array(a)) => a.push(value.into()),
        _ => panic!("the fixture has no {pointer}"),
    }
}

/// Answers `200` with `v`.
pub fn answer(stream: &mut TcpStream, v: &Value) {
    respond(stream, 200, "OK", "application/json", &v.to_string());
}

/// Answers with the problem in `<name>.json`, under the status it carries.
pub fn refuse(stream: &mut TcpStream, name: &str) {
    let v = body(name);
    let status = v["status"].as_u64().expect("a status") as u16;
    respond(
        stream,
        status,
        "Refused",
        "application/problem+json",
        &v.to_string(),
    );
}

/// `p`, a proposal as the agent wrote it, is `<name>.json` but for the ids and
/// the time, which only look alike.
pub fn assert_proposal(p: &Value, name: &str) {
    let mut want = body(name);
    // Digits as `0`, the fraction of a second (of any length) left out.
    let shape = |v: &Value| -> String {
        let text = v.as_str().unwrap_or("null");
        let zeros = text.replace(|c: char| c.is_ascii_hexdigit(), "0");
        match zeros.split_once('.') {
            Some((time, fraction)) => format!("{time}{}", fraction.trim_start_matches('0')),
            None => zeros,
        }
    };
    for key in ["id", "task_id", "created_at"] {
        assert_eq!(shape(&p[key]), shape(&want[key]), "{key} of {p}");
        want[key] = p[key].clone();
    }
    assert_eq!(p, &want);
}
