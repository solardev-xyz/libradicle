//! Test observation seams for the bounded walks: counters the walks bump,
//! and a hook that cancels a walk's token where a test asks. And for the
//! seed dials: hooks as a dial starts and as it subscribes, and what
//! heartwood's `connect` answered it. Test builds only, and per thread: a
//! test reads what its own calls did.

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

/// What heartwood's `connect` answered a seed dial ([`crate::dial_seed`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ConnectAnswer {
    Connected,
    Disconnected(String),
    /// Its subscription ended before the dial's outcome came: "command
    /// channel is not connected".
    ChannelDisconnected,
    Other(String),
}

type Hook = RefCell<Option<Box<dyn FnMut()>>>;

thread_local! {
    /// What a test runs as a seed dial starts on its thread, before the
    /// dial's deadline is set.
    static DIALING: Hook = const { RefCell::new(None) };
    /// What a test runs each time a seed dial on its thread has subscribed
    /// to the node's events, before it reads them.
    static SUBSCRIBED: Hook = const { RefCell::new(None) };
    /// What a test runs each time a seed dial's own subscription on its
    /// thread has ended, before the dial looks at the session again.
    static FEED_ENDED: Hook = const { RefCell::new(None) };
    /// What `connect` answered the last seed dial made on this thread.
    static CONNECT_ANSWER: RefCell<Option<ConnectAnswer>> = const { RefCell::new(None) };
}

fn run(hook: &'static LocalKey<Hook>) {
    hook.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook();
        }
    });
}

/// Runs the test's hook, if any, as a seed dial starts.
pub(crate) fn dialing() {
    run(&DIALING);
}

/// Runs the test's hook, if any, once a seed dial has subscribed to the
/// node's events.
pub(crate) fn subscribed() {
    run(&SUBSCRIBED);
}

/// Runs the test's hook, if any, once a seed dial's own subscription has
/// ended.
pub(crate) fn feed_ended() {
    run(&FEED_ENDED);
}

/// Keeps what `connect` answered a seed dial, for the test to read.
pub(crate) fn connect_answered(
    answer: &Result<radicle::node::ConnectResult, radicle_node::runtime::handle::Error>,
) {
    use radicle::node::ConnectResult;
    use radicle_node::runtime::handle::Error;

    let answer = match answer {
        Ok(ConnectResult::Connected) => ConnectAnswer::Connected,
        Ok(ConnectResult::Disconnected { reason }) => ConnectAnswer::Disconnected(reason.clone()),
        Err(Error::ChannelDisconnected) => ConnectAnswer::ChannelDisconnected,
        Err(err) => ConnectAnswer::Other(err.to_string()),
    };
    CONNECT_ANSWER.with(|last| *last.borrow_mut() = Some(answer));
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

/// libradicle #52: seed dials whose subscriptions to the node's events
/// heartwood's emitter drops, full, during a gossip burst.
///
/// The burst is a relay's replay of two announcements it holds, as a fresh
/// node's first peers replay theirs: a seed's node announcement, then another
/// seed's inventory, empty. The node knows that other seed, and
/// [`ROUTES`] repositories it seeds, so the inventory drops each of them from
/// its routing table, and emits a `SeedDropped` for each: more events than a
/// subscription holds (`MAX_PENDING_EVENTS`), in one call of the emitter. A
/// subscription that isn't read while they are emitted ends.
///
/// The node's gate holds its reactor at the node announcement's address,
/// which it checks as it takes it into its address book: the inventory is
/// handled once the gate lets it go, in the same turn, before the reactor
/// reads its commands. So a dial subscribed by then, waiting for the
/// reactor's answer to a command, is sure to lose its subscription:
/// - **in heartwood's `connect`**, which subscribes, then waits for the
///   reactor's look at the sessions before it reads anything. The dials are
///   let go while the gate holds the reactor, and given
///   [`SUBSCRIBE_WITHIN`] to subscribe; each checks that `connect` answered
///   `ChannelDisconnected`, so a dial late to subscribe fails the test rather
///   than pass it without the burst;
/// - **in the dial's own wait** ([`crate::dial_seed`]), which the test holds
///   on its thread once it has subscribed, until the burst is over.
mod dial {
    use std::collections::HashMap;
    use std::net::{SocketAddr, TcpListener};
    use std::path::{Path, PathBuf};
    use std::str::FromStr as _;
    use std::sync::{mpsc, Arc, Condvar, Mutex};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use radicle::crypto::{Seed, Signer as _, SigningKey};
    use radicle::node::events::MAX_PENDING_EVENTS;
    use radicle::node::{
        Address, Alias, ConnectOptions, Features, Handle as _, NodeId, State, Timestamp, UserAgent,
    };

    use super::*;
    use crate::{seeds, Embedded, HostKey, Options, RepoId};

    /// The repositories the empty inventory drops from the node's routing
    /// table, each an event: more than a subscription holds.
    const ROUTES: usize = MAX_PENDING_EVENTS + 1_000;
    /// The port of the address the node's reactor is held at.
    const HOLD_PORT: u16 = 1;
    /// How long the dials have, once let go while the reactor is held, to
    /// subscribe in heartwood's `connect`.
    const SUBSCRIBE_WITHIN: Duration = Duration::from_millis(1_500);
    /// The budget of the dial still connecting at its deadline.
    const STILL_CONNECTING: Duration = Duration::from_secs(6);
    /// How long the test waits for any one step.
    const STEP: Duration = Duration::from_secs(60);

    /// The node's gate: it holds the reactor at [`HOLD_PORT`]'s address until
    /// let go, and holds each name's lookup until the name is answered, or
    /// until the end.
    #[derive(Debug, Default)]
    struct Gate {
        state: Mutex<Gated>,
        changed: Condvar,
    }

    #[derive(Debug, Default)]
    struct Gated {
        /// Whether the reactor is held.
        held: bool,
        /// Whether the hold is let go.
        released: bool,
        /// The names looked up.
        asked: Vec<String>,
        /// The names answered, and their answers.
        answers: HashMap<String, Vec<SocketAddr>>,
        /// Whether every lookup still held is answered with no address.
        ended: bool,
    }

    impl Gate {
        fn change(&self, change: impl FnOnce(&mut Gated)) {
            change(&mut self.state.lock().unwrap());
            self.changed.notify_all();
        }

        fn wait(&self, what: &str, until: impl Fn(&Gated) -> bool) {
            let deadline = Instant::now() + STEP;
            let mut state = self.state.lock().unwrap();
            while !until(&state) {
                let left = deadline
                    .checked_duration_since(Instant::now())
                    .unwrap_or_else(|| panic!("{what}: not within {STEP:?}"));
                state = self.changed.wait_timeout(state, left).unwrap().0;
            }
        }
    }

    impl radicle::node::dial::Gate for Gate {
        fn allows(&self, _: &Address, addr: &SocketAddr) -> bool {
            if addr.port() != HOLD_PORT {
                return true;
            }
            self.change(|state| state.held = true);
            let mut state = self.state.lock().unwrap();
            while !state.released {
                state = self.changed.wait(state).unwrap();
            }
            false
        }

        fn resolve(&self, host: &str, _: u16) -> std::io::Result<Vec<SocketAddr>> {
            self.change(|state| state.asked.push(host.to_owned()));
            let mut state = self.state.lock().unwrap();
            loop {
                if let Some(answer) = state.answers.get(host) {
                    return Ok(answer.clone());
                }
                if state.ended {
                    return Ok(vec![]);
                }
                state = self.changed.wait(state).unwrap();
            }
        }

        fn resolve_timeout(&self) -> Duration {
            Duration::from_secs(600)
        }
    }

    /// Lets go of whatever the gate still holds, as the test ends, however
    /// it ends: the nodes then stop.
    struct Release(Arc<Gate>);

    impl Drop for Release {
        fn drop(&mut self) {
            self.0.change(|state| {
                state.released = true;
                state.ended = true;
            });
        }
    }

    /// A one-way gate for the dials' threads.
    #[derive(Clone, Default)]
    struct Latch(Arc<(Mutex<bool>, Condvar)>);

    impl Latch {
        fn open(&self) {
            *self.0 .0.lock().unwrap() = true;
            self.0 .1.notify_all();
        }

        fn wait(&self) {
            let deadline = Instant::now() + STEP;
            let mut open = self.0 .0.lock().unwrap();
            while !*open {
                let left = deadline
                    .checked_duration_since(Instant::now())
                    .expect("the latch never opened");
                open = self.0 .1.wait_timeout(open, left).unwrap().0;
            }
        }
    }

    fn signer(byte: u8) -> SigningKey {
        SigningKey::from_seed(Seed::new([byte; 32]))
    }

    fn nid(byte: u8) -> NodeId {
        *signer(byte).public_key()
    }

    fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    }

    /// A free port on loopback, nobody listening on it.
    fn free() -> SocketAddr {
        TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
    }

    /// A fresh home on the test network, with a static peer set and no seed.
    fn home(name: &str, relay: bool) -> PathBuf {
        let home = std::env::temp_dir().join(format!("rd52-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let relay = if relay { "always" } else { "never" };
        std::fs::write(
            home.join("config.json"),
            format!(
                r#"{{"preferredSeeds":[],"node":{{"alias":"{name}","network":"test","relay":"{relay}","connect":[],"peers":{{"type":"static"}}}}}}"#
            ),
        )
        .unwrap();
        home
    }

    fn start(home: &Path, key: u8, listen: Vec<SocketAddr>, gate: Option<Arc<Gate>>) -> Embedded {
        let opts = Options {
            home: home.to_path_buf(),
            alias: "rd52".into(),
            listen,
            control_socket: false,
            routing: Some(crate::Routing {
                proxy: None,
                onion: radicle::node::config::AddressConfig::Drop,
                gate: match gate {
                    Some(gate) => crate::hermetic::wrapping(gate),
                    None => crate::hermetic::gate(),
                },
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
        let mut bytes = vec![key; 32];
        Embedded::start_with_key(opts, HostKey::from_bytes(&mut bytes).expect("32 bytes"))
            .expect("start")
    }

    /// Writes into the database of the node on `home`, before it starts:
    /// `seed`, a seed it knows, and [`ROUTES`] repositories `seed` seeds.
    fn known_routes(home: &Path, seed: NodeId) {
        use radicle::node::address::Store as _;
        use radicle::node::routing::Store as _;

        let home = radicle::profile::Home::new(home).unwrap();
        let mut db = home.database_mut(Default::default()).unwrap();
        let at = Timestamp::try_from(now() - 60_000).unwrap();
        db.insert(
            &seed,
            radicle::node::PROTOCOL_VERSION,
            Features::SEED,
            &Alias::new("seeder"),
            0,
            &UserAgent::default(),
            at,
            std::iter::empty(),
        )
        .unwrap();
        let rids = (0..ROUTES as u64)
            .map(|i| {
                let mut bytes = [0xab; 20];
                bytes[..8].copy_from_slice(&i.to_be_bytes());
                RepoId::from(git2::Oid::from_bytes(&bytes).unwrap())
            })
            .collect::<Vec<_>>();
        db.add_inventory(rids.iter(), seed, at).unwrap();
    }

    /// The number of repositories `seed` seeds, as the node on `home` has it.
    fn routes(home: &Path, seed: &NodeId) -> usize {
        use radicle::node::routing::Store as _;

        let home = radicle::profile::Home::new(home).unwrap();
        let db = home.database(Default::default()).unwrap();
        db.get_inventory(seed).unwrap().len()
    }

    /// Writes into the gossip store of the relay on `home`, before it starts,
    /// as if it had them from others: `hold`'s node announcement, if any, as
    /// a seed at [`HOLD_PORT`]'s address, then `seed`'s inventory, empty.
    fn burst(home: &Path, hold: Option<&SigningKey>, seed: &SigningKey) {
        use radicle_protocol::service::gossip::Store as _;
        use radicle_protocol::service::message::{
            InventoryAnnouncement, Message, NodeAnnouncement,
        };

        let home = radicle::profile::Home::new(home).unwrap();
        let mut db = home.database_mut(Default::default()).unwrap();
        let mut messages = Vec::new();
        if let Some(hold) = hold {
            let addresses: Vec<Address> =
                vec![SocketAddr::from(([127, 0, 0, 1], HOLD_PORT)).into()];
            let node = NodeAnnouncement {
                version: radicle::node::PROTOCOL_VERSION,
                features: Features::SEED,
                timestamp: Timestamp::try_from(now() - 2_000).unwrap(),
                alias: Alias::new("hold"),
                addresses: addresses.try_into().unwrap(),
                nonce: 0,
                agent: UserAgent::default(),
            }
            .solve(0)
            .unwrap();
            messages.push(Message::node(node, hold));
        }
        let inventory = InventoryAnnouncement {
            inventory: Vec::<RepoId>::new().try_into().unwrap(),
            timestamp: Timestamp::try_from(now() - 1_000).unwrap(),
        };
        messages.push(Message::inventory(inventory, seed));
        for message in messages {
            let Message::Announcement(announcement) = message else {
                unreachable!("an announcement");
            };
            assert!(db
                .announced(&announcement.node, &announcement)
                .unwrap()
                .is_some());
        }
    }

    fn candidate(nid: NodeId, addr: &str) -> seeds::Candidate {
        seeds::Candidate {
            alias: "rd52".into(),
            address: (nid, Address::from_str(addr).unwrap()).into(),
        }
    }

    /// A seed dial's outcome, what `connect` answered it, and how long it
    /// took from its start.
    #[derive(Debug)]
    struct Dialled {
        result: Result<(), String>,
        answer: Option<ConnectAnswer>,
        took: Duration,
    }

    /// Dials `candidate` from `node`, on a thread of its own, with `dialing`,
    /// `subscribed` and `ended` as its hooks.
    fn dial(
        node: &Embedded,
        candidate: seeds::Candidate,
        timeout: Duration,
        mut dialing: impl FnMut() + Send + 'static,
        subscribed: impl FnMut() + Send + 'static,
        ended: impl FnMut() + Send + 'static,
    ) -> JoinHandle<Dialled> {
        let mut handle = node.handle.clone();
        std::thread::spawn(move || {
            let started = std::rc::Rc::new(std::cell::Cell::new(None));
            let at = started.clone();
            DIALING.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    dialing();
                    at.set(Some(Instant::now()));
                }))
            });
            SUBSCRIBED.with(|hook| *hook.borrow_mut() = Some(Box::new(subscribed)));
            FEED_ENDED.with(|hook| *hook.borrow_mut() = Some(Box::new(ended)));
            let result = crate::dial_seed(&mut handle, &candidate, timeout);
            Dialled {
                result,
                answer: CONNECT_ANSWER.with(|answer| answer.borrow_mut().take()),
                took: started.get().expect("the dial started").elapsed(),
            }
        })
    }

    fn state(node: &Embedded, seed: NodeId) -> Option<State> {
        node.handle
            .sessions()
            .unwrap()
            .into_iter()
            .find(|session| session.nid == seed)
            .map(|session| session.state)
    }

    #[test]
    // libradicle #52: a fresh node's first gossip burst overflows heartwood's
    // event emitter, which drops the subscriptions of the dials waiting on
    // the node. Each dial answers from the node's sessions instead: connected
    // only once its session is, failed when its dial fails, and not connected
    // when its dial is still connecting at its deadline. Before, `connect`'s
    // dropped subscription failed the dial with "command channel is not
    // connected", and the dial's own with "the node's events ended", while
    // the dial went on.
    fn dials_whose_subscriptions_a_burst_drops_answer_from_the_sessions() {
        let (relay_key, seed_key, other_key, refused_key, held_key, node_key) =
            (61, 62, 63, 64, 65, 13);
        let (hold_key, seeder_key) = (66, 67);

        let relay_addr = free();
        let relay_home = home("relay", true);
        burst(&relay_home, Some(&signer(hold_key)), &signer(seeder_key));
        let relay = start(&relay_home, relay_key, vec![relay_addr], None);
        let seed_addr = free();
        let seed_home = home("seed", false);
        let seed = start(&seed_home, seed_key, vec![seed_addr], None);
        let other_addr = free();
        let other_home = home("other", false);
        let other = start(&other_home, other_key, vec![other_addr], None);

        let node_home = home("node", false);
        known_routes(&node_home, nid(seeder_key));
        let gate = Arc::new(Gate::default());
        let release = Release(gate.clone());
        let node = start(&node_home, node_key, vec![], Some(gate.clone()));
        assert_eq!(routes(&node_home, &nid(seeder_key)), ROUTES);

        // The other seed's session is in flight: a dial of its name, not the
        // test's, held at its lookup.
        let other_name = format!("other.test:{}", other_addr.port());
        let in_flight = {
            let mut handle = node.handle.clone();
            let addr = Address::from_str(&other_name).unwrap();
            std::thread::spawn(move || {
                handle.connect(
                    nid(other_key),
                    addr,
                    ConnectOptions {
                        persistent: false,
                        timeout: STEP,
                    },
                )
            })
        };
        gate.wait("the other seed's lookup", |state| {
            state.asked.iter().any(|name| name == "other.test")
        });

        // A dial of it, which `connect` answers connected at once, as
        // heartwood answers a dial of a session in flight: it waits on its
        // own subscription, held unread on its thread from then on.
        let (subscriptions, subscribed) = mpsc::channel();
        let unread = Latch::default();
        let waiting = {
            let unread = unread.clone();
            let mut count = 0;
            dial(
                &node,
                candidate(nid(other_key), &other_name),
                STEP,
                || {},
                move || {
                    count += 1;
                    subscriptions.send(count).ok();
                    if count == 1 {
                        unread.wait();
                    }
                },
                || {},
            )
        };
        if let Err(e) = subscribed.recv_timeout(STEP) {
            panic!(
                "the waiting dial never subscribed ({e:?}): {:?}",
                waiting.join()
            );
        }

        // Three dials, each held as it starts: one of a seed that listens,
        // one of an address nobody listens at, and one whose lookup is held
        // past its deadline.
        let (parked, at_start) = mpsc::channel();
        let go = Latch::default();
        let held = |parked: &mpsc::Sender<()>| {
            let (parked, go) = (parked.clone(), go.clone());
            move || {
                parked.send(()).ok();
                go.wait();
            }
        };
        let connects = dial(
            &node,
            candidate(nid(seed_key), &seed_addr.to_string()),
            STEP,
            held(&parked),
            || {},
            || {},
        );
        let fails = dial(
            &node,
            candidate(nid(refused_key), &free().to_string()),
            STEP,
            held(&parked),
            || {},
            || {},
        );
        let still = dial(
            &node,
            candidate(nid(held_key), "held.test:8776"),
            STILL_CONNECTING,
            held(&parked),
            || {},
            || {},
        );
        for _ in 0..3 {
            at_start.recv_timeout(STEP).expect("a dial started");
        }

        // The node connects to the relay, which replays the burst: the
        // reactor is held at its first announcement. The three dials go on
        // into `connect`, which subscribes and waits for the reactor.
        let relayed = {
            let mut handle = node.handle.clone();
            std::thread::spawn(move || {
                handle.connect(
                    nid(relay_key),
                    relay_addr.into(),
                    ConnectOptions {
                        persistent: false,
                        timeout: STEP,
                    },
                )
            })
        };
        gate.wait("the hold", |state| state.held);
        go.open();
        std::thread::sleep(SUBSCRIBE_WITHIN);
        gate.change(|state| state.released = true);

        // The burst: the routes are dropped, and the reactor has emitted
        // their events once it answers.
        let deadline = Instant::now() + STEP;
        while routes(&node_home, &nid(seeder_key)) != 0 {
            assert!(Instant::now() < deadline, "the burst never came");
            std::thread::sleep(Duration::from_millis(10));
        }
        state(&node, nid(seed_key));

        // `connect` answered each of the three dials `ChannelDisconnected`:
        // their subscriptions were dropped. Each answers from the sessions.
        let connected = connects.join().unwrap();
        assert_eq!(
            connected.answer,
            Some(ConnectAnswer::ChannelDisconnected),
            "{connected:?}"
        );
        assert_eq!(connected.result, Ok(()), "{connected:?}");
        assert!(
            matches!(state(&node, nid(seed_key)), Some(State::Connected { .. })),
            "{:?}",
            state(&node, nid(seed_key))
        );

        let failed = fails.join().unwrap();
        assert_eq!(
            failed.answer,
            Some(ConnectAnswer::ChannelDisconnected),
            "{failed:?}"
        );
        assert!(failed.result.is_err(), "{failed:?}");

        let timed_out = still.join().unwrap();
        assert_eq!(
            timed_out.answer,
            Some(ConnectAnswer::ChannelDisconnected),
            "{timed_out:?}"
        );
        assert!(
            timed_out
                .result
                .as_ref()
                .is_err_and(|reason| reason.contains("still connecting")),
            "{timed_out:?}"
        );
        // At its deadline, not past it: what was left of its budget once
        // `connect` answered.
        assert!(
            timed_out.took >= STILL_CONNECTING
                && timed_out.took < STILL_CONNECTING + Duration::from_millis(750),
            "{timed_out:?}"
        );
        assert!(
            !matches!(state(&node, nid(held_key)), Some(State::Connected { .. })),
            "{:?}",
            state(&node, nid(held_key))
        );

        // The waiting dial's own subscription was dropped too: it subscribes
        // again, and answers once its seed's lookup is answered and its
        // session connects.
        unread.open();
        if let Err(e) = subscribed.recv_timeout(STEP) {
            panic!(
                "the waiting dial didn't subscribe again ({e:?}): {:?}",
                waiting.join()
            );
        }
        assert!(
            matches!(
                state(&node, nid(other_key)),
                Some(State::Initial | State::Attempted)
            ),
            "{:?}",
            state(&node, nid(other_key))
        );
        gate.change(|state| {
            state
                .answers
                .insert("other.test".to_owned(), vec![other_addr]);
        });
        let waited = waiting.join().unwrap();
        assert_eq!(waited.answer, Some(ConnectAnswer::Connected), "{waited:?}");
        assert_eq!(waited.result, Ok(()), "{waited:?}");
        assert!(
            matches!(state(&node, nid(other_key)), Some(State::Connected { .. })),
            "{:?}",
            state(&node, nid(other_key))
        );

        drop(release);
        let _ = in_flight.join();
        let _ = relayed.join();
        node.shutdown().expect("the node stops");
        for peer in [relay, seed, other] {
            peer.shutdown().expect("a peer stops");
        }
        for home in [node_home, relay_home, seed_home, other_home] {
            let _ = std::fs::remove_dir_all(home);
        }
    }

    #[test]
    // Review of libradicle #53, round 1: a run of bursts can drop a dial's
    // subscription again and again. Past its deadline, a dial still
    // connecting answers so on its next look at the state, and subscribes no
    // more. Before, only the feed's wait read the deadline, and a dropped
    // feed was subscribed to again before that, so a run of bursts could
    // keep the dial, and its seed worker, going past its budget.
    fn a_dial_whose_subscriptions_bursts_keep_dropping_ends_at_its_deadline() {
        const BUDGET: Duration = Duration::from_secs(8);
        let (first_key, second_key, node_key, seed_key) = (71, 72, 15, 73);
        let (first_seeder, second_seeder) = (74, 75);

        // Two relays, each with a burst of its own: one seeder's inventory,
        // empty, which drops [`ROUTES`] routes.
        let first_addr = free();
        let first_home = home("first", true);
        burst(&first_home, None, &signer(first_seeder));
        let first = start(&first_home, first_key, vec![first_addr], None);
        let second_addr = free();
        let second_home = home("second", true);
        burst(&second_home, None, &signer(second_seeder));
        let second = start(&second_home, second_key, vec![second_addr], None);

        let node_home = home("bursts", false);
        known_routes(&node_home, nid(first_seeder));
        known_routes(&node_home, nid(second_seeder));
        let gate = Arc::new(Gate::default());
        let release = Release(gate.clone());
        let node = start(&node_home, node_key, vec![], Some(gate.clone()));

        // The seed's session is in flight: a dial of its name, not the
        // test's, held at its lookup to the end.
        let in_flight = {
            let mut handle = node.handle.clone();
            std::thread::spawn(move || {
                handle.connect(
                    nid(seed_key),
                    Address::from_str("slow.test:8776").unwrap(),
                    ConnectOptions {
                        persistent: false,
                        timeout: STEP,
                    },
                )
            })
        };
        gate.wait("the seed's lookup", |state| {
            state.asked.iter().any(|name| name == "slow.test")
        });

        // A dial of it, which `connect` answers connected at once. Its first
        // two subscriptions are each held unread on its thread until the
        // test lets them go, and its second subscription's end until its
        // deadline has passed.
        let (start_at, started) = mpsc::channel();
        let (subscriptions, subscribed) = mpsc::channel();
        let (endings, ended) = mpsc::channel();
        let held = [Latch::default(), Latch::default()];
        let late = Latch::default();
        let dialled = {
            let (held, late) = (held.clone(), late.clone());
            let (mut subscribed, mut ended) = (0, 0);
            dial(
                &node,
                candidate(nid(seed_key), "slow.test:8776"),
                BUDGET,
                move || {
                    start_at.send(Instant::now()).ok();
                },
                move || {
                    subscribed += 1;
                    subscriptions.send(subscribed).ok();
                    if let Some(latch) = held.get(subscribed - 1) {
                        latch.wait();
                    }
                },
                move || {
                    ended += 1;
                    endings.send(ended).ok();
                    if ended == 2 {
                        late.wait();
                    }
                },
            )
        };
        let deadline = started.recv_timeout(STEP).expect("the dial started") + BUDGET;

        // The node connects to a relay, whose burst drops the dial's held
        // subscription: the routes are dropped, and the reactor has emitted
        // their events once it answers.
        let burst_through = |relay: NodeId, addr: SocketAddr, seeder: NodeId| {
            let _ = node.handle.clone().connect(
                relay,
                addr.into(),
                ConnectOptions {
                    persistent: false,
                    timeout: STEP,
                },
            );
            let deadline = Instant::now() + STEP;
            while routes(&node_home, &seeder) != 0 {
                assert!(Instant::now() < deadline, "the burst never came");
                std::thread::sleep(Duration::from_millis(10));
            }
            state(&node, relay);
        };

        // The first burst drops the first subscription. The dial subscribes
        // again.
        assert_eq!(subscribed.recv_timeout(STEP), Ok(1));
        burst_through(nid(first_key), first_addr, nid(first_seeder));
        held[0].open();
        assert_eq!(ended.recv_timeout(STEP), Ok(1));
        assert_eq!(subscribed.recv_timeout(STEP), Ok(2));

        // The second burst drops that one too. Its end is held until the
        // deadline has passed, as a slow look at the sessions would hold it.
        burst_through(nid(second_key), second_addr, nid(second_seeder));
        held[1].open();
        assert_eq!(ended.recv_timeout(STEP), Ok(2));
        assert!(
            Instant::now() < deadline,
            "both subscriptions ended only past the deadline: too slow a host for {BUDGET:?}"
        );
        if let Some(left) =
            (deadline + Duration::from_millis(300)).checked_duration_since(Instant::now())
        {
            std::thread::sleep(left);
        }
        late.open();

        // It answers still connecting on its next look at the state, and
        // subscribes no more.
        let dialled = dialled.join().unwrap();
        assert!(
            dialled
                .result
                .as_ref()
                .is_err_and(|reason| reason.contains("still connecting")),
            "{dialled:?}"
        );
        assert_eq!(
            subscribed.try_iter().collect::<Vec<_>>(),
            Vec::<usize>::new(),
            "it subscribed again past its deadline: {dialled:?}"
        );
        assert!(
            dialled.took < BUDGET + Duration::from_secs(2),
            "{dialled:?}"
        );
        assert!(
            !matches!(state(&node, nid(seed_key)), Some(State::Connected { .. })),
            "{:?}",
            state(&node, nid(seed_key))
        );

        drop(release);
        let _ = in_flight.join();
        node.shutdown().expect("the node stops");
        for relay in [first, second] {
            relay.shutdown().expect("a relay stops");
        }
        for home in [node_home, first_home, second_home] {
            let _ = std::fs::remove_dir_all(home);
        }
    }

    #[test]
    // libradicle #52: a subscription that ends is no answer while the node
    // runs, but one that ends with the node is the dial's end. A dial still
    // connecting as the node stops fails as soon as the node's events end,
    // not at its deadline, and isn't connected.
    fn a_dial_still_connecting_as_the_node_stops_fails_with_it() {
        let node_home = home("stops", false);
        let gate = Arc::new(Gate::default());
        let release = Release(gate.clone());
        let mut node = start(&node_home, 14, vec![], Some(gate.clone()));

        let dialled = dial(
            &node,
            candidate(nid(68), "held.test:8776"),
            STEP,
            || {},
            || {},
            || {},
        );
        gate.wait("the lookup", |state| {
            state.asked.iter().any(|name| name == "held.test")
        });
        let stopped = node.shutdown_within(Duration::from_secs(3));
        assert_eq!(stopped.thread, crate::ThreadEnd::Stopped, "{stopped:?}");
        let dialled = dialled.join().unwrap();
        assert!(dialled.result.is_err(), "{dialled:?}");
        assert!(dialled.took < STEP / 2, "{dialled:?}");

        drop(release);
        drop(node);
        let _ = std::fs::remove_dir_all(node_home);
    }
}
