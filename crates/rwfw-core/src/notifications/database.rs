//! The bell's rows: [`DatabaseMessage`], what `to_database` gives, and the SQL of
//! `rwfw_notifications`.

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DatabaseBackend, DbErr};
use uuid::Uuid;

use crate::sql;
use crate::sql::Sql;

/// The longest title, in characters: a longer one is cut with "…".
pub(crate) const MAX_TITLE: usize = 200;
/// The longest body, in characters.
pub(crate) const MAX_BODY: usize = 1000;
/// The largest `data`, as JSON.
pub(crate) const MAX_DATA: usize = 4096;
/// The longest `about`, in bytes.
pub(crate) const MAX_ABOUT: usize = 200;
/// Rows of one INSERT.
const BATCH: usize = 500;

/// A row of the bell, with its text ready in the recipient's language: a notification of six
/// months ago shows what it showed.
#[derive(Debug, Clone, PartialEq)]
pub struct DatabaseMessage {
    pub(crate) title: String,
    pub(crate) body: Option<String>,
    pub(crate) url: Option<String>,
    pub(crate) data: Option<serde_json::Value>,
    pub(crate) about: Option<String>,
}

impl DatabaseMessage {
    /// The title: cut at 200 characters with "…"; an empty one refuses the send.
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            body: None,
            url: None,
            data: None,
            about: None,
        }
    }

    /// A line under the title: cut at 1000 characters.
    pub fn body(mut self, body: impl Into<String>) -> Self {
        self.body = Some(body.into());
        self
    }

    /// Where opening the notification goes: a path of the app, `/shop/orders/7`. Anything else
    /// refuses the send.
    pub fn url(mut self, url: impl Into<String>) -> Self {
        self.url = Some(url.into());
        self
    }

    /// What the app's template of the bell reads, up to 4 KB as JSON. It is input the template
    /// does not trust: a link from it goes through the `local_path` filter.
    pub fn data(mut self, data: serde_json::Value) -> Self {
        self.data = Some(data);
        self
    }

    /// Whom the notification speaks of, `auth.user:<id>`: `forget_about` deletes the rows of
    /// others about that person. Up to 200 bytes.
    pub fn about(mut self, about: impl Into<String>) -> Self {
        self.about = Some(about.into());
        self
    }

    pub fn title_text(&self) -> &str {
        &self.title
    }

    /// The message as the row keeps it: the title and the body cut, the url and the sizes
    /// checked. The reason of a refusal.
    pub(crate) fn checked(self, name: &str) -> Result<Self, String> {
        if self.title.trim().is_empty() {
            return Err("the title of to_database is empty".into());
        }
        let url =
            match self.url {
                Some(url) => Some(crate::flash::local_path(&url).ok_or_else(|| {
                    "the url must be a path of the app, starting with /".to_string()
                })?),
                None => None,
            };
        if let Some(data) = &self.data {
            let size = data.to_string().len();
            if size > MAX_DATA {
                return Err(format!("its data is {size} bytes as JSON, over {MAX_DATA}"));
            }
        }
        if let Some(about) = &self.about
            && (about.is_empty() || about.len() > MAX_ABOUT)
        {
            return Err(format!("about must be 1 to {MAX_ABOUT} bytes"));
        }
        Ok(Self {
            title: cut(self.title, MAX_TITLE, name, "title"),
            body: self.body.map(|body| cut(body, MAX_BODY, name, "body")),
            url,
            data: self.data,
            about: self.about,
        })
    }
}

/// `text` with at most `max` characters, the last one "…" when it was longer.
pub(crate) fn cut(text: String, max: usize, name: &str, what: &str) -> String {
    match text.char_indices().nth(max) {
        None => text,
        Some(_) => {
            let end = text
                .char_indices()
                .nth(max - 1)
                .map_or(text.len(), |(at, _)| at);
            tracing::debug!(
                target: "rwfw::notifications",
                notification = name,
                "the {what} of a notification is longer than {max} characters: cut"
            );
            format!("{}…", &text[..end])
        }
    }
}

/// A row to write.
pub(crate) struct NewRow<'a> {
    pub(crate) id: Uuid,
    pub(crate) user: Uuid,
    pub(crate) message: &'a DatabaseMessage,
}

pub(crate) fn table(backend: DatabaseBackend) -> Sql {
    match backend {
        DatabaseBackend::Sqlite => sql!("rwfw_notifications"),
        _ => sql!("public.rwfw_notifications"),
    }
}

/// A UUID as the column takes it: `uuid` on Postgres, its text with hyphens on SQLite (a
/// `Uuid` bound as is would be a BLOB there, and match nothing).
pub(crate) fn uuid_sql(backend: DatabaseBackend, id: Uuid) -> Sql {
    let text = id.to_string();
    match backend {
        DatabaseBackend::Sqlite => sql!("{text}"),
        _ => sql!("{text}::uuid"),
    }
}

/// JSON as the column takes it: `jsonb` on Postgres, text on SQLite.
fn json_sql(backend: DatabaseBackend, value: Option<&serde_json::Value>) -> Sql {
    let text = value.map(|value| value.to_string());
    match backend {
        DatabaseBackend::Sqlite => sql!("{text}"),
        _ => sql!("{text}::jsonb"),
    }
}

/// Write the rows of one delivery, `BATCH` at a time.
pub(crate) async fn insert(
    db: &impl ConnectionTrait,
    rows: &[NewRow<'_>],
    delivery: Uuid,
    notification: &str,
    tenant: &str,
    now: DateTime<Utc>,
) -> Result<(), DbErr> {
    let backend = db.get_database_backend();
    for batch in rows.chunks(BATCH) {
        let values = batch.iter().map(|row| {
            let id = uuid_sql(backend, row.id);
            let delivery = uuid_sql(backend, delivery);
            let user = uuid_sql(backend, row.user);
            let message = row.message;
            let (title, body, url, about) = (
                message.title.as_str(),
                message.body.as_deref(),
                message.url.as_deref(),
                message.about.as_deref(),
            );
            let data = json_sql(backend, message.data.as_ref());
            let at = Sql::time(now);
            sql!(
                "({id}, {delivery}, {user}, {tenant}, {notification}, {title}, {body}, {url},
                  {data}, {about}, {at})"
            )
        });
        let values = Sql::join(values, ", ");
        let table = table(backend);
        sql!(
            "INSERT INTO {table} (id, delivery_id, user_id, tenant_id, notification, title, body,
                                  url, data, about, created_at)
             VALUES {values}"
        )
        .execute(db)
        .await?;
    }
    Ok(())
}

/// A row of the bell, as read.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct StoredNotification {
    pub id: Uuid,
    /// The `send_in` that wrote it: the same in its rows and jobs.
    pub delivery: Uuid,
    pub user: Uuid,
    /// The tenant of the sender's scope, `""` for none.
    pub tenant: String,
    /// The notification's name.
    pub notification: String,
    pub title: String,
    pub body: Option<String>,
    pub url: Option<String>,
    pub data: Option<serde_json::Value>,
    pub about: Option<String>,
    pub created_at: DateTime<Utc>,
    /// Read by opening it; "mark all as read" moves the user's mark instead.
    pub read_at: Option<DateTime<Utc>>,
    /// Read: opened, or not newer than the user's mark of "mark all as read".
    pub read: bool,
    /// Seen: read, or not newer than what the bell showed when it was opened.
    pub seen: bool,
}

impl StoredNotification {
    /// Where it stands in the user's list: the cursor after it, and the mark up to it.
    pub fn mark(&self) -> Mark {
        Mark {
            at: self.created_at,
            id: self.id,
        }
    }
}

/// Where a row stands in a user's list, its `(created_at, id)`: the cursor of a
/// [`Feed`](super::Feed), and how far `mark_seen` and `mark_all_read` go. As text,
/// `<RFC 3339>_<id>`, for a form's field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Mark {
    pub(crate) at: DateTime<Utc>,
    pub(crate) id: Uuid,
}

impl Mark {
    pub fn created_at(&self) -> DateTime<Utc> {
        self.at
    }

    pub fn id(&self) -> Uuid {
        self.id
    }
}

impl std::fmt::Display for Mark {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let at = self.at.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true);
        write!(f, "{at}_{}", self.id)
    }
}

/// Text that is not a [`Mark`].
#[derive(Debug, Clone, thiserror::Error)]
#[error("not a mark of the notifications: `{0}`")]
pub struct BadMark(String);

impl std::str::FromStr for Mark {
    type Err = BadMark;

    fn from_str(text: &str) -> Result<Self, BadMark> {
        let bad = || BadMark(text.chars().take(80).collect());
        let (at, id) = text.split_once('_').ok_or_else(bad)?;
        let at = DateTime::parse_from_rfc3339(at).map_err(|_| bad())?;
        let id = id.parse().map_err(|_| bad())?;
        Ok(Self {
            at: at.with_timezone(&Utc),
            id,
        })
    }
}

impl serde::Serialize for Mark {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for Mark {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// Which page of a user's list: [`Feed::first`], then [`after`](Feed::after) the `next` of the
/// page before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Feed {
    pub(crate) limit: u32,
    pub(crate) after: Option<Mark>,
    pub(crate) tenant: Option<String>,
}

impl Feed {
    /// The most rows of a page.
    pub const MAX: u32 = 100;

    /// The newest `limit` rows, 1 to 100.
    pub fn first(limit: u32) -> Self {
        Self {
            limit: limit.clamp(1, Self::MAX),
            after: None,
            tenant: None,
        }
    }

    /// The rows older than `cursor`: the `next` of the page before.
    pub fn after(mut self, cursor: Mark) -> Self {
        self.after = Some(cursor);
        self
    }

    /// Only the rows sent from `tenant`'s scope (`""` for none). Without it, the list has the
    /// rows of every tenant of the user.
    pub fn tenant(mut self, tenant: impl Into<String>) -> Self {
        self.tenant = Some(tenant.into());
        self
    }
}

/// A page of a user's list.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct FeedPage {
    /// The newest first.
    pub items: Vec<StoredNotification>,
    /// The cursor of the next page, when there is one.
    pub next: Option<Mark>,
}

/// A row opened by `mark_read`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Read {
    /// Where to go: its `url`, checked again as a path of the app; `None` without one, or with
    /// one that is not a path of the app (a row of an older version, or written by hand).
    pub url: Option<String>,
}

/// A user's marks: how far the bell was seen, and how far "mark all as read" went.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Marks {
    pub(crate) seen: Option<Mark>,
    pub(crate) read: Option<Mark>,
}

impl Marks {
    fn is_read(&self, mark: Mark, read_at: Option<DateTime<Utc>>) -> bool {
        read_at.is_some() || self.read.is_some_and(|read| mark <= read)
    }

    fn is_seen(&self, mark: Mark, read: bool) -> bool {
        read || self.seen.is_some_and(|seen| mark <= seen)
    }

    /// The mark past which a row is unseen.
    fn unseen_after(&self) -> Option<Mark> {
        self.seen.max(self.read)
    }
}

pub(crate) fn marks_table(backend: DatabaseBackend) -> Sql {
    match backend {
        DatabaseBackend::Sqlite => sql!("rwfw_notification_marks"),
        _ => sql!("public.rwfw_notification_marks"),
    }
}

fn mark_of(row: &sea_orm::QueryResult, at: &str, id: &str) -> Result<Option<Mark>, DbErr> {
    let Some(at) = crate::sql::get_time(row, at)? else {
        return Ok(None);
    };
    let text: Option<String> = row.try_get("", id)?;
    let Some(text) = text else {
        return Ok(None);
    };
    let id = text.parse().map_err(|error| {
        DbErr::Custom(format!("rwfw_notification_marks.{id} `{text}`: {error}"))
    })?;
    Ok(Some(Mark { at, id }))
}

/// The marks of `user`.
pub(crate) async fn marks(db: &impl ConnectionTrait, user: Uuid) -> Result<Marks, DbErr> {
    let backend = db.get_database_backend();
    let (table, user) = (marks_table(backend), uuid_sql(backend, user));
    let columns = match backend {
        DatabaseBackend::Sqlite => sql!("seen_at, seen_id, read_at, read_id"),
        _ => sql!("seen_at, seen_id::text AS seen_id, read_at, read_id::text AS read_id"),
    };
    let Some(row) = sql!("SELECT {columns} FROM {table} WHERE user_id = {user}")
        .optional(db)
        .await?
    else {
        return Ok(Marks::default());
    };
    Ok(Marks {
        seen: mark_of(&row, "seen_at", "seen_id")?,
        read: mark_of(&row, "read_at", "read_id")?,
    })
}

/// The columns of a [`StoredNotification`], the UUIDs as text.
pub(crate) fn columns(backend: DatabaseBackend) -> Sql {
    match backend {
        DatabaseBackend::Sqlite => sql!(
            "id, delivery_id, user_id, tenant_id, notification, title, body, url, data, about,
             created_at, read_at"
        ),
        _ => sql!(
            "id::text AS id, delivery_id::text AS delivery_id, user_id::text AS user_id,
             tenant_id, notification, title, body, url, data::text AS data, about, created_at,
             read_at"
        ),
    }
}

fn get_uuid(row: &sea_orm::QueryResult, column: &str) -> Result<Uuid, DbErr> {
    let text: String = row.try_get("", column)?;
    text.parse()
        .map_err(|error| DbErr::Custom(format!("rwfw_notifications.{column} `{text}`: {error}")))
}

pub(crate) fn stored(
    row: &sea_orm::QueryResult,
    marks: &Marks,
) -> Result<StoredNotification, DbErr> {
    let data: Option<String> = row.try_get("", "data")?;
    let data = data
        .map(|text| serde_json::from_str(&text))
        .transpose()
        .map_err(|error| DbErr::Custom(format!("rwfw_notifications.data: {error}")))?;
    let id = get_uuid(row, "id")?;
    let created_at = crate::sql::get_time(row, "created_at")?
        .ok_or_else(|| DbErr::Custom("rwfw_notifications.created_at is NULL".to_string()))?;
    let read_at = crate::sql::get_time(row, "read_at")?;
    let mark = Mark { at: created_at, id };
    let read = marks.is_read(mark, read_at);
    Ok(StoredNotification {
        id,
        delivery: get_uuid(row, "delivery_id")?,
        user: get_uuid(row, "user_id")?,
        tenant: row.try_get("", "tenant_id")?,
        notification: row.try_get("", "notification")?,
        title: row.try_get("", "title")?,
        body: row.try_get("", "body")?,
        url: row.try_get("", "url")?,
        data,
        about: row.try_get("", "about")?,
        created_at,
        read_at,
        read,
        seen: marks.is_seen(mark, read),
    })
}

/// Every row of `user`, the newest first: for `app.notifications().stored(..)`.
#[cfg(feature = "testing")]
pub(crate) async fn all_of(
    db: &impl ConnectionTrait,
    user: Uuid,
) -> Result<Vec<StoredNotification>, DbErr> {
    let marks = marks(db, user).await?;
    let backend = db.get_database_backend();
    let (table, columns, user) = (table(backend), columns(backend), uuid_sql(backend, user));
    // `n.` in the ORDER BY: the column, not the text the SELECT names `id` on Postgres.
    sql!(
        "SELECT {columns} FROM {table} n WHERE n.user_id = {user}
          ORDER BY n.created_at DESC, n.id DESC"
    )
    .all(db)
    .await?
    .iter()
    .map(|row| stored(row, &marks))
    .collect()
}

/// A page of `user`'s list, the newest first, by key: never `OFFSET`.
pub(crate) async fn list(
    db: &impl ConnectionTrait,
    user: Uuid,
    feed: &Feed,
) -> Result<FeedPage, DbErr> {
    let marks = marks(db, user).await?;
    let backend = db.get_database_backend();
    let (table, columns, user) = (table(backend), columns(backend), uuid_sql(backend, user));
    let tenant = match feed.tenant.as_deref() {
        Some(tenant) => sql!("AND n.tenant_id = {tenant}"),
        None => sql!(""),
    };
    let after = match feed.after {
        Some(mark) => before(backend, mark),
        None => sql!(""),
    };
    let limit = i64::from(feed.limit) + 1;
    let rows = sql!(
        "SELECT {columns} FROM {table} n WHERE n.user_id = {user} {tenant} {after}
          ORDER BY n.created_at DESC, n.id DESC LIMIT {limit}"
    )
    .all(db)
    .await?;
    let mut items = rows
        .iter()
        .map(|row| stored(row, &marks))
        .collect::<Result<Vec<_>, _>>()?;
    let next = if items.len() > feed.limit as usize {
        items.truncate(feed.limit as usize);
        items.last().map(StoredNotification::mark)
    } else {
        None
    };
    Ok(FeedPage { items, next })
}

/// `AND` the row is older than `mark`.
fn before(backend: DatabaseBackend, mark: Mark) -> Sql {
    let (at, id) = (Sql::time(mark.at), uuid_sql(backend, mark.id));
    sql!("AND (n.created_at, n.id) < ({at}, {id})")
}

/// `AND` the row is not newer than `mark`.
fn up_to(backend: DatabaseBackend, mark: Mark) -> Sql {
    let (at, id) = (Sql::time(mark.at), uuid_sql(backend, mark.id));
    sql!("AND (n.created_at, n.id) <= ({at}, {id})")
}

/// The most rows [`unseen`] counts: the bell shows "99+" from it.
pub(crate) const UNSEEN_MAX: i64 = 100;

/// How many rows of `user` are unseen, up to [`UNSEEN_MAX`], by the list's index.
pub(crate) async fn unseen(db: &impl ConnectionTrait, user: Uuid) -> Result<u32, DbErr> {
    let marks = marks(db, user).await?;
    let backend = db.get_database_backend();
    let (table, user) = (table(backend), uuid_sql(backend, user));
    let after = match marks.unseen_after() {
        Some(mark) => {
            let (at, id) = (Sql::time(mark.at), uuid_sql(backend, mark.id));
            sql!("AND (n.created_at, n.id) > ({at}, {id})")
        }
        None => sql!(""),
    };
    let limit = UNSEEN_MAX;
    let row = sql!(
        "SELECT COUNT(*) AS unseen FROM (
             SELECT 1 FROM {table} n
              WHERE n.user_id = {user} AND n.read_at IS NULL {after}
              ORDER BY n.created_at DESC, n.id DESC LIMIT {limit}) x"
    )
    .one(db)
    .await?;
    let count: i64 = row.try_get("", "unseen")?;
    Ok(count.clamp(0, UNSEEN_MAX) as u32)
}

/// The newest row of `user`, not newer than `upto` when given: how far a mark goes, so a mark
/// from a form never runs past what the user has.
async fn newest(
    db: &impl ConnectionTrait,
    user: Uuid,
    upto: Option<Mark>,
) -> Result<Option<Mark>, DbErr> {
    let backend = db.get_database_backend();
    let (table, user) = (table(backend), uuid_sql(backend, user));
    let id = match backend {
        DatabaseBackend::Sqlite => sql!("n.id"),
        _ => sql!("n.id::text"),
    };
    let upto = match upto {
        Some(mark) => up_to(backend, mark),
        None => sql!(""),
    };
    let Some(row) = sql!(
        "SELECT n.created_at, {id} AS id FROM {table} n WHERE n.user_id = {user} {upto}
          ORDER BY n.created_at DESC, n.id DESC LIMIT 1"
    )
    .optional(db)
    .await?
    else {
        return Ok(None);
    };
    let at = crate::sql::get_time(&row, "created_at")?
        .ok_or_else(|| DbErr::Custom("rwfw_notifications.created_at is NULL".to_string()))?;
    Ok(Some(Mark {
        at,
        id: get_uuid(&row, "id")?,
    }))
}

/// The seen mark moves to it, never back.
const SEEN_BEHIND: &str =
    "(m.seen_at IS NULL OR (m.seen_at, m.seen_id) < (excluded.seen_at, excluded.seen_id))";
/// The read mark moves to it, never back.
const READ_BEHIND: &str =
    "(m.read_at IS NULL OR (m.read_at, m.read_id) < (excluded.read_at, excluded.read_id))";

/// Move `user`'s seen mark, and with `read` the read mark too, up to the newest row not newer
/// than `upto`: one UPSERT, no row of the list changes. `false` when the user has no such row.
pub(crate) async fn mark(
    db: &impl ConnectionTrait,
    user: Uuid,
    upto: Option<Mark>,
    read: bool,
    now: DateTime<Utc>,
) -> Result<bool, DbErr> {
    let Some(mark) = newest(db, user, upto).await? else {
        return Ok(false);
    };
    let backend = db.get_database_backend();
    let (table, user) = (marks_table(backend), uuid_sql(backend, user));
    let (at, id, now) = (
        Sql::time(mark.at),
        uuid_sql(backend, mark.id),
        Sql::time(now),
    );
    if read {
        let (read_at, read_id) = (Sql::time(mark.at), uuid_sql(backend, mark.id));
        sql!(
            "INSERT INTO {table} AS m (user_id, seen_at, seen_id, read_at, read_id, updated_at)
             VALUES ({user}, {at}, {id}, {read_at}, {read_id}, {now})
             ON CONFLICT (user_id) DO UPDATE SET
                seen_at = CASE WHEN {SEEN_BEHIND:raw} THEN excluded.seen_at ELSE m.seen_at END,
                seen_id = CASE WHEN {SEEN_BEHIND:raw} THEN excluded.seen_id ELSE m.seen_id END,
                read_at = CASE WHEN {READ_BEHIND:raw} THEN excluded.read_at ELSE m.read_at END,
                read_id = CASE WHEN {READ_BEHIND:raw} THEN excluded.read_id ELSE m.read_id END,
                updated_at = excluded.updated_at"
        )
        .execute(db)
        .await?;
    } else {
        sql!(
            "INSERT INTO {table} AS m (user_id, seen_at, seen_id, updated_at)
             VALUES ({user}, {at}, {id}, {now})
             ON CONFLICT (user_id) DO UPDATE SET
                seen_at = CASE WHEN {SEEN_BEHIND:raw} THEN excluded.seen_at ELSE m.seen_at END,
                seen_id = CASE WHEN {SEEN_BEHIND:raw} THEN excluded.seen_id ELSE m.seen_id END,
                updated_at = excluded.updated_at"
        )
        .execute(db)
        .await?;
    }
    Ok(true)
}

/// Mark one row of `user` read: `None` when it is not theirs, its `url` otherwise, with
/// whether this call read it.
pub(crate) async fn mark_read(
    db: &impl ConnectionTrait,
    user: Uuid,
    id: Uuid,
    now: DateTime<Utc>,
) -> Result<Option<(Option<String>, bool)>, DbErr> {
    let backend = db.get_database_backend();
    let rows = table(backend);
    let (row_id, owner, at) = (
        uuid_sql(backend, id),
        uuid_sql(backend, user),
        Sql::time(now),
    );
    let updated = sql!(
        "UPDATE {rows} SET read_at = {at}
          WHERE id = {row_id} AND user_id = {owner} AND read_at IS NULL
          RETURNING url"
    )
    .optional(db)
    .await?;
    if let Some(row) = updated {
        return Ok(Some((row.try_get("", "url")?, true)));
    }
    let rows = table(backend);
    let (row_id, owner) = (uuid_sql(backend, id), uuid_sql(backend, user));
    let found = sql!("SELECT url FROM {rows} WHERE id = {row_id} AND user_id = {owner}")
        .optional(db)
        .await?;
    found
        .map(|row| Ok((row.try_get("", "url")?, false)))
        .transpose()
}

/// Delete `user`'s rows, marks and preferences: the rows deleted.
pub(crate) async fn forget_user(db: &impl ConnectionTrait, user: Uuid) -> Result<u64, DbErr> {
    let backend = db.get_database_backend();
    let (rows, marks, prefs) = (
        table(backend),
        marks_table(backend),
        super::prefs::table(backend),
    );
    let (a, b, c) = (
        uuid_sql(backend, user),
        uuid_sql(backend, user),
        uuid_sql(backend, user),
    );
    let deleted = sql!("DELETE FROM {rows} WHERE user_id = {a}")
        .execute(db)
        .await?;
    sql!("DELETE FROM {marks} WHERE user_id = {b}")
        .execute(db)
        .await?;
    sql!("DELETE FROM {prefs} WHERE user_id = {c}")
        .execute(db)
        .await?;
    Ok(deleted)
}

/// Delete `user`'s rows of `tenant`.
pub(crate) async fn forget_member(
    db: &impl ConnectionTrait,
    user: Uuid,
    tenant: &str,
) -> Result<u64, DbErr> {
    let backend = db.get_database_backend();
    let (table, user) = (table(backend), uuid_sql(backend, user));
    sql!("DELETE FROM {table} WHERE user_id = {user} AND tenant_id = {tenant}")
        .execute(db)
        .await
}

/// Delete the rows that speak of `about`, whoever they went to.
pub(crate) async fn forget_about(db: &impl ConnectionTrait, about: &str) -> Result<u64, DbErr> {
    let table = table(db.get_database_backend());
    sql!("DELETE FROM {table} WHERE about = {about}")
        .execute(db)
        .await
}

/// Delete the rows created before `before`, read or not, `batch` at a time.
pub(crate) async fn prune(
    db: &impl ConnectionTrait,
    before: DateTime<Utc>,
    batch: u32,
) -> Result<u64, DbErr> {
    let table = table(db.get_database_backend());
    let before = Sql::time(before);
    sql!(
        "DELETE FROM {table} WHERE id IN (
            SELECT id FROM {table} WHERE created_at < {before} LIMIT {batch})"
    )
    .execute(db)
    .await
}

/// Whether the three tables are there.
pub(crate) async fn tables_exist(db: &impl ConnectionTrait) -> bool {
    let schema = match db.get_database_backend() {
        DatabaseBackend::Sqlite => "",
        _ => "public.",
    };
    for table in [
        "rwfw_notifications",
        "rwfw_notification_marks",
        "rwfw_notification_prefs",
    ] {
        if sql!("SELECT 1 FROM {schema:raw}{table:raw} WHERE 1 = 0")
            .execute(db)
            .await
            .is_err()
        {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_text_is_cut_on_a_character() {
        assert_eq!(cut("abc".into(), 3, "t", "title"), "abc");
        assert_eq!(cut("abcd".into(), 3, "t", "title"), "ab…");
        assert_eq!(cut("ááááá".into(), 4, "t", "title"), "ááá…");
        assert_eq!(cut("ááááá".into(), 4, "t", "title").chars().count(), 4);
    }

    #[test]
    fn the_url_is_a_path_of_the_app() {
        let ok = DatabaseMessage::new("t")
            .url(" /shop/7 ")
            .checked("n")
            .unwrap();
        assert_eq!(ok.url.as_deref(), Some("/shop/7"));
        for bad in ["/\t/x", "//x", "/\\x", "https:x", "https://x", "x", "/á"] {
            assert!(
                DatabaseMessage::new("t").url(bad).checked("n").is_err(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn an_empty_title_and_large_data_refuse() {
        assert!(DatabaseMessage::new("  ").checked("n").is_err());
        let data = serde_json::json!({ "x": "a".repeat(MAX_DATA) });
        assert!(DatabaseMessage::new("t").data(data).checked("n").is_err());
        assert!(
            DatabaseMessage::new("t")
                .about("a".repeat(MAX_ABOUT + 1))
                .checked("n")
                .is_err()
        );
    }
}
