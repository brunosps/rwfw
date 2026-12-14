//! One load per key in each instance, and the pause after a failed reload of a stale value.
//!
//! The first task to miss a key loads it; the others that ask during the load wait for it and
//! get the same JSON, or the same error's text. A `forget` during the load marks it discarded:
//! the value goes back to whoever asked, and is not stored. A leader that goes away without an
//! outcome (its future dropped) leaves the waiters to try again.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::watch;

/// The JSON a load produced, or the text of its error.
pub(crate) type Outcome = Result<Arc<Vec<u8>>, Arc<String>>;

type Id = (String, String);

#[derive(Debug, Default)]
pub(crate) struct Flights {
    map: Mutex<HashMap<Id, Arc<Flight>>>,
}

#[derive(Debug)]
pub(crate) struct Flight {
    sender: watch::Sender<Option<Outcome>>,
    discarded: AtomicBool,
}

/// What `join` made of the caller.
pub(crate) enum Join<'a> {
    /// It loads, and settles the flight with [`Leader::finish`].
    Leader(Leader<'a>),
    /// It waits: `None` when the leader went away.
    Follower(watch::Receiver<Option<Outcome>>),
}

impl Flights {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Id, Arc<Flight>>> {
        self.map.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn join(&self, tenant: &str, key: &str) -> Join<'_> {
        let id = (tenant.to_string(), key.to_string());
        let mut map = self.lock();
        if let Some(flight) = map.get(&id) {
            return Join::Follower(flight.sender.subscribe());
        }
        let (sender, _) = watch::channel(None);
        let flight = Arc::new(Flight {
            sender,
            discarded: AtomicBool::new(false),
        });
        map.insert(id.clone(), flight.clone());
        Join::Leader(Leader {
            flights: self,
            id,
            flight,
        })
    }

    /// Whether a load of the key is running.
    pub(crate) fn in_flight(&self, tenant: &str, key: &str) -> bool {
        self.lock()
            .contains_key(&(tenant.to_string(), key.to_string()))
    }

    /// Mark the running load of the key discarded: it does not store what it gets.
    pub(crate) fn discard(&self, tenant: &str, key: &str) {
        if let Some(flight) = self.lock().get(&(tenant.to_string(), key.to_string())) {
            flight.discarded.store(true, Ordering::SeqCst);
        }
    }

    pub(crate) fn discard_prefix(&self, tenant: &str, prefix: &str) {
        for ((flight_tenant, key), flight) in self.lock().iter() {
            if flight_tenant == tenant && key.starts_with(prefix) {
                flight.discarded.store(true, Ordering::SeqCst);
            }
        }
    }
}

/// The task that loads a key.
pub(crate) struct Leader<'a> {
    flights: &'a Flights,
    id: Id,
    flight: Arc<Flight>,
}

impl Leader<'_> {
    /// Give the outcome to the waiters; `true` when a `forget` came during the load, and the
    /// value must not be stored.
    pub(crate) fn finish(self, outcome: Outcome) -> bool {
        self.leave();
        let _ = self.flight.sender.send(Some(outcome));
        self.flight.discarded.load(Ordering::SeqCst)
    }

    fn leave(&self) {
        let mut map = self.flights.lock();
        if map
            .get(&self.id)
            .is_some_and(|flight| Arc::ptr_eq(flight, &self.flight))
        {
            map.remove(&self.id);
        }
    }
}

impl Drop for Leader<'_> {
    fn drop(&mut self) {
        // Finished or dropped: the next task that misses starts a new load. The sender goes with
        // the flight, so the waiters of a dropped leader wake up with nothing.
        self.leave();
    }
}

/// Wait for a leader: its outcome, or `None` when it went away without one.
pub(crate) async fn wait(mut receiver: watch::Receiver<Option<Outcome>>) -> Option<Outcome> {
    match receiver.wait_for(Option::is_some).await {
        Ok(outcome) => outcome.clone(),
        Err(_) => None,
    }
}

/// After a failed reload of a stale value, the key is not reloaded until this instant: one try
/// per interval while the source is down, not one per request.
#[derive(Debug, Default)]
pub(crate) struct Backoffs {
    until: Mutex<HashMap<Id, i64>>,
}

const BACKOFFS: usize = 10_000;

impl Backoffs {
    pub(crate) fn active(&self, tenant: &str, key: &str, now: i64) -> bool {
        let until = self.until.lock().unwrap_or_else(|e| e.into_inner());
        until
            .get(&(tenant.to_string(), key.to_string()))
            .is_some_and(|at| *at > now)
    }

    pub(crate) fn set(&self, tenant: &str, key: &str, at: i64, now: i64) {
        let mut until = self.until.lock().unwrap_or_else(|e| e.into_inner());
        if until.len() >= BACKOFFS {
            until.retain(|_, at| *at > now);
            if until.len() >= BACKOFFS {
                return;
            }
        }
        until.insert((tenant.to_string(), key.to_string()), at);
    }

    pub(crate) fn clear(&self, tenant: &str, key: &str) {
        self.until
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(tenant.to_string(), key.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_waiters_get_the_leaders_outcome() {
        let flights = Flights::default();
        let Join::Leader(leader) = flights.join("", "k") else {
            panic!("the first is the leader");
        };
        let Join::Follower(receiver) = flights.join("", "k") else {
            panic!("the second waits");
        };
        assert!(flights.in_flight("", "k"));
        let waiting = tokio::spawn(wait(receiver));
        assert!(!leader.finish(Ok(Arc::new(b"1".to_vec()))));
        let outcome = waiting.await.unwrap().unwrap().unwrap();
        assert_eq!(outcome.as_slice(), b"1");
        assert!(!flights.in_flight("", "k"));
    }

    #[tokio::test]
    async fn a_dropped_leader_wakes_the_waiters_with_nothing() {
        let flights = Flights::default();
        let Join::Leader(leader) = flights.join("", "k") else {
            panic!("the first is the leader");
        };
        let Join::Follower(receiver) = flights.join("", "k") else {
            panic!("the second waits");
        };
        drop(leader);
        assert!(wait(receiver).await.is_none());
        assert!(matches!(flights.join("", "k"), Join::Leader(_)));
    }

    #[test]
    fn a_forget_during_the_load_discards_it() {
        let flights = Flights::default();
        let Join::Leader(leader) = flights.join("t", "user:1") else {
            panic!("the first is the leader");
        };
        flights.discard_prefix("t", "user:");
        assert!(leader.finish(Ok(Arc::new(Vec::new()))));
    }
}
