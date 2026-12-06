//! A clone waits for heartwood's fetch only within its budget (libradicle
//! #50), even where heartwood holds the fetch past it: queued behind another
//! repository's fetch from the same peer (heartwood runs one at a time per
//! peer), or joined to a fetch of the same repository already running. Its
//! own timeout counts only from when its fetch starts, so a clone that
//! waited on heartwood's answer was held until the fetch ahead of it ended.
//!
//! Two real nodes: a seed, and the node that clones from it through a relay
//! on loopback. The relay pauses: it holds what it reads, so a fetch under
//! way stalls, its session still up. A first clone's fetch stalls there,
//! with a long budget; the clones behind it, with short ones, answer
//! `Timeout` at their budgets, their fetches listed until heartwood answers
//! them. Once the relay goes on, it does.
//!
//! First, a clone whose fetch starts at once, and stalls: heartwood's own
//! timeout for it is what was left of the clone's budget, not its per-peer
//! timeout, so heartwood answers it about when the clone does.

mod common;

use std::io::{self, Read as _, Write as _};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use libradicle::{CancelToken, Embedded, Error, FetchPolicy, HostKey, Options, CANCEL_SLICE};
use radicle::git::raw as git2;
use radicle::identity::RepoId;

/// How long a test waits, at most, for something it expects soon.
const SOON: Duration = Duration::from_secs(60);

/// What a clone may take past its budget: its last slice, and a slow
/// machine's scheduling.
const SLACK: Duration = Duration::from_secs(2);

/// Whether a relay holds what it reads.
#[derive(Default)]
struct Paused {
    paused: Mutex<bool>,
    changed: Condvar,
}

impl Paused {
    fn set(&self, paused: bool) {
        *self.paused.lock().unwrap() = paused;
        self.changed.notify_all();
    }

    /// Waits while paused.
    fn wait(&self) {
        let _going = self
            .changed
            .wait_while(self.paused.lock().unwrap(), |paused| *paused)
            .unwrap();
    }
}

/// A relay on loopback to `target`, which can pause.
struct Relay {
    addr: SocketAddr,
    paused: Arc<Paused>,
    stop: Arc<AtomicBool>,
    open: Arc<Mutex<Vec<TcpStream>>>,
    thread: Option<JoinHandle<()>>,
}

impl Relay {
    fn start(target: SocketAddr) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let paused = Arc::new(Paused::default());
        let stop = Arc::new(AtomicBool::new(false));
        let open = Arc::new(Mutex::new(Vec::new()));
        let thread = {
            let (paused, stop, open) = (paused.clone(), stop.clone(), open.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(inbound) = stream else { continue };
                    let Ok(outbound) = TcpStream::connect(target) else {
                        let _ = inbound.shutdown(Shutdown::Both);
                        continue;
                    };
                    let mut streams = open.lock().unwrap();
                    streams.push(inbound.try_clone().unwrap());
                    streams.push(outbound.try_clone().unwrap());
                    drop(streams);
                    pipe(
                        inbound.try_clone().unwrap(),
                        outbound.try_clone().unwrap(),
                        paused.clone(),
                    );
                    pipe(outbound, inbound, paused.clone());
                }
            })
        };
        Relay {
            addr,
            paused,
            stop,
            open,
            thread: Some(thread),
        }
    }

    /// Holds what it reads from here on, each connection still open.
    fn pause(&self) {
        self.paused.set(true);
    }

    /// Passes what it holds, and goes on.
    fn go_on(&self) {
        self.paused.set(false);
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.go_on();
        self.stop.store(true, Ordering::SeqCst);
        for stream in self.open.lock().unwrap().drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
        // Wakes the accept.
        let _ = TcpStream::connect(self.addr);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Copies `from` to `to` on a thread of its own, holding what it reads while
/// `paused`, and closes both at the end of either.
fn pipe(mut from: TcpStream, mut to: TcpStream, paused: Arc<Paused>) {
    std::thread::spawn(move || {
        let mut buffer = vec![0; 64 * 1024];
        let _ = (|| -> io::Result<()> {
            loop {
                let read = from.read(&mut buffer)?;
                if read == 0 {
                    return Ok(());
                }
                paused.wait();
                to.write_all(&buffer[..read])?;
            }
        })();
        let _ = to.shutdown(Shutdown::Both);
        let _ = from.shutdown(Shutdown::Both);
    });
}

/// A free port on loopback, for the seed to listen on.
fn free_port() -> SocketAddr {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}

/// A home on the test network with a static peer set, and `seed` as its one
/// preferred seed, if any.
fn home(name: &str, seed: Option<&str>) -> PathBuf {
    let home = std::env::temp_dir().join(format!("lr-queue-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let seeds = seed.map(|seed| format!(r#""{seed}""#)).unwrap_or_default();
    std::fs::write(
        home.join("config.json"),
        format!(
            r#"{{"preferredSeeds":[{seeds}],"node":{{"alias":"{name}","network":"test","connect":[],"peers":{{"type":"static"}}}}}}"#
        ),
    )
    .unwrap();
    home
}

fn start(home: &Path, alias: &str, key: u8, listen: Vec<SocketAddr>) -> Embedded {
    let mut bytes = vec![key; 32];
    common::start_with_key(
        Options {
            home: home.to_path_buf(),
            alias: alias.into(),
            listen,
            control_socket: false,
            routing: Some(common::routing()),
            seeding_policy: None,
            inventory: None,
            isolated: false,
            repositories: None,
        },
        HostKey::from_bytes(&mut bytes).expect("32 bytes"),
    )
    .expect("start")
}

/// A repository named `name` imported into `node`, from a working copy with
/// one commit.
fn import(node: &mut Embedded, name: &str) -> RepoId {
    let work = std::env::temp_dir().join(format!("lr-queue-work-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();
    let repo = git2::Repository::init(&work).unwrap();
    std::fs::write(work.join("README.md"), format!("# {name}\n")).unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("README.md")).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let signature = git2::Signature::now("Queue", "queue@example.invalid").unwrap();
    repo.commit(
        Some("refs/heads/master"),
        &signature,
        &signature,
        "First",
        &tree,
        &[],
    )
    .unwrap();
    let rid = node
        .import_repo(&work, name, "A queue test.", "master")
        .expect("import");
    let _ = std::fs::remove_dir_all(&work);
    rid
}

/// Waits up to `within` for `done`, or panics naming `what`.
fn wait_for(what: &str, within: Duration, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < within, "no {what} within {within:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The fetches `node` lists as waiting, each with whether it's overdue.
fn fetches(node: &Embedded) -> Vec<bool> {
    node.waiting_on_node()
        .iter()
        .filter(|wait| wait.call == "fetch" && wait.clone)
        .map(|wait| wait.overdue)
        .collect()
}

#[test]
fn a_clone_behind_a_stalled_fetch_answers_at_its_budget() {
    let listen = free_port();
    let seed_home = home("seed", None);
    let mut seed = start(&seed_home, "seed", 81, vec![listen]);
    let (first, queued, control) = (
        import(&mut seed, "first"),
        import(&mut seed, "queued"),
        import(&mut seed, "control"),
    );
    let relay = Relay::start(listen);
    let node_home = home(
        "node",
        Some(&format!("{}@{}", seed.identity().nid, relay.addr)),
    );
    let node = start(&node_home, "node", 82, vec![]);
    let report = node
        .connect_seed_book(Duration::from_secs(10))
        .expect("a seed book report");
    assert_eq!(report.connected, 1, "{report:?}");

    // Through the relay going on, a clone completes.
    node.clone_repo(control, SOON).expect("a clone");
    assert!(node.waiting_on_node().is_empty());

    relay.pause();
    // A clone with a short budget and a long per-peer timeout: its fetch
    // starts, and stalls. The clone answers at its budget, and heartwood
    // gives up on the fetch at it too.
    let budget = Duration::from_millis(1500);
    let short = FetchPolicy {
        overall_timeout: budget,
        peer_timeout: SOON,
        ..FetchPolicy::default()
    };
    let asked = Instant::now();
    let cloned = node.clone_repo_with(first, &short, &CancelToken::new(), &mut |_| {});
    let took = asked.elapsed();
    assert!(
        matches!(cloned, Err(Error::Timeout(rid)) if rid == first),
        "{cloned:?}"
    );
    assert!(took >= budget && took < budget + SLACK, "{took:?}");
    wait_for("heartwood's answer", SLACK, || fetches(&node).is_empty());

    // A first clone, with a long budget: its fetch starts, and stalls.
    let cancel = CancelToken::new();
    let (answer, answered) = mpsc::channel();
    let started = {
        let (network, cancel) = (node.network(), cancel.clone());
        std::thread::spawn(move || {
            let mut network = network;
            let policy = FetchPolicy::from_timeout(SOON);
            let cloned = network.clone_repo_with(first, &policy, &cancel, &mut |_| {});
            answer.send(cloned).unwrap();
        })
    };
    wait_for("the first fetch", SOON, || fetches(&node) == [false]);
    // Its command reaches the reactor, which starts it.
    std::thread::sleep(Duration::from_millis(500));

    // A clone of another repository, from the same peer: heartwood queues its
    // fetch behind the first. It answers at its budget.
    let clone = |rid: RepoId| {
        let asked = Instant::now();
        let cloned = node.clone_repo_with(
            rid,
            &FetchPolicy::from_timeout(budget),
            &CancelToken::new(),
            &mut |_| {},
        );
        (cloned, asked.elapsed())
    };
    let (cloned, took) = clone(queued);
    assert!(
        matches!(cloned, Err(Error::Timeout(rid)) if rid == queued),
        "{cloned:?}"
    );
    assert!(took >= budget && took < budget + SLACK, "{took:?}");
    // A clone of the same repository: heartwood joins its fetch to the
    // first. It answers at its budget too.
    let (cloned, took) = clone(first);
    assert!(
        matches!(cloned, Err(Error::Timeout(rid)) if rid == first),
        "{cloned:?}"
    );
    assert!(took >= budget && took < budget + SLACK, "{took:?}");
    // The first fetch went on all along, within its own budget: the two are
    // listed, overdue, behind it.
    assert!(
        matches!(answered.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "the first clone answered"
    );
    assert_eq!(fetches(&node), [false, true, true]);

    // The first clone, cancelled while its fetch waits, answers within a
    // slice.
    let asked = Instant::now();
    cancel.cancel();
    let cloned = answered
        .recv_timeout(SOON)
        .expect("the first clone's answer");
    let took = asked.elapsed();
    assert!(matches!(cloned, Err(Error::Cancelled)), "{cloned:?}");
    assert!(took < CANCEL_SLICE + SLACK, "{took:?}");
    started.join().unwrap();
    assert_eq!(fetches(&node), [true, true, true]);

    // The relay goes on: heartwood answers each fetch, and they end.
    relay.go_on();
    wait_for("end of the fetches", SOON, || {
        node.waiting_on_node().is_empty()
    });

    node.shutdown().expect("node shutdown");
    seed.shutdown().expect("seed shutdown");
    drop(relay);
    let _ = std::fs::remove_dir_all(&node_home);
    let _ = std::fs::remove_dir_all(&seed_home);
}
