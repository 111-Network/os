//! Layer 9 (`9-evolution/README.md` §3.3 rules 2 and 4; §20 G19 (3), the witness half; row L1):
//! `111 heal-witness`, run as the real binary the unit's `ExecStopPost=` runs, on a temp
//! `NODE111_ROOT`, with the variables systemd sets for `ExecStopPost=` (systemd.exec(5):
//! `SERVICE_RESULT`, `EXIT_CODE`, `EXIT_STATUS`) standing in for the service manager.
//!
//! Row D12 (§3.3 rules 1, 5 and 7; G19 (3), (4) and (10)): the daemon's start step over a temp node
//! root, unit, hook and boot id, its facts recorded in a real `ApiState`'s incident table. Only the
//! recovery window is shortened.

use node111::daemon::dashboard::api_v1::events::Frame;
use node111::daemon::dashboard::{ApiConfig, ApiState, DashboardState};
use node111::daemon::heal::observer::{Table, Tick};
use node111::daemon::heal::witness::{
    self, InboxLine, LineClass, Places, Run, StartFacts, WitnessAt,
};
use node111::daemon::DaemonLayout;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, RwLock};
use std::time::Duration;

/// `linux/capability.h`: the two capabilities that let root open a directory whatever its mode.
const CAP_DAC_OVERRIDE: libc::c_ulong = 1;
const CAP_DAC_READ_SEARCH: libc::c_ulong = 2;

/// A node root with `state/heal/` as `111d` creates it at its first start (0700).
fn node_root() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("state/heal");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    root
}

fn inbox(root: &Path) -> PathBuf {
    root.join("state/heal/inbox")
}

/// `111 <args>` with exactly the service-manager variables `vars` (inherited ones removed).
fn command(root: &Path, args: &[&str], vars: &[(&str, &[u8])]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_111"));
    cmd.args(args).env("NODE111_ROOT", root);
    for k in ["SERVICE_RESULT", "EXIT_CODE", "EXIT_STATUS"] {
        cmd.env_remove(k);
    }
    for (k, v) in vars {
        cmd.env(k, OsStr::from_bytes(v));
    }
    cmd
}

fn run(root: &Path, args: &[&str], vars: &[(&str, &[u8])]) -> Output {
    command(root, args, vars).output().unwrap()
}

/// The entries of `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// `111 heal-witness` with these variables; it must exit 0, whatever happened (§3.3 rule 2).
fn witness(root: &Path, vars: &[(&str, &[u8])]) -> Output {
    let out = run(root, &["heal-witness"], vars);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    out
}

/// A run that wrote its line: nothing on stderr either.
fn witness_ok(root: &Path, vars: &[(&str, &[u8])]) {
    let out = witness(root, vars);
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn lines(root: &Path) -> Vec<String> {
    std::fs::read_to_string(inbox(root))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

/// The `boot` field every line must carry: the kernel's boot id without its dashes, or `-`.
fn boot() -> String {
    let raw = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
    let hex: String = raw.trim_end().chars().filter(|&c| c != '-').collect();
    if raw.trim_end().len() == 36 && hex.len() == 32 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        hex.to_ascii_lowercase()
    } else {
        "-".to_string()
    }
}

/// §3.3 rule 4's grammar: `v1 boot=<32 hex|-> result=<word ≤16> code=<≤3 digits|-> signal=<≤3
/// digits|->`, ASCII, at most 96 B.
fn grammar_ok(line: &str) -> bool {
    let digits =
        |v: &str| v == "-" || ((1..=3).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_digit()));
    let parts: Vec<&str> = line.split(' ').collect();
    line.len() <= 96
        && line.bytes().all(|b| (0x20..=0x7e).contains(&b))
        && parts.len() == 5
        && parts[0] == "v1"
        && parts[1].strip_prefix("boot=").is_some_and(|v| {
            v == "-"
                || (v.len() == 32
                    && v.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        })
        && parts[2].strip_prefix("result=").is_some_and(|v| {
            (1..=16).contains(&v.len())
                && v.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        && parts[3].strip_prefix("code=").is_some_and(digits)
        && parts[4].strip_prefix("signal=").is_some_and(digits)
}

/// G19 (3): `SERVICE_RESULT=signal EXIT_STATUS=KILL` reads `signal=9`, as do systemd's own
/// `EXIT_CODE=killed` and a watchdog's `dumped` `ABRT` (6).
#[test]
fn a_signal_name_is_written_as_its_number() {
    let root = node_root();
    witness_ok(
        root.path(),
        &[("SERVICE_RESULT", b"signal"), ("EXIT_STATUS", b"KILL")],
    );
    witness_ok(
        root.path(),
        &[
            ("SERVICE_RESULT", b"signal"),
            ("EXIT_CODE", b"killed"),
            ("EXIT_STATUS", b"KILL"),
        ],
    );
    witness_ok(
        root.path(),
        &[
            ("SERVICE_RESULT", b"watchdog"),
            ("EXIT_CODE", b"dumped"),
            ("EXIT_STATUS", b"ABRT"),
        ],
    );
    let b = boot();
    assert_eq!(
        lines(root.path()),
        [
            format!("v1 boot={b} result=signal code=- signal=9"),
            format!("v1 boot={b} result=signal code=- signal=9"),
            format!("v1 boot={b} result=watchdog code=- signal=6"),
        ]
    );
    let mode = std::fs::metadata(inbox(root.path()))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600, "J2: 0600");
}

/// G19 (3): the line a `111d` exit with status 75 leaves (a store verb held `node/lock`) is written
/// as such, `result=exit-code code=75`; a clean exit as `result=success code=0`.
#[test]
fn result_exit_code_75_is_written_as_such() {
    let root = node_root();
    witness_ok(
        root.path(),
        &[
            ("SERVICE_RESULT", b"exit-code"),
            ("EXIT_CODE", b"exited"),
            ("EXIT_STATUS", b"75"),
        ],
    );
    witness_ok(
        root.path(),
        &[
            ("SERVICE_RESULT", b"success"),
            ("EXIT_CODE", b"exited"),
            ("EXIT_STATUS", b"0"),
        ],
    );
    let b = boot();
    assert_eq!(
        lines(root.path()),
        [
            format!("v1 boot={b} result=exit-code code=75 signal=-"),
            format!("v1 boot={b} result=success code=0 signal=-"),
        ]
    );
}

/// §3.3 rule 2: a signal name the compiled table lacks is written `-`, the line still written.
#[test]
fn an_unknown_signal_name_is_a_dash() {
    let root = node_root();
    for status in [&b"RTMIN+3"[..], b"NOSUCHSIG", b"kill"] {
        witness_ok(
            root.path(),
            &[
                ("SERVICE_RESULT", b"signal"),
                ("EXIT_CODE", b"killed"),
                ("EXIT_STATUS", status),
            ],
        );
    }
    let b = boot();
    assert_eq!(
        lines(root.path()),
        vec![format!("v1 boot={b} result=signal code=- signal=-"); 3]
    );
}

/// G19 (3), J2: 300 exits leave the newest 256 lines, in order, 0600, and no temp file.
#[test]
fn three_hundred_runs_leave_the_newest_256_lines() {
    let root = node_root();
    for i in 0..300 {
        let result = format!("r{i}");
        let status = (i % 256).to_string();
        witness_ok(
            root.path(),
            &[
                ("SERVICE_RESULT", result.as_bytes()),
                ("EXIT_CODE", b"exited"),
                ("EXIT_STATUS", status.as_bytes()),
            ],
        );
    }
    let all = lines(root.path());
    assert_eq!(all.len(), 256);
    let b = boot();
    for (n, line) in all.iter().enumerate() {
        let i = n + 44;
        assert_eq!(
            *line,
            format!("v1 boot={b} result=r{i} code={} signal=-", i % 256)
        );
    }
    let mode = std::fs::metadata(inbox(root.path()))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(
        names(&root.path().join("state/heal")),
        ["inbox"],
        "only the inbox: no temp file stays"
    );
}

/// Review of row L1 (§3.3 rule 4's bound, carried to the inbox's temp files): a witness killed
/// between its temp file's create and its rename (here by SIGXFSZ, its `RLIMIT_FSIZE` 16 B, below
/// any line; in the field a power cut or the stop timeout's kill) leaves `.inbox.tmp-<pid>-0` and
/// no line. The next run removes it before it writes, so at most one ever stays, and a whole run
/// leaves the inbox only.
#[test]
fn a_temp_file_a_killed_run_left_goes_with_the_next_run() {
    let root = node_root();
    let dir = root.path().join("state/heal");
    let vars: &[(&str, &[u8])] = &[("SERVICE_RESULT", b"signal"), ("EXIT_STATUS", b"KILL")];
    witness_ok(root.path(), vars);
    for _ in 0..3 {
        let mut cmd = command(root.path(), &["heal-witness"], vars);
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        // SAFETY: setrlimit(2) is async-signal-safe; the closure touches only its own stack.
        unsafe {
            cmd.pre_exec(|| {
                for (resource, limit) in [(libc::RLIMIT_CORE, 0), (libc::RLIMIT_FSIZE, 16)] {
                    let rl = libc::rlimit {
                        rlim_cur: limit,
                        rlim_max: limit,
                    };
                    if libc::setrlimit(resource, &rl) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let child = cmd.spawn().unwrap();
        let pid = child.id();
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.signal(), Some(libc::SIGXFSZ), "{out:?}");
        assert_eq!(
            names(&dir),
            [format!(".inbox.tmp-{pid}-0"), "inbox".to_string()],
            "the killed run's temp file, the earlier one's gone"
        );
    }
    witness_ok(root.path(), vars);
    assert_eq!(names(&dir), ["inbox"]);
    let line = format!("v1 boot={} result=signal code=- signal=9", boot());
    assert_eq!(lines(root.path()), [line.clone(), line]);
}

/// Review of row L1: a step that fails after the rename landed, the directory's fsync, leaves the
/// line in the inbox, and the stderr line says so, never "unchanged". `state/heal/` 0300: the
/// witness can create and rename in it but not open it; as root the child first drops
/// CAP_DAC_OVERRIDE and CAP_DAC_READ_SEARCH from its bounding set, so the root it execs has neither.
#[test]
fn a_line_whose_directory_cannot_be_synced_is_reported_in() {
    let root = node_root();
    let dir = root.path().join("state/heal");
    let vars: &[(&str, &[u8])] = &[("SERVICE_RESULT", b"signal"), ("EXIT_STATUS", b"KILL")];
    let mut cmd = command(root.path(), &["heal-witness"], vars);
    // SAFETY: geteuid(2) cannot fail and touches no memory.
    if unsafe { libc::geteuid() } == 0 {
        // SAFETY: prctl(2) is async-signal-safe; the closure touches only its own stack.
        unsafe {
            cmd.pre_exec(|| {
                for cap in [CAP_DAC_OVERRIDE, CAP_DAC_READ_SEARCH] {
                    let zero: libc::c_ulong = 0;
                    if libc::prctl(libc::PR_CAPBSET_DROP, cap, zero, zero, zero) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
    }
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o300)).unwrap();
    let out = cmd.output();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let out = match out {
        Err(e) if e.raw_os_error() == Some(libc::EPERM) => {
            eprintln!("skipped: this root cannot drop CAP_DAC_OVERRIDE ({e})");
            return;
        }
        out => out.unwrap(),
    };
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("the line is in state/heal/inbox"), "{err}");
    assert!(!err.contains("unchanged"), "{err}");
    assert_eq!(
        lines(root.path()),
        [format!("v1 boot={} result=signal code=- signal=9", boot())]
    );
}

/// §3.3 rule 4: every line is at most 96 B with each field at its maximum (84 B: the renderer with
/// both numbers at 3 digits; the verb with the longest values systemd can pass), and hostile values
/// (too long, free text, a second line, non-UTF-8 bytes) still write one line of the grammar.
#[test]
fn every_line_is_at_most_96_bytes_with_each_field_at_its_maximum() {
    use node111::heal_witness::{BootId, Facts, ResultWord, LINE_MAX};
    let max = Facts {
        boot: BootId::parse(b"ffffffff-ffff-ffff-ffff-ffffffffffff\n"),
        result: ResultWord::parse(b"abcdefghijklmnop"),
        code: Some(255),
        signal: Some(255),
    };
    assert_eq!(max.line().len(), 84);
    assert!(max.line().len() <= LINE_MAX && grammar_ok(&max.line()));

    let root = node_root();
    let long = vec![b'a'; 4096];
    let cases: [&[(&str, &[u8])]; 9] = [
        &[
            ("SERVICE_RESULT", b"abcdefghijklmnop"),
            ("EXIT_CODE", b"exited"),
            ("EXIT_STATUS", b"255"),
        ],
        &[
            ("SERVICE_RESULT", b"start-limit-hit"),
            ("EXIT_CODE", b"killed"),
            ("EXIT_STATUS", b"VTALRM"),
        ],
        &[
            ("SERVICE_RESULT", b"core-dump"),
            ("EXIT_CODE", b"dumped"),
            ("EXIT_STATUS", b"64"),
        ],
        &[
            ("SERVICE_RESULT", b"abcdefghijklmnopq"),
            ("EXIT_CODE", b"exited"),
            ("EXIT_STATUS", b"2550"),
        ],
        &[
            ("SERVICE_RESULT", &long),
            ("EXIT_CODE", &long),
            ("EXIT_STATUS", &long),
        ],
        &[
            (
                "SERVICE_RESULT",
                b"success\nv1 boot=- result=success code=0 signal=-",
            ),
            ("EXIT_STATUS", b"9\n"),
        ],
        &[
            ("SERVICE_RESULT", b"exit code"),
            ("EXIT_STATUS", b"TERM signal=9"),
        ],
        &[
            ("SERVICE_RESULT", b"succ\xff\xfe"),
            ("EXIT_CODE", b"\xff"),
            ("EXIT_STATUS", b"K\xc3\xa9LL"),
        ],
        &[("SERVICE_RESULT", b"")],
    ];
    for (n, vars) in cases.iter().enumerate() {
        witness_ok(root.path(), vars);
        assert_eq!(lines(root.path()).len(), n + 1, "one line per run");
    }
    let all = lines(root.path());
    for line in &all {
        assert!(line.len() <= 96 && grammar_ok(line), "{line:?}");
    }
    let b = boot();
    assert_eq!(
        all,
        [
            format!("v1 boot={b} result=abcdefghijklmnop code=255 signal=-"),
            format!("v1 boot={b} result=start-limit-hit code=- signal=26"),
            format!("v1 boot={b} result=core-dump code=- signal=64"),
            format!("v1 boot={b} result=- code=- signal=-"),
            format!("v1 boot={b} result=- code=- signal=-"),
            format!("v1 boot={b} result=- code=- signal=-"),
            format!("v1 boot={b} result=- code=- signal=-"),
            format!("v1 boot={b} result=- code=- signal=-"),
            format!("v1 boot={b} result=- code=- signal=-"),
        ]
    );
    let raw = std::fs::read(inbox(root.path())).unwrap();
    assert!(
        raw.iter()
            .all(|&b| b == b'\n' || (0x20..=0x7e).contains(&b)),
        "ASCII only"
    );
}

/// §3.3 rule 2: with `state/heal/` missing the verb exits 0 and writes no file (`111d` creates the
/// directory, never the witness); so with something else in its place, or an inbox it cannot
/// replace.
#[test]
fn state_heal_missing_exits_0_and_writes_no_file() {
    let vars: &[(&str, &[u8])] = &[("SERVICE_RESULT", b"signal"), ("EXIT_STATUS", b"KILL")];
    let empty = tempfile::tempdir().unwrap();
    let out = witness(empty.path(), vars);
    assert!(String::from_utf8_lossy(&out.stderr).contains("state/heal/ is missing"));
    assert_eq!(
        std::fs::read_dir(empty.path()).unwrap().count(),
        0,
        "no state/"
    );

    std::fs::create_dir(empty.path().join("state")).unwrap();
    witness(empty.path(), vars);
    assert_eq!(
        std::fs::read_dir(empty.path().join("state"))
            .unwrap()
            .count(),
        0,
        "no state/heal/"
    );

    std::fs::write(empty.path().join("state/heal"), b"").unwrap();
    let out = witness(empty.path(), vars);
    assert!(String::from_utf8_lossy(&out.stderr).contains("not a directory"));
    assert_eq!(std::fs::read(empty.path().join("state/heal")).unwrap(), b"");

    // an inbox the rename cannot replace (a directory): exit 0, nothing left behind
    let root = node_root();
    std::fs::create_dir(inbox(root.path())).unwrap();
    let out = witness(root.path(), vars);
    assert!(String::from_utf8_lossy(&out.stderr).contains("could not be written"));
    assert_eq!(names(&root.path().join("state/heal")), ["inbox"]);
    assert!(inbox(root.path()).is_dir());
}

/// §3.3 rule 2: not run by the service manager (`$SERVICE_RESULT` unset): exit 0, nothing written;
/// extra arguments are ignored, never a failure of the unit.
#[test]
fn without_service_result_nothing_is_written() {
    let root = node_root();
    let out = witness(root.path(), &[("EXIT_STATUS", b"KILL")]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("SERVICE_RESULT"));
    assert!(!inbox(root.path()).exists());

    let out = run(
        root.path(),
        &["heal-witness", "extra", "--flag"],
        &[("SERVICE_RESULT", b"success")],
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        lines(root.path()),
        [format!("v1 boot={} result=success code=- signal=-", boot())]
    );
}

/// Row L1: the verb is hidden, absent from the usage text, and routed all the same: `111
/// heal-witness` runs (status 0, its own note on stderr), never the unknown-subcommand error.
#[test]
fn the_verb_is_absent_from_the_usage_text() {
    let root = tempfile::tempdir().unwrap();
    for args in [&["help"][..], &["--help"], &[]] {
        let out = run(root.path(), args, &[]);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("USAGE:"), "{text}");
        assert!(
            !text.contains("heal-witness") && !text.contains("witness"),
            "{text}"
        );
    }
    let out = witness(root.path(), &[]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("heal-witness: $SERVICE_RESULT is unset"),
        "{err}"
    );
    assert!(!err.contains("unknown subcommand"), "{err}");
}

// ---------------------------------------------------------------- the daemon's start (row D12)

const UNIT: &str = include_str!("../../../systemd/111node.service");
const HOOK: &str = include_str!("../../../termux/sv/111node/finish");
const BOOT: &str = "f873725214f34204bca0aa8a822e4e08";
const OTHER_BOOT: &str = "0123456789abcdef0123456789abcdef";
const RELEASE: &str = "2026.10.12";

/// A node as the start step finds it: its witness in place, release [`RELEASE`] running, nothing
/// left by an earlier run.
struct Host {
    root: tempfile::TempDir,
    places: Places,
}

impl Host {
    fn new(witness: impl FnOnce(PathBuf) -> WitnessAt, text: &str) -> Host {
        let root = tempfile::tempdir().unwrap();
        let at = |name: &str| root.path().join(name);
        std::fs::write(at("witness"), text).unwrap();
        std::fs::write(at("boot_id"), "f8737252-14f3-4204-bca0-aa8a822e4e08\n").unwrap();
        std::os::unix::fs::symlink(at("releases").join(RELEASE), at("current")).unwrap();
        std::fs::create_dir_all(at("state/heal")).unwrap();
        let places = Places {
            layout: DaemonLayout {
                root: root.path().to_path_buf(),
                etc: at("etc"),
            },
            boot_id: at("boot_id"),
            witness: witness(at("witness")),
        };
        Host { root, places }
    }

    fn linux() -> Host {
        Host::new(WitnessAt::Unit, UNIT)
    }

    fn termux() -> Host {
        Host::new(WitnessAt::Hook, HOOK)
    }

    fn at(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn write(&self, name: &str, bytes: impl AsRef<[u8]>) {
        std::fs::write(self.at(name), bytes).unwrap();
    }

    fn left(&self, boot: &str, release: &str, clean: bool, starts: u32) -> String {
        let marker = format!(
            r#"{{"schema":1,"boot_id":"{boot}","release":"{release}","clean":{clean},"starts":{starts}}}"#
        );
        self.write("state/heal/run", &marker);
        marker
    }

    fn inbox(&self, lines: &[&str]) {
        let text: String = lines
            .iter()
            .map(|l| format!("v1 boot={BOOT} {l}\n"))
            .collect();
        self.write("state/heal/inbox", text);
    }

    fn journal(&self, version: &str, pending: bool, confirmed: bool) {
        let text = format!(
            r#"{{"schema":1,"pending":{pending},"version":"{version}","previous":"2026.10.01",
                "deadline_epoch":9,"health_confirmed":{confirmed}}}"#
        );
        self.write("state/update.json", text);
    }

    fn run(&self) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(self.at("state/heal/run")).unwrap()).unwrap()
    }

    fn start(&self) -> (Run, StartFacts) {
        witness::start(&self.places, |_| {})
    }

    /// The incidents a start opens.
    fn opens(&self) -> Vec<String> {
        let api = api(self.root.path());
        self.start().1.record(&api, &tick());
        held(&api)
    }
}

fn api(root: &Path) -> Arc<ApiState> {
    let layout = DaemonLayout {
        root: root.to_path_buf(),
        etc: root.join("etc"),
    };
    let mut cfg = ApiConfig::new(layout, false);
    cfg.persist_auth = false;
    ApiState::new(Arc::new(RwLock::new(DashboardState::new("t"))), cfg)
}

fn tick() -> Tick {
    Arc::new(|| 3)
}

/// `layer subject reason count state [evidence]…`
fn incident(i: &serde_json::Value) -> String {
    let word = |v: &serde_json::Value| v.as_str().unwrap().to_string();
    let fp = &i["fingerprint"];
    let mut out = format!(
        "{} {} {} {} {}",
        fp["layer"],
        word(&fp["subject"]),
        word(&fp["reason_code"]),
        i["count"],
        word(&i["state"])
    );
    for e in i["evidence"].as_array().unwrap() {
        out += &format!(" [{}: {}]", word(&e["ref"]), word(&e["excerpt"]));
    }
    out
}

fn records(api: &ApiState) -> Vec<serde_json::Value> {
    Table::of(api)
        .lock()
        .iter()
        .map(|i| serde_json::to_value(i).unwrap())
        .collect()
}

fn held(api: &ApiState) -> Vec<String> {
    records(api).iter().map(incident).collect()
}

/// §3.3 rule 5's first table, one line a start, under a clean marker.
#[test]
fn each_inbox_line_opens_what_its_table_says() {
    let unclean = "unclean_exit";
    for (host, line, reason) in [
        (Host::linux(), "result=success code=0 signal=-", None),
        (Host::linux(), "result=success code=- signal=15", None),
        (Host::termux(), "result=exit code=0 signal=-", None),
        (Host::linux(), "result=exit-code code=75 signal=-", None),
        (Host::termux(), "result=exit code=75 signal=-", None),
        (
            Host::linux(),
            "result=watchdog code=- signal=6",
            Some("watchdog_kill"),
        ),
        (
            Host::termux(),
            "result=signal code=- signal=9",
            Some("killed_by_os"),
        ),
        // the same words from the service manager: not Android's kill
        (
            Host::linux(),
            "result=signal code=- signal=9",
            Some(unclean),
        ),
        (
            Host::termux(),
            "result=signal code=- signal=11",
            Some(unclean),
        ),
        (
            Host::linux(),
            "result=exit-code code=1 signal=-",
            Some(unclean),
        ),
        (
            Host::linux(),
            "result=oom-kill code=- signal=9",
            Some(unclean),
        ),
        (
            Host::linux(),
            "result=timeout code=- signal=9",
            Some(unclean),
        ),
        (
            Host::termux(),
            "result=exit code=101 signal=-",
            Some(unclean),
        ),
        (Host::linux(), "result=- code=- signal=-", Some(unclean)),
    ] {
        host.left(BOOT, RELEASE, true, 3);
        host.inbox(&[line]);
        let want: Vec<String> = reason
            .map(|r| format!("1 111d {r} 1 open [state/heal/inbox: v1 boot={BOOT} {line}]"))
            .into_iter()
            .collect();
        assert_eq!(host.opens(), want, "{line}");
    }
}

/// One event, one incident: each line alone, the evidence of a fingerprint its newest line; a
/// refused `node/lock` is kept with its code and never counted.
#[test]
fn a_whole_inbox_is_classified_line_by_line() {
    let host = Host::linux();
    let last = "result=exit-code code=2 signal=-";
    host.inbox(&[
        "result=exit-code code=1 signal=-",
        "result=success code=0 signal=-",
        "result=watchdog code=- signal=6",
        "result=exit-code code=75 signal=-",
        last,
    ]);
    // the run those lines tell of: one of them is its own
    host.left(BOOT, RELEASE, false, 3);
    let (_, facts) = host.start();
    let kept: Vec<&InboxLine> = facts
        .lines
        .iter()
        .filter(|l| l.class(false) == LineClass::Held)
        .collect();
    assert_eq!(kept.len(), 1);
    assert_eq!(
        kept[0].text(),
        format!("v1 boot={BOOT} result=exit-code code=75 signal=-")
    );
    assert_eq!(
        host.opens(),
        [
            format!("1 111d unclean_exit 2 open [state/heal/inbox: v1 boot={BOOT} {last}]"),
            format!(
                "1 111d watchdog_kill 1 open [state/heal/inbox: v1 boot={BOOT} result=watchdog code=- signal=6]"
            ),
        ]
    );
    // J2: the inbox stays until the fold clears it
    assert_eq!(lines(host.root.path()).len(), 5);
}

/// §3.3 rule 5's second table, the marker's rows.
#[test]
fn the_marker_opens_what_its_table_says() {
    let absent = " [witness: absent]";
    let no_witness = format!("1 111d witness_absent 1 open{absent}");
    let line = "result=exit-code code=1 signal=-";
    let lines_own = format!("1 111d unclean_exit 1 open [state/heal/inbox: v1 boot={BOOT} {line}]");
    let of = |reason: &str| Some(format!("1 111d {reason} 1 open"));
    for (boot, now, clean, lined, want) in [
        (BOOT, BOOT, true, false, None),
        (OTHER_BOOT, BOOT, true, false, None),
        (BOOT, BOOT, false, false, of("unclean_exit")),
        (BOOT, BOOT, false, true, Some(lines_own.clone())),
        (OTHER_BOOT, BOOT, false, false, of("unclean_boot")),
        // the boots cannot be told apart
        ("-", BOOT, false, false, of("unclean_exit")),
        (BOOT, "-", false, false, of("unclean_exit")),
        ("-", "-", false, false, of("unclean_exit")),
        ("-", "-", false, true, Some(lines_own.clone())),
    ] {
        let host = Host::linux();
        host.left(boot, RELEASE, clean, 0);
        host.write("boot_id", now);
        if lined {
            host.inbox(&[line]);
        }
        let what = format!("{boot} then {now}, clean {clean}, lines {lined}");
        let wanted: Vec<String> = want.clone().into_iter().collect();
        assert_eq!(host.opens(), wanted, "{what}");
        // without the witness the marker alone, and its absence beside it
        host.left(boot, RELEASE, clean, 0);
        host.write(
            "witness",
            "[Service]\nExecStart=/usr/local/bin/111 daemon\n",
        );
        let alone = match (clean, boot == OTHER_BOOT) {
            (true, _) => None,
            (false, true) => of("unclean_boot"),
            (false, false) => of("unclean_exit"),
        };
        let wanted: Vec<String> = alone
            .map(|a| a + absent)
            .into_iter()
            .chain([no_witness.clone()])
            .collect();
        assert_eq!(host.opens(), wanted, "{what}, no witness");
    }
    // a first start
    assert_eq!(Host::linux().opens(), Vec::<String>::new());
}

/// G19 (4), and the guard's torn revert beside it. The tombstone is never cleared: it is a fact only
/// while the marker, or an exit beyond the one of the marker's own run, lets its release be the last.
#[test]
fn a_reverted_update_is_read_from_the_tombstone_else_from_the_marker() {
    let newer = "2026.10.13";
    let fault = "result=exit-code code=1 signal=-";
    let clean = "result=success code=0 signal=-";
    let held = "result=exit-code code=75 signal=-";
    let reverted = "1 updater update_reverted 1 open [state/update.json: version: 2026.10.13, \
                    previous: 2026.10.01, pending: false, health_confirmed: false]";
    let went_back = "1 updater release_reverted_at_start 1 open";
    let taken_back = Some((newer, false, false));
    let own = Some(RELEASE);
    for (journal, last, lines, want) in [
        (taken_back, Some(newer), &[][..], Some(reverted)),
        (taken_back, Some(newer), &[fault], Some(reverted)),
        (taken_back, Some("-"), &[], Some(reverted)),
        (taken_back, None, &[], Some(reverted)),
        // this release ran last: an earlier start told of it
        (taken_back, own, &[], None),
        (taken_back, own, &[clean], None),
        (taken_back, own, &[fault], None),
        (taken_back, own, &[held, fault, held], None),
        (taken_back, Some("2026.10.01"), &[], None),
        // a daemon ended since, before its marker or before its facts were kept
        (taken_back, own, &[clean, fault], Some(reverted)),
        (taken_back, own, &[fault, clean], Some(reverted)),
        // in probation, confirmed, or what runs
        (Some((newer, true, false)), own, &[], None),
        (Some((newer, true, false)), None, &[], None),
        (Some((newer, false, true)), None, &[], None),
        (Some((RELEASE, false, false)), None, &[], None),
        // no such tombstone
        (None, Some(newer), &[], Some(went_back)),
        (
            Some((RELEASE, false, true)),
            Some(newer),
            &[],
            Some(went_back),
        ),
        (None, Some("2026.10.12.2"), &[], Some(went_back)),
        (None, Some("2026.10.2"), &[], None),
        (None, Some("-"), &[], None),
    ] {
        let host = Host::linux();
        if let Some(last) = last {
            host.left(BOOT, last, true, 0);
        }
        host.inbox(lines);
        if let Some((version, pending, confirmed)) = journal {
            host.journal(version, pending, confirmed);
        }
        let mut got = host.opens();
        got.retain(|i| i.starts_with("1 updater "));
        let want: Vec<&str> = want.into_iter().collect();
        assert_eq!(got, want, "{journal:?}, last {last:?}, {lines:?}");
    }
    // without the witness the marker alone
    let host = Host::new(WitnessAt::Unit, "");
    host.left(BOOT, RELEASE, true, 0);
    host.inbox(&[clean, fault]);
    host.journal(newer, false, false);
    assert_eq!(
        host.opens(),
        ["1 111d witness_absent 1 open [witness: absent]"]
    );
}

/// One revert, one incident: the guard's own revert and the starts after it, each with the inbox
/// the fold leaves (J2); a second try taken back counts again.
#[test]
fn a_revert_is_told_until_its_facts_are_kept_and_at_no_later_start() {
    use node111::probation::Journal;
    use node111::testkit::MockRunner;
    use node111::{update_guard, update_helper};
    let newer = "2026.10.13";
    let host = Host::linux();
    let layout = &host.places.layout;
    let stopped = "result=success code=0 signal=-";
    let died = "result=exit-code code=1 signal=-";
    for release in [RELEASE, newer] {
        std::fs::create_dir_all(host.at("releases").join(release)).unwrap();
    }
    // a start that keeps its facts, so its fold clears the inbox; then its exit
    let told = || {
        let got = host.opens();
        host.inbox(&[stopped]);
        let of = |i: &&String| i.starts_with("1 updater update_reverted 1 open");
        got.iter().filter(of).count()
    };
    assert_eq!(told(), 0);
    for (what, wrote_its_marker, first_start_dies) in [
        ("it ran", true, false),
        ("it died before its marker", false, false),
        ("it ran, the start after it died", true, true),
    ] {
        let journal = Journal {
            schema: 1,
            pending: true,
            version: newer.into(),
            previous: RELEASE.into(),
            deadline_epoch: 600,
            health_confirmed: false,
            ..Default::default()
        };
        journal.write(&host.at("state/update.json")).unwrap();
        update_helper::flip_current(layout, newer).unwrap();
        if wrote_its_marker {
            assert_eq!(told(), 0, "{what}: in probation");
        } else {
            host.inbox(&[stopped, died]);
        }
        let ok = node111::util::run::Output {
            status: 0,
            stdout: String::new(),
            stderr: String::new(),
        };
        let runner = MockRunner::new(vec![("systemctl reset-failed 111node.service", ok)]);
        let report = update_guard::run_with(layout, &runner, 601);
        assert_eq!(report.reverted.as_deref(), Some(RELEASE));
        if first_start_dies {
            host.start();
            host.inbox(&[stopped, died]);
        }
        assert_eq!([told(), told(), told()], [1, 0, 0], "{what}");
    }
}

/// Rule 1, and rule 5's order: the old marker stands while the undo record is reconciled.
#[test]
fn the_marker_counts_the_starts_and_reads_clean_after_a_graceful_stop() {
    let host = Host::linux();
    let marker = |clean: bool, starts: u32| {
        serde_json::json!({
            "schema": 1, "boot_id": BOOT, "release": RELEASE, "clean": clean, "starts": starts
        })
    };
    std::fs::remove_dir_all(host.at("state")).unwrap();
    for n in 0..3u32 {
        let before = std::fs::read(host.at("state/heal/run")).ok();
        let mut seen = None;
        let (run, _) = witness::start(&host.places, |facts| {
            seen = Some((
                std::fs::read(host.at("state/heal/run")).ok(),
                facts.marker.as_ref().map(|m| (m.starts, m.clean)),
            ));
        });
        let old = n.checked_sub(1).map(|n| (n, n != 1));
        assert_eq!(seen, Some((before, old)), "start {n}");
        assert_eq!(host.run(), marker(false, n));
        assert_eq!(run.marker().starts, n);
        // the second run dies
        if n != 1 {
            run.stopped();
            assert_eq!(host.run(), marker(true, n));
        }
        let meta = std::fs::metadata(host.at("state/heal/run")).unwrap();
        assert_eq!(meta.permissions().mode() & 0o7777, 0o600);
        assert!(meta.len() <= 128);
        assert_eq!(names(&host.at("state/heal")), ["run"], "no temp file");
    }
    let dir = std::fs::metadata(host.at("state/heal")).unwrap();
    assert_eq!(dir.permissions().mode() & 0o7777, 0o700);
    // with nothing known it still counts
    std::fs::remove_file(host.at("current")).unwrap();
    host.write("boot_id", "no uuid");
    host.start();
    assert_eq!(
        host.run(),
        serde_json::json!({
            "schema": 1, "boot_id": "-", "release": "-", "clean": false, "starts": 3
        })
    );
}

fn frames(bus: &mut tokio::sync::broadcast::Receiver<Arc<Frame>>) -> Vec<String> {
    std::iter::from_fn(|| bus.try_recv().ok())
        .map(|f| {
            assert_eq!(f.event, "incident");
            incident(&serde_json::from_str(&f.data).unwrap())
        })
        .collect()
}

#[tokio::test]
async fn a_start_fact_closes_once_the_daemon_has_served_for_the_window() {
    let window = Duration::from_millis(300);
    let host = Host::linux();
    host.left(BOOT, RELEASE, false, 0);
    host.write("witness", "");
    let api = api(host.root.path());
    let mut bus = api.events.subscribe(None).rx;
    let opened = host.start().1.record(&api, &tick());
    let fact = "1 111d unclean_exit 1 open [witness: absent]";
    let absent = "1 111d witness_absent 1 open [witness: absent]";
    assert_eq!(held(&api), [fact, absent]);
    assert_eq!(frames(&mut bus), [fact, absent], "a frame each");
    // it does not serve yet: no time counts
    tokio::time::sleep(2 * window).await;
    assert_eq!(held(&api), [fact, absent]);
    let served = opened.serving_for(&api, tick(), window);
    assert!(served.armed());
    tokio::time::sleep(window / 3).await;
    assert_eq!(held(&api), [fact, absent], "not before the window");
    let end = tokio::time::Instant::now() + Duration::from_secs(20);
    let closed = fact.replace("open", "closed");
    while held(&api) != [closed.as_str(), absent] {
        assert!(tokio::time::Instant::now() < end, "{:?}", held(&api));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(frames(&mut bus), [closed], "its close, and nothing else");
    // the marker's facts alone: no model was asked, nothing delegated, nothing tried
    let all = records(&api);
    assert_eq!(all[0]["outcome"], "self_recovered");
    for i in &all {
        assert!(
            i["explanation"].is_null() && i["diagnosis"].is_null(),
            "{i}"
        );
        assert_eq!(i["attempts"], serde_json::json!([]));
    }
}

#[tokio::test]
async fn a_daemon_that_stops_inside_the_window_closes_nothing() {
    let host = Host::linux();
    host.inbox(&["result=watchdog code=- signal=6"]);
    let api = api(host.root.path());
    let window = Duration::from_millis(50);
    let served = host
        .start()
        .1
        .record(&api, &tick())
        .serving_for(&api, tick(), window);
    served.stop();
    tokio::time::sleep(4 * window).await;
    assert!(held(&api)[0].starts_with("1 111d watchdog_kill 1 open"));
    // nothing to close, no timer; the witness's absence is not the window's
    let quiet = Host::linux();
    let opened = quiet.start().1.record(&api, &tick());
    assert!(!opened.serving_for(&api, tick(), window).armed());
    let mute = Host::new(WitnessAt::Unit, "");
    let opened = mute.start().1.record(&api, &tick());
    assert!(!opened.serving_for(&api, tick(), window).armed());
}

/// G19 (10).
#[test]
fn a_missing_witness_opens_its_incident_and_neither_file_is_written() {
    let absent = "1 111d witness_absent 1 open [witness: absent]";
    let line = "ExecStopPost=/usr/local/bin/111 heal-witness\n";
    assert!(UNIT.contains(line));
    for (host, text) in [
        (Host::linux(), UNIT.replace(line, "")),
        (Host::linux(), UNIT.replace(line, &format!("# {line}"))),
        (Host::termux(), HOOK.replacen("exit 0", "exit  0", 1)),
        (Host::termux(), format!("{HOOK}\n")),
        (Host::termux(), HOOK[..HOOK.len() - 1].to_string()),
        (Host::termux(), String::new()),
    ] {
        host.write("witness", &text);
        let api = api(host.root.path());
        let (run, facts) = host.start();
        facts.record(&api, &tick());
        run.stopped();
        assert_eq!(held(&api), [absent]);
        assert_eq!(std::fs::read(host.at("witness")).unwrap(), text.as_bytes());
        // no file at all, or a link to a good one
        std::fs::remove_file(host.at("witness")).unwrap();
        assert_eq!(host.opens(), [absent]);
        assert!(!host.at("witness").exists());
        host.left(BOOT, RELEASE, true, 0);
        let good = match host.places.witness {
            WitnessAt::Unit(_) => UNIT,
            WitnessAt::Hook(_) => HOOK,
        };
        host.write("elsewhere", good);
        std::os::unix::fs::symlink(host.at("elsewhere"), host.at("witness")).unwrap();
        assert_eq!(host.opens(), [absent]);
    }
    // a start that finds it closes the incident
    for host in [Host::linux(), Host::termux()] {
        let good = std::fs::read(host.at("witness")).unwrap();
        host.write("witness", "");
        let api = api(host.root.path());
        host.start().1.record(&api, &tick());
        assert_eq!(held(&api), [absent]);
        host.write("witness", good);
        // a graceful stop between the two
        host.left(BOOT, RELEASE, true, 0);
        host.start().1.record(&api, &tick());
        assert_eq!(held(&api), [absent.replace("open", "closed")]);
        assert_eq!(records(&api)[0]["outcome"], "self_recovered");
    }
}

/// The two halves together: the lines the real verb appends, read by the next start.
#[test]
fn a_killed_run_s_own_line_is_read_at_the_next_start() {
    let host = Host::linux();
    let (_, facts) = host.start();
    assert_eq!(facts.facts(), []);
    witness_ok(
        host.root.path(),
        &[
            ("SERVICE_RESULT", b"signal"),
            ("EXIT_CODE", b"killed"),
            ("EXIT_STATUS", b"KILL"),
        ],
    );
    let line = format!("v1 boot={} result=signal code=- signal=9", boot());
    assert_eq!(
        host.opens(),
        [format!(
            "1 111d unclean_exit 1 open [state/heal/inbox: {line}]"
        )]
    );
}

/// What stands at a path of the start step.
#[derive(Debug, Clone, Copy)]
enum Bad {
    Empty,
    Cut,
    Foreign,
    Huge,
    Link,
    Fifo,
    Dir,
}

fn put(bad: Bad, at: &Path, good: &[u8], secret: &Path) {
    let _ = std::fs::remove_file(at);
    match bad {
        Bad::Empty => std::fs::write(at, b"").unwrap(),
        Bad::Cut => std::fs::write(at, &good[..good.len() / 2]).unwrap(),
        Bad::Foreign => std::fs::write(at, b"\xff\0{\"schema\":[[[[\n\n\xfe").unwrap(),
        // sparse: no box holds it in memory
        Bad::Huge => {
            let f = std::fs::File::create(at).unwrap();
            f.set_len(1 << 40).unwrap();
        }
        Bad::Link => std::os::unix::fs::symlink(secret, at).unwrap(),
        Bad::Fifo => {
            let ok = Command::new("mkfifo").arg(at).status().unwrap();
            assert!(ok.success());
        }
        Bad::Dir => std::fs::create_dir(at).unwrap(),
    }
}

/// A file the previous run or another hand left cut, empty, huge or not ours never stops the start,
/// opens nothing, and is never followed.
#[test]
fn a_bad_file_is_read_as_none_and_never_stops_the_start() {
    use Bad::{Cut, Dir, Empty, Fifo, Foreign, Huge, Link};
    let line = format!("v1 boot={BOOT} result=watchdog code=- signal=6\n");
    for bad in [Empty, Cut, Foreign, Huge, Link, Fifo, Dir] {
        for name in ["state/heal/run", "state/heal/inbox", "state/update.json"] {
            let host = Host::linux();
            // each alone would open an incident
            let marker = host.left(BOOT, RELEASE, false, 8);
            std::fs::remove_file(host.at("state/heal/run")).unwrap();
            host.journal("2026.10.13", false, false);
            let journal = std::fs::read(host.at("state/update.json")).unwrap();
            std::fs::remove_file(host.at("state/update.json")).unwrap();
            let good = match name {
                "state/heal/run" => marker.as_bytes(),
                "state/heal/inbox" => line.as_bytes(),
                _ => &journal,
            };
            host.write("elsewhere", good);
            put(bad, &host.at(name), good, &host.at("elsewhere"));
            let (run, facts) = host.start();
            assert_eq!(facts.facts(), [], "{bad:?} {name}");
            assert_eq!(run.marker().starts, 0, "{bad:?} {name}");
            run.stopped();
            assert_eq!(std::fs::read(host.at("elsewhere")).unwrap(), good);
            if !(matches!(bad, Dir) && name == "state/heal/run") {
                assert_eq!(host.run()["clean"], true, "{bad:?} {name}");
            }
        }
    }
    // `state/heal/` itself a link: nothing is written through it
    let host = Host::linux();
    let away = tempfile::tempdir().unwrap();
    std::fs::remove_dir(host.at("state/heal")).unwrap();
    std::os::unix::fs::symlink(away.path(), host.at("state/heal")).unwrap();
    let (run, _) = host.start();
    run.stopped();
    assert_eq!(names(away.path()), Vec::<String>::new());
}

/// An inbox grown by something else costs a bounded read and still yields its newest lines.
#[test]
fn a_grown_inbox_yields_its_newest_256_lines() {
    let host = Host::linux();
    let mut lines = vec!["result=watchdog code=- signal=6"; 5000];
    lines.push("result=exit-code code=3 signal=-");
    host.inbox(&lines);
    let mut grown = vec![b'x'; 3 << 20];
    grown.push(b'\n');
    grown.extend(std::fs::read(host.at("state/heal/inbox")).unwrap());
    host.write("state/heal/inbox", grown);
    let (_, facts) = host.start();
    assert_eq!(facts.lines.len(), 256);
    assert!(facts.lines[255].text().ends_with("code=3 signal=-"));
    let times: Vec<(&str, u64)> = facts.facts().iter().map(|f| (f.reason, f.times)).collect();
    assert_eq!(times, [("watchdog_kill", 255), ("unclean_exit", 1)]);
}
