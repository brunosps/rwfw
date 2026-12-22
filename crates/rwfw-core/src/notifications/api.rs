//! What an app reads and changes besides the send: the preferences and the catalog, the list,
//! the marks and the forgetting. Every call filters by the user it is given: take it from the
//! session (`CurrentUser`), never from the URL or a form.

use sea_orm::ConnectionTrait;
use uuid::Uuid;

use super::database::{self, Feed, FeedPage, Mark, Read};
use super::prefs::{self, CatalogEntry, Origin, Preference};
use super::{DATABASE, MAIL, Notifications, NotifyError};
use crate::bus::Message;

impl Notifications {
    /// The notifications that are on, by name, with `mandatory` and their channels.
    pub fn catalog(&self) -> Vec<CatalogEntry> {
        let mut app_channels: Vec<&'static str> = self.inner.channels.names().collect();
        app_channels.sort_unstable();
        let mut catalog: Vec<CatalogEntry> = self
            .inner
            .registered
            .values()
            .map(|registration| {
                let mut channels = Vec::new();
                if registration.database {
                    channels.push(DATABASE);
                }
                if registration.mail {
                    channels.push(MAIL);
                }
                channels.extend(app_channels.iter().copied());
                CatalogEntry {
                    name: registration.name,
                    mandatory: registration.mandatory,
                    channels,
                }
            })
            .collect();
        catalog.sort_unstable_by_key(|entry| entry.name);
        catalog
    }

    /// What `user` gets, for each notification of the [`catalog`](Self::catalog) and each of
    /// its channels: the screen of preferences builds its switches from it, with its labels.
    pub async fn preferences(
        &self,
        db: &impl ConnectionTrait,
        user: Uuid,
    ) -> Result<Vec<Preference>, NotifyError> {
        let rows = prefs::of_user(db, user).await?;
        let row = |notification: &str, channel: &str| {
            rows.get(&(notification.to_string(), channel.to_string()))
                .copied()
        };
        let mut preferences = Vec::new();
        for entry in self.catalog() {
            let renamed_from = self
                .inner
                .registered
                .get(entry.name)
                .and_then(|registration| registration.renamed_from());
            for channel in entry.channels {
                let (enabled, origin) = if entry.mandatory {
                    (true, Origin::Default)
                } else if let Some(enabled) = row(entry.name, channel) {
                    (enabled, Origin::Name)
                } else if let Some(enabled) = renamed_from.and_then(|old| row(old, channel)) {
                    (enabled, Origin::Name)
                } else if let Some(enabled) = row(prefs::ALL, channel) {
                    (enabled, Origin::All)
                } else {
                    (true, Origin::Default)
                };
                preferences.push(Preference {
                    notification: entry.name,
                    channel,
                    enabled,
                    origin,
                    locked: entry.mandatory,
                });
            }
        }
        Ok(preferences)
    }

    /// Turn `notification` (or `*`, every notification) on or off in `channel` for `user`.
    /// Refuses a name outside the catalog, a `mandatory` notification and an unknown channel.
    pub async fn set_preference(
        &self,
        db: &impl ConnectionTrait,
        user: Uuid,
        notification: &str,
        channel: &str,
        enabled: bool,
    ) -> Result<(), NotifyError> {
        self.check_preference(notification, channel)?;
        let now = self.inner.jobs.clock().now();
        prefs::set(db, user, notification, channel, enabled, now).await?;
        Ok(())
    }

    /// Take `user`'s row of `notification` (or `*`) in `channel` out: the switch goes back to
    /// what `*`, or the default, says.
    pub async fn clear_preference(
        &self,
        db: &impl ConnectionTrait,
        user: Uuid,
        notification: &str,
        channel: &str,
    ) -> Result<(), NotifyError> {
        prefs::clear(db, user, notification, channel).await?;
        Ok(())
    }

    fn check_preference(&self, notification: &str, channel: &str) -> Result<(), NotifyError> {
        if notification != prefs::ALL {
            let Some(registration) = self.inner.registered.get(notification) else {
                return Err(NotifyError::UnknownNotification(notification.to_string()));
            };
            if registration.mandatory {
                return Err(NotifyError::Mandatory(notification.to_string()));
            }
        }
        if channel != DATABASE && channel != MAIL && !self.inner.channels.has(channel) {
            return Err(NotifyError::UnknownPreferenceChannel(channel.to_string()));
        }
        Ok(())
    }

    /// How many of `user`'s rows are unseen, up to 100: the bell shows "99+" from 100.
    pub async fn unseen(&self, db: &impl ConnectionTrait, user: Uuid) -> Result<u32, NotifyError> {
        Ok(database::unseen(db, user).await?)
    }

    /// A page of `user`'s rows, the newest first, each with `read` and `seen`.
    pub async fn list(
        &self,
        db: &impl ConnectionTrait,
        user: Uuid,
        feed: Feed,
    ) -> Result<FeedPage, NotifyError> {
        Ok(database::list(db, user, &feed).await?)
    }

    /// The bell was opened: what it showed, up to `upto` (`None`: up to the newest row), is
    /// seen. A row that came after stays unseen. The mark never moves back. The user's tabs
    /// hear of it.
    pub async fn mark_seen(
        &self,
        db: &impl ConnectionTrait,
        user: Uuid,
        upto: Option<Mark>,
    ) -> Result<(), NotifyError> {
        let now = self.inner.jobs.clock().now();
        if database::mark(db, user, upto, false, now).await? {
            self.tell(db, user).await?;
        }
        Ok(())
    }

    /// Open one row of `user`: `None` when it is not theirs (a 404), its `url` otherwise, also
    /// when it was read already. The user's tabs hear of it.
    pub async fn mark_read(
        &self,
        db: &impl ConnectionTrait,
        user: Uuid,
        id: Uuid,
    ) -> Result<Option<Read>, NotifyError> {
        let now = self.inner.jobs.clock().now();
        let Some((url, changed)) = database::mark_read(db, user, id, now).await? else {
            return Ok(None);
        };
        if changed {
            self.tell(db, user).await?;
        }
        let url = url.and_then(|url| {
            let path = crate::flash::local_path(&url);
            if path.is_none() {
                tracing::warn!(
                    target: "rwfw::notifications",
                    notification = %id,
                    "the url of a notification is not a path of the app: left out"
                );
            }
            path
        });
        Ok(Some(Read { url }))
    }

    /// "Mark all as read": every row up to `upto` (`None`: up to the newest) is read and seen.
    /// One UPSERT of the user's marks; no row changes. The user's tabs hear of it.
    pub async fn mark_all_read(
        &self,
        db: &impl ConnectionTrait,
        user: Uuid,
        upto: Option<Mark>,
    ) -> Result<(), NotifyError> {
        let now = self.inner.jobs.clock().now();
        if database::mark(db, user, upto, true, now).await? {
            self.tell(db, user).await?;
        }
        Ok(())
    }

    /// Delete `user`'s rows, marks and preferences, when the app deletes the user: the tables
    /// have no foreign key to `auth_users`. The rows deleted.
    pub async fn forget_user(
        &self,
        db: &impl ConnectionTrait,
        user: Uuid,
    ) -> Result<u64, NotifyError> {
        Ok(database::forget_user(db, user).await?)
    }

    /// Delete `user`'s rows sent from `tenant`, when the app takes them out of it: the bell
    /// shows the rows of every tenant of the user. The rows deleted.
    pub async fn forget_member(
        &self,
        db: &impl ConnectionTrait,
        user: Uuid,
        tenant: &str,
    ) -> Result<u64, NotifyError> {
        Ok(database::forget_member(db, user, tenant).await?)
    }

    /// Delete the rows of other users that speak of `about` (`DatabaseMessage::about`): their
    /// text copies that person's data. The rows deleted.
    pub async fn forget_about(
        &self,
        db: &impl ConnectionTrait,
        about: &str,
    ) -> Result<u64, NotifyError> {
        Ok(database::forget_about(db, about).await?)
    }

    /// The user's tabs reload their bell: in `db`'s transaction on Postgres, now on the memory
    /// bus. Not while the queue's breaker is open: the bell's safety net catches up.
    async fn tell(&self, db: &impl ConnectionTrait, user: Uuid) -> Result<(), NotifyError> {
        if self.inner.jobs.notify_quiet() {
            return Ok(());
        }
        let id = super::new_id(self.inner.jobs.clock().now());
        self.inner
            .bus
            .publish_in(db, Message::new(super::user_channel(user), id))
            .await?;
        Ok(())
    }
}
