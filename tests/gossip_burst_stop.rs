//! freedom-core #612: a host's stop doesn't wait for the gossip burst its
//! node is handling.
//!
//! A fresh node asks each peer for a day of backlog, and receives hundreds of
//! seeds' node announcements in its first seconds. Before heartwood #36, its
//! reactor read a stop only after it had handled every event of its turn:
//! turns of up to 14 s, and freedom-radicled's 3 s stop missed its bound.
//! heartwood #36 made two changes:
//! - **(b)** a stop preempts the reactor: it is read between events, frames,
//!   outbox items and commands;
//! - **(d)** a received announcement's proof of work isn't computed. That
//!   was an scrypt hash of about 70 ms each, in release.
//!
//! **This test covers (b) only.** Debug builds hash with trivial parameters
//! (`POW_PARAMS` = (1, 1, 1)), so they never had (d)'s cost. Each seed's
//! announcement is made slow at the node's gate instead: 50 ms for its
//! address, which heartwood checks as it takes the address into its address
//! book. (d) is covered by heartwood's own test, and by freedom-radicled's
//! release measurement.

mod common;

use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use libradicle::{Asked, Embedded, HomeLock, HostKey, Options, ThreadEnd};
use radicle::crypto::Signer as _;

/// The seeds whose announcements the peer replays.
const SEEDS: u16 = 100;
/// How long the node takes over each of them.
const DELAY: Duration = Duration::from_millis(50);
/// The first of the seeds' ports, on loopback, one each.
const FIRST_PORT: u16 = 20_001;
/// The host's stop bound (freedom-radicled's).
const STOP_WITHIN: Duration = Duration::from_secs(3);

/// A gate that takes [`DELAY`] over each seed's address, tells the test when
/// it takes the first, and counts those it takes after `asked`. Every other
/// address passes at once, and no name resolves.
#[derive(Debug)]
struct SlowSeeds {
    first: Mutex<Option<mpsc::Sender<()>>>,
    asked: AtomicBool,
    after: AtomicUsize,
}

impl radicle::node::dial::Gate for SlowSeeds {
    fn allows(&self, _: &radicle::node::Address, addr: &SocketAddr) -> bool {
        if !(FIRST_PORT..FIRST_PORT + SEEDS).contains(&addr.port()) {
            return true;
        }
        if self.asked.load(Ordering::SeqCst) {
            self.after.fetch_add(1, Ordering::SeqCst);
        }
        if let Some(first) = self.first.lock().unwrap().take() {
            first.send(()).ok();
        }
        std::thread::sleep(DELAY);
        true
    }

    fn resolve(&self, _: &str, _: u16) -> std::io::Result<Vec<SocketAddr>> {
        Ok(vec![])
    }
}

fn key(byte: u8) -> HostKey {
    let mut bytes = vec![byte; 32];
    HostKey::from_bytes(&mut bytes).expect("32 bytes")
}

/// The node ID of [`key`]`(byte)`.
fn nid(byte: u8) -> radicle::node::NodeId {
    *radicle::crypto::SigningKey::from_seed(radicle::crypto::Seed::new([byte; 32])).public_key()
}

/// A home on the test network with a static peer set: one that relays
/// others' announcements, or one with `seed` as its one preferred seed.
fn home(name: &str, seed: Option<&str>) -> PathBuf {
    let home = std::env::temp_dir().join(format!("lr-burst-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let seeds = seed.map(|seed| format!(r#""{seed}""#)).unwrap_or_default();
    std::fs::write(
        home.join("config.json"),
        format!(
            r#"{{"preferredSeeds":[{seeds}],"node":{{"alias":"{name}","network":"test","relay":"always","connect":[],"peers":{{"type":"static"}}}}}}"#
        ),
    )
    .unwrap();
    home
}

fn start(
    home: &Path,
    alias: &str,
    key_byte: u8,
    listen: Vec<SocketAddr>,
    routing: libradicle::Routing,
) -> Embedded {
    common::start_with_key(
        Options {
            home: home.to_path_buf(),
            alias: alias.into(),
            listen,
            control_socket: false,
            routing: Some(routing),
            seeding_policy: None,
            inventory: None,
            isolated: false,
            repositories: None,
        },
        key(key_byte),
    )
    .expect("start")
}

/// Writes [`SEEDS`] seeds' node announcements, each with its address on
/// loopback at its own port, into the gossip store of the node on `home`,
/// as if it had received them a second ago.
fn store_seeds(home: &Path) {
    use radicle_protocol::service::gossip::Store as _;
    use radicle_protocol::service::message::{Message, NodeAnnouncement};

    let home = radicle::profile::Home::new(home).unwrap();
    let mut db = home.database_mut(Default::default()).unwrap();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let timestamp = radicle::node::Timestamp::try_from(now.as_millis() as u64 - 1_000).unwrap();
    for i in 0..SEEDS {
        let signer =
            radicle::crypto::SigningKey::from_seed(radicle::crypto::Seed::new([100 + i as u8; 32]));
        let addresses: Vec<radicle::node::Address> =
            vec![SocketAddr::from(([127, 0, 0, 1], FIRST_PORT + i)).into()];
        let announcement = NodeAnnouncement {
            version: radicle::node::PROTOCOL_VERSION,
            features: radicle::node::Features::SEED,
            timestamp,
            alias: radicle::node::Alias::new(format!("seed{i}")),
            addresses: addresses.try_into().unwrap(),
            nonce: 0,
            agent: radicle::node::UserAgent::default(),
        }
        .solve(0)
        .unwrap();
        let Message::Announcement(announcement) = Message::node(announcement, &signer) else {
            unreachable!("a node announcement");
        };
        assert!(db
            .announced(&announcement.node, &announcement)
            .unwrap()
            .is_some());
    }
}

#[test]
// freedom-core #612, heartwood #36 (b): a stop asked while the node handles
// a peer's burst of 100 seeds' announcements, 50 ms each, returns within
// freedom-radicled's 3 s: the node's thread stopped, as this call asked, and
// its home let go of. It handles no seed after the stop but, at most, the
// one in hand. Before #36 the reactor handled the whole burst first, 5 s.
fn a_stop_during_a_gossip_burst_returns_within_its_bound() {
    let listen = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let peer_home = home("peer", None);
    store_seeds(&peer_home);
    let peer = start(&peer_home, "peer", 61, vec![listen], common::routing());

    let (first, at_first) = mpsc::channel();
    let gate = Arc::new(SlowSeeds {
        first: Mutex::new(Some(first)),
        asked: AtomicBool::new(false),
        after: AtomicUsize::new(0),
    });
    let node_home = home("node", Some(&format!("{}@{listen}", nid(61))));
    let mut node = start(
        &node_home,
        "node",
        13,
        vec![],
        common::routing_with(Some(gate.clone())),
    );
    let connected = node
        .connect_preferred_seeds(Duration::from_secs(20))
        .expect("connect");
    assert_eq!(connected, 1, "the node didn't connect to its peer");
    at_first
        .recv_timeout(Duration::from_secs(60))
        .expect("the node handles the peer's seeds");

    gate.asked.store(true, Ordering::SeqCst);
    let started = Instant::now();
    let stopped = node.shutdown_within(STOP_WITHIN);
    let took = started.elapsed();

    assert_eq!(stopped.asked, Asked::ThisCall, "{stopped:?}");
    assert_eq!(
        stopped.thread,
        ThreadEnd::Stopped,
        "{stopped:?} after {took:?}"
    );
    assert!(matches!(stopped.home, HomeLock::Released), "{stopped:?}");
    assert!(stopped.is_done(), "{stopped:?}");
    let after = gate.after.load(Ordering::SeqCst);
    assert!(after <= 1, "the node handled {after} seeds after the stop");

    peer.shutdown().expect("the peer stops");
    let _ = std::fs::remove_dir_all(&peer_home);
    let _ = std::fs::remove_dir_all(&node_home);
}
