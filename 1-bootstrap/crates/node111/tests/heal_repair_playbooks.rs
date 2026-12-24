//! Layer 9 row K3: what the shipped repair playbooks (`0-knowledge/playbooks/`) tell a person or
//! file (`9-evolution/README.md` §3.5, §6.2, §6.3). That each one loads is `heal_playbooks`'.

use node111::daemon::heal::action::Action;
use node111::daemon::heal::playbook::grammar::{self, Playbook, Predicate, Severity};
use std::path::PathBuf;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../0-knowledge/playbooks")
}

/// Every `repair-*.md`: its name, text and parsed block.
fn playbooks() -> Vec<(String, String, Playbook)> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir()).expect("the playbook folder") {
        let name = e
            .expect("an entry")
            .file_name()
            .into_string()
            .expect("utf-8");
        if name.starts_with("repair-") {
            let text = std::fs::read_to_string(dir().join(&name)).expect("a playbook");
            let p = grammar::parse_document(&text).unwrap_or_else(|e| panic!("{name}: {e:?}"));
            out.push((name, text, p));
        }
    }
    assert!(!out.is_empty());
    out
}

fn one(file: &str) -> (String, Playbook) {
    let (_, text, p) = playbooks()
        .into_iter()
        .find(|(n, _, _)| n == file)
        .unwrap_or_else(|| panic!("no {file}"));
    (text, p)
}

fn steps(p: &Playbook) -> Vec<String> {
    p.causes
        .iter()
        .filter_map(|c| match &c.action {
            Action::HumanStep { steps } => Some(steps.steps().to_vec()),
            _ => None,
        })
        .flatten()
        .collect()
}

fn advice_only(p: &Playbook) -> bool {
    p.causes
        .iter()
        .all(|c| matches!(c.action, Action::Advise { .. }))
}

#[test]
fn a_termux_step_running_111_sources_the_node_profile() {
    // a plain Termux shell has neither `111` on PATH nor NODE111_ROOT
    for (name, _, p) in playbooks() {
        for s in steps(&p) {
            if s.contains("Termux run `") && s.contains("111 ") {
                assert!(
                    s.contains("run `. $PREFIX/var/lib/111/profile.env && 111 "),
                    "{name}: {s}"
                );
            }
        }
    }
}

#[test]
fn a_restore_step_says_the_link_key_is_discarded_first() {
    let (text, p) = one("repair-identity-no-identity.md");
    let s = steps(&p);
    let at = |word: &str| s.iter().position(|x| x.contains(word)).expect(word);
    assert!(at("discards the paired-hub link key") < at("111 identity restore"));
    let undo = &text[text.find("### Undo").expect("Undo")..];
    assert!(undo.contains("link key"), "{undo}");
}

#[test]
fn no_playbook_reads_the_incident_count_as_time_waited() {
    // `count` is every occurrence since the record first opened (§3.4)
    fn repeats(t: &Predicate) -> bool {
        match t {
            Predicate::IncidentCountAtLeast { n } => n.0 > 1,
            Predicate::All { of } | Predicate::Any { of } => of.iter().any(repeats),
            Predicate::Not { of } => repeats(of),
            _ => false,
        }
    }
    for (name, _, p) in playbooks() {
        assert!(!p.checks.iter().any(|c| repeats(&c.test)), "{name}");
    }
    assert!(advice_only(&one("repair-model-health-503.md").1));
}

#[test]
fn a_missing_counter_floor_never_advises_an_older_file() {
    let (_, p) = one("repair-identity-restore-pending.md");
    for c in &p.causes {
        let Action::Advise { text } = &c.action else {
            panic!("{}: not advice", c.id);
        };
        let text = format!("{text:?}");
        assert!(text.contains("never an older copy"), "{text}");
        assert!(!text.contains("from your own backup"), "{text}");
    }
}

#[test]
fn only_the_spec_s_conditions_are_declared_critical() {
    // §3.5: `revert_failed`, a daemon crash loop, `no_identity`, an unopenable store
    let mut critical: Vec<String> = playbooks()
        .into_iter()
        .filter(|(_, _, p)| p.severity == Severity::Critical)
        .map(|(n, _, _)| n)
        .collect();
    critical.sort();
    assert_eq!(
        critical,
        [
            "repair-heal-revert-failed.md",
            "repair-heal-store-unavailable.md",
            "repair-identity-no-identity.md",
        ]
    );
}

#[test]
fn the_radio_playbook_proposes_no_restart() {
    // no predicate reads which process the radio is bound to (§6.2)
    assert!(advice_only(&one("repair-radio-stack-down.md").1));
}

#[test]
fn the_any_playbook_names_no_incident_subject_any() {
    // `any` is the `[match]` wildcard; an incident's subject is the component's id (§3.4)
    let (text, _) = one("repair-any-child-exit.md");
    assert!(!text.contains("incident for `any`"));
}
