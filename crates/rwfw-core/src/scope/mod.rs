//! Tenant scope (R17): what a transaction may see of the tables with row-level security.
//!
//! - A [`Scope`] carries the tenant, the user and the app's own keys (`app.*`). In a Postgres
//!   transaction they become `rwfw.tenant_id`, `rwfw.user_id` and the `app.*` settings, which the
//!   policies read through `rwfw_tenant_id()`, `rwfw_user_id()` and `rwfw_setting('app.x')`.
//! - A table protected with `SELECT rwfw_protect('items', 'vault_id')` shows nothing to a
//!   transaction without a scope, and refuses its writes. Code that crosses tenants asks for it
//!   in writing: [`Scope::unscoped`], a transaction that acts as the role `rwfw_unscoped_role()`
//!   names, which the policy `rwfw_unscoped` lets see every row.
//! - In a handler, [`ScopedDb`] runs in the request's transaction, with the scope the app's
//!   resolver gave ([`ScopeResolver`], registered with `RwfwApp::scope`). Outside a request,
//!   [`Scope::begin`] opens a transaction with the scope.
//! - The app connects as `database.runtime_role`, a role without superuser, because a superuser
//!   ignores row-level security. The boot refuses what would switch the policies off.
//!
//! SQLite has no row-level security: there the scope reaches the resolver and the code, not
//! the database. The guide is `docs/TENANCY.md` (`rwfw docs tenancy`).

pub(crate) mod check;
mod request;
pub(crate) mod resolver;
pub(crate) mod role;

mod transaction;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::{self, Display};

use sea_orm::{ConnectionTrait, DatabaseBackend, DbErr, TransactionTrait};

use crate::sql::{Sql, sql};

pub(crate) use request::{
    RequestSlot, Scoping, resolve, resolve_ahead, resolved_tenant, scope_middleware, scoped_db,
};
pub use request::{Rollback, ScopedDb};
pub use resolver::{
    Checked, FromHeader, FromPath, FromUser, ScopeResolver, TenantCheck, UserLookup, from_header,
    from_path, from_user,
};
pub use transaction::ScopedTransaction;

/// The Postgres setting with the tenant: `rwfw_tenant_id()` reads it.
pub const TENANT_SETTING: &str = "rwfw.tenant_id";
/// The Postgres setting with the user: `rwfw_user_id()` reads it.
pub const USER_SETTING: &str = "rwfw.user_id";

/// What a transaction may see: a tenant, a user and the app's keys, each optional, or
/// everything ([`Scope::unscoped`]).
///
/// ```ignore
/// let scope = Scope::new().tenant(account_id).user(user.id).set("app.condominio", condominio);
/// let tx = scope.begin(&state.db).await?;
/// ```
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Scope {
    tenant: Option<String>,
    user: Option<String>,
    /// `Cow`, because a job's scope comes back from its row ([`Scope::restore`]).
    values: BTreeMap<Cow<'static, str>, String>,
    unscoped: Option<&'static str>,
    /// Who a guest's upload tickets belong to ([`ticket_owner`](Self::ticket_owner)). It goes
    /// neither to the database nor to a job.
    guest: Option<String>,
    /// Whoever asks is only the guest ([`guest_only`](Self::guest_only)).
    guest_only: bool,
}

impl Scope {
    /// A scope with nothing: the protected tables show no row until a tenant or a user is set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Every row of every protected table, for code that crosses tenants: a worker that claims
    /// jobs, an admin page, a webhook that finds the account. The reason goes to the log (debug,
    /// target `rwfw::scope`) each time a transaction opens with it, and a grep finds every use.
    ///
    /// On Postgres the transaction acts as the role `rwfw_unscoped_role()` names (`current_user`
    /// shows it), which `rwfw_enable` and `rwfw_protect` made. Before any table was protected
    /// there is no such role, and the transaction acts as the app's role.
    #[track_caller]
    pub fn unscoped(reason: &'static str) -> Self {
        assert!(
            !reason.trim().is_empty(),
            "Scope::unscoped needs a reason, such as \"worker: claim jobs\""
        );
        Self {
            unscoped: Some(reason),
            ..Self::default()
        }
    }

    /// The tenant, as its text: a `Uuid` goes in the form Postgres reads.
    pub fn tenant(mut self, id: impl Display) -> Self {
        self.tenant = Some(id.to_string());
        self
    }

    /// The user, as its text.
    pub fn user(mut self, id: impl Display) -> Self {
        self.user = Some(id.to_string());
        self
    }

    /// Let whoever asks in by their guest's grant alone (R34): for a resolver of the app whose
    /// `auth.grants()` has one in the tenant, when nobody is signed in or the account is no member.
    /// An account that is signed in is then not there for the request, so a role it still has in
    /// the tenant does not answer.
    pub fn guest_only(mut self) -> Self {
        self.guest_only = true;
        self.user = None;
        self
    }

    /// One of the app's keys, `app.` and a name of `a-z`, `0-9` and `_`: a policy reads it with
    /// `rwfw_setting('app.condominio')`. Panics on another key, like a malformed route.
    #[track_caller]
    pub fn set(mut self, key: &'static str, value: impl Display) -> Self {
        assert!(
            is_app_key(key),
            "Scope::set: `{key}` is not an app key; app keys look like `app.condominio`"
        );
        self.values.insert(Cow::Borrowed(key), value.to_string());
        self
    }

    /// A scope from what a job's row keeps: the tenant (`''` for none), the user and the app's
    /// keys. A key that is not an app key is an error, which makes the job dead.
    pub(crate) fn restore(
        tenant: &str,
        user: Option<&str>,
        values: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Scope, String> {
        let mut scope = Scope::new();
        if !tenant.is_empty() {
            scope.tenant = Some(tenant.to_string());
        }
        scope.user = user.map(str::to_string);
        for (key, value) in values {
            if !is_app_key(&key) {
                return Err(format!(
                    "the job's scope has `{key}`, which is not an app key"
                ));
            }
            scope.values.insert(Cow::Owned(key), value);
        }
        Ok(scope)
    }

    /// The app's keys and their values, for a job's row.
    pub(crate) fn values(&self) -> impl Iterator<Item = (&str, &str)> {
        self.values
            .iter()
            .map(|(key, value)| (key.as_ref(), value.as_str()))
    }

    pub fn tenant_id(&self) -> Option<&str> {
        self.tenant.as_deref()
    }

    pub fn user_id(&self) -> Option<&str> {
        self.user.as_deref()
    }

    /// The request is a guest's, and `owner` names them for the upload tickets.
    pub(crate) fn of_guest(mut self, owner: String) -> Self {
        self.guest = Some(owner);
        self
    }

    /// The request is an API token's: in the token's tenant, with nobody as the user. The app's own
    /// keys stay as its resolver set them.
    pub(crate) fn of_token(mut self, tenant: Option<&str>, owner: String) -> Self {
        self.tenant = tenant.map(str::to_string);
        self.user = None;
        self.guest = Some(owner);
        self.guest_only = false;
        self
    }

    pub(crate) fn is_guest_only(&self) -> bool {
        self.guest_only
    }

    /// Whose an upload ticket is: the user, else the guest or the API token.
    pub(crate) fn ticket_owner(&self) -> Option<&str> {
        self.user.as_deref().or(self.guest.as_deref())
    }

    /// The value of one of the app's keys.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(String::as_str)
    }

    pub fn is_unscoped(&self) -> bool {
        self.unscoped.is_some()
    }

    /// The reason given to [`Scope::unscoped`].
    pub fn unscoped_reason(&self) -> Option<&'static str> {
        self.unscoped
    }

    /// Open a transaction with this scope, set up on Postgres: a [`ScopedTransaction`], which
    /// derefs to the sea-orm transaction and knows its scope, so a job enqueued in it runs with
    /// it. Dropping it without `commit` rolls it back, as with `db.begin()`.
    ///
    /// On a transaction it opens a savepoint, where this scope replaces the outer one. A rollback
    /// of the savepoint brings the outer scope back; a commit keeps this one until the outer
    /// transaction ends, as Postgres does with `SET LOCAL`.
    pub async fn begin<C>(&self, db: &C) -> Result<ScopedTransaction, DbErr>
    where
        C: TransactionTrait + ConnectionTrait,
    {
        let tx = db.begin().await?;
        self.apply(&tx).await?;
        Ok(ScopedTransaction::new(tx, self.clone()))
    }

    /// Put this scope in the transaction `tx` is in. No-op outside Postgres.
    pub(crate) async fn apply(&self, tx: &impl ConnectionTrait) -> Result<(), DbErr> {
        if let Some(reason) = self.unscoped {
            tracing::debug!(target: "rwfw::scope", reason, "transaction without a tenant scope");
        }
        if tx.get_database_backend() != DatabaseBackend::Postgres {
            return Ok(());
        }
        match self.settings().execute(tx).await {
            Ok(_) => Ok(()),
            Err(error) if error.to_string().contains("permission denied to set role") => {
                Err(DbErr::Custom(format!(
                    "{error}; Scope::unscoped acts as the role rwfw_unscoped_role() names, and \
                     the login of the connection needs it: run as a database admin \
                     `GRANT <that role> TO <the login>` (docs/TENANCY.md)"
                )))
            }
            Err(error) => Err(error),
        }
    }

    /// One `SELECT set_config(..), ..` for every setting. The tenant and the user always go,
    /// empty when unset, so a savepoint never keeps the values of the transaction around it. An
    /// unscoped scope also switches the role, when the role exists.
    fn settings(&self) -> Sql {
        let tenant = self.tenant.clone().unwrap_or_default();
        let user = self.user.clone().unwrap_or_default();
        let mut parts = vec![
            sql!("set_config({TENANT_SETTING}, {tenant}, true)"),
            sql!("set_config({USER_SETTING}, {user}, true)"),
        ];
        for (key, value) in &self.values {
            let key = key.to_string();
            parts.push(sql!("set_config({key}, {value}, true)"));
        }
        if self.unscoped.is_some() {
            parts.push(sql!(
                "(SELECT set_config('role', r.rolname::text, true) FROM pg_roles r
                  WHERE r.rolname = public.rwfw_unscoped_role())"
            ));
        }
        let list = Sql::join(parts, ", ");
        sql!("SELECT {list}")
    }

    /// Which parts are set, without values: for messages and logs.
    pub(crate) fn summary(&self) -> String {
        if self.unscoped.is_some() {
            return "unscoped".into();
        }
        let set = |value: bool| if value { "set" } else { "unset" };
        let mut summary = format!(
            "tenant {}, user {}",
            set(self.tenant.is_some()),
            set(self.user.is_some())
        );
        for key in self.values.keys() {
            summary.push_str(", ");
            summary.push_str(key);
        }
        summary
    }
}

/// The tenant and the user show; the values of the app's keys do not, as they may be secret.
impl fmt::Debug for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("Scope");
        if let Some(reason) = self.unscoped {
            debug.field("unscoped", &reason);
        }
        debug
            .field("tenant", &self.tenant)
            .field("user", &self.user)
            .field("guest_only", &self.guest_only)
            .field("keys", &self.values.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// `app.` followed by a name Postgres takes for a setting: `[a-z_][a-z0-9_]*`.
fn is_app_key(key: &str) -> bool {
    let Some(name) = key.strip_prefix("app.") else {
        return false;
    };
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scope_keeps_what_it_was_given() {
        let scope = Scope::new()
            .tenant(uuid::Uuid::nil())
            .user(7)
            .set("app.condominio", "c-1");
        assert_eq!(
            scope.tenant_id(),
            Some("00000000-0000-0000-0000-000000000000")
        );
        assert_eq!(scope.user_id(), Some("7"));
        assert_eq!(scope.get("app.condominio"), Some("c-1"));
        assert_eq!(scope.get("app.other"), None);
        assert!(!scope.is_unscoped());
        assert_eq!(scope.summary(), "tenant set, user set, app.condominio");

        let all = Scope::unscoped("worker: claim jobs");
        assert!(all.is_unscoped());
        assert_eq!(all.unscoped_reason(), Some("worker: claim jobs"));
        assert_eq!(all.summary(), "unscoped");
        assert_eq!(Scope::new().summary(), "tenant unset, user unset");
    }

    #[test]
    fn app_keys_are_app_dot_a_name() {
        for key in ["app.condominio", "app._x", "app.a1_b2"] {
            assert!(is_app_key(key), "{key}");
        }
        for key in [
            "condominio",
            "app.",
            "app.1x",
            "app.Upper",
            "app.a-b",
            "app.a.b",
            "rwfw.tenant_id",
            "statement_timeout",
        ] {
            assert!(!is_app_key(key), "{key}");
        }
    }

    #[test]
    #[should_panic(expected = "Scope::set: `condominio` is not an app key")]
    fn another_key_panics_with_the_message() {
        let _ = Scope::new().set("condominio", 1);
    }

    #[test]
    #[should_panic(expected = "Scope::unscoped needs a reason")]
    fn unscoped_needs_a_reason() {
        let _ = Scope::unscoped(" ");
    }

    #[test]
    fn debug_shows_the_ids_and_the_key_names_but_not_their_values() {
        let scope = Scope::new()
            .tenant("t-1")
            .user("u-1")
            .set("app.secret", "hunter2");
        let debug = format!("{scope:?}");
        assert!(debug.contains("t-1") && debug.contains("u-1"), "{debug}");
        assert!(debug.contains("app.secret"), "{debug}");
        assert!(!debug.contains("hunter2"), "{debug}");
    }

    #[test]
    fn the_settings_go_in_one_statement_with_the_values_as_parameters() {
        let statement = Scope::new()
            .tenant("t-1")
            .set("app.condominio", "c'1")
            .settings()
            .statement(DatabaseBackend::Postgres)
            .unwrap();
        assert_eq!(
            statement.sql,
            "SELECT set_config($1, $2, true), set_config($3, $4, true), set_config($5, $6, true)"
        );
        assert_eq!(statement.values.unwrap().0.len(), 6);

        let unscoped = Scope::unscoped("test")
            .settings()
            .statement(DatabaseBackend::Postgres)
            .unwrap();
        assert!(
            unscoped
                .sql
                .contains("set_config('role', r.rolname::text, true)"),
            "{}",
            unscoped.sql
        );
    }
}
