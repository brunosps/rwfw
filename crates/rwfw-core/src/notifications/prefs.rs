//! The opt-out: `rwfw_notification_prefs`. No row is on; the row of the name wins over the
//! row of the name it was renamed from, which wins over `*`.

use std::collections::HashMap;

use sea_orm::{ConnectionTrait, DatabaseBackend, DbErr};
use uuid::Uuid;

use super::database::uuid_sql;
use crate::sql;
use crate::sql::Sql;

/// Every notification of a channel.
pub(crate) const ALL: &str = "*";

pub(crate) fn table(backend: DatabaseBackend) -> Sql {
    match backend {
        DatabaseBackend::Sqlite => sql!("rwfw_notification_prefs"),
        _ => sql!("public.rwfw_notification_prefs"),
    }
}

/// The preferences of some users for one notification, by user and channel.
#[derive(Debug, Default)]
pub(crate) struct Prefs {
    /// (user, channel) → (rank, enabled): the lower rank wins.
    map: HashMap<(Uuid, String), (u8, bool)>,
}

impl Prefs {
    /// Whether `user` gets `channel`.
    pub(crate) fn enabled(&self, user: Uuid, channel: &str) -> bool {
        self.map
            .get(&(user, channel.to_string()))
            .is_none_or(|(_, enabled)| *enabled)
    }
}

/// The rows of `users` for `name` (and `renamed_from`, and `*`) in `channels`, in one query.
pub(crate) async fn read(
    db: &impl ConnectionTrait,
    users: &[Uuid],
    name: &str,
    renamed_from: Option<&str>,
    channels: &[&str],
) -> Result<Prefs, DbErr> {
    let mut prefs = Prefs::default();
    if users.is_empty() || channels.is_empty() {
        return Ok(prefs);
    }
    let backend = db.get_database_backend();
    let table = table(backend);
    let ids = Sql::join(users.iter().map(|user| uuid_sql(backend, *user)), ", ");
    let renamed = renamed_from.unwrap_or(name);
    let channel_list = Sql::join(
        channels.iter().map(|channel| {
            let channel = channel.to_string();
            sql!("{channel}")
        }),
        ", ",
    );
    let user_text = match backend {
        DatabaseBackend::Sqlite => sql!("user_id"),
        _ => sql!("user_id::text"),
    };
    let all = ALL;
    let rows = sql!(
        "SELECT {user_text} AS user_id, notification, channel, enabled
           FROM {table}
          WHERE user_id IN ({ids})
            AND notification IN ({name}, {renamed}, {all})
            AND channel IN ({channel_list})"
    )
    .all(db)
    .await?;
    for row in rows {
        let user: String = row.try_get("", "user_id")?;
        let user: Uuid = user.parse().map_err(|error| {
            DbErr::Custom(format!("rwfw_notification_prefs.user_id `{user}`: {error}"))
        })?;
        let notification: String = row.try_get("", "notification")?;
        let channel: String = row.try_get("", "channel")?;
        let enabled = crate::sql::get_bool(&row, "enabled")?;
        let rank = if notification == name {
            0
        } else if notification == ALL {
            2
        } else {
            1
        };
        let entry = prefs.map.entry((user, channel)).or_insert((u8::MAX, true));
        if rank < entry.0 {
            *entry = (rank, enabled);
        }
    }
    Ok(prefs)
}

/// Where the value of a [`Preference`] comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Origin {
    /// No row: on.
    Default,
    /// The row of the notification's name, or of the name it was renamed from.
    Name,
    /// The row of `*`: every notification of the channel.
    All,
}

/// One switch of a user's preferences: a notification in a channel.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Preference {
    pub notification: &'static str,
    pub channel: &'static str,
    pub enabled: bool,
    pub origin: Origin,
    /// A `mandatory` notification: always on, the switch does nothing.
    pub locked: bool,
}

/// A notification of the app that is on, as the screen of preferences lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CatalogEntry {
    pub name: &'static str,
    pub mandatory: bool,
    /// `database` and `mail` when it has `to_database` and `to_mail`, then the app's channels,
    /// which any notification may go to.
    pub channels: Vec<&'static str>,
}

/// The rows of `user`: (notification, channel) → enabled.
pub(crate) async fn of_user(
    db: &impl ConnectionTrait,
    user: Uuid,
) -> Result<HashMap<(String, String), bool>, DbErr> {
    let backend = db.get_database_backend();
    let (table, user) = (table(backend), uuid_sql(backend, user));
    let rows = sql!("SELECT notification, channel, enabled FROM {table} WHERE user_id = {user}")
        .all(db)
        .await?;
    let mut map = HashMap::new();
    for row in rows {
        let notification: String = row.try_get("", "notification")?;
        let channel: String = row.try_get("", "channel")?;
        map.insert(
            (notification, channel),
            crate::sql::get_bool(&row, "enabled")?,
        );
    }
    Ok(map)
}

/// Write the row of `user`, `notification` (or `*`) and `channel`.
pub(crate) async fn set(
    db: &impl ConnectionTrait,
    user: Uuid,
    notification: &str,
    channel: &str,
    enabled: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), DbErr> {
    let backend = db.get_database_backend();
    let (table, user, now) = (table(backend), uuid_sql(backend, user), Sql::time(now));
    sql!(
        "INSERT INTO {table} (user_id, notification, channel, enabled, updated_at)
         VALUES ({user}, {notification}, {channel}, {enabled}, {now})
         ON CONFLICT (user_id, notification, channel) DO UPDATE SET
            enabled = excluded.enabled, updated_at = excluded.updated_at"
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Delete the row: the switch goes back to what `*`, or the default, says.
pub(crate) async fn clear(
    db: &impl ConnectionTrait,
    user: Uuid,
    notification: &str,
    channel: &str,
) -> Result<(), DbErr> {
    let backend = db.get_database_backend();
    let (table, user) = (table(backend), uuid_sql(backend, user));
    sql!(
        "DELETE FROM {table}
          WHERE user_id = {user} AND notification = {notification} AND channel = {channel}"
    )
    .execute(db)
    .await?;
    Ok(())
}

/// How many rows each notification name has: the boot looks for the names no type has.
pub(crate) async fn by_name(db: &impl ConnectionTrait) -> Result<Vec<(String, i64)>, DbErr> {
    let table = table(db.get_database_backend());
    let rows = sql!(
        "SELECT notification, COUNT(*) AS n FROM {table}
          GROUP BY notification ORDER BY notification LIMIT 1000"
    )
    .all(db)
    .await?;
    rows.iter()
        .map(|row| Ok((row.try_get("", "notification")?, row.try_get("", "n")?)))
        .collect()
}
