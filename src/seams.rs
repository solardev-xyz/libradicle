//! Test observation seams for the bounded walks: counters the walks bump,
//! and a hook that cancels a walk's token where a test asks. Test builds
//! only, and per thread: a test reads what its own calls did.

use std::cell::{Cell, RefCell};
use std::thread::LocalKey;

use crate::CancelToken;

/// A step of `repo_stats_bounded` a test can cancel its token at, just
/// before the token is checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Each commit walked.
    Commit,
    /// Each signed remote.
    Remote,
}

thread_local! {
    /// Entries `list_repos_bounded` has read from the storage directory.
    pub(crate) static ENTRIES: Cell<usize> = const { Cell::new(0) };
    /// Repositories `list_repos_bounded` has opened.
    pub(crate) static OPENED: Cell<usize> = const { Cell::new(0) };
    /// Commits `repo_stats_bounded` has read on from, past its token check.
    pub(crate) static COMMITS: Cell<usize> = const { Cell::new(0) };
    /// Signed remotes `repo_stats_bounded` has read on from, past its token
    /// check.
    pub(crate) static REMOTES: Cell<usize> = const { Cell::new(0) };
    /// The step `repo_stats_bounded` cancels its token at, if any.
    static CANCEL_AT: Cell<Option<Step>> = const { Cell::new(None) };
    /// What a test runs once a signed-refs read has resolved the head it
    /// reads at, before it reads there.
    static RESOLVED: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
}

thread_local! {
    /// What a test runs once a canonical-head resolution has looked a
    /// delegate's tip up, before it sizes it.
    static TIP_PINNED: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
}

/// Runs the test's hook, if any, once a delegate's tip is looked up.
pub(crate) fn tip_pinned() {
    TIP_PINNED.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook();
        }
    });
}

/// Runs the test's hook, if any, once a signed-refs read has resolved its
/// head.
pub(crate) fn resolved() {
    RESOLVED.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook();
        }
    });
}

pub(crate) fn bump(counter: &'static LocalKey<Cell<usize>>) {
    counter.with(|count| count.set(count.get() + 1));
}

/// Cancels `token` if this is the step a test cancels at.
pub(crate) fn at(step: Step, token: &CancelToken) {
    if CANCEL_AT.with(Cell::get) == Some(step) {
        token.cancel();
    }
}

fn read(counter: &'static LocalKey<Cell<usize>>) -> usize {
    counter.with(|count| count.replace(0))
}

/// A failure a test gives the next wait on the node made on its thread,
/// once the wait's place is taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WaitFault {
    /// Its thread doesn't start, as with a failed spawn.
    Spawn,
    /// Its thread panics before it asks the node.
    Panic,
}

thread_local! {
    static WAIT_FAULT: Cell<Option<WaitFault>> = const { Cell::new(None) };
}

/// The failure the test gives this wait, if any, taken: it fails once.
pub(crate) fn wait_fault() -> Option<WaitFault> {
    WAIT_FAULT.with(Cell::take)
}

fn fail_next_wait(fault: WaitFault) {
    WAIT_FAULT.with(|next| next.set(Some(fault)));
}

/// What a test runs on a wait's own thread before it asks the node: a
/// reactor slow to answer that call, or one that answers it only once the
/// test lets it.
pub(crate) type Stall = Box<dyn FnOnce() + Send>;

thread_local! {
    /// The stalls a test gives the next waits on the node made on its
    /// thread, by the call's name.
    static STALLS: RefCell<Vec<(&'static str, Stall)>> = const { RefCell::new(Vec::new()) };
}

/// The stall the test gives this wait, named `call`, if any, taken: each
/// stalls one wait.
pub(crate) fn stall(call: &str) -> Option<Stall> {
    STALLS.with(|stalls| {
        let mut stalls = stalls.borrow_mut();
        let at = stalls.iter().position(|(name, _)| *name == call)?;
        Some(stalls.remove(at).1)
    })
}

/// Gives the next wait named `call` made on this thread `stall`.
fn stall_next(call: &'static str, stall: impl FnOnce() + Send + 'static) {
    STALLS.with(|stalls| stalls.borrow_mut().push((call, Box::new(stall))));
}

mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::{
        Bounds, Embedded, Error, FetchPolicy, HostKey, Options, Progress, RepoId, CANCEL_SLICE,
        CLONE_WAIT_LIMIT, NODE_WAIT_LIMIT,
    };

    struct Fixture {
        dir: PathBuf,
        node: Embedded,
        /// The repositories imported, and each one's commit.
        repos: Vec<(RepoId, String)>,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// A node that dials nobody, with `repos` imported repositories of one
    /// commit each.
    fn fixture(name: &str, repos: usize) -> Fixture {
        // Short: a COB ref's path in storage, under it, is long enough to
        // pass Windows' 260 characters under a long name.
        let dir = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("config.json"),
            r#"{"preferredSeeds":[],"node":{"alias":"seams","network":"test","connect":[],"peers":{"type":"static"}}}"#,
        )
        .unwrap();
        let mut bytes = vec![7u8; 32];
        let key = HostKey::from_bytes(&mut bytes).expect("32 bytes");
        let opts = Options {
            home: home.clone(),
            alias: "seams".into(),
            listen: vec![],
            control_socket: false,
            routing: Some(crate::Routing {
                proxy: None,
                onion: radicle::node::config::AddressConfig::Drop,
                gate: crate::hermetic::gate(),
            }),
            seeding_policy: None,
            inventory: None,
            isolated: false,
            repositories: None,
        };
        crate::hermetic::check(
            &opts.home,
            opts.isolated,
            &opts.listen,
            Some((None, &radicle::node::config::AddressConfig::Drop)),
        );
        let mut node = Embedded::start_with_key(opts, key).expect("start");
        let repos = (0..repos)
            .map(|i| {
                let work = dir.join(format!("work{i}"));
                let repo = git2::Repository::init(&work).unwrap();
                repo.set_head("refs/heads/main").unwrap();
                std::fs::write(work.join("README"), format!("repo {i}\n")).unwrap();
                let mut index = repo.index().unwrap();
                index.add_path("README".as_ref()).unwrap();
                let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
                let signature = git2::Signature::now("Test", "test@example.com").unwrap();
                let commit = repo
                    .commit(
                        Some("refs/heads/main"),
                        &signature,
                        &signature,
                        "first",
                        &tree,
                        &[],
                    )
                    .unwrap();
                let rid = node
                    .import_repo(&work, &format!("repo{i}"), "", "main")
                    .expect("import");
                (rid, commit.to_string())
            })
            .collect();
        Fixture { dir, node, repos }
    }

    fn budget(budget: u64) -> Bounds {
        Bounds::new(CancelToken::new(), budget)
    }

    // Review of libradicle #40, round 1: a COB change is committed before
    // it's announced, so every failure of the announcement's wait, not only
    // its bound and the cap, is an announcement's error, and the change
    // stands. The wait's thread doesn't start, or panics before it asks the
    // node; either way its place is given back. A failure of the change
    // itself, before the announcement, isn't one.
    #[test]
    fn a_failed_wait_for_a_cob_changes_announcement_is_the_announcements_error() {
        let f = fixture("rsannounce", 1);
        let rid = f.repos[0].0;
        let within = std::time::Duration::from_secs(30);
        let titles = || {
            let mut titles = f
                .node
                .issues(rid)
                .unwrap()
                .into_iter()
                .map(|(_, issue)| issue.title().to_string())
                .collect::<Vec<_>>();
            titles.sort();
            titles
        };

        fail_next_wait(WaitFault::Spawn);
        let unspawned = f
            .node
            .create_issue_within(rid, "Unspawned", "Its description.", vec![], within)
            .unwrap_err();
        assert!(
            matches!(unspawned, Error::Announce(_)) && unspawned.is_announce(),
            "{unspawned:?}"
        );
        fail_next_wait(WaitFault::Panic);
        let panicked = f
            .node
            .create_issue_within(rid, "Panicked", "Its description.", vec![], within)
            .unwrap_err();
        assert!(
            matches!(panicked, Error::Announce(_)) && panicked.is_announce(),
            "{panicked:?}"
        );
        assert_eq!(titles(), ["Panicked", "Unspawned"]);
        assert!(f.node.waiting_on_node().is_empty());

        // Another call's failed wait is its own: not an announcement's.
        fail_next_wait(WaitFault::Spawn);
        let seeders = f.node.seeders_within(rid, within).unwrap_err();
        assert!(
            matches!(seeders, Error::Io(_)) && !seeders.is_announce(),
            "{seeders:?}"
        );
        fail_next_wait(WaitFault::Panic);
        let seeders = f.node.seeders_within(rid, within).unwrap_err();
        assert!(
            matches!(seeders, Error::NodeThread(_)) && !seeders.is_announce(),
            "{seeders:?}"
        );

        // The change's own failure, before its announcement, isn't one.
        let (issue, _) = f.node.issues(rid).unwrap().remove(0);
        let refused = f
            .node
            .edit_issue_state_within(rid, &issue.to_string(), "bogus", within)
            .unwrap_err();
        assert!(!refused.is_announce(), "{refused:?}");
        assert!(wait_fault().is_none());

        // With no failure given, the change is announced.
        f.node
            .comment_issue_within(rid, &issue.to_string(), "Announced.", None, within)
            .expect("a comment, announced");
        assert!(f.node.waiting_on_node().is_empty());
    }

    /// How long a test waits, at most, for what it expects soon, and how
    /// long a stall holds its call unless the test lets it go first: a
    /// failing test answers, rather than hangs.
    const SOON: Duration = Duration::from_secs(30);

    /// What a clone may take past its budget: its last slice, and a slow
    /// machine's scheduling.
    const SLACK: Duration = Duration::from_secs(2);

    /// A repository a clone asks for, which the node doesn't have. (For one
    /// it has, the node lists itself among its seeds.)
    fn wanted() -> RepoId {
        "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5".parse().unwrap()
    }

    /// Puts a node into `f`'s routing table as one that seeds `rid`, as
    /// gossip would: a clone's one candidate. It is never connected, so the
    /// node answers a fetch from it at once, failed.
    fn known_seeder(f: &Fixture, rid: RepoId) {
        use radicle::crypto::Signer as _;
        use radicle::node::address::Store as _;
        use radicle::node::routing::Store as _;

        let key = radicle::crypto::SigningKey::from_seed(radicle::crypto::Seed::new([9; 32]));
        let nid = *key.public_key();
        let millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let now = radicle::node::Timestamp::try_from(u64::try_from(millis).unwrap()).unwrap();
        let mut db = f.node.profile.database_mut().unwrap();
        db.insert(
            &nid,
            1,
            radicle::node::Features::SEED,
            &"seeder".parse().unwrap(),
            0,
            &radicle::node::UserAgent::default(),
            now,
            Vec::<radicle::node::KnownAddress>::new(),
        )
        .unwrap();
        db.add_inventory([&rid], nid, now).unwrap();
    }

    /// A policy of `budget`, whose candidate fails at once: a peer "not
    /// connected" isn't tried again.
    fn policy(budget: Duration) -> FetchPolicy {
        FetchPolicy {
            overall_timeout: budget,
            peer_timeout: Duration::from_secs(600),
            max_retries_per_peer: 0,
            backoff: Duration::from_millis(10),
        }
    }

    /// Stalls that hold their calls until the test lets them go, or
    /// [`SOON`].
    #[derive(Clone, Default)]
    struct Hold(Arc<(Mutex<bool>, Condvar)>);

    impl Hold {
        /// A stall this holds.
        fn stall(&self) -> impl FnOnce() + Send + 'static {
            let hold = self.clone();
            move || {
                let (released, changed) = &*hold.0;
                let _ = changed
                    .wait_timeout_while(released.lock().unwrap(), SOON, |released| !*released)
                    .unwrap();
            }
        }

        fn release(&self) {
            *self.0 .0.lock().unwrap() = true;
            self.0 .1.notify_all();
        }
    }

    /// The calls `node` lists as waiting: each one's name, whether it's
    /// overdue, and whether a clone made it.
    fn listed(node: &Embedded) -> Vec<(&'static str, bool, bool)> {
        node.waiting_on_node()
            .iter()
            .map(|wait| (wait.call, wait.overdue, wait.clone))
            .collect()
    }

    /// Waits up to [`SOON`] for `done`, or panics naming `what`.
    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let started = Instant::now();
        while !done() {
            assert!(started.elapsed() < SOON, "no {what} within {SOON:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn timed_out(cloned: &Result<(), Error>, rid: RepoId) -> bool {
        matches!(cloned, Err(Error::Timeout(r)) if *r == rid)
    }

    // Review of libradicle #50, round 1: heartwood's fetch waits for its
    // answer with no bound, and may be queued behind another fetch first.
    // A fetch that the node doesn't answer holds the clone only to its
    // budget: the clone answers `Timeout`, and the fetch is listed, overdue,
    // until the node answers it.
    #[test]
    fn a_clone_whose_fetch_isnt_answered_times_out_at_its_budget() {
        let f = fixture("rsfetch", 0);
        let rid = wanted();
        known_seeder(&f, rid);
        let hold = Hold::default();
        stall_next("fetch", hold.stall());
        let budget = Duration::from_millis(500);
        let mut phases = Vec::new();
        let started = Instant::now();
        let cloned =
            f.node
                .clone_repo_with(rid, &policy(budget), &CancelToken::new(), &mut |event| {
                    phases.push(event.phase())
                });
        let took = started.elapsed();
        assert!(timed_out(&cloned, rid), "{cloned:?}");
        assert!(took >= budget && took < budget + SLACK, "{took:?}");
        assert_eq!(phases.last(), Some(&"failed"));
        assert_eq!(listed(&f.node), [("fetch", true, true)]);
        // The node answers it once it's let go, and it ends.
        hold.release();
        wait_for("end of the fetch", || f.node.waiting_on_node().is_empty());
    }

    // Review of libradicle #50, round 1: the budget starts with the clone,
    // and bounds the steps before its fetches too. A clone held at its seed,
    // at its look for seeds or at its look at the sessions answers
    // `Timeout` at its budget. Nothing after that step is sent, and the
    // step is listed, overdue, until the node answers it.
    #[test]
    fn a_clone_held_before_its_fetches_times_out_at_its_budget() {
        let f = fixture("rsbefore", 0);
        let rid = wanted();
        known_seeder(&f, rid);
        let budget = Duration::from_millis(500);
        let steps = ["seed", "seeds_for", "sessions", "fetch"];
        for (at, step) in steps[..3].iter().enumerate() {
            let hold = Hold::default();
            stall_next(step, hold.stall());
            // The steps after it note that they were sent.
            for later in &steps[at + 1..] {
                stall_next(later, || {});
            }
            let started = Instant::now();
            let cloned =
                f.node
                    .clone_repo_with(rid, &policy(budget), &CancelToken::new(), &mut |_| {});
            let took = started.elapsed();
            assert!(timed_out(&cloned, rid), "{step}: {cloned:?}");
            assert!(took >= budget && took < budget + SLACK, "{step}: {took:?}");
            assert_eq!(listed(&f.node), [(*step, true, true)], "{step}");
            for later in &steps[at + 1..] {
                assert!(stall(later).is_some(), "{step}: {later} was sent");
            }
            hold.release();
            wait_for("end of the step", || f.node.waiting_on_node().is_empty());
        }
    }

    // Review of libradicle #50, round 1: the steps before the fetches count
    // against the budget, each answered or not. Three that each take 40% of
    // it leave the third past it: the clone answers `Timeout` there, and
    // sends no fetch.
    #[test]
    fn a_clones_steps_before_its_fetches_share_its_budget() {
        let f = fixture("rsshare", 0);
        let rid = wanted();
        known_seeder(&f, rid);
        let budget = Duration::from_millis(1500);
        let step = budget * 2 / 5;
        for slow in ["seed", "seeds_for", "sessions"] {
            stall_next(slow, move || std::thread::sleep(step));
        }
        stall_next("fetch", || {});
        let started = Instant::now();
        let cloned = f
            .node
            .clone_repo_with(rid, &policy(budget), &CancelToken::new(), &mut |_| {});
        let took = started.elapsed();
        assert!(timed_out(&cloned, rid), "{cloned:?}");
        assert!(took >= budget && took < budget + SLACK, "{took:?}");
        assert_eq!(listed(&f.node), [("sessions", true, true)]);
        assert!(stall("fetch").is_some(), "a fetch was sent");
        wait_for("end of the look", || f.node.waiting_on_node().is_empty());
    }

    // Review of libradicle #50, round 1: with nothing left of the budget,
    // no fetch is sent, not even one with no time: the clone answers
    // `Timeout`. Here its progress takes the rest of its budget, the moment
    // before its fetch.
    #[test]
    fn a_clone_with_nothing_left_sends_no_fetch() {
        let f = fixture("rsnothing", 0);
        let rid = wanted();
        known_seeder(&f, rid);
        stall_next("fetch", || {});
        let budget = Duration::from_millis(500);
        let started = Instant::now();
        let cloned =
            f.node
                .clone_repo_with(rid, &policy(budget), &CancelToken::new(), &mut |event| {
                    if let Progress::Fetching { .. } = event {
                        std::thread::sleep(
                            (budget + Duration::from_millis(50)).saturating_sub(started.elapsed()),
                        );
                    }
                });
        assert!(timed_out(&cloned, rid), "{cloned:?}");
        assert!(stall("fetch").is_some(), "a fetch was sent");
        assert!(f.node.waiting_on_node().is_empty());
    }

    // Review of libradicle #50, round 1: past the budget, the clone answers
    // `Timeout` at whichever step it was, its last candidate's failure
    // included. Within it, that failure is the clone's.
    #[test]
    fn a_clone_whose_last_candidate_fails_past_its_budget_times_out() {
        let f = fixture("rslast", 0);
        let rid = wanted();
        known_seeder(&f, rid);
        let budget = Duration::from_millis(500);
        let started = Instant::now();
        let mut candidates = None;
        let cloned =
            f.node
                .clone_repo_with(
                    rid,
                    &policy(budget),
                    &CancelToken::new(),
                    &mut |event| match event {
                        Progress::Resolving { candidates: n } => candidates = Some(n),
                        Progress::PeerFailed { .. } => std::thread::sleep(
                            (budget + Duration::from_millis(50)).saturating_sub(started.elapsed()),
                        ),
                        _ => {}
                    },
                );
        assert_eq!(candidates, Some(1));
        assert!(timed_out(&cloned, rid), "{cloned:?}");
        let failed = f
            .node
            .clone_repo_with(rid, &policy(SOON), &CancelToken::new(), &mut |_| {});
        assert!(
            matches!(&failed, Err(Error::FetchFailed(r, reason)) if *r == rid && reason.contains("not connected")),
            "{failed:?}"
        );
    }

    // Review of libradicle #50, round 1: a cancel while a fetch waits is
    // noticed within a slice, not once the node answers. The fetch goes on,
    // listed, until it does.
    #[test]
    fn a_clone_cancelled_while_its_fetch_waits_stops_within_a_slice() {
        let f = fixture("rscancel", 0);
        let rid = wanted();
        known_seeder(&f, rid);
        let hold = Hold::default();
        stall_next("fetch", hold.stall());
        let cancel = CancelToken::new();
        let after = Duration::from_millis(500);
        let canceller = {
            let cancel = cancel.clone();
            std::thread::spawn(move || {
                std::thread::sleep(after);
                cancel.cancel();
            })
        };
        let mut phases = Vec::new();
        let started = Instant::now();
        let cloned = f
            .node
            .clone_repo_with(rid, &policy(SOON), &cancel, &mut |event| {
                phases.push(event.phase())
            });
        let took = started.elapsed();
        canceller.join().unwrap();
        assert!(matches!(cloned, Err(Error::Cancelled)), "{cloned:?}");
        assert!(
            took >= after && took < after + CANCEL_SLICE + SLACK,
            "{took:?}"
        );
        assert_eq!(phases.last(), Some(&"cancelled"));
        assert_eq!(listed(&f.node), [("fetch", true, true)]);
        hold.release();
        wait_for("end of the fetch", || f.node.waiting_on_node().is_empty());
    }

    // Review of libradicle #50, round 1: the clones' calls have a cap of
    // their own. With `CLONE_WAIT_LIMIT` fetches waiting, a clone sends
    // nothing, and answers `CloneBusy` at once. The other calls keep every
    // one of `NODE_WAIT_LIMIT`'s places meanwhile.
    #[test]
    fn a_clone_past_the_clones_cap_is_refused_and_the_reads_keep_their_places() {
        let f = fixture("rscap", 0);
        let rid = wanted();
        known_seeder(&f, rid);
        let (fetches, reads) = (Hold::default(), Hold::default());
        let node = &f.node;
        let count = |clone: bool| {
            node.waiting_on_node()
                .iter()
                .filter(|wait| wait.clone == clone)
                .count()
        };
        std::thread::scope(|scope| {
            let clones = (0..CLONE_WAIT_LIMIT)
                .map(|_| {
                    let stall = fetches.stall();
                    scope.spawn(move || {
                        stall_next("fetch", stall);
                        node.clone_repo_with(rid, &policy(SOON), &CancelToken::new(), &mut |_| {})
                    })
                })
                .collect::<Vec<_>>();
            wait_for("full list of fetches", || count(true) == CLONE_WAIT_LIMIT);

            // One more clone: refused at its first step, nothing sent.
            stall_next("seed", || {});
            let started = Instant::now();
            let refused =
                node.clone_repo_with(rid, &policy(SOON), &CancelToken::new(), &mut |_| {});
            assert!(started.elapsed() < SLACK);
            assert!(
                matches!(
                    refused,
                    Err(Error::CloneBusy {
                        call: "seed",
                        waiting: CLONE_WAIT_LIMIT
                    })
                ),
                "{refused:?}"
            );
            assert!(stall("seed").is_some(), "the seed was sent");

            // The reads: as many as `NODE_WAIT_LIMIT` wait at once, and the
            // next isn't sent.
            let waiting = (0..NODE_WAIT_LIMIT)
                .map(|_| {
                    let stall = reads.stall();
                    scope.spawn(move || {
                        stall_next("sessions", stall);
                        node.connected_peers_within(SOON)
                    })
                })
                .collect::<Vec<_>>();
            wait_for("full list of reads", || count(false) == NODE_WAIT_LIMIT);
            let busy = node.connected_peers_within(SOON);
            assert!(
                matches!(
                    busy,
                    Err(Error::NodeBusy {
                        call: "sessions",
                        waiting: NODE_WAIT_LIMIT
                    })
                ),
                "{busy:?}"
            );
            assert_eq!(count(true), CLONE_WAIT_LIMIT);

            reads.release();
            for read in waiting {
                assert_eq!(read.join().unwrap().expect("an answer"), 0);
            }
            fetches.release();
            for clone in clones {
                let cloned = clone.join().unwrap();
                assert!(matches!(cloned, Err(Error::FetchFailed(..))), "{cloned:?}");
            }
        });
        wait_for("end of the calls", || f.node.waiting_on_node().is_empty());
    }

    // Review of libradicle #8, round 2: with no room left for a repository,
    // the listing opens none.
    #[test]
    fn a_listing_with_no_room_left_opens_no_repository() {
        let f = fixture("rsopened", 1);
        read(&OPENED);
        assert!(matches!(
            f.node.list_repos_bounded(&budget(2)),
            Err(Error::TooLarge { size: 64, limit: 2 })
        ));
        assert_eq!(read(&OPENED), 0);
        // The seam counts: with room, the repository opens.
        assert_eq!(
            f.node.list_repos_bounded(&budget(1 << 20)).unwrap().len(),
            1
        );
        assert_eq!(read(&OPENED), 1);
    }

    // Review of libradicle #8, round 2: the listing reads storage one entry at
    // a time, and none past the repository that doesn't fit.
    #[test]
    fn a_listing_reads_no_entry_past_the_repository_that_doesnt_fit() {
        let f = fixture("rsentries", 2);
        let storage = f.node.profile.storage.path().to_owned();
        for i in 0..100 {
            std::fs::create_dir(storage.join(format!(".hidden-{i}"))).unwrap();
        }
        let names = std::fs::read_dir(&storage)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        // The first repository, whichever it is, comes before the second.
        let first = 1 + names
            .iter()
            .position(|name| !name.to_string_lossy().starts_with('.'))
            .unwrap();
        assert!(first < names.len());
        read(&ENTRIES);
        assert!(matches!(
            f.node.list_repos_bounded(&budget(2)),
            Err(Error::TooLarge { .. })
        ));
        assert_eq!(read(&ENTRIES), first);
        assert_eq!(
            f.node.list_repos_bounded(&budget(1 << 20)).unwrap().len(),
            2
        );
        assert_eq!(read(&ENTRIES), names.len());
    }

    // Review of libradicle #8, round 2: cancelled at a commit, or at a
    // remote, `repo_stats` reads nothing of it.
    #[test]
    fn a_stats_walk_cancelled_at_a_step_reads_none_of_it() {
        let f = fixture("rsstats", 1);
        let (rid, commit) = &f.repos[0];
        for (step, counter) in [(Step::Commit, &COMMITS), (Step::Remote, &REMOTES)] {
            read(counter);
            CANCEL_AT.with(|at| at.set(Some(step)));
            let cancelled = f.node.repo_stats_bounded(*rid, commit, &budget(1 << 20));
            CANCEL_AT.with(|at| at.set(None));
            assert!(
                matches!(cancelled, Err(Error::Cancelled)),
                "{step:?}: {cancelled:?}"
            );
            assert_eq!(read(counter), 0, "{step:?}");
        }
        // The seams count: uncancelled, the one commit, and the one remote,
        // the node's, are read.
        read(&COMMITS);
        read(&REMOTES);
        let stats = f
            .node
            .repo_stats_bounded(*rid, commit, &budget(1 << 20))
            .unwrap();
        assert_eq!((stats.commits, stats.branches), (1, 1));
        assert_eq!((read(&COMMITS), read(&REMOTES)), (1, 1));
    }

    /// The bytes this process's peak resident set grew while `run` ran
    /// (Linux), or `None` elsewhere.
    fn peak_growth(run: impl FnOnce()) -> Option<u64> {
        fn status(field: &str) -> u64 {
            let status = std::fs::read_to_string("/proc/self/status").unwrap();
            let line = status.lines().find(|l| l.starts_with(field)).unwrap();
            line.split_whitespace()
                .nth(1)
                .unwrap()
                .parse::<u64>()
                .unwrap()
                * 1024
        }
        if !cfg!(target_os = "linux") {
            run();
            return None;
        }
        std::fs::write("/proc/self/clear_refs", "5").unwrap();
        let before = status("VmRSS:");
        run();
        Some(status("VmHWM:").saturating_sub(before))
    }

    // Review of libradicle #15, round 3: a signed-refs read is pinned to the
    // head it resolved. A fetch moving the ref in between (here, the moment
    // after it is resolved) to a commit with a 20 MiB `refs` blob changes
    // only the next read. In a child, for its peak memory.
    #[test]
    fn a_signed_refs_read_is_pinned_to_the_head_it_resolved() {
        const NAME: &str = "seams::tests::a_signed_refs_read_is_pinned_to_the_head_it_resolved";
        if std::env::var("LIBRADICLE_CHILD").as_deref() != Ok(NAME) {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([NAME, "--exact", "--nocapture", "--test-threads=1"])
                .env("LIBRADICLE_CHILD", NAME)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success(),
                "the child died: {:?}\n{stdout}",
                out.status
            );
            assert!(
                stdout.contains("pinned: 1 remote, moved 1 time"),
                "{stdout}"
            );
            assert!(stdout.contains("next: TooLarge"), "{stdout}");
            if cfg!(target_os = "linux") {
                let read = |prefix: &str| -> u64 {
                    stdout
                        .lines()
                        .find_map(|l| l.strip_prefix(prefix))
                        .unwrap_or_else(|| panic!("no {prefix:?} in {stdout}"))
                        .parse()
                        .unwrap()
                };
                let (grew, control) = (read("peak growth: "), read("control growth: "));
                assert!(
                    grew < 8 * 1024 * 1024,
                    "the read grew the peak by {grew} bytes"
                );
                assert!(
                    control >= 16 * 1024 * 1024,
                    "the measure missed a load: {control}"
                );
            }
            return;
        }
        let f = fixture("rspinned", 1);
        let (rid, _) = f.repos[0];
        let nid = f.node.identity().nid;
        let sigrefs = format!("refs/namespaces/{nid}/refs/rad/sigrefs");
        let stored =
            radicle::storage::ReadStorage::repository(&f.node.profile.storage, rid).unwrap();
        let git = &stored.backend;
        let tip = git
            .find_reference(&sigrefs)
            .unwrap()
            .peel_to_commit()
            .unwrap();
        let huge = git.blob(&vec![b'x'; 20 * 1024 * 1024]).unwrap();
        let replacement = {
            let mut tree = git.treebuilder(Some(&tip.tree().unwrap())).unwrap();
            tree.insert("refs", huge, 0o100644).unwrap();
            let tree = git.find_tree(tree.write().unwrap()).unwrap();
            let signature = git2::Signature::now("Test", "test@example.com").unwrap();
            git.commit(None, &signature, &signature, "replacement", &tree, &[&tip])
                .unwrap()
        };
        let moved = std::rc::Rc::new(Cell::new(0));
        let path = git.path().to_owned();
        let name = sigrefs.clone();
        let counter = moved.clone();
        RESOLVED.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                if counter.get() == 0 {
                    let repo = git2::Repository::open_bare(&path).unwrap();
                    repo.reference(&name, replacement, true, "a fetch").unwrap();
                }
                counter.set(counter.get() + 1);
            }));
        });
        let mut result = None;
        let grew = peak_growth(|| {
            result = Some(f.node.remotes_bounded(rid, &Bounds::for_binding()));
        });
        RESOLVED.with(|hook| *hook.borrow_mut() = None);
        match result.unwrap() {
            Ok(remotes) => println!(
                "pinned: {} remote, moved {} time",
                remotes.len(),
                moved.get()
            ),
            Err(e) => println!("pinned: unexpected {e:?}"),
        }
        // The next read resolves the moved ref, and refuses the replacement.
        match f.node.remotes_bounded(rid, &Bounds::for_binding()) {
            Err(e @ Error::TooLarge { .. }) => println!("next: {e:?}"),
            other => println!("next: unexpected {other:?}"),
        }
        let control = peak_growth(|| {
            assert!(git.find_blob(huge).unwrap().content().len() >= 20 * 1024 * 1024);
        });
        if let (Some(grew), Some(control)) = (grew, control) {
            println!("peak growth: {grew}");
            println!("control growth: {control}");
        }
    }

    // Review of libradicle #15, round 5: with no usable local HEAD, the
    // canonical head uses the delegate tips it looked up, sized and charged.
    // A ref moved the moment after its lookup (here, to a 32 MiB blob)
    // changes only the next read. In a child, for its peak memory.
    #[test]
    fn a_canonical_head_uses_the_tips_it_pinned() {
        const NAME: &str = "seams::tests::a_canonical_head_uses_the_tips_it_pinned";
        if std::env::var("LIBRADICLE_CHILD").as_deref() != Ok(NAME) {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([NAME, "--exact", "--nocapture", "--test-threads=1"])
                .env("LIBRADICLE_CHILD", NAME)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success(),
                "the child died: {:?}\n{stdout}",
                out.status
            );
            assert!(
                stdout.contains("pinned: the charged tip, moved 1 time"),
                "{stdout}"
            );
            assert!(stdout.contains("next: TooLarge"), "{stdout}");
            if cfg!(target_os = "linux") {
                let read = |prefix: &str| -> u64 {
                    stdout
                        .lines()
                        .find_map(|l| l.strip_prefix(prefix))
                        .unwrap_or_else(|| panic!("no {prefix:?} in {stdout}"))
                        .parse()
                        .unwrap()
                };
                let (grew, control) = (read("peak growth: "), read("control growth: "));
                assert!(
                    grew < 8 * 1024 * 1024,
                    "the read grew the peak by {grew} bytes"
                );
                assert!(
                    control >= 24 * 1024 * 1024,
                    "the measure missed a load: {control}"
                );
            }
            return;
        }
        let f = fixture("rstips", 1);
        let (rid, commit) = f.repos[0].clone();
        let nid = f.node.identity().nid;
        let tip_ref = format!("refs/namespaces/{nid}/refs/heads/main");
        let stored =
            radicle::storage::ReadStorage::repository(&f.node.profile.storage, rid).unwrap();
        let git = &stored.backend;
        git.set_head("refs/heads/does-not-exist").unwrap();
        let huge = git.blob(&vec![b'x'; 32 * 1024 * 1024]).unwrap();
        let moved = std::rc::Rc::new(Cell::new(0));
        let path = git.path().to_owned();
        let name = tip_ref.clone();
        let counter = moved.clone();
        TIP_PINNED.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                if counter.get() == 0 {
                    let repo = git2::Repository::open_bare(&path).unwrap();
                    repo.reference(&name, huge, true, "a fetch").unwrap();
                }
                counter.set(counter.get() + 1);
            }));
        });
        let mut result = None;
        let grew = peak_growth(|| {
            result = Some(f.node.repo_info_bounded(rid, &Bounds::for_binding()));
        });
        TIP_PINNED.with(|hook| *hook.borrow_mut() = None);
        match result.unwrap() {
            Ok(info) if info.head == commit => {
                println!("\npinned: the charged tip, moved {} time", moved.get())
            }
            other => println!("\npinned: unexpected {other:?}"),
        }
        // The next read looks the moved ref up, and refuses its target from
        // the header.
        match f.node.repo_info_bounded(rid, &Bounds::for_binding()) {
            Err(e @ Error::TooLarge { .. }) => println!("next: {e:?}"),
            other => println!("next: unexpected {other:?}"),
        }
        let control = peak_growth(|| {
            assert!(git.find_blob(huge).unwrap().content().len() >= 32 * 1024 * 1024);
        });
        if let (Some(grew), Some(control)) = (grew, control) {
            println!("peak growth: {grew}");
            println!("control growth: {control}");
        }
    }
}
