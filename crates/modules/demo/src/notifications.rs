//! `demo.export_ready`, the example of `docs/NOTIFICATIONS.md`: the end of `demo.export` reaches
//! who asked for it, in the bell and by mail, and an address of the tests by mail alone. The mail
//! is the Mailable `demo.export_ready` (`src/mail.rs`), through `MailOut::mailable`.
//!
//! `demo.review_keys`, in the bell alone: someone who saw the value of a project's API key changed
//! the password or the email, and the managers of the project have to look at it.

use std::collections::BTreeSet;

use rwfw_core::api_tokens::ApiTokensNeedReview;
use rwfw_core::authz::{Named, Resource};
use rwfw_core::error::AppError;
use rwfw_core::events::EventContext;
use rwfw_core::i18n;
use rwfw_core::listener;
use rwfw_core::notification;
use rwfw_core::notifications::{DatabaseMessage, MailOut, MailTo, Notification, Recipient, Via};
use rwfw_core::sql::sql;
use rwfw_macros::route;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::mail::ExportReady;
use crate::projects::{OrgRole, Project, ProjectRole};

/// The export `export_id` of `rows` rows is ready. `sensitive`, by default: the job's args carry
/// the recipient, an address for one without an account.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportReadyNotice {
    pub export_id: i64,
    pub rows: u32,
}

#[notification(name = "demo.export_ready")]
impl Notification for ExportReadyNotice {
    /// The bell for a user (an address has none), and the mail for both.
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new().database().mail()
    }

    fn to_database(&self, _to: &Recipient) -> DatabaseMessage {
        // The core calls this in the recipient's language (docs/NOTIFICATIONS.md).
        let locale = i18n::current().expect("a notification has a language");
        let (id, rows) = (self.export_id, self.rows);
        DatabaseMessage::new(locale.t_with(i18n::key!("demo.bell.export_ready"), &[("id", &id)]))
            .body(locale.t_with(i18n::key!("demo.bell.export_rows"), &[("rows", &rows)]))
            .url(route!("/demo/exports/{id}", id = self.export_id))
    }

    fn to_mail(&self, to: &MailTo) -> MailOut {
        MailOut::mailable(ExportReady {
            to: to.address().clone(),
            export_id: self.export_id,
            rows: self.rows,
        })
    }
}

/// The keys of the project `project_id` have to be reviewed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewKeysNotice {
    pub project_id: i64,
    pub project: String,
}

#[notification(name = "demo.review_keys")]
impl Notification for ReviewKeysNotice {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new().database()
    }

    fn to_database(&self, _to: &Recipient) -> DatabaseMessage {
        let locale = i18n::current().expect("a notification has a language");
        let name = &self.project;
        DatabaseMessage::new(locale.t_with(i18n::key!("demo.bell.review_keys"), &[("name", name)]))
            .body(locale.t(i18n::key!("demo.bell.review_keys_body")))
            .url(route!("/demo/projects/{id}/keys", id = self.project_id))
    }
}

/// Only the app knows who manages a project: the same tables `projects::resources` declares.
/// Whoever changed the password is left out, as the one who already knows.
#[listener(name = "demo.review_keys")]
async fn review_keys(event: &ApiTokensNeedReview, ctx: &EventContext<'_>) -> Result<(), AppError> {
    let mut projects = BTreeSet::new();
    for token in event
        .tokens
        .iter()
        .filter(|token| token.kind == Project::KIND)
    {
        projects.insert(token.target().resource::<i64>()?);
    }
    let (manager, owner) = (ProjectRole::Manager.name(), OrgRole::Owner.name());
    let user = event.user;
    for id in projects {
        let Some(project) = sql!("SELECT name FROM demo_projects WHERE id = {id}")
            .optional(ctx.db())
            .await?
        else {
            continue;
        };
        // A direct member, a member of a group that manages, or the organization's owner.
        let rows = sql!(
            "SELECT managers.user_id FROM ( \
                 SELECT user_id FROM demo_project_members \
                  WHERE project_id = {id} AND role = {manager} AND user_id IS NOT NULL \
                 UNION \
                 SELECT g.user_id FROM demo_project_members m \
                   JOIN demo_group_members g ON g.group_id = m.group_id \
                  WHERE m.project_id = {id} AND m.role = {manager} \
                 UNION \
                 SELECT o.user_id FROM demo_org_members o \
                   JOIN demo_projects p ON p.org_id = o.org_id \
                  WHERE p.id = {id} AND o.role = {owner} \
             ) AS managers WHERE managers.user_id <> {user}"
        )
        .all(ctx.db())
        .await?;
        let to = rows
            .iter()
            .map(|row| row.try_get::<Uuid>("", "user_id").map(Recipient::user))
            .collect::<Result<Vec<_>, _>>()?;
        if to.is_empty() {
            continue;
        }
        let notice = ReviewKeysNotice {
            project_id: id,
            project: project.try_get("", "name")?,
        };
        ctx.state().notify.send_in(ctx.db(), to, notice).await?;
    }
    Ok(())
}
