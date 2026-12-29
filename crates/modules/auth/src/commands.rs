//! The support commands of mod-auth, run as `rwfw auth <command>` (`<app> __rwfw auth:<command>`)
//! with the app's config and database, and the boot's count of the accounts the confirmation
//! leaves out.

use std::io::Write;

use rwfw_core::app::AppState;
use rwfw_core::auth::EmailConfirmation;
use rwfw_core::jobs::Enqueued;
use rwfw_core::module::{CommandContext, ModuleCommand};
use rwfw_core::sql::{Sql, sql};
use sea_orm::{ConnectionTrait, TransactionTrait};

use crate::accounts::{self, Block, Proof};
use crate::config::AuthConfig;
use crate::jobs::{LinkRequest, Request};
use crate::org_sso::{self, OrgSsoError};
use crate::second_factor::{self, Reset, ResetError};
use crate::tokens::{self, Purpose};

pub fn commands() -> Vec<ModuleCommand> {
    vec![
        ModuleCommand {
            name: "send-reset",
            usage: "<email>",
            about: "Queue a password reset link to an account; nobody sees the password",
            run: |ctx| Box::pin(send_reset(ctx)),
        },
        ModuleCommand {
            name: "confirm-email",
            usage: "<email>",
            about: "Confirm an account's email, for whom the link does not reach; signs it out",
            run: |ctx| Box::pin(confirm_email(ctx)),
        },
        ModuleCommand {
            name: "reset-second-factor",
            usage: "<email> --by <who> --reason <why> [--keep-password]",
            about: "Take the second factor out, for whom lost the phone and the recovery codes",
            run: |ctx| Box::pin(reset_second_factor(ctx)),
        },
        ModuleCommand {
            name: "block",
            usage: "<email> --by <who> --reason <why>",
            about: "Block an account: it signs out, and comes in by no door",
            run: |ctx| Box::pin(block(ctx)),
        },
        ModuleCommand {
            name: "unblock",
            usage: "<email> --by <who>",
            about: "Let a blocked account back",
            run: |ctx| Box::pin(unblock(ctx)),
        },
        ModuleCommand {
            name: "org-sso",
            usage: "list | confirm-domain <org> <domain> --issuer <issuer> --by <who> [--with-admins] | remove-domain <org> <domain> --by <who>",
            about: "The sign-in of each organization: its provider and the domains it speaks for",
            run: |ctx| Box::pin(org_sso_command(ctx)),
        },
    ]
}

fn auth_config(ctx: &CommandContext) -> anyhow::Result<std::sync::Arc<AuthConfig>> {
    match ctx.get::<AuthConfig>() {
        Ok(config) => Ok(config),
        Err(_) => Ok(std::sync::Arc::new(AuthConfig::read(ctx.config())?)),
    }
}

fn one_email(ctx: &CommandContext, command: &str) -> anyhow::Result<String> {
    match ctx.args() {
        [email] => Ok(email.clone()),
        _ => anyhow::bail!("usage: rwfw auth {command} <email>"),
    }
}

/// `rwfw auth send-reset <email>`: the support request, with a key of its own and outside the
/// limit of mails to an address.
async fn send_reset(ctx: &mut CommandContext) -> anyhow::Result<()> {
    let email = one_email(ctx, "send-reset")?;
    let config = auth_config(ctx)?;
    if !config.password_reset {
        anyhow::bail!("auth.password_reset is off: turn it on to send reset links");
    }
    let Some(account) = accounts::find(ctx.db(), &email).await? else {
        anyhow::bail!("no account uses {email}");
    };
    let masked = accounts::masked(&account.email);
    if account.blocked {
        anyhow::bail!("the account of {masked} is blocked: rwfw auth unblock lets it back");
    }
    if !account.has_password() && !config.password_reset_for_sso {
        let identities = org_sso::ways_in(ctx.db(), &config, &account).await?;
        if !identities.is_empty() {
            let providers: Vec<String> = identities
                .into_iter()
                .map(|identity| identity.provider)
                .collect();
            let names = org_sso::provider_names(ctx.db(), &config, &providers).await?;
            if !names.is_empty() {
                let names = names.join(", ");
                anyhow::bail!(
                    "{masked} signs in only through SSO ({names}): turn \
                     auth.password_reset_for_sso on to give it a password"
                );
            }
        }
    }
    let request = LinkRequest::new(
        ctx.config(),
        Request::PasswordReset {
            email: account.email.clone(),
            support: true,
        },
    );
    let id = match ctx.jobs().enqueue_in(ctx.db(), request).await? {
        Enqueued::New(id) | Enqueued::Duplicate(id) | Enqueued::Merged(id) => id,
        Enqueued::Throttled { until } => anyhow::bail!(
            "a reset link for {masked} was queued less than a minute ago; try again after {until}"
        ),
        other => anyhow::bail!("the request for {masked} did not go in: {other:?}"),
    };
    writeln!(
        ctx.out(),
        "Queued a reset link for {masked} (job {id}); the worker sends it."
    )?;
    Ok(())
}

/// `rwfw auth confirm-email <email>`: the mark, and the rule of the identities and of the
/// sessions. A command has no bus: it writes `credentials_changed_at` only.
async fn confirm_email(ctx: &mut CommandContext) -> anyhow::Result<()> {
    let email = one_email(ctx, "confirm-email")?;
    let Some(account) = accounts::find(ctx.db(), &email).await? else {
        anyhow::bail!("no account uses {email}");
    };
    let masked = accounts::masked(&account.email);
    if account.verified {
        writeln!(ctx.out(), "{masked} is already confirmed; nothing changed.")?;
        return Ok(());
    }
    let txn = ctx.db().begin().await?;
    if accounts::lock(&txn, account.id).await?.is_none() {
        anyhow::bail!("the account of {masked} went away");
    }
    tokens::forget_purpose(&txn, account.id, Purpose::EmailConfirmation).await?;
    accounts::proved(&txn, account.id, Proof::default()).await?;
    txn.commit().await?;
    writeln!(
        ctx.out(),
        "Confirmed the email of {masked}; its sessions were signed out."
    )?;
    Ok(())
}

/// `rwfw auth reset-second-factor <email> --by <who> --reason <why>`: [`second_factor::reset`]. A
/// command has no bus: it writes `credentials_changed_at` only.
async fn reset_second_factor(ctx: &mut CommandContext) -> anyhow::Result<()> {
    let (mut email, mut by, mut why, mut keep) = (None, None, None, false);
    let mut args = ctx.args().iter().cloned();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--by" => by = args.next(),
            "--reason" => why = args.next(),
            "--keep-password" => keep = true,
            _ if email.is_none() && !arg.starts_with('-') => email = Some(arg),
            _ => anyhow::bail!("unknown argument {arg}"),
        }
    }
    let (Some(email), Some(by), Some(why)) = (email, by, why) else {
        anyhow::bail!(
            "usage: rwfw auth reset-second-factor <email> --by <who> --reason <why> \
             [--keep-password]"
        );
    };
    let config = auth_config(ctx)?;
    let Some(account) = accounts::find(ctx.db(), &email).await? else {
        anyhow::bail!("no account uses {email}");
    };
    let masked = accounts::masked(&account.email);
    let mut reset = Reset::by(by, why);
    if keep {
        reset = reset.keep_password();
    }
    let txn = ctx.db().begin().await?;
    match second_factor::release(ctx.config(), &config, ctx.jobs(), &txn, account.id, &reset).await
    {
        Ok(()) => {}
        Err(ResetError::NoLink) => anyhow::bail!(
            "{masked} has a password, and the app sends no link to a new one \
             (auth.password_reset or auth.invites): add --keep-password to leave it as it is"
        ),
        Err(error) => anyhow::bail!("{masked}: {error}"),
    }
    txn.commit().await?;
    let password = match (account.has_password() && !keep, account.blocked) {
        (true, false) => " Its password stopped working, and the mail has the link to a new one.",
        (true, true) => {
            " Its password stopped working. The account is blocked, so no mail goes: after \
             auth unblock, send the link with auth send-reset."
        }
        (false, _) => "",
    };
    writeln!(
        ctx.out(),
        "Took the second factor of {masked} out; its sessions and API tokens stopped.{password}"
    )?;
    Ok(())
}

/// `<email>` and the flags `names`, each with its value and all of them asked for.
fn email_and<const N: usize>(
    ctx: &CommandContext,
    names: [&str; N],
    usage: &str,
) -> anyhow::Result<(String, [String; N])> {
    let mut email = None;
    let mut values: [Option<String>; N] = std::array::from_fn(|_| None);
    let mut args = ctx.args().iter().cloned();
    while let Some(arg) = args.next() {
        match names.iter().position(|name| *name == arg) {
            Some(at) => values[at] = args.next(),
            None if email.is_none() && !arg.starts_with('-') => email = Some(arg),
            None => anyhow::bail!("unknown argument {arg}"),
        }
    }
    match (email, values.iter().all(Option::is_some)) {
        (Some(email), true) => Ok((email, values.map(Option::unwrap_or_default))),
        _ => anyhow::bail!("usage: rwfw auth {usage}"),
    }
}

/// `rwfw auth block <email> --by <who> --reason <why>`: [`accounts::block`]. A command has no bus: a
/// page that is open stops at its next check (`streams.recheck_secs`), and no click passes.
async fn block(ctx: &mut CommandContext) -> anyhow::Result<()> {
    let usage = "block <email> --by <who> --reason <why>";
    let (email, [by, why]) = email_and(ctx, ["--by", "--reason"], usage)?;
    let Some(account) = accounts::find(ctx.db(), &email).await? else {
        anyhow::bail!("no account uses {email}");
    };
    let masked = accounts::masked(&account.email);
    let txn = ctx.db().begin().await?;
    let blocked = crate::blocking::shut(&txn, account.id, &Block::by(by, why))
        .await
        .map_err(|error| anyhow::anyhow!("{masked}: {error}"))?;
    txn.commit().await?;
    match blocked {
        true => writeln!(
            ctx.out(),
            "Blocked {masked}; its sessions, links and personal API tokens stopped."
        )?,
        false => writeln!(ctx.out(), "{masked} is blocked already; nothing changed.")?,
    }
    Ok(())
}

/// `rwfw auth unblock <email> --by <who>`: [`accounts::unblock`].
async fn unblock(ctx: &mut CommandContext) -> anyhow::Result<()> {
    let (email, [by]) = email_and(ctx, ["--by"], "unblock <email> --by <who>")?;
    let Some(account) = accounts::find(ctx.db(), &email).await? else {
        anyhow::bail!("no account uses {email}");
    };
    let masked = accounts::masked(&account.email);
    let txn = ctx.db().begin().await?;
    let back = accounts::unblock(&txn, account.id, &by)
        .await
        .map_err(|error| anyhow::anyhow!("{masked}: {error}"))?;
    txn.commit().await?;
    match back {
        true => writeln!(ctx.out(), "Let {masked} back; it signs in as before.")?,
        false => writeln!(ctx.out(), "{masked} is not blocked; nothing changed.")?,
    }
    Ok(())
}

/// `rwfw auth org-sso <what>`.
async fn org_sso_command(ctx: &mut CommandContext) -> anyhow::Result<()> {
    if !auth_config(ctx)?.org_sso_on() {
        anyhow::bail!("auth.org_sso is off in the app's config");
    }
    let args = ctx.args().to_vec();
    let mut rest = args.iter().skip(1);
    let (mut names, mut issuer, mut by, mut with_admins) = (Vec::new(), None, None, false);
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--issuer" => issuer = rest.next(),
            "--by" => by = rest.next(),
            "--with-admins" => with_admins = true,
            _ if arg.starts_with('-') => anyhow::bail!("unknown argument {arg}"),
            _ => names.push(arg.as_str()),
        }
    }
    match (
        args.first().map(String::as_str),
        names.as_slice(),
        issuer,
        by,
    ) {
        (Some("list"), [], None, None) => list_connections(ctx).await,
        (Some("confirm-domain"), [org, domain], Some(issuer), Some(by)) => {
            confirm_domain(ctx, org, domain, issuer, by, with_admins).await
        }
        (Some("remove-domain"), [org, domain], None, Some(by)) => {
            remove_domain(ctx, org, domain, by).await
        }
        _ => anyhow::bail!(
            "usage: rwfw auth org-sso list\n       \
             rwfw auth org-sso confirm-domain <org> <domain> --issuer <issuer> --by <who> \
             [--with-admins]\n       \
             rwfw auth org-sso remove-domain <org> <domain> --by <who>"
        ),
    }
}

async fn list_connections(ctx: &mut CommandContext) -> anyhow::Result<()> {
    let config = auth_config(ctx)?;
    let all = org_sso::all(ctx.db(), &config).await?;
    if all.is_empty() {
        writeln!(ctx.out(), "No organization connected its provider.")?;
    }
    for connection in all {
        writeln!(
            ctx.out(),
            "{}  {}\n  issuer:    {}\n  callback:  {}",
            connection.org,
            connection.name,
            connection.issuer,
            connection.callback_url
        )?;
        if connection.domains.is_empty() {
            writeln!(ctx.out(), "  no domain confirmed: nobody comes in by it")?;
        }
        for domain in &connection.domains {
            writeln!(
                ctx.out(),
                "  {}  confirmed by {} at {}",
                domain.domain,
                domain.confirmed_by,
                domain.confirmed_at.format("%Y-%m-%d %H:%M UTC")
            )?;
        }
    }
    Ok(())
}

/// [`org_sso::confirm_domain`], and what it opens: the issuer that now speaks for the domain, and
/// how many accounts are there already. One of the app's administrators among them stops it,
/// without `--with-admins`: the company's provider would open that account too.
async fn confirm_domain(
    ctx: &mut CommandContext,
    org: &str,
    domain: &str,
    issuer: &str,
    by: &str,
    with_admins: bool,
) -> anyhow::Result<()> {
    let txn = ctx.db().begin().await?;
    let (accounts, admins) = org_sso::accounts_at(&txn, domain)
        .await
        .map_err(|error| anyhow::anyhow!("{org}, {domain}: {error}"))?;
    if admins > 0 && !with_admins {
        anyhow::bail!(
            "{admins} of the accounts at {domain} have the role admin, and the provider at {issuer} \
             would open them: nothing changed. Give them another email, or say --with-admins"
        );
    }
    match org_sso::confirm_domain(&txn, org, domain, issuer, by).await {
        Ok(()) => {}
        Err(OrgSsoError::OtherIssuer) => anyhow::bail!(
            "the connection of {org} has another issuer than {issuer}: see it with \
             rwfw auth org-sso list, and make sure it is the company's"
        ),
        Err(error) => anyhow::bail!("{org}, {domain}: {error}"),
    }
    txn.commit().await?;
    writeln!(
        ctx.out(),
        "Confirmed {domain} for {org}. The provider at {issuer} now opens every account with an \
         email there: {accounts} today."
    )?;
    Ok(())
}

/// [`org_sso::remove_domain`]. A command has no bus: a page that is open stops at its next check.
async fn remove_domain(
    ctx: &mut CommandContext,
    org: &str,
    domain: &str,
    by: &str,
) -> anyhow::Result<()> {
    if by.trim().is_empty() {
        anyhow::bail!("say who does it: --by <who>");
    }
    let txn = ctx.db().begin().await?;
    let gone = org_sso::drop_domain(&txn, org, domain)
        .await
        .map_err(|error| anyhow::anyhow!("{org}, {domain}: {error}"))?;
    txn.commit().await?;
    let Some(gone) = gone else {
        writeln!(
            ctx.out(),
            "{domain} is not confirmed for {org}; nothing changed."
        )?;
        return Ok(());
    };
    tracing::info!(org = %org, domain = %domain, by = %by, "A domain was taken out by command");
    writeln!(
        ctx.out(),
        "Took {domain} out of {org}. Nobody with an email there comes in by the company's \
         sign-in any more; {} accounts lost that way in, and stay.",
        gone.len()
    )?;
    Ok(())
}

/// The roles of `auth.second_factor.required_roles` the app does not have: a name with a typo asks
/// nothing of anybody.
pub(crate) async fn warn_unknown_roles(state: &AppState) {
    let rules = state.second_factor();
    if !rules.enabled() {
        return;
    }
    for role in rules.required_roles().iter().filter(|role| *role != "*") {
        let found = sql!("SELECT 1 AS found FROM auth_roles WHERE name = {role}")
            .optional(&state.db)
            .await;
        match found {
            Ok(Some(_)) => {}
            Ok(None) => tracing::warn!(
                "auth.second_factor.required_roles has {role:?}, and the app has no such role: \
                 nobody is asked for a second factor by it"
            ),
            Err(error) => tracing::warn!(error = %error, "Failed to read the roles"),
        }
    }
}

/// Past this many, the count says "more than".
const COUNT_CAP: i64 = 10_000;

/// With the confirmation on, in the process that runs the worker, once per boot: how many
/// accounts the confirmation leaves out. The migration does not mark the old accounts (UPGRADING).
pub(crate) async fn warn_unconfirmed(state: &AppState) {
    if state.email_confirmation() == EmailConfirmation::Off || !state.role().runs_jobs() {
        return;
    }
    match unconfirmed_accounts(&state.db).await {
        Ok((with_password, sso_only)) => {
            if with_password > 0 {
                tracing::warn!(
                    "{} accounts with a password have no confirmed email: see UPGRADING",
                    counted(with_password)
                );
            }
            if sso_only > 0 {
                tracing::warn!(
                    "{} accounts sign in only through a provider that does not confirm email",
                    counted(sso_only)
                );
            }
        }
        Err(error) => tracing::warn!(error = %error, "Failed to count the unconfirmed accounts"),
    }
}

fn counted(n: i64) -> String {
    if n > COUNT_CAP {
        format!("more than {COUNT_CAP}")
    } else {
        n.to_string()
    }
}

/// What the boot counts, each up to 10 001: the accounts with a password, without the mark and
/// without a live confirmation link; and those without a password and without the mark whose
/// identities are all of providers that did not confirm the email.
pub async fn unconfirmed_accounts(db: &impl ConnectionTrait) -> anyhow::Result<(i64, i64)> {
    let now = Sql::now();
    let cap = COUNT_CAP + 1;
    let yes = true;
    let with_password = sql!(
        "SELECT COUNT(*) AS n FROM (SELECT 1 AS one FROM auth_users u \
         WHERE u.password_hash IS NOT NULL AND u.email_verified_at IS NULL \
         AND NOT EXISTS (SELECT 1 FROM auth_tokens t WHERE t.user_id = u.id \
         AND t.purpose = 'email_confirmation' AND t.expires_at > {now}) \
         LIMIT {cap}) counted"
    )
    .one(db)
    .await?
    .try_get::<i64>("", "n")?;
    let sso_only = sql!(
        "SELECT COUNT(*) AS n FROM (SELECT 1 AS one FROM auth_users u \
         WHERE u.password_hash IS NULL AND u.email_verified_at IS NULL \
         AND EXISTS (SELECT 1 FROM auth_oauth_identities i WHERE i.user_id = u.id) \
         AND NOT EXISTS (SELECT 1 FROM auth_oauth_identities i WHERE i.user_id = u.id \
         AND i.email_verified = {yes}) \
         LIMIT {cap}) counted"
    )
    .one(db)
    .await?
    .try_get::<i64>("", "n")?;
    Ok((with_password, sso_only))
}
