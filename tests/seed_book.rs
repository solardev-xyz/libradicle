//! The seed book (`seeds::effective` and `seeds::install`): a profile's
//! preferred seeds, then the shipped seeds, which are seeds of the main
//! network, for a profile with a dynamic peer set, heartwood's default. A
//! profile on another network, or with a static peer set ("my configured
//! peers alone"), gets its preferred seeds alone. A profile with none, as
//! heartwood writes every new one, gets the shipped seeds when it is on the
//! main network with a dynamic peer set, and nothing otherwise.
//!
//! Every node here dials through a gate that refuses every target and
//! resolves no name, so a dial fails before any socket or DNS query.
//! Refusing a name takes the gate a while, as a lookup does, so that a
//! dynamic node's own dials of its address book are in flight as the pass
//! dials: Windows runners' timing alone made that a coin toss.

mod common;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use libradicle::{Embedded, HostKey, Options};
use radicle::node::address::Store as _;

/// A gate that refuses every target and resolves no name, the name after
/// [`REFUSAL`].
#[derive(Debug)]
struct Refusing;

/// How long [`Refusing`] takes to refuse a name. On Linux, 50 ms made every
/// dynamic test here count seeds connected that weren't, before
/// `connect_seed_book` waited for the node's own dials (libradicle #48's
/// Windows runs); 5 ms, some.
const REFUSAL: Duration = Duration::from_millis(50);

impl radicle::node::dial::Gate for Refusing {
    fn allows(&self, _: &radicle::node::Address, _: &std::net::SocketAddr) -> bool {
        false
    }

    fn resolve(&self, _: &str, _: u16) -> std::io::Result<Vec<std::net::SocketAddr>> {
        std::thread::sleep(REFUSAL);
        Err(std::io::ErrorKind::PermissionDenied.into())
    }
}

/// A preferred seed at a loopback address nothing listens on.
const PREFERRED: &str = "z6MktwupdmLXVVqTzCw4i46r4uGyosGXRnR3XjN4Zq7oMMsw@127.0.0.1:1";

/// A home on `network` with a `peers` peer set (`static` or `dynamic`) and
/// one preferred seed.
fn home(name: &str, network: &str, peers: &str) -> PathBuf {
    configured(name, network, peers, &format!(r#""{PREFERRED}""#))
}

/// A home on `network` with a `peers` peer set and `seeds`, the members of
/// its `preferredSeeds`.
fn configured(name: &str, network: &str, peers: &str, seeds: &str) -> PathBuf {
    let home = empty(name);
    std::fs::write(
        home.join("config.json"),
        format!(
            r#"{{"preferredSeeds":[{seeds}],"node":{{"alias":"seeds","network":"{network}","connect":[],"peers":{{"type":"{peers}"}}}}}}"#
        ),
    )
    .unwrap();
    home
}

/// Whether `book` holds nothing but, perhaps, the preferred seed.
fn at_most_the_preferred_seed(book: &BTreeSet<String>) -> bool {
    book.is_empty() || *book == [PREFERRED.split('@').next().unwrap().to_owned()].into()
}

/// An empty home: no `config.json`, as before a node's first start.
fn empty(name: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!("lr-seeds-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    home
}

fn start(home: &Path) -> Embedded {
    let mut bytes = vec![41u8; 32];
    common::start_with_key(
        Options {
            home: home.to_path_buf(),
            alias: "seeds".into(),
            listen: vec![],
            control_socket: false,
            routing: Some(common::routing_with(Some(Arc::new(Refusing)))),
            seeding_policy: None,
            inventory: None,
            isolated: false,
            repositories: None,
        },
        HostKey::from_bytes(&mut bytes).expect("32 bytes"),
    )
    .expect("start")
}

/// The node IDs in `home`'s address book.
fn address_book(home: &Path) -> BTreeSet<String> {
    let book = radicle::profile::Home::new(home)
        .unwrap()
        .addresses(Default::default())
        .unwrap();
    book.entries()
        .unwrap()
        .map(|entry| entry.node.to_string())
        .collect()
}

/// Every seed the node's seed book holds, by the dials `connect_seed_book`
/// tries: one per candidate, each refused by the gate. Exact for a node with
/// a static peer set, or none to bootstrap from, which dials nothing on its
/// own: a dynamic main-network node's own dials of the address book (Iris and
/// Rosa, and the shipped seeds) take sessions the pass then skips, so for one
/// of those see [`dynamic_book`].
fn seed_book(node: &Embedded) -> usize {
    node.connect_seed_book(Duration::from_secs(10))
        .expect("a seed book report")
        .attempted
}

/// For a dynamic main-network node, whose own dials race the pass: its book
/// has at least the four seeds `connect_seed_book` aims for, each dial the
/// pass made was refused, and the shipped seeds are in the address book
/// (`seeds::install`, before the node runs). `seeds::effective`'s unit
/// tests pin the book itself.
///
/// A seed the node itself began to dial after the pass looked at its
/// sessions is one heartwood answers the pass's dial of as connected, at
/// once; the pass waits for that dial instead, which the gate refuses too
/// (libradicle's `dial_seed`). Before it did, Windows runs counted up to
/// four such seeds connected.
fn dynamic_book(node: &Embedded, home: &Path) {
    let report = node
        .connect_seed_book(Duration::from_secs(10))
        .expect("a seed book report");
    assert_eq!(report.target, 4, "{report:?}");
    assert_eq!(report.connected, 0, "{report:?}");
    assert_eq!(report.failures.len(), report.attempted, "{report:?}");
    let book = address_book(home);
    assert_eq!(book.len(), 14, "the address book holds {book:?}");
}

#[test]
fn a_test_network_profile_with_a_preferred_seed_gets_that_seed_alone() {
    let home = home("test", "test", "static");
    let node = start(&home);
    assert_eq!(seed_book(&node), 1);
    let book = address_book(&home);
    assert!(
        at_most_the_preferred_seed(&book),
        "the address book holds {book:?}"
    );
    node.shutdown().expect("clean shutdown");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_dynamic_main_network_profile_with_a_preferred_seed_gets_the_shipped_seeds_after_it() {
    let home = home("main", "main", "dynamic");
    let node = start(&home);
    // The preferred seed, then the fourteen shipped ones.
    dynamic_book(&node, &home);
    node.shutdown().expect("clean shutdown");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_static_main_network_profile_with_a_preferred_seed_gets_that_seed_alone() {
    let home = home("main-static", "main", "static");
    let node = start(&home);
    // A static peer set is its configured peers alone: no shipped seed is
    // dialled or installed.
    assert_eq!(seed_book(&node), 1);
    let book = address_book(&home);
    assert!(
        at_most_the_preferred_seed(&book),
        "the address book holds {book:?}"
    );
    node.shutdown().expect("clean shutdown");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_dynamic_main_network_profile_with_no_preferred_seed_gets_the_shipped_seeds() {
    let home = configured("main-none", "main", "dynamic", "");
    let node = start(&home);
    // An empty list is no longer a host's isolation: `Options::isolated` is.
    dynamic_book(&node, &home);
    node.shutdown().expect("clean shutdown");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_static_main_network_profile_with_no_preferred_seed_dials_and_installs_nothing() {
    let home = configured("main-static-none", "main", "static", "");
    let node = start(&home);
    let report = node
        .connect_seed_book(Duration::from_secs(10))
        .expect("a seed book report");
    assert_eq!((report.attempted, report.target), (0, 0), "{report:?}");
    let book = address_book(&home);
    assert!(book.is_empty(), "the address book holds {book:?}");
    node.shutdown().expect("clean shutdown");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_fresh_home_gets_the_shipped_seeds() {
    let home = empty("fresh");
    let node = start(&home);
    // The profile the node wrote: heartwood's defaults, the main network, a
    // dynamic peer set and no preferred seed (heartwood 5790e319).
    let config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(home.join("config.json")).unwrap()).unwrap();
    assert_eq!(config["preferredSeeds"], serde_json::json!([]), "{config}");
    assert_eq!(config["node"]["network"], "main", "{config}");
    assert_eq!(config["node"]["peers"]["type"], "dynamic", "{config}");
    // The shipped seeds, Iris and Rosa among them, whom heartwood's own
    // bootstrap of an empty address book adds too.
    dynamic_book(&node, &home);
    node.shutdown().expect("clean shutdown");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_test_network_profile_with_no_preferred_seed_has_no_seed_book() {
    // A dynamic peer set: the network alone keeps the shipped seeds out.
    let home = configured("test-none", "test", "dynamic", "");
    let node = start(&home);
    let report = node
        .connect_seed_book(Duration::from_secs(10))
        .expect("a seed book report");
    assert_eq!((report.attempted, report.target), (0, 0), "{report:?}");
    assert!(address_book(&home).is_empty());
    node.shutdown().expect("clean shutdown");
    let _ = std::fs::remove_dir_all(&home);
}
