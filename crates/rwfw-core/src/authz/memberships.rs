//! Where the memberships of a type are: the app's table, the root's, or the framework's.
//!
//! The declaration and its storage. `query` writes the SQL that reads them and `boot` checks
//! them against the database.

use std::any::TypeId;

use std::future::Future;
use std::pin::Pin;

use uuid::Uuid;

use super::{Authz, AuthzId, IdKind, Named, Policy, Principal};
use crate::app::AppState;
use crate::error::AppError;
use crate::scope::ScopedTransaction;

/// The memberships of a resource type, declared at the boot with `RwfwApp::resource`.
///
/// ```ignore
/// RwfwApp::new(config)
///     .resource::<Project>(
///         Memberships::table("project_roles")
///             .resource("project_id").user("user_id").role("role")
///             .groups("group_id", Memberships::groups("group_members", "group_id", "user_id"))
///             .active("status", &["active"])
///             .inherit::<Org, _>("org_id", |role| matches!(role, OrgRole::Owner).then_some(ProjectRole::Manager)),
///     )
///     .resource::<Prototype>(Memberships::root())
///     .resource::<Vault>(Memberships::framework())
/// ```
#[derive(Clone, Debug)]
pub struct Memberships {
    pub(crate) source: Source,
}

#[derive(Clone, Debug)]
pub(crate) enum Source {
    /// A table of the app.
    Table(TableMemberships),
    /// The root's memberships: the type has a [`Policy::PARENT`].
    Root,
    /// `rwfw_memberships`.
    Framework,
}

impl Memberships {
    /// The app's table `name`, with [`resource`](TableMemberships::resource),
    /// [`user`](TableMemberships::user) and [`role`](TableMemberships::role) to name its columns.
    pub fn table(name: &'static str) -> TableMemberships {
        TableMemberships {
            table: name,
            resource: None,
            user: None,
            role: None,
            groups: None,
            active: None,
            until: None,
            kind: None,
            inherit: None,
        }
    }

    /// The memberships of the type's root, for a child type.
    pub fn root() -> Memberships {
        Memberships {
            source: Source::Root,
        }
    }

    /// The framework's `rwfw_memberships`, for an app without a table of its own. Each row
    /// keeps the resource's tenant ([`Resource::tenant`](super::Resource::tenant)).
    pub fn framework() -> Memberships {
        Memberships {
            source: Source::Framework,
        }
    }

    /// The members of a group, for [`TableMemberships::groups`]: the table and its columns.
    pub fn groups(table: &'static str, group: &'static str, user: &'static str) -> Groups {
        Groups { table, group, user }
    }
}

/// The table of a group's members.
#[derive(Clone, Copy, Debug)]
pub struct Groups {
    pub(crate) table: &'static str,
    pub(crate) group: &'static str,
    pub(crate) user: &'static str,
}

/// The columns of the app's table of memberships. Names are `[A-Za-z_][A-Za-z0-9_]*`, with an
/// optional `schema.` before a table; the boot refuses another.
#[derive(Clone)]
pub struct TableMemberships {
    pub(crate) table: &'static str,
    pub(crate) resource: Option<&'static str>,
    pub(crate) user: Option<&'static str>,
    pub(crate) role: Option<&'static str>,
    /// The row's group column, and the group's members.
    pub(crate) groups: Option<(&'static str, Groups)>,
    /// The column and the values of a membership that counts.
    pub(crate) active: Option<(&'static str, &'static [&'static str])>,
    /// A column that is `NULL` or in the future for a membership that counts.
    pub(crate) until: Option<&'static str>,
    /// The column and the value of this type's rows, in a table with several types.
    pub(crate) kind: Option<(&'static str, &'static str)>,
    pub(crate) inherit: Option<Inherit>,
}

/// The roles from the type above, one level: a column of the resource's table with the id of
/// the row above, and which of its roles give which role here.
#[derive(Clone)]
pub(crate) struct Inherit {
    /// The resource's column with the id of the row above.
    pub(crate) column: &'static str,
    pub(crate) kind: &'static str,
    /// The `Role` type the map gives, which `RwfwApp::resource` checks is the resource's.
    pub(crate) role_type: TypeId,
    pub(crate) role_type_name: &'static str,
    /// Every role above, by name.
    pub(crate) up_roles: Vec<&'static str>,
    /// The role above that gives a role here: `(above, here)`, by name, computed over the
    /// roles above when the type is declared.
    pub(crate) pairs: Vec<(&'static str, &'static str)>,
}

impl std::fmt::Debug for TableMemberships {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TableMemberships")
            .field("table", &self.table)
            .field("resource", &self.resource)
            .field("user", &self.user)
            .field("role", &self.role)
            .field("groups", &self.groups)
            .field("active", &self.active)
            .field("until", &self.until)
            .field("kind", &self.kind)
            .field(
                "inherit",
                &self.inherit.as_ref().map(|inherit| inherit.kind),
            )
            .finish()
    }
}

impl TableMemberships {
    /// The column with the resource's id.
    pub fn resource(mut self, column: &'static str) -> Self {
        self.resource = Some(column);
        self
    }

    /// The column with the user's id. A row with it `NULL` never matches.
    pub fn user(mut self, column: &'static str) -> Self {
        self.user = Some(column);
        self
    }

    /// The column with the role's name. A name that is no role of the type never gives one.
    pub fn role(mut self, column: &'static str) -> Self {
        self.role = Some(column);
        self
    }

    /// A row with `column` set gives its role to each member of the group.
    pub fn groups(mut self, column: &'static str, members: Groups) -> Self {
        self.groups = Some((column, members));
        self
    }

    /// Only a row whose `column` is one of `values` counts.
    pub fn active(mut self, column: &'static str, values: &'static [&'static str]) -> Self {
        self.active = Some((column, values));
        self
    }

    /// Only a row whose `column` is `NULL` or in the future counts.
    pub fn until(mut self, column: &'static str) -> Self {
        self.until = Some(column);
        self
    }

    /// Only the rows whose `column` is `value`, in a table with several types of resource.
    pub fn kind(mut self, column: &'static str, value: &'static str) -> Self {
        self.kind = Some((column, value));
        self
    }

    /// The roles on `Up`, by the resource's `column` with `Up`'s id, give the roles `map` says.
    pub fn inherit<Up: Policy, R: Named>(
        mut self,
        column: &'static str,
        map: impl Fn(Up::Role) -> Option<R>,
    ) -> Self {
        self.inherit = Some(Inherit {
            column,
            kind: Up::KIND,
            role_type: TypeId::of::<R>(),
            role_type_name: std::any::type_name::<R>(),
            up_roles: Up::Role::ALL.iter().map(|role| role.name()).collect(),
            pairs: Up::Role::ALL
                .iter()
                .filter_map(|role| map(*role).map(|here| (role.name(), here.name())))
                .collect(),
        });
        self
    }
}

impl From<TableMemberships> for Memberships {
    fn from(table: TableMemberships) -> Self {
        Memberships {
            source: Source::Table(table),
        }
    }
}

/// A type registered with `RwfwApp::resource`: its declaration and what its policy says, erased
/// so the registry keeps every type together.
#[derive(Clone)]
pub(crate) struct Registration {
    pub(crate) kind: &'static str,
    pub(crate) type_name: &'static str,
    pub(crate) table: &'static str,
    pub(crate) id_column: &'static str,
    pub(crate) id_kind: IdKind,
    pub(crate) role_type: TypeId,
    pub(crate) role_type_name: &'static str,
    /// Every role of the type, by name, for the commands.
    pub(crate) roles: Vec<&'static str>,
    pub(crate) parent: Option<super::Parent>,
    pub(crate) root_kind: &'static str,
    pub(crate) memberships: Memberships,
    /// `(role, action)` where the role allows the action but not `VIEW`: the boot refuses.
    pub(crate) view_gaps: Vec<(&'static str, &'static str)>,
    /// The actions the global admin passes, when it does not pass `VIEW`: the boot refuses.
    pub(crate) admin_gaps: Vec<&'static str>,
    /// What each role allows: `(role, actions)`.
    pub(crate) allowed: Vec<(&'static str, Vec<&'static str>)>,
    /// The actions the type frees to an API token.
    pub(crate) token_actions: Vec<&'static str>,
    /// Whether it frees one but not `VIEW`: the boot refuses.
    pub(crate) token_gap: bool,
    /// Whether it declares `token_roles`, which only a root may.
    pub(crate) token_roles: bool,
    pub(crate) account_roles: AccountRoles,
}

/// The names of the roles of an account on a resource, by the canonical text of its id: for a
/// caller that does not have the type, the door of the API tokens.
pub(crate) type AccountRoles =
    for<'a> fn(&'a AppState, &'a ScopedTransaction, &'a str, &'a str, Uuid) -> RolesRead<'a>;
type RolesRead<'a> = Pin<Box<dyn Future<Output = Result<Vec<&'static str>, AppError>> + Send + 'a>>;

fn account_roles<'a, P: Policy>(
    state: &'a AppState,
    db: &'a ScopedTransaction,
    id: &'a str,
    tenant: &'a str,
    user: Uuid,
) -> RolesRead<'a> {
    Box::pin(async move {
        let Some(id) = P::Id::parse_canonical(id) else {
            return Ok(Vec::new());
        };
        let principal = Principal::User {
            id: user,
            admin: false,
        };
        let tenant_id = (!tenant.is_empty()).then(|| tenant.to_string());
        let roles = Authz::new(state, principal, tenant_id)
            .read_roles::<P>(db, &id, tenant)
            .await?;
        Ok(roles.into_iter().map(Named::name).collect())
    })
}

impl Registration {
    pub(crate) fn of<P: Policy>(memberships: Memberships) -> Self {
        Registration {
            kind: P::KIND,
            type_name: std::any::type_name::<P>(),
            table: P::TABLE,
            id_column: P::ID_COLUMN,
            id_kind: <P::Id as AuthzId>::KIND,
            role_type: TypeId::of::<P::Role>(),
            role_type_name: std::any::type_name::<P::Role>(),
            roles: P::Role::ALL.iter().map(|role| role.name()).collect(),
            parent: P::PARENT,
            root_kind: <P::Root as super::Resource>::KIND,
            memberships,
            view_gaps: P::Role::ALL
                .iter()
                .flat_map(|role| {
                    P::Action::ALL.iter().filter_map(move |action| {
                        (P::allows(*role, *action) && !P::allows(*role, P::VIEW))
                            .then(|| (role.name(), action.name()))
                    })
                })
                .collect(),
            admin_gaps: P::Action::ALL
                .iter()
                .filter(|action| P::admin_passes(**action) && !P::admin_passes(P::VIEW))
                .map(|action| action.name())
                .collect(),
            allowed: P::Role::ALL
                .iter()
                .map(|role| {
                    let actions = P::Action::ALL.iter();
                    let allowed = actions.filter(|action| P::allows(*role, **action));
                    (role.name(), allowed.map(|action| action.name()).collect())
                })
                .collect(),
            token_actions: P::Action::ALL
                .iter()
                .filter(|action| P::token_passes(**action))
                .map(|action| action.name())
                .collect(),
            token_gap: !P::token_passes(P::VIEW)
                && P::Action::ALL.iter().any(|action| P::token_passes(*action)),
            token_roles: P::Role::ALL
                .iter()
                .any(|role| !P::token_roles(*role).is_empty()),
            account_roles: account_roles::<P>,
        }
    }

    fn allows(&self, role: &str) -> &[&'static str] {
        self.allowed
            .iter()
            .find(|(name, _)| *name == role)
            .map(|(_, actions)| actions.as_slice())
            .unwrap_or_default()
    }

    /// Whether `held`, together, allow all that `role` does.
    pub(crate) fn covers(&self, held: &[&str], role: &str) -> bool {
        self.allows(role)
            .iter()
            .all(|action| held.iter().any(|held| self.allows(held).contains(action)))
    }
}
