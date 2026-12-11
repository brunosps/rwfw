//! The app's process: `rwfw-app` serves HTTP and runs the jobs (role `all`), `rwfw-app web`
//! and `rwfw-app worker` split them, and `rwfw-app __rwfw <command>` runs `rwfw migrate`,
//! `rwfw jobs ..` and the others (`rwfw_core::process`).

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    rwfw_core::process::run(
        rwfw_core::process::Entry::new(rwfw_app::build_app)
            .migrations(rwfw_app::run_migrations)
            .modules(rwfw_app::registered_modules),
    )
    .await
}
