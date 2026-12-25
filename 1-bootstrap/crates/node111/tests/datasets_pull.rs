//! Layer 8 row D31 (`os/8-storage/README.md` §7.3 (3) to (5), §5.1 (3); §18.2 G15 (5), (11), (12)): the
//! pull of one dataset from node origins, against in-process origins on loopback sockets.
//!
//! The hubs here are told how to misbehave, request by request ([`Flaw`]), and log what they were
//! asked. A stopped pull is stopped at a [`Step`]; a killed one is this binary run again as a child
//! that takes `SIGKILL` at one ([`the_run_that_is_killed`]).

use node111::daemon::datasets::pull::{discard, Entry, Pull, PullError, Source, Step};
use node111::daemon::datasets::sidecar::{hash_pass, Blocks, SidecarError};
use node111::util::hash::{sha256_bytes, sha256_file};
use node111::util::http::HttpException;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{symlink, FileExt, MetadataExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const BLOCK: u64 = 1024 * 1024;
const OB_LOG: u8 = 10;
/// Five blocks, the last one short.
const SIZE: u64 = 4 * BLOCK + 4321;

// ---------------------------------------------------------------- the dataset

struct Set {
    entry: Entry,
    data: Vec<u8>,
    sidecar: Vec<u8>,
}

fn dataset(size: u64, seed: &str) -> Set {
    let mut data = vec![0; size as usize];
    let mut noise = blake3::Hasher::new_derive_key(seed).finalize_xof();
    noise.fill(&mut data);
    let blocks = Blocks::new(size, OB_LOG).unwrap();
    let mut sidecar = Vec::new();
    let hashes = hash_pass(&data[..], blocks, &mut sidecar, |_| true).unwrap();
    let entry = Entry {
        size,
        sha256: hashes.sha256,
        blake3: hashes.blake3,
        ob_log: OB_LOG,
        outboard_sha256: hashes.outboard_sha256,
    };
    Set {
        entry,
        data,
        sidecar,
    }
}

fn set() -> &'static Set {
    static SET: OnceLock<Set> = OnceLock::new();
    SET.get_or_init(|| dataset(SIZE, "the dataset"))
}

impl Set {
    /// What an honest hub holds of it.
    fn files(&self) -> Vec<(String, Vec<u8>)> {
        vec![
            (self.entry.sha256.clone(), self.data.clone()),
            (self.entry.outboard_sha256.clone(), self.sidecar.clone()),
        ]
    }

    fn block(&self, n: u64) -> &[u8] {
        let end = ((n + 1) * BLOCK).min(self.entry.size);
        &self.data[(n * BLOCK) as usize..end as usize]
    }
}

// ---------------------------------------------------------------- the hubs

#[derive(Debug, Clone, PartialEq)]
struct Ask {
    name: String,
    first: u64,
    len: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Flaw {
    None,
    /// One byte of the body flipped.
    Flip,
    /// 200 and the whole file, whatever was asked.
    Whole,
    Status(u16),
    /// Half of the body, then the connection closed.
    Cut,
    /// Half of the body, then nothing.
    Hang,
    /// The range asked, of a file said to be one hash pair longer.
    Longer,
}

struct Hub {
    base: String,
    log: Arc<Mutex<Vec<Ask>>>,
}

impl Hub {
    fn honest(set: &Set) -> Hub {
        Hub::new(set.files(), |_, _| Flaw::None)
    }

    /// `flaw` gets each request and how often the same one came before.
    fn new(
        files: Vec<(String, Vec<u8>)>,
        flaw: impl Fn(&Ask, usize) -> Flaw + Send + Sync + 'static,
    ) -> Hub {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let base = format!("http://{}/origin/v1/", listener.local_addr().unwrap());
        let log = Arc::new(Mutex::new(Vec::new()));
        let served = (Arc::new(files), Arc::new(flaw), log.clone());
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let (files, flaw, log) = served.clone();
                std::thread::spawn(move || serve(conn.unwrap(), &files, &*flaw, &log));
            }
        });
        Hub { base, log }
    }

    fn source(&self) -> Source {
        Source {
            base: self.base.clone(),
            http: None,
        }
    }

    fn asked(&self) -> Vec<Ask> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }

    /// The blocks of `set`'s file asked for since the last look, each request one block of it.
    fn blocks(&self, set: &Set) -> Vec<u64> {
        let data = |a: &Ask| a.name == set.entry.sha256;
        let number = |a: Ask| {
            let n = a.first / BLOCK;
            assert_eq!((a.first, a.len), (n * BLOCK, set.block(n).len() as u64));
            n
        };
        self.asked().into_iter().filter(data).map(number).collect()
    }
}

fn serve(
    mut conn: TcpStream,
    files: &[(String, Vec<u8>)],
    flaw: &dyn Fn(&Ask, usize) -> Flaw,
    log: &Mutex<Vec<Ask>>,
) {
    loop {
        let (mut head, mut byte) = (Vec::new(), [0u8]);
        while !head.ends_with(b"\r\n\r\n") {
            if conn.read(&mut byte).unwrap_or(0) == 0 {
                return;
            }
            head.push(byte[0]);
        }
        let head = String::from_utf8(head).unwrap().to_ascii_lowercase();
        let after = |mark: &str, end: char| {
            let rest = head.split_once(mark).unwrap().1;
            rest.split(end).next().unwrap().to_owned()
        };
        let name = after("get /origin/v1/blob/", ' ');
        let range = after("\r\nrange: bytes=", '\r');
        let (first, last) = range.split_once('-').unwrap();
        let first: u64 = first.parse().unwrap();
        let ask = Ask {
            name,
            first,
            len: last.parse::<u64>().unwrap() + 1 - first,
        };
        let before = {
            let mut log = log.lock().unwrap();
            log.push(ask.clone());
            log.iter().filter(|a| **a == ask).count() - 1
        };
        let flaw = flaw(&ask, before);
        let held = files.iter().find(|(name, _)| *name == ask.name);
        let refuse = match (flaw, held) {
            (Flaw::Status(code), _) => Some(code),
            (_, None) => Some(404),
            _ => None,
        };
        if let Some(code) = refuse {
            let answer = format!("HTTP/1.1 {code} No\r\nContent-Length: 0\r\n\r\n");
            conn.write_all(answer.as_bytes()).unwrap();
            continue;
        }
        let whole = &held.unwrap().1;
        let total = whole.len() as u64;
        if flaw == Flaw::Whole {
            let answer = format!("HTTP/1.1 200 OK\r\nContent-Length: {total}\r\n\r\n");
            let _ = conn.write_all(answer.as_bytes());
            let _ = conn.write_all(whole);
            return;
        }
        let end = (first + ask.len).min(total);
        let mut body = whole[first as usize..end as usize].to_vec();
        let said = if flaw == Flaw::Longer {
            total + 64
        } else {
            total
        };
        let answer = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {first}-{}/{said}\r\n\
             Content-Length: {}\r\n\r\n",
            end - 1,
            body.len()
        );
        if flaw == Flaw::Flip {
            let middle = body.len() / 2;
            body[middle] ^= 1;
        }
        if matches!(flaw, Flaw::Cut | Flaw::Hang) {
            body.truncate(body.len() / 2);
        }
        let _ = conn.write_all(answer.as_bytes());
        let _ = conn.write_all(&body);
        match flaw {
            Flaw::Cut => return,
            Flaw::Hang => while conn.read(&mut byte).unwrap_or(0) == 1 {},
            _ => {}
        }
    }
}

// ---------------------------------------------------------------- the node

/// `state/origin/` of the node that pulls.
struct Node(tempfile::TempDir);

/// The bytes of `.blocks` before its marks, and the boot id among them.
const HEAD: usize = 85;
const BOOT: std::ops::Range<usize> = 8..44;

impl Node {
    fn new() -> Node {
        Node(tempfile::tempdir().unwrap())
    }

    /// A node a pull of `set` left with its first `blocks` blocks marked.
    fn left(set: &Set, blocks: u64) -> Node {
        let node = Node::new();
        let at = Step::Proven {
            done: blocks * BLOCK,
        };
        let (r, _) = node.run(&set.entry, &[&Hub::honest(set)], |s| s != at);
        assert!(matches!(r, Err(PullError::Stopped)), "{r:?}");
        node
    }

    /// Hold `bytes` in the tree under `name`; the file's identity and times to compare later.
    fn hold(&self, name: &str, bytes: &[u8]) -> Held {
        std::fs::create_dir_all(self.0.path().join("blob")).unwrap();
        std::fs::write(self.blob(name), bytes).unwrap();
        Held::of(&self.blob(name))
    }

    fn blob(&self, name: &str) -> PathBuf {
        self.0.path().join("blob").join(name)
    }

    fn own(&self, set: &Set, suffix: &str) -> PathBuf {
        let name = format!("{}{suffix}", set.entry.sha256);
        self.0.path().join("incoming").join(name)
    }

    /// The names in `blob/` and in `incoming/`.
    fn names(&self) -> (Vec<String>, Vec<String>) {
        let list = |dir: &str| {
            let dir = std::fs::read_dir(self.0.path().join(dir));
            let name =
                |e: io::Result<std::fs::DirEntry>| e.unwrap().file_name().into_string().unwrap();
            let mut names: Vec<String> = dir.into_iter().flatten().map(name).collect();
            names.sort();
            names
        };
        (list("blob"), list("incoming"))
    }

    /// One run, ended where `on` says so, with the steps it took.
    fn run(
        &self,
        entry: &Entry,
        hubs: &[&Hub],
        on: impl FnMut(Step) -> bool,
    ) -> (Result<(), PullError>, Vec<Step>) {
        let sources: Vec<Source> = hubs.iter().map(|h| h.source()).collect();
        self.run_from(entry, &sources, on)
    }

    fn run_from(
        &self,
        entry: &Entry,
        sources: &[Source],
        mut on: impl FnMut(Step) -> bool,
    ) -> (Result<(), PullError>, Vec<Step>) {
        let pull = Pull {
            origin: self.0.path(),
            entry,
            sources,
        };
        let (mut steps, mut landed) = (Vec::new(), 0);
        let r = pull.run(
            |s| {
                steps.push(s);
                on(s)
            },
            || {
                landed += 1;
                assert!(self.blob(&entry.sha256).exists(), "landed before the file");
                assert!(self.blob(&entry.outboard_sha256).exists());
                Ok(())
            },
        );
        assert_eq!(landed, i32::from(r.is_ok()), "{r:?}");
        (r, steps)
    }

    fn pull(&self, set: &Set, hubs: &[&Hub]) -> Vec<Step> {
        let (r, steps) = self.run(&set.entry, hubs, |_| true);
        r.unwrap();
        self.holds(set);
        steps
    }

    /// The pull is done: both files in the tree, whole, and nothing left in `incoming/`.
    fn holds(&self, set: &Set) {
        assert_eq!(
            std::fs::read(self.blob(&set.entry.sha256)).unwrap(),
            set.data
        );
        let sidecar = std::fs::read(self.blob(&set.entry.outboard_sha256)).unwrap();
        assert_eq!(sidecar, set.sidecar);
        assert_eq!(self.names().1, Vec::<String>::new());
    }

    /// At any moment: a file in `blob/` has its name, and a marked block is the dataset's. The
    /// marked blocks.
    fn sound(&self, set: &Set) -> Vec<u64> {
        for name in self.names().0 {
            assert_eq!(sha256_file(&self.blob(&name)).unwrap(), name);
        }
        let marks = std::fs::read(self.own(set, ".blocks")).unwrap_or_default();
        let Some(bits) = marks.get(HEAD..).filter(|b| !b.is_empty()) else {
            return Vec::new();
        };
        let marked = |n: &u64| bits[(n / 8) as usize] >> (n % 8) & 1 == 1;
        let marked: Vec<u64> = (0..5).filter(marked).collect();
        let Ok(part) = std::fs::read(self.own(set, ".part")) else {
            return Vec::new(); // renamed, its marks not yet deleted
        };
        for &n in &marked {
            let at = (n * BLOCK) as usize;
            assert_eq!(&part[at..][..set.block(n).len()], set.block(n), "block {n}");
        }
        marked
    }

    /// `.blocks` as another boot of this machine left it.
    fn reboot(&self, set: &Set) {
        self.edit(
            set,
            ".blocks",
            BOOT.start as u64,
            &[b'0'; BOOT.end - BOOT.start],
        );
    }

    fn boot(&self, set: &Set) -> Vec<u8> {
        std::fs::read(self.own(set, ".blocks")).unwrap()[BOOT].to_vec()
    }

    fn spoil(&self, set: &Set, block: u64) {
        self.edit(set, ".part", block * BLOCK + 77, b"spoilt");
    }

    fn edit(&self, set: &Set, suffix: &str, at: u64, bytes: &[u8]) {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(self.own(set, suffix));
        file.unwrap().write_all_at(bytes, at).unwrap();
    }
}

/// What a write to a held file would change.
#[derive(Debug, PartialEq)]
struct Held(u64, i64, i64, Vec<u8>);

impl Held {
    fn of(path: &Path) -> Held {
        let m = std::fs::symlink_metadata(path).unwrap();
        let bytes = std::fs::read(path).unwrap();
        Held(m.ino(), m.ctime(), m.ctime_nsec(), bytes)
    }
}

fn readings(steps: &[Step]) -> usize {
    steps.iter().filter(|s| **s == Step::Reading).count()
}

// ---------------------------------------------------------------- the pull

/// (3)(a) to (e): the sidecar at exactly its length, then every block once, one a request; hashed as
/// it arrived, so nothing is read back for the name.
#[test]
fn a_pull_asks_for_the_sidecar_then_each_block_once() {
    let (set, node) = (set(), Node::new());
    let hub = Hub::honest(set);
    let steps = node.pull(set, &[&hub]);
    let asked = hub.asked();
    let sidecar = Ask {
        name: set.entry.outboard_sha256.clone(),
        first: 0,
        len: 4 * 64,
    };
    assert_eq!(asked[0], sidecar);
    let blocks = (0..5).map(|n| Ask {
        name: set.entry.sha256.clone(),
        first: n * BLOCK,
        len: set.block(n).len() as u64,
    });
    assert_eq!(asked[1..], blocks.collect::<Vec<_>>());

    assert_eq!(readings(&steps), 0, "hashed in arrival order: {steps:?}");
    let proven = |s: &Step| matches!(s, Step::Proven { .. }).then_some(*s);
    let done = [0, BLOCK, 2 * BLOCK, 3 * BLOCK, 4 * BLOCK, SIZE];
    let done = done.map(|done| Step::Proven { done });
    assert_eq!(steps.iter().filter_map(proven).collect::<Vec<_>>(), done);
    let mode = |p: &Path| std::fs::metadata(p).unwrap().mode();
    let plain = node.0.path().join("plain");
    std::fs::write(&plain, b"").unwrap(); // 0666 under this process's umask
    let file = mode(&node.blob(&set.entry.sha256)) & 0o777;
    assert_eq!(file, mode(&plain) & 0o644);

    // again: the tree holds it, nothing is asked
    let steps = node.pull(set, &[&hub]);
    assert_eq!(hub.asked(), []);
    assert_eq!(readings(&steps), 5, "each block of the held file read once");
}

/// A file of one block has an empty sidecar: no request can ask for it, and its name is still held to.
#[test]
fn a_file_of_one_block_needs_no_sidecar_request() {
    let set = dataset(4321, "one block");
    let (node, hub) = (Node::new(), Hub::honest(&set));
    node.pull(&set, &[&hub]);
    assert_eq!(hub.asked().len(), 1);

    let mut entry = set.entry.clone();
    entry.outboard_sha256 = sha256_bytes(b"not empty");
    let (r, _) = Node::new().run(&entry, &[&hub], |_| true);
    assert!(matches!(r, Err(PullError::NameMismatch)), "{r:?}");
    assert_eq!(hub.asked(), []);
}

/// §5.2 (2), §5.3: figures no node takes and names that are none, before any request or file.
#[test]
fn an_entry_no_node_takes_is_refused_before_any_request() {
    let set = set();
    let hub = Hub::honest(set);
    let with = |change: &dyn Fn(&mut Entry)| {
        let (node, mut entry) = (Node::new(), set.entry.clone());
        change(&mut entry);
        let (r, steps) = node.run(&entry, &[&hub], |_| true);
        assert_eq!((steps, hub.asked()), (vec![], vec![]), "{r:?}");
        assert_eq!(node.names(), (vec![], vec![]));
        assert!(std::fs::read_dir(node.0.path()).unwrap().next().is_none());
        r.unwrap_err()
    };
    // 131,074 blocks: 64 bytes of sidecar over 8 MiB
    let e = with(&|e| e.size = 131_073 * BLOCK + 1);
    assert!(
        matches!(e, PullError::Entry(SidecarError::TooLarge(_))),
        "{e}"
    );
    for (size, ob_log) in [(0, OB_LOG), (SIZE, 9), (SIZE, 17), (u64::MAX, 16)] {
        let e = with(&|e| (e.size, e.ob_log) = (size, ob_log));
        assert!(matches!(e, PullError::Entry(_)), "{e}");
    }
    for name in ["../../node/state.db", "", &"A".repeat(64), &"a".repeat(65)] {
        let e = with(&|e| e.sha256 = name.into());
        assert!(matches!(e, PullError::Entry(SidecarError::Name)), "{e}");
        let e = with(&|e| e.outboard_sha256 = name.into());
        assert!(matches!(e, PullError::Entry(SidecarError::Name)), "{e}");
    }
    // one name for the file and its sidecar: one of the two lies
    let e = with(&|e| e.outboard_sha256 = e.sha256.clone());
    assert!(matches!(e, PullError::NameMismatch), "{e}");
}

// ---------------------------------------------------------------- the resume

/// What a stopped or killed run left at step `at`: sound, and finished by the next run with at most
/// one block fetched twice.
fn finishes(set: &Set, node: &Node, hub: &Hub, at: usize) {
    let marked = node.sound(set);
    let mut fetched = hub.blocks(set);
    let steps = node.pull(set, &[hub]);
    let again = hub.blocks(set);
    let kept = again.iter().all(|n| !marked.contains(n));
    assert!(kept, "step {at}: {marked:?} proven, {again:?} asked again");
    fetched.extend(again);
    let bytes: usize = fetched.iter().map(|&n| set.block(n).len()).sum();
    assert!(bytes as u64 <= SIZE + BLOCK, "step {at}: {fetched:?}");
    assert!(fetched.len() <= 6, "step {at}: {fetched:?} {steps:?}");
}

/// G15 (5): a job stopped at any step resumes at the next missing block.
#[test]
fn a_stopped_job_resumes_at_the_next_missing_block() {
    let set = set();
    let hub = Hub::honest(set);
    let steps = Node::new().pull(set, &[&hub]).len();
    assert_eq!(steps, 2 + 1 + 5 * 3, "an Ask and a Came each, a Proven");
    hub.asked();
    for at in 0..steps {
        let (node, mut n) = (Node::new(), 0);
        let (r, _) = node.run(&set.entry, &[&hub], |_| {
            n += 1;
            n <= at
        });
        assert!(matches!(r, Err(PullError::Stopped)), "step {at}: {r:?}");
        finishes(set, &node, &hub, at);
    }
}

const CHILD: &str = "L8_D31_CHILD";

/// Not a test of its own: the pull another test runs as a child and kills. `CHILD` is the node's
/// `state/origin/`, the hub's base and the step to die at (one past the last: with the files in the
/// tree and the index not told).
#[test]
fn the_run_that_is_killed() {
    let Ok(job) = std::env::var(CHILD) else {
        return;
    };
    let mut job = job.split('|');
    let origin = PathBuf::from(job.next().unwrap());
    let base = job.next().unwrap().to_owned();
    let at: usize = job.next().unwrap().parse().unwrap();
    // SAFETY: a signal to this process.
    let die = || unsafe { libc::kill(libc::getpid(), libc::SIGKILL) };
    let mut n = 0;
    let pull = Pull {
        origin: &origin,
        entry: &set().entry,
        sources: &[Source { base, http: None }],
    };
    let r = pull.run(
        |_| {
            if n == at {
                die();
            }
            n += 1;
            true
        },
        || {
            die();
            Ok(())
        },
    );
    panic!("outlived its kill: {r:?}");
}

fn child(node: &Node, hub: &Hub, at: usize) -> std::process::Child {
    let job = format!("{}|{}|{at}", node.0.path().display(), hub.base);
    std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "the_run_that_is_killed"])
        .env(CHILD, job)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap()
}

/// The same with a process that is killed: at every step, inside a block's body, and between the
/// rename and the index.
#[test]
fn a_killed_job_resumes_at_the_next_missing_block() {
    let set = set();
    let hub = Hub::honest(set);
    for at in 0..=18 {
        let node = Node::new();
        let status = child(&node, &hub, at).wait().unwrap();
        assert_eq!(status.signal(), Some(libc::SIGKILL), "step {at}");
        let (blob, _) = node.names();
        assert_eq!(blob.len(), if at == 18 { 2 } else { 0 }, "step {at}");
        finishes(set, &node, &hub, at);
    }

    let third = |a: &Ask, _| match a.first == 2 * BLOCK {
        true => Flaw::Hang,
        false => Flaw::None,
    };
    let (node, stuck) = (Node::new(), Hub::new(set.files(), third));
    let mut torn = child(&node, &stuck, usize::MAX);
    let since = Instant::now();
    let written = |n: &Node| std::fs::metadata(n.own(set, ".part")).map_or(0, |m| m.len());
    while written(&node) <= 2 * BLOCK && since.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(10));
    }
    torn.kill().unwrap();
    torn.wait().unwrap();
    assert!((2 * BLOCK + 1..3 * BLOCK).contains(&written(&node)));
    assert_eq!(node.sound(set), [0, 1]);
    node.pull(set, &[&hub]);
    assert_eq!(hub.blocks(set), [2, 3, 4], "the torn block again, no other");
}

/// The two renames and the clean-up: each state a kill between them leaves is finished with no request
/// for data.
#[test]
fn a_kill_between_the_renames_loses_nothing() {
    let set = set();
    let hub = Hub::honest(set);
    // the sidecar renamed, the file not
    let node = Node::left(set, 4);
    node.edit(set, ".part", 4 * BLOCK, set.block(4));
    let sidecar = node.blob(&set.entry.outboard_sha256);
    std::fs::rename(node.own(set, ".outboard"), &sidecar).unwrap();
    let held = Held::of(&sidecar);
    node.pull(set, &[&hub]);
    assert_eq!(hub.asked(), []);
    assert_eq!(Held::of(&sidecar), held, "the held sidecar is kept");
    // nor is the file ever there without its sidecar: it is not renamed when the sidecar was not
    let node = Node::new();
    let (r, _) = node.run(&set.entry, &[&hub], |s| {
        if s == (Step::Proven { done: SIZE }) {
            std::fs::remove_file(node.own(set, ".outboard")).unwrap();
        }
        true
    });
    assert!(matches!(r, Err(PullError::Disk(_))), "{r:?}");
    assert_eq!(node.names().0, Vec::<String>::new());
    hub.asked();
    node.pull(set, &[&hub]);
    assert_eq!(hub.blocks(set), Vec::<u64>::new());
    // both renamed, the marks still there
    let marks = std::fs::read(Node::left(set, 3).own(set, ".blocks")).unwrap();
    std::fs::write(node.own(set, ".blocks"), marks).unwrap();
    node.pull(set, &[&hub]);
    assert_eq!(hub.asked(), []);
}

/// §7.3 (5): the marks of this boot are trusted and the one block that was being written is checked;
/// under another boot id every marked block is.
#[test]
fn the_boot_id_decides_what_a_resume_checks_again() {
    let set = set();
    let hub = Hub::honest(set);
    let run = |node: &Node| {
        let steps = node.pull(set, &[&hub]);
        let first = steps.iter().position(|s| matches!(s, Step::Ask { .. }));
        let first = first.unwrap_or(steps.len());
        (readings(&steps[..first]), hub.blocks(set))
    };

    let same = Node::left(set, 3);
    assert_eq!(run(&same), (0, vec![3, 4]));
    let same = Node::left(set, 3);
    same.edit(set, ".part", 3 * BLOCK, set.block(3)); // written, its mark not
    assert_eq!(run(&same), (1, vec![4]));
    let same = Node::left(set, 3);
    same.edit(set, ".part", 3 * BLOCK, &vec![7; BLOCK as usize]);
    assert_eq!(run(&same), (1, vec![3, 4]));
    // trusted, so found wrong only by the file's name; it costs that block and not the file
    let same = Node::left(set, 3);
    same.spoil(set, 1);
    assert_eq!(run(&same), (0, vec![3, 4, 1]));

    let other = Node::left(set, 3);
    other.reboot(set);
    assert_eq!(run(&other), (3, vec![3, 4]));
    let other = Node::left(set, 3);
    other.reboot(set);
    other.spoil(set, 1);
    assert_eq!(run(&other), (3, vec![1, 3, 4]));

    // the power went with four blocks on the disk and the mark of the first: all four are kept; and with
    // one of them not on the disk after all, only that one is asked for again
    let other = Node::left(set, 4);
    other.reboot(set);
    other.edit(set, ".blocks", HEAD as u64, &[1]);
    assert_eq!(run(&other), (4, vec![4]));
    let other = Node::left(set, 4);
    other.reboot(set);
    other.edit(set, ".blocks", HEAD as u64, &[1]);
    other.spoil(set, 1);
    assert_eq!(run(&other), (4, vec![1, 4]));

    // stopped while it checks: the marks still are the other boot's, and are checked again
    let other = Node::left(set, 3);
    other.reboot(set);
    let (boot, mut n) = (other.boot(set), 0);
    let (r, _) = other.run(&set.entry, &[&hub], |s| {
        n += i32::from(s == Step::Reading);
        n < 3
    });
    assert!(matches!(r, Err(PullError::Stopped)), "{r:?}");
    assert_eq!(other.boot(set), boot);
    other.spoil(set, 0);
    assert_eq!(run(&other), (3, vec![0, 3, 4]));
    // and once checked they are this boot's
    let other = Node::left(set, 3);
    other.reboot(set);
    let (r, _) = other.run(&set.entry, &[&hub], |s| !matches!(s, Step::Ask { .. }));
    assert!(matches!(r, Err(PullError::Stopped)), "{r:?}");
    assert_ne!(other.boot(set), boot);
    assert_eq!(run(&other), (0, vec![3, 4]));
}

/// The marks are a hint: without them, or with marks that are not this entry's, the bytes there are
/// checked, and marks without bytes prove nothing.
#[test]
fn the_marks_are_a_hint_and_the_hashes_the_proof() {
    let set = set();
    let hub = Hub::honest(set);
    type Spoil = fn(&Node, &Set);
    let unreadable: [Spoil; 4] = [
        |n, s| std::fs::remove_file(n.own(s, ".blocks")).unwrap(),
        |n, s| std::fs::write(n.own(s, ".blocks"), b"111blk").unwrap(),
        |n, s| n.edit(s, ".blocks", 0, b"other"),
        // of a file with another root
        |n, s| n.edit(s, ".blocks", 60, b"other"),
    ];
    for spoil in unreadable {
        let node = Node::left(set, 3);
        spoil(&node, set);
        node.spoil(set, 1);
        let steps = node.pull(set, &[&hub]);
        assert_eq!(hub.blocks(set), [1, 3, 4]);
        assert_eq!(readings(&steps[..4]), 3, "{steps:?}");
    }

    // marks of more blocks than the file has are replaced, not kept beside the new ones
    let node = Node::left(set, 3);
    std::fs::write(node.own(set, ".blocks"), [7; 200]).unwrap();
    let ask = |s| !matches!(s, Step::Ask { .. });
    for checked in [3, 0] {
        let (r, steps) = node.run(&set.entry, &[&hub], ask);
        assert!(matches!(r, Err(PullError::Stopped)), "{r:?}");
        assert_eq!(readings(&steps), checked);
    }

    let node = Node::left(set, 3);
    std::fs::remove_file(node.own(set, ".part")).unwrap();
    node.pull(set, &[&hub]);
    assert_eq!(hub.blocks(set), [0, 1, 2, 3, 4]);

    // longer than the file ever was
    let node = Node::left(set, 3);
    node.edit(set, ".part", SIZE, &[7; 99]);
    node.pull(set, &[&hub]);
    let asked = hub.asked().into_iter().map(|a| a.first);
    let blocks = [3 * BLOCK, 4 * BLOCK];
    assert_eq!(asked.collect::<Vec<_>>(), blocks, "nor the sidecar again");

    // the sidecar's copy spoilt: fetched again, the blocks not
    let node = Node::left(set, 3);
    node.edit(set, ".outboard", 5, b"spoilt");
    node.pull(set, &[&hub]);
    assert_eq!(hub.asked().len(), 3);
}

#[test]
fn a_cancelled_pull_leaves_nothing() {
    let set = set();
    let node = Node::left(set, 3);
    assert_eq!(node.names().1.len(), 3);
    discard(node.0.path(), &set.entry.sha256).unwrap();
    assert_eq!(node.names(), (vec![], vec![]));
    discard(node.0.path(), &set.entry.sha256).unwrap();
    assert!(discard(node.0.path(), "../../x").is_err());

    // the marks go first: none is left to speak for bytes that are gone
    let node = Node::left(set, 3);
    std::fs::remove_file(node.own(set, ".part")).unwrap();
    std::fs::create_dir(node.own(set, ".part")).unwrap();
    assert!(discard(node.0.path(), &set.entry.sha256).is_err());
    assert!(!node.own(set, ".blocks").exists());
}

// ---------------------------------------------------------------- the sources

/// G15 (5): a block that fails twice at one source comes from the next, which stays in use; one that
/// fails once comes from the same source.
#[test]
fn a_failed_block_is_fetched_again_then_from_the_next_source() {
    let set = set();
    let is = |a: &Ask, n: u64| a.name == set.entry.sha256 && a.first == n * BLOCK;
    for flaw in [Flaw::Flip, Flaw::Cut, Flaw::Status(500)] {
        let once = move |a: &Ask, before| match is(a, 2) && before == 0 {
            true => flaw,
            false => Flaw::None,
        };
        let (node, h, h2) = (Node::new(), Hub::new(set.files(), once), Hub::honest(set));
        node.pull(set, &[&h, &h2]);
        assert_eq!(h.blocks(set), [0, 1, 2, 2, 3, 4], "{flaw:?}");
        assert_eq!(h2.asked(), []);

        let always = move |a: &Ask, _| if is(a, 2) { flaw } else { Flaw::None };
        let (node, h) = (Node::new(), Hub::new(set.files(), always));
        let steps = node.pull(set, &[&h, &h2]);
        assert_eq!(h.blocks(set), [0, 1, 2, 2], "{flaw:?}");
        assert_eq!(h2.blocks(set), [2, 3, 4], "{flaw:?}");
        let source = |s: &Step| match s {
            Step::Ask { source, .. } => Some(*source),
            _ => None,
        };
        let sources: Vec<usize> = steps.iter().filter_map(source).collect();
        assert_eq!(sources, [0, 0, 0, 0, 0, 1, 1, 1], "Job.source");
    }

    // each has what the other has not: round to the first again
    let bad = |n: u64| {
        let flaw = move |a: &Ask, _: usize| match is(a, n) {
            true => Flaw::Flip,
            false => Flaw::None,
        };
        Hub::new(set.files(), flaw)
    };
    let (node, h, h2) = (Node::new(), bad(1), bad(3));
    node.pull(set, &[&h, &h2]);
    assert_eq!(h.blocks(set), [0, 1, 1, 3, 4]);
    assert_eq!(h2.blocks(set), [1, 2, 3, 3]);

    // nobody has block 1: the others' work is kept
    let (node, h, h2) = (Node::new(), bad(1), bad(1));
    let (r, _) = node.run(&set.entry, &[&h, &h2], |_| true);
    assert!(matches!(r, Err(PullError::NoSource(_))), "{r:?}");
    assert_eq!((h.blocks(set).len(), h2.blocks(set).len()), (3, 2));
    assert_eq!(node.sound(set), [0]);
}

/// What the job waits for when no source has the bytes; a busy source is asked once, and a source
/// that is not an HTTP origin never (§7.10).
#[test]
fn what_ends_a_pull_when_no_source_serves() {
    let set = set();
    let answers = |code| Hub::new(set.files(), move |_, _| Flaw::Status(code));
    let (busy, gone, good) = (answers(503), answers(404), Hub::honest(set));
    let closed = {
        let port = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr();
        Source {
            base: format!("http://{}/origin/v1/", port.unwrap()),
            http: None,
        }
    };
    let ends = |sources: &[Source]| {
        let (r, _) = Node::new().run_from(&set.entry, sources, |_| true);
        r.unwrap_err()
    };
    let e = ends(&[gone.source(), busy.source(), closed.clone()]);
    assert!(matches!(e, PullError::Busy { source: 1 }), "{e}");
    assert_eq!((gone.asked().len(), busy.asked().len()), (2, 1));
    let e = ends(&[gone.source(), closed.clone()]);
    assert!(matches!(e, PullError::Offline), "{e}");
    let e = ends(&[gone.source()]);
    assert!(matches!(e, PullError::NoSource(_)), "{e}");
    assert!(e.to_string().contains("404"), "{e}");
    assert!(matches!(ends(&[]), PullError::Offline));

    let other = |base: &str, http| Source {
        base: base.into(),
        http,
    };
    // no address of ours, so a request would fail as offline
    let plain = other("http://192.0.2.1/origin/v1/", None);
    let typed = Some(HttpException::UserTypedDataset);
    let refused = [
        plain,
        other("lora://hub/origin/v1/", typed),
        other("/media/stick", typed),
    ];
    let e = ends(&refused);
    assert!(matches!(e, PullError::NoSource(_)), "{e}");
    assert!(!e.to_string().contains("/stick"), "a URL is not told: {e}");

    // a name, so no loopback address: it passes as the home hub's origin and not without a type
    let named = |http| other(&good.base.replace("127.0.0.1", "localhost"), http);
    let e = ends(&[named(None)]);
    assert!(matches!(e, PullError::NoSource(_)), "{e}");
    let node = Node::new();
    let hub = named(Some(HttpException::HomeHubOrigin));
    let all = [&refused[..], &[closed, busy.source(), hub]].concat();
    node.run_from(&set.entry, &all, |_| true).0.unwrap();
    node.holds(set);
}

/// G15 (12): the whole file answered for a range past its start ends the job, nothing of it written;
/// what was proven stays for a source that can.
#[test]
fn a_source_that_cannot_resume_ends_the_pull() {
    let set = set();
    let whole = Hub::new(set.files(), |_, _| Flaw::Whole);
    let (node, good) = (Node::new(), Hub::honest(set));
    let (r, _) = node.run(&set.entry, &[&whole, &good], |_| true);
    assert!(matches!(r, Err(PullError::CannotResume)), "{r:?}");
    assert_eq!(r.unwrap_err().to_string(), "source cannot resume");
    assert_eq!((whole.blocks(set), good.asked()), (vec![0, 1], vec![]));
    let part = std::fs::read(node.own(set, ".part")).unwrap();
    assert_eq!(part, set.block(0), "the first block and nothing after it");
    node.pull(set, &[&good]);
    assert_eq!(good.blocks(set), [1, 2, 3, 4]);
}

// ---------------------------------------------------------------- the names

/// G15 (5): what a source serves as the sidecar is held to its length, its name and the root before any
/// byte of the file is asked for, and nothing of it stays.
#[test]
fn a_swapped_sidecar_fails_before_any_data_byte() {
    let set = set();
    let theirs = dataset(SIZE, "another dataset of its size");
    let refused = |entry: &Entry, sidecar: &[u8], flaw: Flaw, node: &Node| {
        let files = vec![
            (entry.sha256.clone(), set.data.clone()),
            (entry.outboard_sha256.clone(), sidecar.to_vec()),
        ];
        let hub = Hub::new(files, move |_, _| flaw);
        let (r, _) = node.run(entry, &[&hub, &Hub::honest(set)], |_| true);
        let asked = hub.asked();
        assert!(asked.iter().all(|a| a.name != entry.sha256), "{asked:?}");
        assert_eq!(node.names().1, Vec::<String>::new());
        (r.unwrap_err(), asked.len())
    };
    let (node, entry) = (Node::new(), &set.entry);
    let mut longer = set.sidecar.clone();
    longer.extend([0; 64]);
    for (sidecar, flaw) in [
        (&theirs.sidecar[..], Flaw::None),
        (&set.sidecar[..], Flaw::Flip),
        (&set.sidecar[..], Flaw::Longer),
        (&longer, Flaw::None),
        (&longer, Flaw::Whole),
        (&set.sidecar[64..], Flaw::None),
    ] {
        let (e, asked) = refused(entry, sidecar, flaw, &node);
        assert!(matches!(e, PullError::NameMismatch), "{flaw:?}: {e}");
        assert_eq!((e.to_string().as_str(), asked), ("name mismatch", 1));
    }
    // its own name, another file's hashes
    let mut other = entry.clone();
    other.outboard_sha256 = theirs.entry.outboard_sha256.clone();
    let (e, _) = refused(&other, &theirs.sidecar, Flaw::None, &node);
    assert!(
        matches!(e, PullError::Entry(SidecarError::RootMismatch)),
        "{e}"
    );

    // the true sidecar under a release payload's name: it has its length and its root
    let payload = b"a release payload".repeat(99);
    let mut pin = entry.clone();
    pin.outboard_sha256 = sha256_bytes(&payload);
    let (e, asked) = refused(&pin, &set.sidecar, Flaw::None, &node);
    assert!(matches!(e, PullError::NameMismatch), "{e}");
    assert_eq!((asked, node.names().0.len()), (1, 0));
    // and with that payload held
    let held = node.hold(&pin.outboard_sha256, &payload);
    let (e, asked) = refused(&pin, &set.sidecar, Flaw::None, &node);
    assert!(matches!(e, PullError::NameMismatch), "{e}");
    assert_eq!(asked, 0, "the held payload says enough");
    assert_eq!(Held::of(&node.blob(&pin.outboard_sha256)), held);
}

/// G15 (5): bytes that pass their root under a name that is not theirs never get that name.
#[test]
fn a_wrong_sha256_fails_and_leaves_no_part() {
    let set = set();
    let mut lie = set.entry.clone();
    lie.sha256 = sha256_bytes(b"another pin's file");
    let lying = Set {
        entry: lie.clone(),
        data: set.data.clone(),
        sidecar: set.sidecar.clone(),
    };
    let hub = Hub::honest(&lying);
    let fails = |node: &Node| {
        let (r, steps) = node.run(&lie, &[&hub], |_| true);
        assert!(matches!(r, Err(PullError::NameMismatch)), "{r:?}");
        assert_eq!(node.names(), (vec![], vec![]));
        steps
    };
    // front to back, and on marks an earlier run left: not the marks' fault, and said once
    assert_eq!(readings(&fails(&Node::new())), 0);
    assert_eq!(hub.blocks(&lying), [0, 1, 2, 3, 4]);
    fails(&Node::left(&lying, 3));
    assert_eq!(hub.blocks(&lying), [3, 4]);
}

/// §5.1 (3): a file the tree holds is never replaced, whatever an entry says of its name.
#[test]
fn a_held_file_is_never_replaced() {
    let set = set();
    let hub = Hub::honest(set);
    let e = &set.entry;
    // the entry names a payload held here
    let payload = b"a release payload".repeat(99);
    let mut lie = e.clone();
    lie.sha256 = sha256_bytes(&payload);
    let node = Node::new();
    let held = node.hold(&lie.sha256, &payload);
    let files = vec![
        (lie.sha256.clone(), set.data.clone()),
        (e.outboard_sha256.clone(), set.sidecar.clone()),
    ];
    let liar = Hub::new(files, |_, _| Flaw::None);
    let (r, _) = node.run(&lie, &[&liar], |_| true);
    assert!(matches!(r, Err(PullError::NameMismatch)), "{r:?}");
    assert_eq!(liar.blocks(set), Vec::<u64>::new());
    assert_eq!(Held::of(&node.blob(&lie.sha256)), held);
    assert_eq!(node.names(), (vec![lie.sha256.clone()], vec![]));

    // the entry's own file and sidecar, held for another publisher
    let node = Node::new();
    let held = [
        node.hold(&e.sha256, &set.data),
        node.hold(&e.outboard_sha256, &set.sidecar),
    ];
    node.pull(set, &[]);
    let now = [&e.sha256, &e.outboard_sha256].map(|n| Held::of(&node.blob(n)));
    assert_eq!(now, held);

    // the file alone: only its sidecar is asked for
    let node = Node::new();
    let held = node.hold(&e.sha256, &set.data);
    node.pull(set, &[&hub]);
    let asked = hub.asked();
    assert!(asked.iter().all(|a| a.name == e.outboard_sha256));
    assert_eq!((asked.len(), Held::of(&node.blob(&e.sha256))), (1, held));

    // held, and damaged since: said, not mended
    let mut spoilt = set.data.clone();
    spoilt[BLOCK as usize] ^= 1;
    for (name, bytes) in [
        (&e.sha256, &spoilt[..]),
        (&e.sha256, &set.data[1..]),
        (&e.outboard_sha256, &set.sidecar[1..]),
        (&e.outboard_sha256, &[0; 256]),
    ] {
        let node = Node::new();
        let held = node.hold(name, bytes);
        let (r, _) = node.run(e, &[&hub], |_| true);
        assert!(matches!(r, Err(PullError::HeldDamaged)), "{r:?}");
        assert_eq!(Held::of(&node.blob(name)), held);
        assert_eq!(hub.blocks(set), Vec::<u64>::new());
    }

    // placed by another part of the daemon while the pull ran
    let node = Node::new();
    let mut held = None;
    let (r, _) = node.run(e, &[&hub], |s| {
        if s == (Step::Proven { done: SIZE }) {
            held = Some([
                node.hold(&e.sha256, &set.data),
                node.hold(&e.outboard_sha256, &set.sidecar),
            ]);
        }
        true
    });
    r.unwrap();
    node.holds(set);
    let now = [&e.sha256, &e.outboard_sha256].map(|n| Held::of(&node.blob(n)));
    assert_eq!(Some(now), held);
}

/// §5.5's crash order, as a start settles it: a run with no source tells a file this pull's renames
/// left in the tree from a blob the tree holds for something else, and asks nobody.
#[test]
fn a_run_with_no_source_settles_a_record_whose_name_is_held() {
    let set = set();
    let e = &set.entry;
    // killed between the rename of the file and the index
    let node = Node::new();
    node.hold(&e.sha256, &set.data);
    node.hold(&e.outboard_sha256, &set.sidecar);
    node.pull(set, &[]);

    // a payload's name in a signed entry, killed before the sidecar came, and after
    let payload = b"a release payload".repeat(99);
    let mut lie = e.clone();
    lie.sha256 = sha256_bytes(&payload);
    let node = Node::new();
    let held = node.hold(&lie.sha256, &payload);
    let (r, _) = node.run(&lie, &[], |_| true);
    assert!(matches!(r, Err(PullError::Offline)), "{r:?}");
    let copy = format!("{}.outboard", lie.sha256);
    std::fs::write(node.0.path().join("incoming").join(copy), &set.sidecar).unwrap();
    let (r, _) = node.run(&lie, &[], |_| true);
    assert!(matches!(r, Err(PullError::NameMismatch)), "{r:?}");
    assert_eq!(Held::of(&node.blob(&lie.sha256)), held);
    assert_eq!(node.names(), (vec![lie.sha256.clone()], vec![]));
}

/// A link under any of the pull's names is refused, and what it points at is not written.
#[test]
fn a_planted_link_is_not_followed() {
    let set = set();
    let hub = Hub::honest(set);
    let victim = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(victim.path(), b"theirs").unwrap();
    for suffix in [".part", ".blocks", ".outboard"] {
        let node = Node::left(set, 1);
        std::fs::remove_file(node.own(set, suffix)).unwrap();
        symlink(victim.path(), node.own(set, suffix)).unwrap();
        let (r, _) = node.run(&set.entry, &[&hub], |_| true);
        assert!(matches!(r, Err(PullError::Disk(_))), "{suffix}: {r:?}");
        assert_eq!(std::fs::read(victim.path()).unwrap(), b"theirs", "{suffix}");
    }
    for name in [&set.entry.sha256, &set.entry.outboard_sha256] {
        let node = Node::new();
        node.hold("x", b"");
        symlink(victim.path(), node.blob(name)).unwrap();
        let (r, _) = node.run(&set.entry, &[&hub], |_| true);
        assert!(matches!(r, Err(PullError::Disk(_))), "{r:?}");
        assert!(node.blob(name).is_symlink());
    }
    assert_eq!(std::fs::read(victim.path()).unwrap(), b"theirs");
}

/// G15 (11): `incoming/` and `blob/` on two filesystems: refused at start.
#[test]
fn two_filesystems_are_refused_before_any_request() {
    let (set, node) = (set(), Node::new());
    let here = std::fs::metadata(node.0.path()).unwrap().dev();
    let elsewhere = ["/dev/shm", "/run", env!("CARGO_TARGET_TMPDIR")]
        .into_iter()
        .filter(|d| std::fs::metadata(d).is_ok_and(|m| m.dev() != here))
        .find_map(|d| tempfile::tempdir_in(d).ok())
        .expect("a writable filesystem beside the temp directory's");
    symlink(elsewhere.path(), node.0.path().join("incoming")).unwrap();
    let hub = Hub::honest(set);
    let (r, steps) = node.run(&set.entry, &[&hub], |_| true);
    assert!(matches!(r, Err(PullError::OtherFilesystem)), "{r:?}");
    assert_eq!((steps, hub.asked()), (vec![], vec![]));
    assert_eq!(node.names(), (vec![], vec![]));
}

/// The index that cannot be written is said; the file is in the tree and the next run only tells it.
#[test]
fn an_index_that_fails_leaves_the_file_held() {
    let (set, node) = (set(), Node::new());
    let hub = Hub::honest(set);
    let pull = Pull {
        origin: node.0.path(),
        entry: &set.entry,
        sources: &[hub.source()],
    };
    let r = pull.run(|_| true, || Err(io::Error::other("full")));
    assert!(matches!(r, Err(PullError::Index(_))), "{r:?}");
    node.holds(set);
    hub.asked();
    node.pull(set, &[&hub]);
    assert_eq!(hub.asked(), []);
}
