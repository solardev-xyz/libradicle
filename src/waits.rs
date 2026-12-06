//! Calls that wait on the node's reactor for an answer, each within a bound.
//!
//! heartwood's handle sends a command to the reactor and waits for its answer
//! with no bound (`Handle::sessions`, `Handle::seeds_for`,
//! `Handle::announce_refs_for`, `Handle::unseed`, ...). A reactor that
//! never answers would hold the caller, and any lock the caller holds, for
//! good. So each such call here runs on a thread of its own, and its caller
//! waits for the answer up to a bound: past it, the caller has
//! [`Error::NodeDeadline`], and the thread goes on waiting in the background
//! until the reactor answers, or ends, and so drops the command.
//!
//! The calls still waiting are listed, by name, for a host that stops the node
//! to report ([`Waits::waiting`]). They are capped: with [`NODE_WAIT_LIMIT`]
//! calls waiting, within their bounds or past them, a new call isn't sent, and
//! its caller has [`Error::NodeBusy`] at once. A call takes its place under
//! the lock that counts them, before its thread starts, so callers arriving
//! together can't pass the cap: a wedged reactor holds at most that many
//! threads and commands, however many calls are made of it.
//!
//! A clone's calls ([`crate::Network::clone_repo_with`]: its seed,
//! `seeds_for`, `sessions` and each `fetch`) wait the same way
//! ([`Waits::clone_call`]), each within what is left of the clone's budget,
//! with two differences:
//! - **Their own cap,** [`CLONE_WAIT_LIMIT`]: a clone's call past it isn't
//!   sent, and its caller has [`Error::CloneBusy`] at once. Clones never take
//!   the places of the other calls, nor those of clones.
//! - **Their caller's cancel** is noticed within [`CANCEL_SLICE`]: the caller
//!   waits in slices of it, and checks its token between them.
//!
//! A caller that stops waiting, at its bound or its cancel, only lets go of
//! the call: heartwood has no way to withdraw a command. Its fetch, in
//! particular, goes on in heartwood's worker, or in its queue, until it
//! ends, and the call stays listed until then.

use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use radicle_node::runtime::handle::{Error as HandleError, Handle as NodeHandle};

use crate::{CancelToken, Error};

/// How long the calls that wait on the node's reactor wait for its answer:
/// [`crate::Embedded::connected_peers`], [`crate::Embedded::seeders`],
/// [`crate::Embedded::unseed_repo`], [`crate::Embedded::remove_quarantined`],
/// and the announcement of a COB change ([`crate::Embedded::create_issue`],
/// [`crate::Embedded::comment_issue`], [`crate::Embedded::edit_issue_state`],
/// [`crate::Embedded::comment_patch`]) or of an import
/// ([`crate::Embedded::import_repo`]). A caller with a bound of its own
/// passes it to their `_within` forms.
pub const NODE_ANSWER_WITHIN: Duration = Duration::from_secs(30);

/// How many calls may wait on the node at once, within their bounds or past
/// them, clones' aside ([`CLONE_WAIT_LIMIT`]): a call past this many isn't
/// sent ([`Error::NodeBusy`]). Above the most freedom-radicled makes at once,
/// from its four read threads, its writer and its watch of the node.
pub const NODE_WAIT_LIMIT: usize = 8;

/// How many of the clones' calls may wait on the node at once, within their
/// clones' budgets or past them: a clone's call past this many isn't sent
/// ([`Error::CloneBusy`]). Apart from [`NODE_WAIT_LIMIT`], so that clones
/// never take the places of reads, unseeds and announcements.
///
/// Twice freedom-radicled's network pool, whose 8 threads each run one clone
/// at a time: a clone has one call waiting at a time, so at most 8 wait
/// within their budgets. A clone that stops waiting, at its budget or its
/// cancel, leaves its call waiting in the background until heartwood answers
/// it, and a fetch that heartwood queued behind another, or still runs, ends
/// only with heartwood's own timeout. The other 8 places let each of the
/// pool's threads start one more clone while those drain. Past that,
/// heartwood isn't keeping up: a clone is refused at once, rather than add a
/// thread and a command to what heartwood holds.
pub const CLONE_WAIT_LIMIT: usize = 16;

/// How often a clone waiting on the node checks its token: its cancel is
/// noticed within this much.
pub const CANCEL_SLICE: Duration = Duration::from_millis(50);

/// A call waiting on the node's reactor ([`crate::Embedded::waiting_on_node`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeWait {
    /// The call's name, heartwood's handle's: `sessions`, `seeds_for`,
    /// `announce_refs_for` or `unseed`, and, a clone's, `seed` and `fetch`.
    pub call: &'static str,
    /// How long it has waited.
    pub waited: Duration,
    /// Whether its caller stopped waiting for it: at its bound, or, a
    /// clone's, at its cancel.
    pub overdue: bool,
    /// Whether a clone made it ([`CLONE_WAIT_LIMIT`]'s), and not another
    /// call ([`NODE_WAIT_LIMIT`]'s). A clone's fetch past its caller's
    /// budget says nothing of the reactor: heartwood answers it only once
    /// the fetch ends.
    pub clone: bool,
}

/// The calls of one node waiting on its reactor.
#[derive(Clone, Default)]
pub(crate) struct Waits(Arc<Mutex<Inner>>);

#[derive(Default)]
struct Inner {
    next: u64,
    calls: Vec<Call>,
}

struct Call {
    id: u64,
    name: &'static str,
    since: Instant,
    overdue: bool,
    clone: bool,
}

/// A call's place in [`Waits`], given up when the call ends, however it ends.
struct Entry {
    waits: Waits,
    id: u64,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.waits.lock().calls.retain(|call| call.id != self.id);
    }
}

impl Waits {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The calls waiting on the reactor, oldest first.
    pub(crate) fn waiting(&self) -> Vec<NodeWait> {
        self.lock()
            .calls
            .iter()
            .map(|call| NodeWait {
                call: call.name,
                waited: call.since.elapsed(),
                overdue: call.overdue,
                clone: call.clone,
            })
            .collect()
    }

    /// Runs `ask`, which waits on the reactor through `handle`, on a thread of
    /// its own, and waits for its answer up to `within`.
    pub(crate) fn call<T, F>(
        &self,
        handle: &NodeHandle,
        name: &'static str,
        within: Duration,
        ask: F,
    ) -> Result<T, Error>
    where
        T: Send + 'static,
        F: FnOnce(NodeHandle) -> Result<T, HandleError> + Send + 'static,
    {
        let sent = self.send(handle, name, false, ask)?;
        match sent.answer.recv_timeout(within) {
            Ok(answer) => Ok(answer?),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.let_go(sent.id);
                Err(Error::NodeDeadline { call: name, within })
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(sent.ended()),
        }
    }

    /// A clone's call ([`crate::Network::clone_repo_with`]): as
    /// [`Waits::call`], until `deadline`, the end of the clone of `rid`'s
    /// budget (`None`: no end), counted against [`CLONE_WAIT_LIMIT`]
    /// ([`Error::CloneBusy`]).
    ///
    /// With nothing left of the budget, or the token cancelled, nothing is
    /// sent. Once it is sent, its caller waits for the answer in slices of
    /// [`CANCEL_SLICE`], and stops waiting at `deadline`, with
    /// [`Error::Timeout`], or at the first slice that finds `cancel`
    /// cancelled, with [`Error::Cancelled`]. Either way, the call waits on
    /// in the background, listed, until the node answers it.
    pub(crate) fn clone_call<T, F>(
        &self,
        handle: &NodeHandle,
        name: &'static str,
        rid: radicle::prelude::RepoId,
        deadline: Option<Instant>,
        cancel: &CancelToken,
        ask: F,
    ) -> Result<T, Error>
    where
        T: Send + 'static,
        F: FnOnce(NodeHandle) -> Result<T, HandleError> + Send + 'static,
    {
        let past = || deadline.is_some_and(|deadline| Instant::now() >= deadline);
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if past() {
            return Err(Error::Timeout(rid));
        }
        let sent = self.send(handle, name, true, ask)?;
        loop {
            let left = deadline.map_or(CANCEL_SLICE, |deadline| {
                deadline.saturating_duration_since(Instant::now())
            });
            match sent.answer.recv_timeout(left.min(CANCEL_SLICE)) {
                Ok(answer) => return Ok(answer?),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let stop = if cancel.is_cancelled() {
                        Error::Cancelled
                    } else if past() {
                        Error::Timeout(rid)
                    } else {
                        continue;
                    };
                    self.let_go(sent.id);
                    return Err(stop);
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(sent.ended()),
            }
        }
    }

    /// Takes a place for `ask` under its cap ([`CLONE_WAIT_LIMIT`]'s for a
    /// `clone`'s call, [`NODE_WAIT_LIMIT`]'s for another), and runs it on a
    /// thread of its own.
    fn send<T, F>(
        &self,
        handle: &NodeHandle,
        name: &'static str,
        clone: bool,
        ask: F,
    ) -> Result<Sent<T>, Error>
    where
        T: Send + 'static,
        F: FnOnce(NodeHandle) -> Result<T, HandleError> + Send + 'static,
    {
        // The call's place is taken here, under the lock, before anything is
        // sent: a call past the cap sends nothing.
        let entry = {
            let mut inner = self.lock();
            let waiting = inner
                .calls
                .iter()
                .filter(|call| call.clone == clone)
                .count();
            if clone && waiting >= CLONE_WAIT_LIMIT {
                return Err(Error::CloneBusy {
                    call: name,
                    waiting,
                });
            }
            if !clone && waiting >= NODE_WAIT_LIMIT {
                return Err(Error::NodeBusy {
                    call: name,
                    waiting,
                });
            }
            inner.next += 1;
            let id = inner.next;
            inner.calls.push(Call {
                id,
                name,
                since: Instant::now(),
                overdue: false,
                clone,
            });
            Entry {
                waits: self.clone(),
                id,
            }
        };
        let id = entry.id;
        #[cfg(test)]
        let fault = crate::seams::wait_fault();
        #[cfg(test)]
        if fault == Some(crate::seams::WaitFault::Spawn) {
            return Err(std::io::Error::other("a test's failed spawn").into());
        }
        #[cfg(test)]
        let stall = crate::seams::stall(name);
        let (send, answer) = mpsc::sync_channel(1);
        let handle = handle.clone();
        // A failed spawn drops the closure, and the entry with it; so does a
        // panic. The entry goes before the answer does, so that a caller
        // with its answer doesn't find the call still waiting.
        std::thread::Builder::new()
            .name("radicle-wait".into())
            .spawn(move || {
                #[cfg(test)]
                if fault == Some(crate::seams::WaitFault::Panic) {
                    panic!("a test's panic, before the node is asked");
                }
                #[cfg(test)]
                if let Some(stall) = stall {
                    stall();
                }
                let answer = ask(handle);
                drop(entry);
                send.send(answer).ok();
            })?;
        Ok(Sent { id, name, answer })
    }

    /// Marks the call `id`, if it still waits, as one its caller stopped
    /// waiting for.
    fn let_go(&self, id: u64) {
        if let Some(call) = self.lock().calls.iter_mut().find(|call| call.id == id) {
            call.overdue = true;
        }
    }
}

/// A call sent: its place in [`Waits`], and where its answer comes.
struct Sent<T> {
    id: u64,
    name: &'static str,
    answer: mpsc::Receiver<Result<T, HandleError>>,
}

impl<T> Sent<T> {
    /// The error of a call whose thread ended without its answer.
    fn ended(&self) -> Error {
        Error::NodeThread(format!(
            "the thread waiting on the node's answer to {} ended without it",
            self.name
        ))
    }
}
