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

pub(crate) fn stored(row: &sea_orm::QueryResult) -> Result<StoredNotification, DbErr> {
    let data: Option<String> = row.try_get("", "data")?;
    let data = data
        .map(|text| serde_json::from_str(&text))
        .transpose()
        .map_err(|error| DbErr::Custom(format!("rwfw_notifications.data: {error}")))?;
    Ok(StoredNotification {
        id: get_uuid(row, "id")?,
        delivery: get_uuid(row, "delivery_id")?,
        user: get_uuid(row, "user_id")?,
        tenant: row.try_get("", "tenant_id")?,
        notification: row.try_get("", "notification")?,
        title: row.try_get("", "title")?,
        body: row.try_get("", "body")?,
        url: row.try_get("", "url")?,
        data,
        about: row.try_get("", "about")?,
        created_at: crate::sql::get_time(row, "created_at")?
            .ok_or_else(|| DbErr::Custom("rwfw_notifications.created_at is NULL".to_string()))?,
        read_at: crate::sql::get_time(row, "read_at")?,
    })
}

/// Every row of `user`, the newest first.
pub(crate) async fn all_of(
    db: &impl ConnectionTrait,
    user: Uuid,
) -> Result<Vec<StoredNotification>, DbErr> {
    let backend = db.get_database_backend();
    let (table, columns, user) = (table(backend), columns(backend), uuid_sql(backend, user));
    sql!(
        "SELECT {columns} FROM {table} WHERE user_id = {user}
          ORDER BY created_at DESC, id DESC"
    )
    .all(db)
    .await?
    .iter()
    .map(stored)
    .collect()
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
