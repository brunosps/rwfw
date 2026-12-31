//! `/admin/queues` (R30): what failed and what died in the queues, with the error and the button
//! that puts a dead job back. Only with `jobs.panel`, and only for who has the permission
//! `jobs.view`; the button, for who has `jobs.retry`. It shows every tenant: it is the page of who
//! runs the app. The guide is `docs/JOBS.md`, "The panel".
//!
//! The templates are `rwfw/queues/{layout,index,show}`. They use no class of the app's CSS and no
//! script; an app that wants its own look replaces the layout.

use axum::extract::{Path, Query, State};
use axum::response::{Redirect, Response};
use axum::routing::{get, post};
use axum::{Router, middleware};
use chrono::{DateTime, Utc};
use sea_orm::DatabaseConnection;
use serde::Deserialize;
use serde_json::{Value, json};

use super::admin::{cut, time};
use super::{Failures, JobId, JobInfo, JobState, QueueStats, RetryError, human};
use crate::app::AppState;
use crate::auth::{CurrentUser, Permission};
use crate::error::AppError;
use crate::i18n::{self, Locale};
use crate::module::Module;
use crate::view::{RedirectExt, View};

const VIEW: &str = "jobs.view";
const RETRY: &str = "jobs.retry";
/// Synced by `migrate`, with those of the modules.
pub(crate) const PERMISSIONS: [Permission; 2] = [
    Permission::new(
        VIEW,
        "View the queues of every tenant, with the errors and the args",
    ),
    Permission::new(RETRY, "Retry a dead job"),
];

const PAGE: &str = "/admin/queues";
/// The jobs of a page.
const ROWS: u32 = 50;
/// The last page: past it, a filter finds a job sooner.
const LAST_PAGE: u32 = 1_000;
/// The longest error in the list.
const ERROR_WIDTH: usize = 160;

/// The panel asks for a permission, so it needs the accounts; and a permission of the app with the
/// same name was given to people for something else.
pub(crate) async fn check(
    db: &DatabaseConnection,
    modules: &[Box<dyn Module>],
) -> anyhow::Result<()> {
    if let Some((module, permission)) = taken(modules) {
        anyhow::bail!(
            "jobs.panel is on and the module `{module}` declares the permission `{permission}`, \
             which opens the panel: whoever has it would see the queues of every tenant. Rename \
             it, or turn the panel off"
        );
    }
    if !crate::auth::rbac_tables_available(db).await? {
        anyhow::bail!(
            "jobs.panel is on and the tables of the accounts and roles do not exist: the panel \
             needs mod-auth, and the app's migrate command"
        );
    }
    Ok(())
}

/// The first module that declares a permission of the panel, and which.
fn taken(modules: &[Box<dyn Module>]) -> Option<(String, &'static str)> {
    modules.iter().find_map(|module| {
        let ours = |name: &str| PERMISSIONS.iter().any(|permission| permission.name == name);
        let declared = module.permissions();
        let taken = declared.iter().find(|permission| ours(permission.name))?;
        Some((module.name().to_string(), taken.name))
    })
}

pub(crate) fn routes() -> Router<AppState> {
    use crate::routes::declare;
    Router::new()
        .route(declare("/admin/queues"), get(index))
        .route(declare("/admin/queues/{id}"), get(show))
        .route(declare("/admin/queues/{id}/retry"), post(retry))
        // An error may carry someone's data: no page of the panel stays in the browser.
        .layer(middleware::from_fn(crate::view::sensitive))
}

fn allowed(user: &CurrentUser, permission: &str) -> Result<(), AppError> {
    match user.can(permission) {
        true => Ok(()),
        false => Err(AppError::Forbidden("forbidden".into())),
    }
}

#[derive(Debug, Default, Deserialize)]
struct Asked {
    #[serde(default)]
    list: String,
    #[serde(default)]
    queue: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    page: String,
}

/// What the page shows, from a query that anyone may write: whatever does not read is left out.
struct Listing {
    retrying: bool,
    queue: String,
    name: String,
    page: u32,
}

impl From<Asked> for Listing {
    fn from(asked: Asked) -> Self {
        let text = |text: String| text.replace('\0', "").trim().to_string();
        Self {
            retrying: asked.list == "retrying",
            queue: text(asked.queue),
            name: text(asked.name),
            page: asked.page.parse().unwrap_or(1).clamp(1, LAST_PAGE),
        }
    }
}

impl Listing {
    fn url(&self, retrying: bool, queue: &str, page: u32) -> String {
        let page = page.to_string();
        let query: Vec<(&str, &str)> = [
            ("list", if retrying { "retrying" } else { "" }),
            ("queue", queue),
            ("name", self.name.as_str()),
            ("page", if page == "1" { "" } else { page.as_str() }),
        ]
        .into_iter()
        .filter(|(_, value)| !value.is_empty())
        .collect();
        match serde_urlencoded::to_string(query) {
            Ok(query) if !query.is_empty() => format!("{PAGE}?{query}"),
            _ => PAGE.to_string(),
        }
    }

    fn failures(&self) -> Failures {
        let mut which = match self.retrying {
            true => Failures::retrying(),
            false => Failures::dead(),
        };
        if !self.queue.is_empty() {
            which = which.queue(self.queue.as_str());
        }
        if !self.name.is_empty() {
            which = which.name(self.name.as_str());
        }
        // One more than a page has, to know whether there is a next one.
        which.limit(ROWS + 1).offset((self.page - 1) * ROWS)
    }
}

fn at(time_of: DateTime<Utc>) -> Value {
    json!({
        "iso": time_of.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "text": format!("{} UTC", time(time_of)),
    })
}

fn state_text(locale: &Locale, state: JobState) -> String {
    locale.t(match state {
        JobState::Scheduled => i18n::key!("rwfw.queues.state.scheduled"),
        JobState::Available => i18n::key!("rwfw.queues.state.available"),
        JobState::Running => i18n::key!("rwfw.queues.state.running"),
        JobState::Completed => i18n::key!("rwfw.queues.state.completed"),
        JobState::Dead => i18n::key!("rwfw.queues.state.dead"),
        JobState::Cancelled => i18n::key!("rwfw.queues.state.cancelled"),
    })
}

/// Why it died, in words. A reason this version does not know shows as it is.
fn reason_text(locale: &Locale, reason: &str) -> String {
    locale.t(match reason {
        "exhausted" => i18n::key!("rwfw.queues.reason.exhausted"),
        "fatal" => i18n::key!("rwfw.queues.reason.fatal"),
        "expired" => i18n::key!("rwfw.queues.reason.expired"),
        "lost_too_often" => i18n::key!("rwfw.queues.reason.lost_too_often"),
        "undecodable" => i18n::key!("rwfw.queues.reason.undecodable"),
        "unknown_kind" => i18n::key!("rwfw.queues.reason.unknown_kind"),
        "off" => i18n::key!("rwfw.queues.reason.off"),
        other => return other.to_string(),
    })
}

fn row(locale: &Locale, job: &JobInfo) -> Value {
    json!({
        "id": job.id().get(),
        "url": format!("{PAGE}/{}", job.id()),
        "name": job.name(),
        "queue": job.queue(),
        "tenant": job.tenant(),
        "user": job.user(),
        "schedule": job.schedule(),
        "state": state_text(locale, job.state()),
        "attempt": job.attempt(),
        "error": job.last_error().map(|error| cut(error, ERROR_WIDTH)),
        "reason": job.dead_reason().map(|reason| reason_text(locale, reason)),
        "created": at(job.created_at()),
        "finished": job.finished_at().map(at),
        "next": matches!(job.state(), JobState::Scheduled | JobState::Available)
            .then(|| at(job.run_at())),
    })
}

fn queue(listing: &Listing, stats: &QueueStats) -> Value {
    json!({
        "name": stats.queue,
        "url": listing.url(false, &stats.queue, 1),
        "waiting": stats.scheduled + stats.available,
        "running": stats.running,
        "dead": stats.dead,
        "head_wait": stats.head_wait.map(|wait| {
            human(std::time::Duration::from_secs(wait.as_secs().max(1)))
        }),
        "paused": stats.paused,
        "worked": stats.worked_at.map(at),
    })
}

async fn index(
    user: CurrentUser,
    State(state): State<AppState>,
    Query(asked): Query<Asked>,
    locale: Locale,
    view: View,
) -> Result<Response, AppError> {
    allowed(&user, VIEW)?;
    let listing = Listing::from(asked);
    let stats = state.jobs.stats().await?;
    let mut jobs = state.jobs.failures(listing.failures()).await?;
    let more = jobs.len() > ROWS as usize;
    jobs.truncate(ROWS as usize);
    let url = |retrying, page| listing.url(retrying, &listing.queue, page);
    let context = json!({
        "queues": stats.iter().map(|stats| queue(&listing, stats)).collect::<Vec<_>>(),
        "jobs": jobs.iter().map(|job| row(&locale, job)).collect::<Vec<_>>(),
        "retrying": listing.retrying,
        "queue": listing.queue,
        "name": listing.name,
        "home_url": PAGE,
        "dead_url": url(false, 1),
        "retrying_url": url(true, 1),
        "refresh_url": url(listing.retrying, listing.page),
        "previous_url": (listing.page > 1).then(|| url(listing.retrying, listing.page - 1)),
        "next_url": (more && listing.page < LAST_PAGE)
            .then(|| url(listing.retrying, listing.page + 1)),
        "now": at(state.jobs.clock().now()),
    });
    Ok(view.render("rwfw/queues/index", context))
}

/// The id of a path. What is no id is no job.
fn job_id(id: &str) -> Result<JobId, AppError> {
    id.parse()
        .map(JobId)
        .map_err(|_| AppError::NotFound("job".into()))
}

async fn show(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
    locale: Locale,
    view: View,
) -> Result<Response, AppError> {
    allowed(&user, VIEW)?;
    let job = state.jobs.details(job_id(&id)?).await?;
    let job = job.ok_or_else(|| AppError::NotFound("job".into()))?;
    let info = job.info();
    let over = matches!(info.state(), JobState::Dead | JobState::Cancelled);
    let context = json!({
        "job": row(&locale, info),
        "error": info.last_error(),
        "attempted": job.attempted_at().map(at),
        // Not `sensitive`, which the layout gets as true on a page that no cache keeps.
        "args_hidden": job.is_sensitive(),
        "steps": job.steps().iter().map(|step| json!({
            "name": step.name(),
            "at": at(step.at()),
            "until": step.until().map(at),
        })).collect::<Vec<_>>(),
        "args": job.args().map(|args| format!("{args:#}")),
        "home_url": PAGE,
        "retry_url": (over && user.can(RETRY)).then(|| format!("{PAGE}/{}/retry", info.id())),
        "now": at(state.jobs.clock().now()),
    });
    Ok(view.render("rwfw/queues/show", context))
}

async fn retry(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
    locale: Locale,
) -> Result<Response, AppError> {
    allowed(&user, VIEW)?;
    allowed(&user, RETRY)?;
    let id = job_id(&id)?;
    let back = Redirect::to(&format!("{PAGE}/{id}"));
    let refusal = match state.jobs.retry(id).await {
        Ok(()) => {
            tracing::info!(target: "rwfw::jobs", job = id.get(), user_id = %user.id, "job retried");
            return Ok(back.with_success(locale.t(i18n::key!("rwfw.queues.retry.done"))));
        }
        Err(RetryError::Queue(error)) => return Err(error.into()),
        Err(RetryError::NotFound) => return Err(AppError::NotFound("job".into())),
        Err(refusal) => refusal,
    };
    let text = match refusal {
        RetryError::HookPending => locale.t(i18n::key!("rwfw.queues.retry.hook_pending")),
        RetryError::ArgsGone | RetryError::NoArgs => {
            locale.t(i18n::key!("rwfw.queues.retry.args_gone"))
        }
        RetryError::KeyHeld(_) => locale.t(i18n::key!("rwfw.queues.retry.key_held")),
        _ => locale.t(i18n::key!("rwfw.queues.retry.changed")),
    };
    Ok(back.with_error(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Vacancies(Permission);

    #[async_trait::async_trait]
    impl Module for Vacancies {
        fn name(&self) -> &str {
            "vacancies"
        }
        fn routes(&self) -> Router<AppState> {
            Router::new()
        }
        fn permissions(&self) -> Vec<Permission> {
            vec![self.0.clone()]
        }
    }

    /// A module of job openings may have a `jobs.view` of its own, given to anyone.
    #[test]
    fn a_permission_of_the_app_with_the_same_name_is_found() {
        let module = |name| -> Box<dyn Module> { Box::new(Vacancies(Permission::new(name, ""))) };
        assert_eq!(taken(&[module("vacancies.view")]), None);
        assert_eq!(
            taken(&[module("vacancies.view"), module(VIEW)]),
            Some(("vacancies".to_string(), VIEW))
        );
    }

    fn listing(query: &str) -> Listing {
        serde_urlencoded::from_str::<Asked>(query).unwrap().into()
    }

    #[test]
    fn a_query_that_does_not_read_is_the_first_page() {
        for (query, page) in [
            ("", 1),
            ("page=0", 1),
            ("page=-3", 1),
            ("page=x", 1),
            ("page=7", 7),
            ("page=99999999", LAST_PAGE),
            ("page=99999999999999", 1),
        ] {
            assert_eq!(listing(query).page, page, "{query}");
        }
        assert!(!listing("list=other").retrying);
        assert_eq!(listing("name=%00+a%00b+").name, "ab");
    }

    #[test]
    fn a_link_keeps_the_filter_and_escapes_it() {
        let asked = listing("list=retrying&queue=mail&name=a%26b&page=3");
        assert_eq!(
            asked.url(true, "mail", 4),
            "/admin/queues?list=retrying&queue=mail&name=a%26b&page=4"
        );
        assert_eq!(asked.url(false, "", 1), "/admin/queues?name=a%26b");
        assert_eq!(listing("").url(false, "", 1), "/admin/queues");
    }
}
