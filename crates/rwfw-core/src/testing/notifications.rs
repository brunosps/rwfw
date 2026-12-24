//! `app.notifications()`: the notifications the app sent, for a test's asserts. See
//! `docs/NOTIFICATIONS.md` and `docs/TESTING.md`.

use std::any::TypeId;
use std::collections::HashSet;
use std::panic::Location;

use sea_orm::{ConnectionTrait, DatabaseBackend};
use uuid::Uuid;

use super::TestApp;
use crate::app::AppState;
use crate::mail::SentMail;
use crate::notifications::mail::{MailKind, NotificationMail, check_action, check_mailable};
use crate::notifications::recorder::Sending;
use crate::notifications::{
    MailTo, Notification, Notifications, Outcome, Recipient, Skip, StoredNotification,
};
use crate::sql;
use crate::sql::Sql;

/// The notifications of a [`TestApp`]: `app.notifications()`. A send counts while one of its
/// rows is in `rwfw_notifications` or one of its jobs in `rwfw_jobs`: a send in a transaction
/// that rolled back does not, on either database and through any connection.
pub struct TestNotifications {
    state: AppState,
}

impl TestApp {
    /// The app's notifications. Panics when the router did not come from `RwfwApp::build`.
    #[track_caller]
    pub fn notifications(&self) -> TestNotifications {
        let Some(state) = self.inner.state.clone() else {
            panic!(
                "{}: the app has no notifications: its router did not come from RwfwApp::build",
                Location::caller()
            );
        };
        TestNotifications { state }
    }
}

/// One run of a job of a notification: [`TestNotifications::outcomes`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct NotificationRun {
    pub notification: &'static str,
    pub delivery: Uuid,
    pub recipient: Recipient,
    pub channel: String,
    pub outcome: Outcome,
}

/// A notification through every path it has: [`TestNotifications::render`].
#[derive(Debug)]
#[non_exhaustive]
pub struct RenderedNotification {
    /// The bell's row, as `send_in` keeps it: `None` without `to_database`.
    pub database: Option<RenderedRow>,
    /// The mail, rendered as the worker would: `None` without `to_mail`.
    pub mail: Option<SentMail>,
}

/// The bell's row of a [`RenderedNotification`]: the title and the body cut, the url checked.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct RenderedRow {
    pub title: String,
    pub body: Option<String>,
    pub url: Option<String>,
    pub data: Option<serde_json::Value>,
    pub about: Option<String>,
}

/// A send, with what of it is still in the database.
struct Live<'a> {
    sending: &'a Sending,
    /// The recipients (by index) with a row or a job left.
    reached: HashSet<usize>,
}

impl TestNotifications {
    /// The app's [`Notifications`], as handlers get it in `state.notify`.
    pub fn handle(&self) -> &Notifications {
        &self.state.notify
    }

    /// The ids of the rows and the jobs that exist, of every send.
    async fn existing(&self) -> (HashSet<Uuid>, HashSet<i64>) {
        let (rows, jobs) = self
            .state
            .notify
            .inner
            .recorder
            .with(|records| {
                let rows: Vec<Uuid> = records
                    .iter()
                    .flat_map(|sending| sending.stored.iter().map(|(id, _)| *id))
                    .collect();
                let jobs: Vec<i64> = records
                    .iter()
                    .flat_map(|sending| sending.queued.iter().map(|(id, ..)| *id))
                    .collect();
                (rows, jobs)
            })
            .expect("rwfw: the harness builds the app with the notifications' recorder on");
        let db = &self.state.db;
        let backend = db.get_database_backend();
        let mut found_rows = HashSet::new();
        for batch in rows.chunks(500) {
            let ids = Sql::join(
                batch
                    .iter()
                    .map(|id| crate::notifications::database::uuid_sql(backend, *id)),
                ", ",
            );
            let (table, id) = match backend {
                DatabaseBackend::Sqlite => (sql!("rwfw_notifications"), sql!("id")),
                _ => (sql!("public.rwfw_notifications"), sql!("id::text")),
            };
            for row in sql!("SELECT {id} AS id FROM {table} WHERE id IN ({ids})")
                .all(db)
                .await
                .expect("rwfw: read rwfw_notifications")
            {
                let id: String = row.try_get("", "id").expect("rwfw_notifications.id");
                found_rows.insert(id.parse().expect("a UUID"));
            }
        }
        let mut found_jobs = HashSet::new();
        for batch in jobs.chunks(500) {
            let ids = Sql::join(batch.iter().map(|id| sql!("{id}")), ", ");
            let table = match backend {
                DatabaseBackend::Sqlite => sql!("rwfw_jobs"),
                _ => sql!("public.rwfw_jobs"),
            };
            for row in sql!("SELECT id FROM {table} WHERE id IN ({ids})")
                .all(db)
                .await
                .expect("rwfw: read rwfw_jobs")
            {
                let id: i64 = row.try_get("", "id").expect("rwfw_jobs.id");
                found_jobs.insert(id);
            }
        }
        (found_rows, found_jobs)
    }

    /// Run `read` over the sends that left something.
    async fn live<R>(&self, read: impl FnOnce(&[Live<'_>]) -> R) -> R {
        let (rows, jobs) = self.existing().await;
        self.state
            .notify
            .inner
            .recorder
            .with(|records| {
                let live: Vec<Live<'_>> = records
                    .iter()
                    .filter_map(|sending| {
                        let mut reached = HashSet::new();
                        for (index, recipient) in sending.recipients.iter().enumerate() {
                            let row = sending.stored.iter().any(|(id, user)| {
                                Some(*user) == recipient.user_id() && rows.contains(id)
                            });
                            let job = sending
                                .queued
                                .iter()
                                .any(|(id, of, _)| *of == index && jobs.contains(id));
                            if row || job {
                                reached.insert(index);
                            }
                        }
                        (!reached.is_empty()).then_some(Live { sending, reached })
                    })
                    .collect();
                read(&live)
            })
            .expect("rwfw: the harness builds the app with the notifications' recorder on")
    }

    /// `2 × shop.order_shipped, 1 × billing.payment_failed`, or that nothing was sent.
    fn describe(live: &[Live<'_>]) -> String {
        if live.is_empty() {
            return "nothing was notified".to_string();
        }
        let mut names: Vec<&str> = live.iter().map(|live| live.sending.name).collect();
        names.sort();
        let mut out: Vec<String> = Vec::new();
        let mut index = 0;
        while index < names.len() {
            let count = names[index..]
                .iter()
                .take_while(|name| **name == names[index])
                .count();
            out.push(format!("{count} × {}", names[index]));
            index += count;
        }
        format!("notified: {}", out.join(", "))
    }

    /// `N` reached `to` (a row or a job of it is in the database). Panics otherwise.
    pub async fn assert_notified<N: Notification>(&self, to: Recipient) {
        self.assert_notified_where::<N>(to, |_| true).await;
    }

    /// `N` reached `to` with a value that passes `check`. Panics otherwise.
    pub async fn assert_notified_where<N: Notification>(
        &self,
        to: Recipient,
        check: impl Fn(&N) -> bool,
    ) {
        let identity = to.identity();
        let (found, description) = self
            .live(|live| {
                let found =
                    live.iter().any(|live| {
                        live.sending.type_id == TypeId::of::<N>()
                            && live
                                .sending
                                .notification
                                .downcast_ref::<N>()
                                .is_some_and(&check)
                            && live.sending.recipients.iter().enumerate().any(
                                |(index, recipient)| {
                                    live.reached.contains(&index)
                                        && recipient.identity() == identity
                                },
                            )
                    });
                (found, Self::describe(live))
            })
            .await;
        assert!(found, "expected {} to reach {to:?}; {description}", N::NAME);
    }

    /// `N` reached nobody. Panics otherwise.
    pub async fn assert_not_notified<N: Notification>(&self) {
        let (count, description) = self
            .live(|live| {
                let count = live
                    .iter()
                    .filter(|live| live.sending.type_id == TypeId::of::<N>())
                    .count();
                (count, Self::describe(live))
            })
            .await;
        assert_eq!(count, 0, "expected no {}; {description}", N::NAME);
    }

    /// No notification reached anyone. Panics otherwise.
    pub async fn assert_nothing_notified(&self) {
        let description = self
            .live(|live| (!live.is_empty()).then(|| Self::describe(live)))
            .await;
        if let Some(description) = description {
            panic!("expected no notification; {description}");
        }
    }

    /// What each run of a job `notification:<name>` did, in order: `Queued` with the mail's id,
    /// `Sent`, `Skipped` with the reason, or `Failed`.
    pub fn outcomes(&self) -> Vec<NotificationRun> {
        self.state
            .notify
            .inner
            .recorder
            .with_runs(|runs| {
                runs.iter()
                    .map(|run| NotificationRun {
                        notification: run.name,
                        delivery: run.delivery,
                        recipient: run.recipient.clone(),
                        channel: run.channel.clone(),
                        outcome: run.outcome.clone(),
                    })
                    .collect()
            })
            .expect("rwfw: the harness builds the app with the notifications' recorder on")
    }

    /// A job of `N` for `to` on `channel` was skipped for `reason`. Panics otherwise, with the
    /// outcomes.
    #[track_caller]
    pub fn assert_skipped<N: Notification>(&self, to: Recipient, channel: &str, reason: Skip) {
        let identity = to.identity();
        let outcomes = self.outcomes();
        let found = outcomes.iter().any(|run| {
            run.notification == N::NAME
                && run.channel == channel
                && run.recipient.identity() == identity
                && run.outcome == Outcome::Skipped(reason)
        });
        assert!(
            found,
            "{}: expected {} to {to:?} on {channel} skipped ({}); outcomes: {outcomes:?}",
            Location::caller(),
            N::NAME,
            reason.as_str()
        );
    }

    /// `value` for `to` through every path its impl has, whatever its `via` says: `to_database`
    /// checked as `send_in` checks it, and `to_mail` rendered as the worker would, without
    /// sending. Both in the language they are sent in: `Recipient::locale(..)`, the current
    /// locale, or `app.locale`. A text that breaks fails here, before production. The address of a
    /// `Recipient::user` comes from `auth_users`.
    #[track_caller]
    pub fn render<N: Notification>(
        &self,
        value: N,
        to: Recipient,
    ) -> impl Future<Output = RenderedNotification> + '_ {
        let caller = Location::caller();
        async move {
            let Some(registration) = crate::notifications::registrations()
                .find(|registration| (registration.type_id)() == TypeId::of::<N>())
            else {
                panic!("{caller}: notification {} is not registered", N::NAME);
            };
            let speaks = match to.language() {
                Some(tag) => self.state.locale_for(tag),
                None => crate::i18n::current().unwrap_or_else(|| self.state.default_locale()),
            };
            let database = registration.database.then(|| {
                let message = speaks
                    .sync_scope(|| value.to_database(&to))
                    .checked(N::NAME)
                    .unwrap_or_else(|reason| {
                        panic!("{caller}: notification {}: {reason}", N::NAME)
                    });
                RenderedRow {
                    title: message.title,
                    body: message.body,
                    url: message.url,
                    data: message.data,
                    about: message.about,
                }
            });
            let mail = if registration.mail {
                Some(speaks.scope(self.render_mail(&value, &to, caller)).await)
            } else {
                None
            };
            RenderedNotification { database, mail }
        }
    }

    async fn render_mail<N: Notification>(
        &self,
        value: &N,
        to: &Recipient,
        caller: &Location<'_>,
    ) -> SentMail {
        let fail = |reason: &dyn std::fmt::Display| -> ! {
            panic!("{caller}: notification {}: {reason}", N::NAME)
        };
        let address = match (to.address(), to.user_id()) {
            (Some(address), _) => address.clone(),
            (None, Some(user)) => {
                let found = crate::auth::user_address(&self.state.db, user)
                    .await
                    .unwrap_or_else(|error| fail(&error))
                    .unwrap_or_else(|| fail(&format!("the user {user} has no row in auth_users")));
                found.address().unwrap_or_else(|error| fail(&error))
            }
            (None, None) => fail(&"a recipient without a user nor an address"),
        };
        let mail_to = MailTo {
            address: address.clone(),
            user: to.user_id(),
            locale: to.language().map(str::to_string),
        };
        let rendered = match value.to_mail(&mail_to).kind {
            MailKind::Message(mut message) => {
                check_action(&mut message).unwrap_or_else(|reason| fail(&reason));
                let mail = NotificationMail {
                    to: address,
                    notification: N::NAME.to_string(),
                    message,
                    locale: mail_to.locale.clone(),
                };
                crate::mail::preview::render_value(self.state.clone(), mail, None).await
            }
            MailKind::Mailable(mail) => {
                check_mailable(&*mail, &address, N::options().sensitive)
                    .unwrap_or_else(|reason| fail(&reason));
                mail.render(self.state.clone()).await
            }
        };
        SentMail::rendered(rendered.unwrap_or_else(|error| fail(&format!("{error:#}"))))
    }

    /// The bell's rows of `user`, the newest first.
    pub async fn stored(&self, user: Uuid) -> Vec<StoredNotification> {
        crate::notifications::database::all_of(&self.state.db, user)
            .await
            .expect("rwfw: read rwfw_notifications")
    }

    /// A row of `user` passes `check`. Panics otherwise, with the titles.
    pub async fn assert_stored(&self, user: Uuid, check: impl Fn(&StoredNotification) -> bool) {
        let rows = self.stored(user).await;
        if !rows.iter().any(check) {
            let titles: Vec<&str> = rows.iter().map(|row| row.title.as_str()).collect();
            panic!("no row of {user} passes the check; its rows: {titles:?}");
        }
    }
}
