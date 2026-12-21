//! What `app.notifications()` reads: each `send_in` of an app under test, with the ids of its
//! rows and jobs. Off outside the harness.

use std::any::{Any, TypeId};
use std::sync::{Arc, Mutex, PoisonError};

use uuid::Uuid;

use super::Recipient;

/// One `send_in` that got past its checks.
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) struct Sending {
    pub(crate) type_id: TypeId,
    pub(crate) name: &'static str,
    pub(crate) notification: Box<dyn Any + Send + Sync>,
    pub(crate) recipients: Vec<Recipient>,
    pub(crate) delivery: Uuid,
    /// The rows: their id and their user.
    pub(crate) stored: Vec<(Uuid, Uuid)>,
    /// The jobs: their id, the index of their recipient and their channel.
    pub(crate) queued: Vec<(i64, usize, &'static str)>,
}

/// The sends of an app built by the test harness; nothing otherwise.
#[derive(Clone, Default)]
pub(crate) struct Recorder(Option<Arc<Mutex<Vec<Sending>>>>);

impl Recorder {
    pub(crate) fn new(on: bool) -> Self {
        Self(on.then(Arc::default))
    }

    pub(crate) fn is_on(&self) -> bool {
        self.0.is_some()
    }

    pub(crate) fn record(&self, sending: Sending) {
        if let Some(records) = &self.0 {
            records
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(sending);
        }
    }

    /// Read the records; `None` when not recording.
    #[cfg(feature = "testing")]
    pub(crate) fn with<R>(&self, read: impl FnOnce(&[Sending]) -> R) -> Option<R> {
        let records = self.0.as_ref()?;
        let records = records.lock().unwrap_or_else(PoisonError::into_inner);
        Some(read(&records))
    }
}
