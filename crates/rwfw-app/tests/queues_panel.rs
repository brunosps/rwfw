//! R30: `/admin/queues`, the panel of what failed and died in the queues, and the functions behind
//! it, which `rwfw jobs retry` uses too. SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

use rwfw_core::jobs::{
    Failure, Failures, Job, JobContext, JobError, JobId, JobState, RetryError, job,
};
use rwfw_core::scope::Scope;
use rwfw_core::testing::{TestApp, TestAppBuilder, TestResponse, TestUser, UserFactory};
use serde::{Deserialize, Serialize};

const PAGE: &str = "/admin/queues";

/// Dies at once, with markup in the error.
#[derive(Debug, Serialize, Deserialize)]
struct Broken {
    order: u32,
}

#[job(name = "panel.broken", queue = "reports")]
impl Job for Broken {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Err(JobError::fatal(anyhow::anyhow!(
            "<script>alert({})</script>",
            self.order
        )))
    }
}

/// Fails and waits for another attempt.
#[derive(Debug, Serialize, Deserialize)]
struct Shaky {}

#[job(name = "panel.shaky", attempts = 3, backoff = "10s")]
impl Job for Shaky {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Err(JobError::msg("the service did not answer"))
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Secret {
    token: String,
}

#[job(name = "panel.secret", sensitive)]
impl Job for Secret {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Err(JobError::fatal(anyhow::anyhow!("refused")))
    }
}

/// Records a step and a sleep in the past, then dies.
#[derive(Debug, Serialize, Deserialize)]
struct Stepped {}

#[job(name = "panel.stepped")]
impl Job for Stepped {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        ctx.step("provision", async { Ok("hunter2".to_string()) })
            .await?;
        ctx.sleep_until("cooling", chrono::DateTime::UNIX_EPOCH)
            .await?;
        Err(JobError::fatal(anyhow::anyhow!("refused")))
    }
}

/// One at a time for each account.
#[derive(Debug, Serialize, Deserialize)]
struct Sync {
    account: u32,
}

#[job(name = "panel.sync", unique = "pending", key = "{account}")]
impl Job for Sync {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Err(JobError::fatal(anyhow::anyhow!("no such account")))
    }
}

/// Its death has something to do.
#[derive(Debug, Serialize, Deserialize)]
struct Hooked {}

#[job(name = "panel.hooked")]
impl Job for Hooked {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Err(JobError::fatal(anyhow::anyhow!("no")))
    }

    async fn on_dead(self, _ctx: JobContext, _failure: Failure) -> Result<(), JobError> {
        Ok(())
    }
}

async fn boot(builder: TestAppBuilder) -> TestApp {
    builder
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await
}

async fn on() -> TestApp {
    boot(TestApp::builder().config("jobs.panel", true)).await
}

async fn operator(app: &TestApp, permissions: &[&str]) -> TestUser {
    let mut user = UserFactory::new();
    for permission in permissions {
        user = user.permission(*permission);
    }
    let user = user.create(app).await;
    app.sign_in(user.id).await;
    user
}

async fn dies<J: Job>(app: &TestApp, job: J) -> JobId {
    let performed = app.jobs().perform(job).await;
    performed.assert_dead();
    performed.id()
}

fn page_of(id: JobId) -> String {
    format!("{PAGE}/{id}")
}

async fn retry(app: &TestApp, id: JobId) -> TestResponse {
    app.post(&format!("{PAGE}/{id}/retry")).await
}

async fn command(app: &TestApp, args: &[&str]) -> Result<String, String> {
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let mut out = Vec::new();
    let result = app
        .clock()
        .scope(rwfw_core::command::run_with(
            &args,
            app.config(),
            rwfw_app::run_migrations,
            rwfw_app::registered_modules,
            &mut out,
        ))
        .await;
    let text = String::from_utf8(out).unwrap();
    result
        .map(|()| text.clone())
        .map_err(|error| format!("{text}{error:#}"))
}

// --- who gets in --------------------------------------------------------------------------------

#[rwfw_macros::test(app = on)]
async fn only_who_has_the_permission_gets_in(app: TestApp) {
    let id = dies(&app, Broken { order: 1 }).await;
    let one = page_of(id);
    for page in [PAGE, one.as_str()] {
        let response = app.get(page).await.assert_status(303);
        let to = response.header("location").unwrap_or_default().to_string();
        assert!(to.starts_with("/auth/login"), "{to}");
    }
    operator(&app, &[]).await;
    app.get(PAGE).await.assert_forbidden();
    app.get(&one).await.assert_forbidden();
    retry(&app, id).await.assert_forbidden();

    // Seeing is not retrying.
    operator(&app, &["jobs.view"]).await;
    app.get(PAGE)
        .await
        .assert_ok()
        .assert_header("cache-control", "no-store");
    app.get(&one)
        .await
        .assert_ok()
        .assert_header("cache-control", "no-store")
        .assert_select_count("form[action$='/retry']", 0);
    retry(&app, id).await.assert_forbidden();

    let user = operator(&app, &["jobs.view", "jobs.retry"]).await;
    app.get(&one)
        .await
        .assert_select(&format!("form[action='{one}/retry']"));
    // R40: whoever is blocked sees nothing.
    let block = mod_auth::accounts::Block::by("bruno", "left the company");
    mod_auth::accounts::block(app.state(), app.db(), user.id, block)
        .await
        .unwrap();
    app.get(PAGE).await.assert_status(303);
    retry(&app, id).await.assert_status(303);

    app.sign_in_admin().await;
    app.get(PAGE).await.assert_ok();
}

#[rwfw_macros::test]
async fn off_there_is_no_page(app: TestApp) {
    app.sign_in_admin().await;
    app.get(PAGE).await.assert_not_found();
    let id = dies(&app, Broken { order: 1 }).await;
    app.get(&page_of(id)).await.assert_not_found();
    retry(&app, id).await.assert_not_found();
    // An app with a page of its own uses the functions.
    assert_eq!(
        app.state()
            .jobs
            .failures(Failures::dead())
            .await
            .unwrap()
            .len(),
        1
    );
}

// --- what it shows ------------------------------------------------------------------------------

#[rwfw_macros::test(app = on)]
async fn it_shows_what_died_and_what_fails(app: TestApp) {
    app.sign_in_admin().await;
    app.get(PAGE).await.assert_see_text("Nothing here.");
    let broken = dies(&app, Broken { order: 41 }).await;
    app.jobs().perform(Shaky {}).await.assert_retrying();

    let list = app
        .get(PAGE)
        .await
        .assert_see_text("panel.broken")
        .assert_dont_see_text("panel.shaky")
        // Text, not markup; and the args are not in the list.
        .assert_see_text("<script>alert(41)</script>")
        .assert_dont_see("<script>alert")
        .assert_dont_see_text("\"order\"");
    assert_eq!(list.select("tbody th a[href^='/admin/queues/']").len(), 1);
    app.get(&format!("{PAGE}?list=retrying"))
        .await
        .assert_see_text("panel.shaky")
        .assert_see_text("the service did not answer")
        .assert_dont_see_text("panel.broken");

    app.get(&page_of(broken))
        .await
        .assert_see_text("The job said that trying again would not help.")
        .assert_see_text("\"order\": 41")
        .assert_see_text("<script>alert(41)</script>")
        .assert_dont_see("<script>alert");
    for missing in ["999999", "x", "-1", "99999999999999999999"] {
        app.get(&format!("{PAGE}/{missing}"))
            .await
            .assert_not_found();
    }
}

#[rwfw_macros::test(app = on)]
async fn a_sensitive_job_hides_its_data(app: TestApp) {
    app.sign_in_admin().await;
    let token = "hunter2".to_string();
    let id = dies(&app, Secret { token }).await;
    app.get(PAGE)
        .await
        .assert_see_text("panel.secret")
        .assert_dont_see("hunter2");
    app.get(&page_of(id))
        .await
        .assert_see_text("marked as sensitive")
        .assert_dont_see("hunter2");
    // One that still waits has its args in the row.
    let token = "hunter3".to_string();
    let jobs = app.jobs();
    let waiting = jobs.handle().enqueue(Secret { token }).await.unwrap();
    let waiting = waiting.id().unwrap();
    let details = app.state().jobs.details(waiting).await.unwrap().unwrap();
    assert!(details.is_sensitive() && details.args().is_none());
    app.get(&page_of(waiting)).await.assert_dont_see("hunter3");
    retry(&app, id).await.assert_redirect(&page_of(id));
    app.get(&page_of(id))
        .await
        .assert_select_text("[role=alert]", "The data of this job is gone");
}

/// R29: the names and the times of the steps, never what they gave.
#[rwfw_macros::test(app = on)]
async fn the_page_of_a_job_lists_its_steps(app: TestApp) {
    app.sign_in_admin().await;
    let id = dies(&app, Stepped {}).await;
    let page = app.get(&page_of(id)).await.assert_dont_see("hunter2");
    let steps: Vec<String> = page
        .select(".rwfw-queues ol li")
        .iter()
        .map(|node| node.text().trim().to_string())
        .collect();
    assert_eq!(steps.len(), 2, "{steps:?}");
    assert!(steps[0].starts_with("provision: "), "{steps:?}");
    assert!(steps[1].starts_with("cooling: waits until "), "{steps:?}");
    let without = dies(&app, Broken { order: 1 }).await;
    app.get(&page_of(without))
        .await
        .assert_dont_select(".rwfw-queues ol");
}

#[rwfw_macros::test(app = on)]
async fn the_list_filters_and_has_pages(app: TestApp) {
    app.sign_in_admin().await;
    for order in 0..51 {
        dies(&app, Broken { order }).await;
    }
    dies(&app, Sync { account: 1 }).await;
    let rows = async |query: &str| {
        let page = app.get(&format!("{PAGE}{query}")).await.assert_ok();
        let rows = page.select("tbody th a[href^='/admin/queues/']").len();
        let next = page.select("a[rel=next]").len();
        (rows, next)
    };
    assert_eq!(rows("").await, (50, 1));
    assert_eq!(rows("?page=2").await, (2, 0));
    assert_eq!(rows("?page=1000").await, (0, 0));
    assert_eq!(rows("?queue=reports&page=2").await, (1, 0));
    assert_eq!(rows("?name=panel.sync").await, (1, 0));
    assert_eq!(rows("?name=panel.sync&queue=reports").await, (0, 0));
    // What does not read is left out.
    assert_eq!(rows("?page=x&list=%00&name=%00").await, (50, 1));
    // The last to die comes first.
    app.get(PAGE)
        .await
        .assert_select_text("tbody th a[href^='/admin/queues/']", "panel.sync");
}

/// It is the page of who runs the app: every tenant, and each job says whose it is.
#[rwfw_macros::test(app = on)]
async fn it_shows_every_tenant(app: TestApp) {
    app.sign_in_admin().await;
    for tenant in ["acme", "globex"] {
        let tx = Scope::new().tenant(tenant).begin(app.db()).await.unwrap();
        app.jobs()
            .handle()
            .enqueue_in(&tx, Broken { order: 1 })
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    app.jobs().drain().await;
    app.get(PAGE)
        .await
        .assert_see_text("acme")
        .assert_see_text("globex");
}

// --- retrying -----------------------------------------------------------------------------------

#[rwfw_macros::test(app = on)]
async fn the_button_puts_a_dead_job_back_once(app: TestApp) {
    operator(&app, &["jobs.view", "jobs.retry"]).await;
    let id = dies(&app, Broken { order: 7 }).await;
    retry(&app, id).await.assert_redirect(&page_of(id));
    app.get(&page_of(id))
        .await
        .assert_select_text("[role=status]", "back in its queue")
        .assert_select_count("form[action$='/retry']", 0);
    app.get(PAGE).await.assert_dont_see_text("panel.broken");
    // A second click.
    retry(&app, id).await.assert_redirect(&page_of(id));
    app.get(&page_of(id))
        .await
        .assert_select_text("[role=alert]", "not dead any more");
    let waiting = app.jobs().waiting::<Broken>().await;
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].info.attempt(), 0);
    retry(&app, JobId(999_999)).await.assert_not_found();
}

/// The page and the command refuse the same jobs.
#[rwfw_macros::test(app = on)]
async fn the_page_and_the_command_refuse_alike(app: TestApp) {
    app.sign_in_admin().await;
    let held = dies(&app, Sync { account: 1 }).await;
    app.jobs()
        .handle()
        .enqueue(Sync { account: 1 })
        .await
        .unwrap();
    let hooked = dies(&app, Hooked {}).await;
    for (id, page, line) in [
        (held, "Another job for the same thing", "with the same key"),
        (hooked, "still handling the end", "has its on_dead pending"),
    ] {
        retry(&app, id).await.assert_redirect(&page_of(id));
        app.get(&page_of(id))
            .await
            .assert_select_text("[role=alert]", page);
        let said = command(&app, &["jobs:retry", &id.to_string()])
            .await
            .unwrap_err();
        assert!(said.contains(&format!("job #{id} ")), "{said}");
        assert!(said.contains(line), "{said}");
    }
    let handle = app.jobs().handle().clone();
    let error = handle.retry(held).await.unwrap_err();
    assert!(matches!(error, RetryError::KeyHeld(Some(_))), "{error:?}");
    let error = handle.retry(hooked).await.unwrap_err();
    assert!(matches!(error, RetryError::HookPending), "{error:?}");
    let error = handle.retry(JobId(999_999)).await.unwrap_err();
    assert!(matches!(error, RetryError::NotFound), "{error:?}");
}

#[rwfw_macros::test(app = on)]
async fn two_at_once_put_it_back_once(app: TestApp) {
    let id = dies(&app, Broken { order: 1 }).await;
    let jobs = app.jobs().handle().clone();
    let (one, two) = tokio::join!(jobs.retry(id), jobs.retry(id));
    let done = [&one, &two].iter().filter(|done| done.is_ok()).count();
    assert_eq!(done, 1, "{one:?} {two:?}");
    let refused = one.err().or(two.err()).unwrap();
    assert!(
        matches!(refused, RetryError::Changed | RetryError::NotOver(_)),
        "{refused:?}"
    );
    assert_eq!(app.jobs().waiting::<Broken>().await.len(), 1);
}

/// The dogfood's own: a member of the batch of `/demo/batch` that dies.
#[rwfw_macros::test(app = on)]
async fn a_member_of_a_batch_runs_again_on_its_own(app: TestApp) {
    app.sign_in_admin().await;
    app.post("/demo/batch/run")
        .form(&[("fail", "1"), ("ms", "0")])
        .await;
    app.jobs().drain().await;
    let which = Failures::dead().name("demo.batch_item").limit(5);
    let dead = app.state().jobs.failures(which).await.unwrap();
    assert!(!dead.is_empty());
    let id = dead[0].id();
    app.get(&page_of(id))
        .await
        .assert_see_text("fails on purpose");
    retry(&app, id).await.assert_redirect(&page_of(id));
    app.jobs().drain().await;
    let again = app.state().jobs.details(id).await.unwrap().unwrap();
    assert_eq!(again.info().state(), JobState::Dead, "{again:?}");
}
