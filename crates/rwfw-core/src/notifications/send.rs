//! `state.notify`: the notifications of the app, and `send_in`.

use std::any::TypeId;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use sea_orm::{DatabaseConnection, TransactionTrait};
use uuid::Uuid;

use super::channel::Channels;
use super::database::{self, DatabaseMessage, NewRow};
use super::job::NotificationJob;
use super::recorder::{Recorder, Sending};
use super::{
    DATABASE, IntoRecipients, Notification, NotificationRegistration, NotificationsConfig, Notify,
    NotifyError, Recipient, prefs,
};
use crate::bus::{Bus, Message};
use crate::i18n::{I18n, Locale};
use crate::jobs::{Enqueue, JobConnection, Jobs, Prepared, QueueError};
use crate::scope::Scope;

/// The largest notification value, as JSON.
pub(crate) const MAX_VALUE: usize = 8192;
/// How often a refusal for the missing tables looks for them again.
const PROBE_EVERY: Duration = Duration::from_secs(5);

/// The notifications of the app (`state.notify`): send, and (`docs/NOTIFICATIONS.md`) read the
/// bell and the preferences.
#[derive(Clone)]
pub struct Notifications {
    pub(crate) inner: Arc<Inner>,
}

pub(crate) struct Inner {
    pub(crate) config: NotificationsConfig,
    /// The zone of the bell's hours: `notifications.timezone`, else `schedule.timezone`, else UTC.
    pub(crate) zone: Option<jiff::tz::TimeZone>,
    /// The notifications that are on, by name.
    pub(crate) registered: HashMap<&'static str, &'static NotificationRegistration>,
    /// The ones whose `when` is off.
    pub(crate) off: HashSet<&'static str>,
    pub(crate) channels: Channels,
    pub(crate) jobs: Jobs,
    pub(crate) bus: Bus,
    pub(crate) db: DatabaseConnection,
    /// The tables are missing: `send_in` refuses, and looks for them again.
    pub(crate) missing: AtomicBool,
    probed_at: Mutex<Option<Instant>>,
    pub(crate) recorder: Recorder,
    /// The app's locales: set at the boot, after the catalogs load.
    i18n: OnceLock<Arc<I18n>>,
}

impl std::fmt::Debug for Notifications {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Notifications")
            .field("registered", &self.inner.registered.len())
            .finish_non_exhaustive()
    }
}

/// What `send_in` did.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Sent {
    /// The delivery: the same in its rows and jobs.
    pub id: Uuid,
    /// The notification is off in this app (its `when`): nothing was done.
    pub off: bool,
    /// Rows written in the bell.
    pub stored: usize,
    /// Jobs enqueued for the channels outside the database.
    pub queued: usize,
    /// What the recipients' preferences took out.
    pub opted_out: Vec<OptedOut>,
}

/// A recipient and a channel the opt-out took out.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct OptedOut {
    pub recipient: Recipient,
    pub channel: &'static str,
}

/// One recipient's part of a send, decided before any SQL.
struct Planned {
    recipient: Recipient,
    database: Option<DatabaseMessage>,
    /// The channels outside the database, each with its job prepared.
    outside: Vec<(&'static str, Prepared)>,
}

impl Notifications {
    pub(crate) fn new(
        config: NotificationsConfig,
        app: &crate::config::AppConfig,
        channels: Channels,
        jobs: Jobs,
        bus: Bus,
        db: DatabaseConnection,
        recording: bool,
    ) -> Self {
        let mut registered = HashMap::new();
        let mut off = HashSet::new();
        for registration in super::registrations() {
            if registration.is_on(app) {
                registered.insert(registration.name, registration);
            } else {
                off.insert(registration.name);
            }
        }
        let schedule = app.schedule().ok().and_then(|schedule| schedule.timezone);
        let zone = config
            .timezone
            .clone()
            .or(schedule)
            .and_then(|name| crate::schedule::when::zone(&name))
            .map(|(zone, _)| zone);
        Self {
            inner: Arc::new(Inner {
                config,
                zone,
                registered,
                off,
                channels,
                jobs,
                bus,
                db,
                missing: AtomicBool::new(false),
                probed_at: Mutex::new(None),
                recorder: Recorder::new(recording),
                i18n: OnceLock::new(),
            }),
        }
    }

    pub(crate) fn set_i18n(&self, i18n: Arc<I18n>) {
        let _ = self.inner.i18n.set(i18n);
    }

    /// The language a notification speaks to `to`: the recipient's, else the sender's (its
    /// request, or its `Locale::scope`), else `app.locale`.
    fn speaks(&self, to: &Recipient) -> Option<Locale> {
        let i18n = self.inner.i18n.get()?;
        Some(match to.language() {
            Some(tag) => i18n.locale_for(crate::i18n::locale_tag(tag).as_deref()),
            None => crate::i18n::current().unwrap_or_else(|| i18n.default.clone()),
        })
    }

    /// The `notifications:` section the app runs with.
    pub fn config(&self) -> &NotificationsConfig {
        &self.inner.config
    }

    /// Whether the app has a notification that is on.
    pub(crate) fn is_used(&self) -> bool {
        !self.inner.registered.is_empty()
    }

    /// Whether the tables were missing when last looked for.
    pub(crate) fn is_missing(&self) -> bool {
        self.inner.missing.load(Ordering::Relaxed)
    }

    /// Whether some notification that is on has a row in the bell.
    pub(crate) fn has_database(&self) -> bool {
        self.inner.registered.values().any(|r| r.database)
    }

    /// Send `notification` to `to` in `conn`'s transaction: the bell's rows and the jobs of the
    /// other channels go in with the sender's writes, and the user's open tabs hear of it at
    /// the commit. Every check runs before the first statement; the writes go in one block (a
    /// savepoint on Postgres), so a refusal leaves the caller's transaction whole.
    ///
    /// On SQLite through a `ScopedDb` there is no request transaction: the block is atomic in
    /// itself, not with what the handler wrote. Call it last.
    pub async fn send_in<C: JobConnection, N: Notification>(
        &self,
        conn: &C,
        to: impl IntoRecipients,
        notification: impl Into<Notify<N>>,
    ) -> Result<Sent, NotifyError> {
        let inner = &self.inner;
        let notify = notification.into();
        let now = inner.jobs.clock().now();
        let id = super::new_id(now);
        let mut sent = Sent {
            id,
            off: false,
            stored: 0,
            queued: 0,
            opted_out: Vec::new(),
        };
        if inner.off.contains(N::NAME) {
            sent.off = true;
            return Ok(sent);
        }
        let registered = inner
            .registered
            .get(N::NAME)
            .is_some_and(|registration| (registration.type_id)() == TypeId::of::<N>());
        if !registered {
            return Err(NotifyError::NotRegistered(N::NAME));
        }

        // 1. Everything that refuses, before any SQL: on Postgres an error of SQL aborts the
        // sender's transaction.
        let recipients = unique(to.into_recipients());
        let max = inner.config.max_recipients;
        if recipients.len() > max {
            return Err(NotifyError::TooManyRecipients {
                name: N::NAME,
                count: recipients.len(),
                max,
            });
        }
        if recipients.is_empty() {
            return Ok(sent);
        }
        let value =
            serde_json::to_value(&notify.notification).map_err(|source| NotifyError::Encode {
                name: N::NAME,
                source,
            })?;
        let size = value.to_string().len();
        if size > MAX_VALUE {
            return Err(NotifyError::TooLarge {
                name: N::NAME,
                size,
            });
        }
        let options = N::options();
        let scope = scope_of(options.unscoped.is_some(), notify.scope.as_ref(), conn)?;
        let tenant = scope
            .and_then(Scope::tenant_id)
            .unwrap_or_default()
            .to_string();
        let mut planned = Vec::with_capacity(recipients.len());
        let mut channels: Vec<&'static str> = Vec::new();
        for recipient in recipients {
            let via = notify.notification.via(&recipient);
            for route in &via.channels {
                if !inner.channels.has(route.name) {
                    return Err(NotifyError::UnknownChannel {
                        name: N::NAME,
                        channel: route.name,
                    });
                }
            }
            let database = match (via.database, recipient.user_id()) {
                (true, Some(_)) => {
                    let write = || notify.notification.to_database(&recipient);
                    let message = match self.speaks(&recipient) {
                        Some(locale) => locale.sync_scope(write),
                        None => write(),
                    };
                    Some(message.checked(N::NAME).map_err(|reason| {
                        NotifyError::InvalidMessage {
                            name: N::NAME,
                            reason,
                        }
                    })?)
                }
                _ => None,
            };
            if database.is_some() && !channels.contains(&DATABASE) {
                channels.push(DATABASE);
            }
            let mut outside = Vec::new();
            for channel in via.outside() {
                let mut enqueue = Enqueue::new(NotificationJob::<N>::new(
                    value.clone(),
                    recipient.clone(),
                    channel,
                    id,
                ));
                if let Some(scope) = &notify.scope {
                    enqueue = enqueue.scope(scope.clone());
                }
                let prepared = inner.jobs.prepare(conn.__scope(), enqueue)?;
                if !channels.contains(&channel) {
                    channels.push(channel);
                }
                outside.push((channel, prepared));
            }
            planned.push(Planned {
                recipient,
                database,
                outside,
            });
        }
        if planned
            .iter()
            .all(|plan| plan.database.is_none() && plan.outside.is_empty())
        {
            self.record(notify.notification, &planned, Vec::new(), Vec::new());
            return Ok(sent);
        }
        if self.missing_now() {
            return Err(NotifyError::NotMigrated);
        }

        // 2. One block on the caller's connection: the opt-out, the rows, the jobs.
        let users: Vec<Uuid> = planned
            .iter()
            .filter_map(|plan| plan.recipient.user_id())
            .collect();
        let tx = conn.__connection().begin().await?;
        let written = async {
            if inner.recorder.is_on() {
                strangers_fail_the_test(&tx, &users, N::NAME).await?;
            }
            let prefs = if N::MANDATORY {
                prefs::Prefs::default()
            } else {
                prefs::read(&tx, &users, N::NAME, options.renamed_from, &channels).await?
            };
            let mut rows = Vec::new();
            let mut jobs: Vec<&Prepared> = Vec::new();
            let mut job_of = Vec::new();
            let mut opted_out = Vec::new();
            for (index, plan) in planned.iter().enumerate() {
                let user = plan.recipient.user_id();
                let on = |channel: &str| user.is_none_or(|user| prefs.enabled(user, channel));
                if let (Some(message), Some(user)) = (&plan.database, user) {
                    if on(DATABASE) {
                        rows.push(NewRow {
                            id: super::new_id(now),
                            user,
                            message,
                        });
                    } else {
                        opted_out.push(OptedOut {
                            recipient: plan.recipient.clone(),
                            channel: DATABASE,
                        });
                    }
                }
                for (channel, prepared) in &plan.outside {
                    if on(channel) {
                        jobs.push(prepared);
                        job_of.push((index, *channel));
                    } else {
                        opted_out.push(OptedOut {
                            recipient: plan.recipient.clone(),
                            channel,
                        });
                    }
                }
            }
            database::insert(&tx, &rows, id, N::NAME, &tenant, now).await?;
            let job_ids = inner.jobs.enqueue_prepared_many(&tx, &jobs).await?;
            let stored: Vec<(Uuid, Uuid)> = rows.iter().map(|row| (row.id, row.user)).collect();
            let queued: Vec<(i64, usize, &'static str)> = job_ids
                .into_iter()
                .zip(job_of)
                .map(|(job, (index, channel))| (job, index, channel))
                .collect();
            Ok::<_, NotifyError>((stored, queued, opted_out))
        }
        .await;
        let (stored, queued, opted_out) = match written {
            Ok(written) => {
                tx.commit().await?;
                written
            }
            Err(error) => {
                let _ = tx.rollback().await;
                self.note(&error);
                return Err(error);
            }
        };

        // 3. The user's open tabs: at the commit on Postgres, with the dispatch in an EventDb,
        // now on the memory bus. Not while the queue's breaker is open: the bell's safety net
        // catches up.
        let mut users: Vec<Uuid> = stored.iter().map(|(_, user)| *user).collect();
        users.sort();
        users.dedup();
        if !users.is_empty() && !inner.jobs.notify_quiet() {
            let messages: Vec<Message> = users
                .iter()
                .map(|user| Message::new(super::user_channel(*user), id))
                .collect();
            match conn.__event_db() {
                Some(event_db) => event_db.push(messages, Vec::new()),
                None => {
                    inner
                        .bus
                        .publish_many_in(conn.__connection(), messages)
                        .await?
                }
            }
        }
        sent.stored = stored.len();
        sent.queued = queued.len();
        sent.opted_out = opted_out;
        tracing::debug!(
            target: "rwfw::notifications",
            notification = N::NAME,
            delivery = %id,
            stored = sent.stored,
            queued = sent.queued,
            "notification sent"
        );
        self.record(notify.notification, &planned, stored, queued);
        Ok(sent)
    }

    /// Send on the app's pool, as a block of its own, with the empty scope unless the
    /// notification has `.scope(..)`. Inside a request that writes, use
    /// [`send_in`](Self::send_in): this one may tell the user before the request commits.
    pub async fn send<N: Notification>(
        &self,
        to: impl IntoRecipients,
        notification: impl Into<Notify<N>>,
    ) -> Result<Sent, NotifyError> {
        let db = self.inner.db.clone();
        self.send_in(&db, to, notification).await
    }

    fn record<N: Notification>(
        &self,
        notification: N,
        planned: &[Planned],
        stored: Vec<(Uuid, Uuid)>,
        queued: Vec<(i64, usize, &'static str)>,
    ) {
        if !self.inner.recorder.is_on() {
            return;
        }
        self.inner.recorder.record(Sending {
            type_id: TypeId::of::<N>(),
            name: N::NAME,
            notification: Box::new(notification),
            recipients: planned.iter().map(|plan| plan.recipient.clone()).collect(),
            stored,
            queued,
        });
    }

    /// Look for the tables: at the boot, and again from a refusal.
    pub(crate) async fn probe(&self) {
        let found = database::tables_exist(&self.inner.db).await;
        self.inner.missing.store(!found, Ordering::Relaxed);
    }

    /// Whether the tables are known to be missing. While they are, a refusal looks for them
    /// again in the background, every 5 s at most, out of the caller's transaction: a `migrate`
    /// after the boot takes effect without a restart.
    fn missing_now(&self) -> bool {
        let inner = &self.inner;
        if !inner.missing.load(Ordering::Relaxed) {
            return false;
        }
        let now = Instant::now();
        let due = {
            let mut probed_at = inner
                .probed_at
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let due = probed_at.is_none_or(|at| now.duration_since(at) >= PROBE_EVERY);
            if due {
                *probed_at = Some(now);
            }
            due
        };
        if due {
            let notifications = self.clone();
            tokio::spawn(async move { notifications.probe().await });
        }
        true
    }

    /// A statement that found no table marks them missing.
    fn note(&self, error: &NotifyError) {
        let text = match error {
            NotifyError::Database(error) => error.to_string(),
            NotifyError::Queue(QueueError::Database(error)) => error.to_string(),
            _ => return,
        };
        let missing = text.contains("rwfw_notification")
            && (text.contains("does not exist") || text.contains("no such table"));
        if missing {
            self.inner.missing.store(true, Ordering::Relaxed);
        }
    }
}

/// The recipients without repeats, in the order given: a user once, an address once in lower
/// case.
fn unique(recipients: Vec<Recipient>) -> Vec<Recipient> {
    let mut seen = HashSet::new();
    recipients
        .into_iter()
        .filter(|recipient| seen.insert(recipient.identity()))
        .collect()
}

/// The scope of the rows: none for an `unscoped` notification, else the one given, else the
/// connection's. A connection or a scope that says it is unscoped refuses, as the queue does.
fn scope_of<'a, C: JobConnection>(
    unscoped: bool,
    given: Option<&'a Scope>,
    conn: &'a C,
) -> Result<Option<&'a Scope>, NotifyError> {
    if unscoped {
        return Ok(None);
    }
    let scope = given.or(conn.__scope());
    if let Some(reason) = scope.and_then(Scope::unscoped_reason) {
        return Err(NotifyError::Queue(QueueError::Unscoped(reason)));
    }
    Ok(scope)
}

/// Under the harness, a `Recipient::user` without a row in `auth_users` (when the table is
/// there) fails the test: a `vault_id` passed for a `user_id` does not go by in silence. Read
/// on the caller's connection, from the catalog first: nothing here aborts its transaction.
async fn strangers_fail_the_test(
    conn: &impl sea_orm::ConnectionTrait,
    users: &[Uuid],
    name: &str,
) -> Result<(), NotifyError> {
    if users.is_empty() {
        return Ok(());
    }
    let Some(found) = crate::auth::existing_users(conn, users).await? else {
        return Ok(());
    };
    if let Some(stranger) = users.iter().find(|user| !found.contains(user)) {
        panic!(
            "notification {name}: Recipient::user({stranger}) has no row in auth_users; a \
             Recipient::user takes the id of the user"
        );
    }
    Ok(())
}
