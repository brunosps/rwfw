mod commands;

use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "rwfw", version, about = "RWFW - Rust Web Framework CLI")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Start local development server (Rust app + template/CSS live reload)
    Dev,
    /// Build for production
    Build,
    /// Run database migrations; `status` and `rollback` look at them and undo them
    Migrate {
        #[command(subcommand)]
        what: Option<MigrateCommands>,
    },
    /// Look at and fix the job queue: status, list, show, retry, cancel, pause, resume, purge
    /// (`rwfw docs jobs`). They run inside the app's binary, as `__rwfw jobs:<what>`
    Jobs {
        /// status, list, show, retry, cancel, pause, resume or purge
        what: String,
        /// The command's own arguments, such as `--state dead` or job ids
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Look at the schedules and act on one: list, show, run, pause, resume, forget
    /// (`rwfw docs schedule`). They run inside the app's binary, as `__rwfw schedule:<what>`
    Schedule {
        /// list, show, run, pause, resume or forget
        what: String,
        /// The command's own arguments: a schedule name, and `--reason ..` for pause
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Empty the cache of the database driver: clear [--prefix P] [--tenant T], prune
    /// (`rwfw docs cache`). They run inside the app's binary, as `__rwfw cache:<what>`
    Cache {
        /// clear or prune
        what: String,
        /// The command's own arguments, such as `--prefix user:`
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Turn the app's features on and off: list, on <name>.., off <name>.., reset <name>, with
    /// [--reason R] on `on` and `off` (`rwfw docs features`). They run inside the app's binary, as
    /// `__rwfw features:<what>`
    Features {
        /// list, on, off or reset
        what: String,
        /// The command's own arguments: features' names and `--reason`
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Look at and clear the rate limits' keys: show [<name>], reset <name> [<key>], prune
    /// (`rwfw docs limits`). They run inside the app's binary, as `__rwfw limits:<what>`
    Limits {
        /// show, reset or prune
        what: String,
        /// The command's own arguments: a limit's name and a key
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Look at a budget and lift its pause: show <name>, resume <name>, with [--partition P]
    /// (`rwfw docs limits`). They run inside the app's binary, as `__rwfw budgets:<what>`
    Budgets {
        /// show or resume
        what: String,
        /// The command's own arguments: a budget's name and `--partition P`
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// The mail ledger and a test message: list, show <id>, retry <id> [--force],
    /// send-test --to E [--transport T] (`rwfw docs mail`). They run inside the app's binary,
    /// as `__rwfw mail:<what>`
    Mail {
        /// list, show, retry or send-test
        what: String,
        /// The command's own arguments, such as `--state failed` or a mail's id
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Talk to the storage's providers: check [<disk>] writes, reads and deletes a probe
    /// (`rwfw docs storage`). It runs inside the app's binary, as `__rwfw storage:check`
    Storage {
        /// check
        what: String,
        /// The command's own arguments: a disk's name
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// The roles on a resource: roles <kind> <id>, grant|revoke <kind> <id> <email> <role>,
    /// with [--tenant T] (`rwfw docs auth`). They run inside the app's binary, as
    /// `__rwfw authz:<what>`
    Authz {
        /// roles, grant or revoke
        what: String,
        /// The command's own arguments: a resource's kind and id, an email and a role
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// The API tokens, for support: list [--kind K] [--resource ID] [--tenant T] [--user E]
    /// [--all], revoke <id> [--reason TEXT] [--force] (`rwfw docs api-tokens`). Nobody is told.
    /// They run inside the app's binary, as `__rwfw api-tokens:<what>`
    ApiTokens {
        /// list or revoke
        what: String,
        /// The command's own arguments, such as `--kind project` or a token's id
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Run database seeds
    Seed {
        #[command(subcommand)]
        what: Option<SeedCommands>,
    },
    /// Create a new app, example app, or module
    New {
        #[command(subcommand)]
        what: NewCommands,
    },
    /// Generate framework code
    Generate {
        #[command(subcommand)]
        what: GenerateCommands,
    },
    /// Manage roles and permissions
    Rbac {
        #[command(subcommand)]
        what: RbacCommands,
    },
    /// Manage authentication users
    Auth {
        #[command(subcommand)]
        what: AuthCommands,
    },
    /// Read the guides of the RWFW version this app is pinned to (Cargo.lock)
    Docs {
        /// Guide to print, e.g. modules, frontend, auth, upgrading. Omit to list them
        topic: Option<String>,
        /// Print the folder that holds the guides
        #[arg(long, conflicts_with = "topic")]
        path: bool,
    },
    /// Manage the instructions and skills coding agents read in this app
    Agents {
        #[command(subcommand)]
        what: AgentsCommands,
    },
    /// Vendor third-party JavaScript and CSS from jsDelivr, pinned in web/vendor.lock
    Vendor {
        #[command(subcommand)]
        what: VendorCommands,
    },
}

#[derive(Subcommand)]
enum VendorCommands {
    /// Download a package's ESM build, with what it imports, into web/vendor and pin it
    Add {
        /// npm package, with an optional version or range: chart.js, chart.js@4.4, @hotwired/turbo@8.0.20
        package: String,
        /// Take this file of the package as it is (CSS, or JS that imports nothing) instead of the ESM build
        #[arg(long)]
        file: Option<String>,
        /// The app's web folder (default: crates/app/web)
        #[arg(long)]
        web: Option<PathBuf>,
    },
    /// Remove a vendored package, and the files of its imports nothing else needs
    Remove {
        /// npm package: chart.js, @hotwired/turbo
        package: String,
        /// The app's web folder (default: crates/app/web)
        #[arg(long)]
        web: Option<PathBuf>,
    },
    /// Check web/vendor and the templates' integrity against vendor.lock (run it in CI)
    Verify {
        /// Also download each package file again from jsDelivr and compare it
        #[arg(long)]
        remote: bool,
        /// The app's web folder (default: crates/app/web)
        #[arg(long)]
        web: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum AgentsCommands {
    /// Write or refresh the RWFW block in AGENTS.md and CLAUDE.md and the rwfw-* skills
    Sync {
        /// App root. Default: the nearest folder, from here up, with rwfw.toml
        #[arg(long)]
        dir: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum NewCommands {
    /// Create a new RWFW application
    App {
        name: String,
        /// Example application to generate
        #[arg(long, value_enum, default_value = "blog")]
        example: commands::new_app::ExampleKind,
        /// Database backend for the generated app
        #[arg(long, value_enum, default_value = "postgres")]
        database: commands::new_app::DatabaseKind,
        /// Generate a Tauri desktop shell (src-tauri/) around the app
        #[arg(long)]
        tauri: bool,
        /// Use local RWFW framework crates from this repository path
        #[arg(long)]
        rwfw_path: Option<PathBuf>,
        /// Use published RWFW crates at this version
        #[arg(long)]
        rwfw_version: Option<String>,
        /// Use RWFW framework crates from this Git repository URL
        #[arg(long)]
        rwfw_git: Option<String>,
        /// Git tag used with --rwfw-git
        #[arg(long)]
        rwfw_tag: Option<String>,
    },
    /// Create a new RWFW example application
    Example {
        name: String,
        /// Example application to generate
        #[arg(long, value_enum, default_value = "blog")]
        example: commands::new_app::ExampleKind,
        /// Database backend for the generated app
        #[arg(long, value_enum, default_value = "postgres")]
        database: commands::new_app::DatabaseKind,
        /// Generate a Tauri desktop shell (src-tauri/) around the app
        #[arg(long)]
        tauri: bool,
        /// Use local RWFW framework crates from this repository path
        #[arg(long)]
        rwfw_path: Option<PathBuf>,
        /// Use published RWFW crates at this version
        #[arg(long)]
        rwfw_version: Option<String>,
        /// Use RWFW framework crates from this Git repository URL
        #[arg(long)]
        rwfw_git: Option<String>,
        /// Git tag used with --rwfw-git
        #[arg(long)]
        rwfw_tag: Option<String>,
    },
    /// Create a new module
    Module { name: String },
}

#[derive(Subcommand)]
enum GenerateCommands {
    /// Generate a SeaORM model and modular migration
    Model {
        name: String,
        #[arg(long)]
        module: String,
        #[arg(long)]
        fields: Option<String>,
    },
    /// Generate a CRUD scaffold slice for a module
    Scaffold {
        name: String,
        #[arg(long)]
        module: String,
        fields: Vec<String>,
    },
    /// Generate an empty migration (up, SQLite and down) and its entry in the module
    Migration {
        /// snake_case, such as add_due_date
        name: String,
        #[arg(long)]
        module: String,
    },
}

#[derive(Subcommand)]
enum RbacCommands {
    /// List synced permissions
    ListPermissions,
    /// List roles
    ListRoles,
    /// Create or update a role
    CreateRole {
        name: String,
        #[arg(long, default_value = "")]
        description: String,
    },
    /// Grant a permission to a role
    Grant { role: String, permission: String },
    /// Assign a role to a user by email
    Assign { email: String, role: String },
}

#[derive(Subcommand)]
enum MigrateCommands {
    /// Show each migration: applied, pending, changed after it ran, or missing from the code
    Status,
    /// Undo the last batch of migrations (what the last `rwfw migrate` applied) with their downs
    Rollback {
        /// Undo the last N migrations instead, across batches
        #[arg(long)]
        step: Option<usize>,
        /// Run it with `env: production`; without this it only lists what it would undo
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum SeedCommands {
    /// Create or ensure the initial admin user
    Admin {
        #[arg(long, default_value = "Admin")]
        name: String,
        #[arg(long)]
        email: String,
        /// Prefer RWFW_ADMIN_PASSWORD to avoid storing secrets in shell history
        #[arg(long)]
        password: Option<String>,
        /// Replace password when the user already exists
        #[arg(long)]
        update_password: bool,
    },
}

#[derive(Subcommand)]
enum AuthCommands {
    /// Create or ensure the initial admin user
    CreateAdmin {
        #[arg(long, default_value = "Admin")]
        name: String,
        #[arg(long)]
        email: String,
        /// Prefer RWFW_ADMIN_PASSWORD to avoid storing secrets in shell history
        #[arg(long)]
        password: Option<String>,
        /// Replace password when the user already exists
        #[arg(long)]
        update_password: bool,
    },
    /// Queue a password reset link to an account (the worker sends it; nobody sees the password)
    SendReset { email: String },
    /// Confirm an account's email, for whom the link does not reach; signs it out
    ConfirmEmail { email: String },
    /// Take the second factor of an account out, for whom lost the phone and the recovery codes
    ResetSecondFactor {
        email: String,
        /// Who does it, kept with the reason in auth_second_factor_events
        #[arg(long)]
        by: String,
        #[arg(long)]
        reason: String,
        /// Leave the password working, in an app that sends no link to a new one
        #[arg(long)]
        keep_password: bool,
    },
    /// Block an account: it signs out, and comes in by no door
    Block {
        email: String,
        /// Who does it, kept with the reason in auth_users
        #[arg(long)]
        by: String,
        #[arg(long)]
        reason: String,
    },
    /// Let a blocked account back
    Unblock {
        email: String,
        #[arg(long)]
        by: String,
    },
    /// The sign-in of each organization of the app (`rwfw docs sso`): see the providers they
    /// connected, and say which email domains are theirs
    OrgSso {
        #[command(subcommand)]
        what: OrgSsoCommands,
    },
    /// Manage SSO/OIDC providers
    Sso {
        #[command(subcommand)]
        what: SsoCommands,
    },
}

#[derive(Subcommand)]
enum OrgSsoCommands {
    /// The connections, with their issuer, the address of the callback and the domains
    List,
    /// Say that a domain is the organization's: its provider opens every account with an email there
    ConfirmDomain {
        /// The organization's id, as the app keeps it
        org: String,
        /// Such as acme.com; it does not cover branch.acme.com
        domain: String,
        /// The issuer you checked is the company's; refused when the connection has another
        #[arg(long)]
        issuer: String,
        /// Who confirms, kept with the domain
        #[arg(long)]
        by: String,
        /// Also when the app's administrators have an email there: the provider opens their
        /// accounts too
        #[arg(long)]
        with_admins: bool,
    },
    /// Take a domain out: nobody with an email there comes in by the company's sign-in any more
    RemoveDomain {
        org: String,
        domain: String,
        /// Who does it, for the log
        #[arg(long)]
        by: String,
    },
}

#[derive(Subcommand)]
enum SsoCommands {
    /// Add or update an OIDC SSO provider in this app
    Add {
        name: String,
        #[arg(long, value_enum, default_value = "oidc")]
        provider: commands::auth::SsoProviderKind,
        #[arg(long)]
        issuer_url: String,
        #[arg(long)]
        client_id_env: String,
        #[arg(long)]
        client_secret_env: String,
        #[arg(long)]
        display_name: Option<String>,
        #[arg(long)]
        redirect_base_url: Option<String>,
        #[arg(long, default_value = "openid profile email")]
        scopes: String,
        #[arg(long)]
        force: bool,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Dev => commands::dev::run().await?,
        Commands::Build => commands::build::run().await?,
        Commands::Migrate { what } => {
            let args = match what {
                None => vec!["migrate".to_string()],
                Some(MigrateCommands::Status) => vec!["migrate:status".to_string()],
                Some(MigrateCommands::Rollback { step, force }) => {
                    let mut args = vec!["migrate:rollback".to_string()];
                    if let Some(step) = step {
                        args.extend(["--step".to_string(), step.to_string()]);
                    }
                    if force {
                        args.push("--force".to_string());
                    }
                    args
                }
            };
            commands::migrate::run(&args).await?
        }
        Commands::Jobs { what, args } => {
            const WHAT: [&str; 8] = [
                "status", "list", "show", "retry", "cancel", "pause", "resume", "purge",
            ];
            if !WHAT.contains(&what.as_str()) {
                anyhow::bail!(
                    "`rwfw jobs {what}` is not a command; use {}",
                    WHAT.join(", ")
                );
            }
            let mut forwarded = vec![format!("jobs:{what}")];
            forwarded.extend(args);
            commands::migrate::run(&forwarded).await?
        }
        Commands::Schedule { what, args } => {
            const WHAT: [&str; 6] = ["list", "show", "run", "pause", "resume", "forget"];
            if !WHAT.contains(&what.as_str()) {
                anyhow::bail!(
                    "`rwfw schedule {what}` is not a command; use {}",
                    WHAT.join(", ")
                );
            }
            let mut forwarded = vec![format!("schedule:{what}")];
            forwarded.extend(args);
            commands::migrate::run(&forwarded).await?
        }
        Commands::Cache { what, args } => forward("cache", &["clear", "prune"], what, args).await?,
        Commands::Features { what, args } => {
            forward("features", &["list", "on", "off", "reset"], what, args).await?
        }
        Commands::Limits { what, args } => {
            forward("limits", &["show", "reset", "prune"], what, args).await?
        }
        Commands::Budgets { what, args } => {
            forward("budgets", &["show", "resume"], what, args).await?
        }
        Commands::Mail { what, args } => {
            forward("mail", &["list", "show", "retry", "send-test"], what, args).await?
        }
        Commands::Storage { what, args } => forward("storage", &["check"], what, args).await?,
        Commands::Authz { what, args } => {
            forward("authz", &["roles", "grant", "revoke"], what, args).await?
        }
        Commands::ApiTokens { what, args } => {
            forward("api-tokens", &["list", "revoke"], what, args).await?
        }
        Commands::Seed { what } => match what {
            Some(SeedCommands::Admin {
                name,
                email,
                password,
                update_password,
            }) => {
                commands::auth::create_admin(&name, &email, password.as_deref(), update_password)
                    .await?
            }
            None => commands::seed::run().await?,
        },
        Commands::New { what } => match what {
            NewCommands::App {
                name,
                example,
                database,
                tauri,
                rwfw_path,
                rwfw_version,
                rwfw_git,
                rwfw_tag,
            } => commands::new_app::run(
                &name,
                example,
                database,
                tauri,
                rwfw_path.as_deref(),
                rwfw_version.as_deref(),
                rwfw_git.as_deref(),
                rwfw_tag.as_deref(),
            )?,
            NewCommands::Example {
                name,
                example,
                database,
                tauri,
                rwfw_path,
                rwfw_version,
                rwfw_git,
                rwfw_tag,
            } => commands::new_app::run(
                &name,
                example,
                database,
                tauri,
                rwfw_path.as_deref(),
                rwfw_version.as_deref(),
                rwfw_git.as_deref(),
                rwfw_tag.as_deref(),
            )?,
            NewCommands::Module { name } => commands::new_module::run(&name).await?,
        },
        Commands::Generate { what } => match what {
            GenerateCommands::Model {
                name,
                module,
                fields,
            } => commands::generate::run_model(&name, &module, fields.as_deref()).await?,
            GenerateCommands::Scaffold {
                name,
                module,
                fields,
            } => commands::generate::run_scaffold(&name, &module, &fields).await?,
            GenerateCommands::Migration { name, module } => {
                commands::generate::run_migration(&name, &module)?
            }
        },
        Commands::Rbac { what } => match what {
            RbacCommands::ListPermissions => commands::rbac::list_permissions().await?,
            RbacCommands::ListRoles => commands::rbac::list_roles().await?,
            RbacCommands::CreateRole { name, description } => {
                commands::rbac::create_role(&name, &description).await?
            }
            RbacCommands::Grant { role, permission } => {
                commands::rbac::grant(&role, &permission).await?
            }
            RbacCommands::Assign { email, role } => commands::rbac::assign(&email, &role).await?,
        },
        Commands::Docs { topic, path } => commands::docs::run(topic.as_deref(), path)?,
        Commands::Agents { what } => match what {
            AgentsCommands::Sync { dir } => commands::agents::run(dir.as_deref())?,
        },
        Commands::Vendor { what } => match what {
            VendorCommands::Add { package, file, web } => {
                commands::vendor::add(&package, file.as_deref(), web.as_deref()).await?
            }
            VendorCommands::Remove { package, web } => {
                commands::vendor::remove(&package, web.as_deref())?
            }
            VendorCommands::Verify { remote, web } => {
                commands::vendor::verify(remote, web.as_deref()).await?
            }
        },
        Commands::Auth { what } => match what {
            AuthCommands::CreateAdmin {
                name,
                email,
                password,
                update_password,
            } => {
                commands::auth::create_admin(&name, &email, password.as_deref(), update_password)
                    .await?
            }
            AuthCommands::SendReset { email } => {
                commands::migrate::run(&["auth:send-reset".to_string(), email]).await?
            }
            AuthCommands::ConfirmEmail { email } => {
                commands::migrate::run(&["auth:confirm-email".to_string(), email]).await?
            }
            AuthCommands::ResetSecondFactor {
                email,
                by,
                reason,
                keep_password,
            } => {
                let mut args = vec!["auth:reset-second-factor".to_string(), email];
                args.extend(["--by".to_string(), by, "--reason".to_string(), reason]);
                if keep_password {
                    args.push("--keep-password".to_string());
                }
                commands::migrate::run(&args).await?
            }
            AuthCommands::Block { email, by, reason } => {
                let mut args = vec!["auth:block".to_string(), email];
                args.extend(["--by".to_string(), by, "--reason".to_string(), reason]);
                commands::migrate::run(&args).await?
            }
            AuthCommands::Unblock { email, by } => {
                let args = ["auth:unblock".to_string(), email, "--by".to_string(), by];
                commands::migrate::run(&args).await?
            }
            AuthCommands::OrgSso { what } => {
                let args = match what {
                    OrgSsoCommands::List => vec!["list".to_string()],
                    OrgSsoCommands::ConfirmDomain {
                        org,
                        domain,
                        issuer,
                        by,
                        with_admins,
                    } => {
                        let mut args = vec!["confirm-domain".to_string(), org, domain];
                        args.extend(["--issuer".to_string(), issuer, "--by".to_string(), by]);
                        if with_admins {
                            args.push("--with-admins".to_string());
                        }
                        args
                    }
                    OrgSsoCommands::RemoveDomain { org, domain, by } => {
                        vec!["remove-domain".to_string(), org, domain, "--by".into(), by]
                    }
                };
                let command = std::iter::once("auth:org-sso".to_string());
                commands::migrate::run(&command.chain(args).collect::<Vec<_>>()).await?
            }
            AuthCommands::Sso { what } => match what {
                SsoCommands::Add {
                    name,
                    provider,
                    issuer_url,
                    client_id_env,
                    client_secret_env,
                    display_name,
                    redirect_base_url,
                    scopes,
                    force,
                } => commands::auth::sso_add(commands::auth::SsoAddInput {
                    name,
                    provider,
                    issuer_url,
                    client_id_env,
                    client_secret_env,
                    display_name,
                    redirect_base_url,
                    scopes,
                    force,
                })?,
            },
        },
    }

    Ok(())
}

/// Hand `rwfw <group> <what> ..` to the app's binary as `__rwfw <group>:<what> ..`.
async fn forward(
    group: &str,
    known: &[&str],
    what: String,
    args: Vec<String>,
) -> anyhow::Result<()> {
    if !known.contains(&what.as_str()) {
        anyhow::bail!(
            "`rwfw {group} {what}` is not a command; use {}",
            known.join(", ")
        );
    }
    let mut forwarded = vec![format!("{group}:{what}")];
    forwarded.extend(args);
    commands::migrate::run(&forwarded).await
}
