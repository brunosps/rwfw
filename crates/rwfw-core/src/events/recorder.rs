//! What `app.events()` reads: each dispatch of an app under test, with its event and outcome.
//! Off outside the harness: the dispatch then drops the event, as it always did.

use std::any::{Any, TypeId};
use std::sync::{Arc, Mutex, PoisonError};

use super::Event;

/// One dispatch: the event, moved in after the dispatch used it, and whether it was undone.
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) struct Record {
    pub(crate) type_id: TypeId,
    pub(crate) name: &'static str,
    pub(crate) event: Box<dyn Any + Send + Sync>,
    /// The dispatch failed, an outer dispatch rolled back, or the request's transaction did.
    pub(crate) undone: bool,
}

/// The dispatches of an app built by the test harness; nothing otherwise.
#[derive(Clone, Default)]
pub(crate) struct Recorder(Option<Arc<Mutex<Vec<Record>>>>);

impl Recorder {
    /// Recording when `on`: the harness is building the app.
    pub(crate) fn new(on: bool) -> Self {
        Self(on.then(Arc::default))
    }

    pub(crate) fn is_on(&self) -> bool {
        self.0.is_some()
    }

    /// Keep `event` with its outcome; its place, when recording.
    pub(crate) fn record<E: Event>(&self, event: E, done: bool) -> Option<usize> {
        let records = self.0.as_ref()?;
        let mut records = records.lock().unwrap_or_else(PoisonError::into_inner);
        records.push(Record {
            type_id: TypeId::of::<E>(),
            name: E::NAME,
            event: Box::new(event),
            undone: !done,
        });
        Some(records.len() - 1)
    }

    /// Mark the dispatches at `ids` undone.
    pub(crate) fn undo(&self, ids: &[usize]) {
        let Some(records) = &self.0 else {
            return;
        };
        undo(records, ids);
    }

    /// What marks the dispatches at `ids` undone when the request's transaction rolls back.
    pub(crate) fn undo_later(&self, ids: Vec<usize>) -> Option<Box<dyn FnOnce() + Send>> {
        let records = self.0.as_ref()?;
        if ids.is_empty() {
            return None;
        }
        let records = Arc::downgrade(records);
        Some(Box::new(move || {
            if let Some(records) = records.upgrade() {
                undo(&records, &ids);
            }
        }))
    }

    /// Read the records; `None` when not recording.
    #[cfg(feature = "testing")]
    pub(crate) fn with<R>(&self, read: impl FnOnce(&[Record]) -> R) -> Option<R> {
        let records = self.0.as_ref()?;
        let records = records.lock().unwrap_or_else(PoisonError::into_inner);
        Some(read(&records))
    }
}

fn undo(records: &Mutex<Vec<Record>>, ids: &[usize]) {
    let mut records = records.lock().unwrap_or_else(PoisonError::into_inner);
    for id in ids {
        if let Some(record) = records.get_mut(*id) {
            record.undone = true;
        }
    }
}
