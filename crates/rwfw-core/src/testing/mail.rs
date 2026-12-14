//! `app.mail()`: what the app enqueued (the ledger) and what its `memory` transports took. See
//! `docs/MAIL.md` and `docs/TESTING.md`.

use std::future::Future;
use std::panic::Location;
use std::sync::Arc;

use serde::de::DeserializeOwned;

use crate::app::AppState;
use crate::mail::ledger::{self, MailState};
use crate::mail::send::Inner;
use crate::mail::transport::memory::Memory;
use crate::mail::{MailFault, MailId, MailRecord, Mailable, SentMail};

use super::TestApp;

/// The mail of a [`TestApp`]: `app.mail()`.
pub struct TestMail {
    state: AppState,
    inner: Arc<Inner>,
}

/// One `memory` transport: `app.mail().transport("primary")`.
pub struct TestTransport {
    memory: Arc<Memory>,
}

impl TestApp {
    /// The app's mail. Panics when the router did not come from `RwfwApp::build`.
    #[track_caller]
    pub fn mail(&self) -> TestMail {
        let caller = Location::caller();
        let Some(state) = self.inner.state.clone() else {
            panic!("{caller}: the app has no mail: its router did not come from RwfwApp::build");
        };
        let Some(inner) = state.mail.inner.clone() else {
            panic!("{caller}: the app has no mail transports");
        };
        TestMail { state, inner }
    }
}

impl TestMail {
    /// The app's [`Mail`](crate::mail::Mail), as handlers get it in `state.mail`.
    pub fn handle(&self) -> &crate::mail::Mail {
        &self.state.mail
    }

    /// The `memory` transports, in the order of `send_by`.
    fn memories(&self) -> Vec<Arc<Memory>> {
        self.inner
            .config
            .send_by
            .iter()
            .filter_map(|name| self.inner.transports.get(name))
            .filter_map(|driver| driver.memory().cloned())
            .collect()
    }

    /// Every message the `memory` transports took, in the order they took them.
    pub fn sent(&self) -> Vec<SentMail> {
        let mut all: Vec<SentMail> = self
            .memories()
            .iter()
            .flat_map(|memory| memory.sent())
            .collect();
        all.sort_by_key(|mail| mail.sequence);
        all
    }

    /// The last message to `email`. Panics without one.
    #[track_caller]
    pub fn last_to(&self, email: &str) -> SentMail {
        let sent = self.sent();
        match sent.iter().rev().find(|mail| mail.is_to(email)) {
            Some(mail) => mail.clone(),
            None => panic!("no mail was sent to {email}; sent: {}", describe(&sent)),
        }
    }

    /// A mail of `T` waits in the queue (its ledger row is `queued`) and its data pass
    /// `matches`. Check it before `run_due()`: once sent, a sensitive mail's data leave its job.
    #[track_caller]
    pub fn assert_queued<'a, T: Mailable + DeserializeOwned + 'a>(
        &'a self,
        matches: impl Fn(&T) -> bool + 'a,
    ) -> impl Future<Output = ()> + 'a {
        let caller = Location::caller();
        async move {
            let rows = self.rows(T::NAME, Some(MailState::Queued), caller).await;
            let mut without_data = 0;
            for (_, args) in &rows {
                let Some(data) = args.as_ref().and_then(|args| args.get("data")) else {
                    without_data += 1;
                    continue;
                };
                match serde_json::from_value::<T>(data.clone()) {
                    Ok(value) if matches(&value) => return,
                    Ok(_) => {}
                    Err(error) => panic!(
                        "{caller}: the data of a mail `{}` do not read: {error}",
                        T::NAME
                    ),
                }
            }
            if without_data > 0 {
                panic!(
                    "{caller}: {without_data} mail `{}` queued without its data in the job: a \
                     sensitive mail's data leave the job once it is sent or dies; check \
                     assert_queued before run_due()",
                    T::NAME
                );
            }
            panic!(
                "{caller}: no queued mail `{}` matches ({} queued)",
                T::NAME,
                rows.len()
            );
        }
    }

    /// No mail of `T` was enqueued, in any state.
    #[track_caller]
    pub fn assert_not_queued<T: Mailable>(&self) -> impl Future<Output = ()> + '_ {
        let caller = Location::caller();
        async move {
            let rows = self.rows(T::NAME, None, caller).await;
            if !rows.is_empty() {
                let states: Vec<&str> = rows.iter().map(|(row, _)| row.state.as_str()).collect();
                panic!(
                    "{caller}: {} mail `{}` were enqueued ({})",
                    rows.len(),
                    T::NAME,
                    states.join(", ")
                );
            }
        }
    }

    async fn rows(
        &self,
        name: &str,
        state: Option<MailState>,
        caller: &Location<'_>,
    ) -> Vec<(MailRecord, Option<serde_json::Value>)> {
        ledger::with_args(&self.state.db, name, state)
            .await
            .unwrap_or_else(|error| panic!("{caller}: the mail ledger: {error}"))
    }

    /// A message of `T` that passes `matches` was sent.
    #[track_caller]
    pub fn assert_sent<T: Mailable>(&self, matches: impl Fn(&SentMail) -> bool) {
        let sent = self.sent();
        if !sent
            .iter()
            .any(|mail| mail.mailable() == T::NAME && matches(mail))
        {
            panic!(
                "no mail `{}` that matches was sent; sent: {}",
                T::NAME,
                describe(&sent)
            );
        }
    }

    /// No message of `T` was sent.
    #[track_caller]
    pub fn assert_not_sent<T: Mailable>(&self) {
        let sent = self.sent();
        let count = sent
            .iter()
            .filter(|mail| mail.mailable() == T::NAME)
            .count();
        if count > 0 {
            panic!("{count} mail `{}` were sent", T::NAME);
        }
    }

    /// No message was sent.
    #[track_caller]
    pub fn assert_nothing_sent(&self) {
        let sent = self.sent();
        if !sent.is_empty() {
            panic!("{} mails were sent: {}", sent.len(), describe(&sent));
        }
    }

    /// `value` rendered as the worker would, without sending: its `context` (in a transaction
    /// that rolls back), its templates and the MIME message.
    #[track_caller]
    pub fn render<T: Mailable>(&self, value: T) -> impl Future<Output = SentMail> + '_ {
        let caller = Location::caller();
        async move {
            let message = crate::mail::preview::render_value(self.state.clone(), value, None)
                .await
                .unwrap_or_else(|error| panic!("{caller}: mail `{}`: {error:#}", T::NAME));
            SentMail::rendered(message)
        }
    }

    /// The next send through the first `memory` transport of `send_by` fails with `fault`.
    #[track_caller]
    pub fn fail_next(&self, fault: MailFault) {
        match self.memories().first() {
            Some(memory) => memory.fail_next(fault),
            None => panic!("the app has no memory transport"),
        }
    }

    /// The `memory` transport `name`: under the harness, every transport of the config.
    #[track_caller]
    pub fn transport(&self, name: &str) -> TestTransport {
        match self
            .inner
            .transports
            .get(name)
            .and_then(|driver| driver.memory().cloned())
        {
            Some(memory) => TestTransport { memory },
            None => panic!("mail transport `{name}` is not a memory transport of the app"),
        }
    }

    /// The ledger's row of the mail `id`. Panics without one.
    #[track_caller]
    pub fn ledger(&self, id: MailId) -> impl Future<Output = MailRecord> + '_ {
        let caller = Location::caller();
        async move {
            ledger::read(&self.state.db, id)
                .await
                .unwrap_or_else(|error| panic!("{caller}: the mail ledger: {error}"))
                .unwrap_or_else(|| panic!("{caller}: mail {id} has no ledger row"))
        }
    }
}

impl TestTransport {
    /// The next send through this transport fails with `fault`.
    pub fn fail_next(&self, fault: MailFault) {
        self.memory.fail_next(fault);
    }

    /// What this transport took, in order.
    pub fn sent(&self) -> Vec<SentMail> {
        self.memory.sent()
    }

    /// Forget what this transport took.
    pub fn clear(&self) {
        self.memory.clear();
    }
}

fn describe(sent: &[SentMail]) -> String {
    if sent.is_empty() {
        return "none".to_string();
    }
    sent.iter()
        .map(|mail| {
            format!(
                "{} to {}",
                mail.mailable(),
                mail.envelope_recipients().join(", ")
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}
