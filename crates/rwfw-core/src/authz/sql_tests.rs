//! The SQL of the queries and the boot's declarations, without a database: types of the shape an
//! app declares (an organization, a project with its groups and its inheritance, a prototype
//! and a screen under it), built here.

use sea_orm::DatabaseBackend;
use uuid::Uuid;

use super::boot::check_declarations;
use super::check::Registry;
use super::query::{Builder, RootId};
use super::{Action, Memberships, Parent, Policy, Registration, Resource, Role};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Role)]
enum ProjectRole {
    Manager,
    Viewer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Action)]
enum ProjectAction {
    View,
    Edit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Role)]
enum OrgRole {
    Owner,
    Member,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Action)]
enum OrgAction {
    View,
}

/// A role type that is not the project's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Role)]
enum Stranger {
    Other,
}

macro_rules! resource {
    ($type:ident, $kind:literal, $table:literal) => {
        struct $type(Uuid);

        impl Resource for $type {
            const KIND: &'static str = $kind;
            const TABLE: &'static str = $table;
            type Id = Uuid;

            fn id(&self) -> Uuid {
                self.0
            }
        }
    };
}

resource!(Org, "org", "orgs");
resource!(Project, "project", "projects");
resource!(Prototype, "prototype", "prototypes");
resource!(Screen, "screen", "screens");
resource!(Loose, "loose", "loose");
resource!(Gappy, "gappy", "gappy");
resource!(Blind, "blind", "blind");
resource!(Odd, "odd", "odd-name");
resource!(Stray, "stray", "strays");
resource!(CycleA, "cycle_a", "cycle_a");
resource!(CycleB, "cycle_b", "cycle_b");
// Another type with the KIND of the project.
resource!(Twin, "project", "twins");

impl Policy for Org {
    type Root = Org;
    type Role = OrgRole;
    type Action = OrgAction;
    const VIEW: OrgAction = OrgAction::View;

    fn allows(_: OrgRole, _: OrgAction) -> bool {
        true
    }
}

macro_rules! project_policy {
    ($type:ident, $root:ident $(, parent = $parent:expr)?) => {
        impl Policy for $type {
            type Root = $root;
            type Role = ProjectRole;
            type Action = ProjectAction;
            const VIEW: ProjectAction = ProjectAction::View;
            $(const PARENT: Option<Parent> = Some($parent);)?

            fn allows(role: ProjectRole, action: ProjectAction) -> bool {
                match action {
                    ProjectAction::View => true,
                    ProjectAction::Edit => role == ProjectRole::Manager,
                }
            }
        }
    };
}

project_policy!(Project, Project);
project_policy!(Twin, Twin);
project_policy!(Loose, Loose);
project_policy!(
    Prototype,
    Project,
    parent = Parent::of::<Project>("project_id")
);
project_policy!(
    Screen,
    Project,
    parent = Parent::of::<Prototype>("prototype_id")
);
project_policy!(Odd, Odd);
// A chain that ends at the wrong root: the parent is the project, the Root another type.
project_policy!(Stray, Loose, parent = Parent::of::<Project>("project_id"));
// A loop.
project_policy!(CycleA, CycleB, parent = Parent::of::<CycleB>("b_id"));
project_policy!(CycleB, CycleA, parent = Parent::of::<CycleA>("a_id"));

/// A role may `Edit` but not `View`.
impl Policy for Gappy {
    type Root = Gappy;
    type Role = ProjectRole;
    type Action = ProjectAction;
    const VIEW: ProjectAction = ProjectAction::View;

    fn allows(role: ProjectRole, action: ProjectAction) -> bool {
        action == ProjectAction::Edit && role == ProjectRole::Manager
    }
}

/// The global admin may `Edit` but not `View`.
impl Policy for Blind {
    type Root = Blind;
    type Role = ProjectRole;
    type Action = ProjectAction;
    const VIEW: ProjectAction = ProjectAction::View;

    fn allows(_: ProjectRole, _: ProjectAction) -> bool {
        true
    }

    fn admin_passes(action: ProjectAction) -> bool {
        action == ProjectAction::Edit
    }
}

fn org_memberships() -> Memberships {
    Memberships::table("org_roles")
        .resource("org_id")
        .user("user_id")
        .role("role")
        .into()
}

fn project_table() -> super::TableMemberships {
    Memberships::table("project_roles")
        .resource("project_id")
        .user("user_id")
        .role("role")
        .groups(
            "group_id",
            Memberships::groups("group_members", "group_id", "user_id"),
        )
        .active("status", &["active"])
        .until("expires_at")
        .inherit::<Org, _>("org_id", |role| {
            matches!(role, OrgRole::Owner).then_some(ProjectRole::Manager)
        })
}

fn registry() -> Registry {
    Registry::new(vec![
        Registration::of::<Org>(org_memberships()),
        Registration::of::<Project>(project_table().into()),
        Registration::of::<Prototype>(Memberships::root()),
        Registration::of::<Screen>(Memberships::root()),
    ])
}

fn render(sql: &crate::sql::Sql, backend: DatabaseBackend) -> String {
    sql.statement(backend).expect("renders").sql
}

#[test]
fn the_filter_of_a_child_climbs_with_groups_and_inheritance() {
    let registry = registry();
    let user = Uuid::from_u128(1);
    let mut builder = Builder::new(&registry, DatabaseBackend::Postgres);
    let prototype = &registry.types["prototype"];
    let condition = builder
        .visible(prototype, "pr", user, "", &["manager"])
        .unwrap()
        .expect("something can match");
    let text = render(&condition, DatabaseBackend::Postgres);

    // The child's own column, then the root's memberships.
    assert!(text.starts_with("pr.\"project_id\" IN (SELECT"), "{text}");
    assert!(text.contains("FROM \"project_roles\" AS rwfw_m0"), "{text}");
    // The groups are a subquery, never a list.
    assert!(
        text.contains(
            "rwfw_m0.\"group_id\" IN (SELECT rwfw_m1.\"group_id\" FROM \"group_members\" AS rwfw_m1"
        ),
        "{text}"
    );
    // The row counts when it is active and not past its end.
    assert!(
        text.contains("CAST(rwfw_m0.\"status\" AS TEXT) IN ("),
        "{text}"
    );
    assert!(
        text.contains("rwfw_m0.\"expires_at\" IS NULL OR rwfw_m0.\"expires_at\" >"),
        "{text}"
    );
    // The role is compared as text.
    assert!(
        text.contains("CAST(rwfw_m0.\"role\" AS TEXT) IN ("),
        "{text}"
    );
    // The organization's owner is a manager of the project: a second branch, on the same level.
    assert!(text.contains(" UNION SELECT "), "{text}");
    assert!(text.contains("FROM \"org_roles\""), "{text}");
    // Every value is a parameter: the user (three times: its own rows, the groups', the
    // organization's), the status, the names.
    assert!(!text.contains(&user.to_string()), "{text}");
}

#[test]
fn a_chain_of_three_levels_has_a_subquery_for_each_hop() {
    let registry = registry();
    let user = Uuid::from_u128(1);
    let mut builder = Builder::new(&registry, DatabaseBackend::Postgres);
    let screen = &registry.types["screen"];
    let condition = builder
        .visible(screen, "s", user, "", &["manager"])
        .unwrap()
        .unwrap();
    let text = render(&condition, DatabaseBackend::Postgres);
    // screen.prototype_id IN (SELECT prototype.id FROM prototypes WHERE prototype.project_id IN (..))
    assert!(text.starts_with("s.\"prototype_id\" IN (SELECT"), "{text}");
    assert!(text.contains("FROM \"prototypes\" AS rwfw_m"), "{text}");
    assert!(text.contains(".\"project_id\" IN (SELECT"), "{text}");
}

#[test]
fn a_grant_climbs_to_its_one_root_and_reads_no_membership() {
    let registry = registry();
    let id = "00000000000000000000000000000007";
    let mut postgres = Builder::new(&registry, DatabaseBackend::Postgres);
    let own = postgres
        .within(&registry.types["project"], "p", id)
        .unwrap();
    assert_eq!(
        render(&own, DatabaseBackend::Postgres),
        "replace(CAST(p.\"id\" AS TEXT), '-', '') IN ($1)"
    );

    let mut sqlite = Builder::new(&registry, DatabaseBackend::Sqlite);
    let screen = sqlite.within(&registry.types["screen"], "s", id).unwrap();
    let text = render(&screen, DatabaseBackend::Sqlite);
    assert!(text.starts_with("s.\"prototype_id\" IN (SELECT"), "{text}");
    assert!(
        text.contains("WHERE lower(hex(rwfw_m0.\"project_id\")) IN (?)"),
        "{text}"
    );
    // Neither the project's memberships nor the organization's: a guest inherits nothing.
    assert!(!text.contains("roles"), "{text}");
}

#[test]
fn no_role_that_can_means_no_condition() {
    let registry = registry();
    let mut builder = Builder::new(&registry, DatabaseBackend::Sqlite);
    let project = &registry.types["project"];
    // The inheritance gives only `manager`: for `viewer` nothing above helps, but the table does.
    let condition = builder.visible(project, "p", Uuid::nil(), "", &[]).unwrap();
    assert!(condition.is_none());
}

#[test]
fn the_framework_table_compares_the_id_as_text_on_both_backends() {
    let registry = Registry::new(vec![Registration::of::<Loose>(Memberships::framework())]);
    let user = Uuid::from_u128(1);
    let loose = &registry.types["loose"];

    let mut postgres = Builder::new(&registry, DatabaseBackend::Postgres);
    let text = render(
        &postgres
            .visible(loose, "l", user, "t1", &["manager"])
            .unwrap()
            .unwrap(),
        DatabaseBackend::Postgres,
    );
    assert!(
        text.starts_with(
            "replace(CAST(l.\"id\" AS TEXT), '-', '') IN (SELECT rwfw_m0.\"resource_id\""
        ),
        "{text}"
    );
    assert!(text.contains("rwfw_m0.\"tenant_id\" = $"), "{text}");

    let mut sqlite = Builder::new(&registry, DatabaseBackend::Sqlite);
    let text = render(
        &sqlite
            .visible(loose, "l", user, "t1", &["manager"])
            .unwrap()
            .unwrap(),
        DatabaseBackend::Sqlite,
    );
    assert!(
        text.starts_with("lower(hex(l.\"id\")) IN (SELECT"),
        "{text}"
    );
}

#[test]
fn the_roles_query_reads_the_person_the_groups_and_the_organization_at_once() {
    let registry = registry();
    let mut builder = Builder::new(&registry, DatabaseBackend::Postgres);
    let project = &registry.types["project"];
    let id = RootId::of(&Uuid::from_u128(7));
    let query = builder.roles(project, &id, Uuid::from_u128(1), "").unwrap();
    let text = render(&query, DatabaseBackend::Postgres);
    assert!(text.starts_with("SELECT 'd' AS rwfw_src"), "{text}");
    assert!(text.contains("UNION ALL SELECT 'u' AS rwfw_src"), "{text}");
    assert!(text.contains("rwfw_m0.\"project_id\" = $1"), "{text}");
}

#[test]
fn a_child_climbs_to_its_root_in_one_statement() {
    let registry = registry();
    let mut builder = Builder::new(&registry, DatabaseBackend::Postgres);
    let screen = &registry.types["screen"];
    let query = builder.root_id(screen, Uuid::from_u128(1).into()).unwrap();
    let text = render(&query, DatabaseBackend::Postgres);
    assert!(text.starts_with("SELECT (SELECT"), "{text}");
    assert!(text.contains("FROM \"prototypes\""), "{text}");
    assert!(text.contains("FROM \"screens\""), "{text}");
    assert!(text.ends_with("AS rwfw_root"), "{text}");
}

#[test]
fn the_climb_of_many_rows_is_one_statement() {
    let registry = registry();
    let ids: Vec<sea_orm::Value> = (1..=3).map(|n| Uuid::from_u128(n).into()).collect();
    let query = Builder::new(&registry, DatabaseBackend::Postgres)
        .climbs(&registry.types["screen"], ids.clone())
        .unwrap();
    let text = render(&query, DatabaseBackend::Postgres);
    assert!(text.contains("AS rwfw_id, (SELECT"), "{text}");
    assert!(text.contains("FROM \"prototypes\""), "{text}");
    assert!(text.contains("FROM \"screens\""), "{text}");
    assert!(text.ends_with("IN ($1, $2, $3)"), "{text}");
    let refused = Builder::new(&registry, DatabaseBackend::Postgres)
        .climbs(&registry.types["project"], ids)
        .unwrap_err();
    assert_eq!(refused, "`project` is a root");
}

fn refusal(registrations: Vec<Registration>) -> String {
    check_declarations(&Registry::new(registrations)).expect_err("the boot refuses")
}

#[test]
fn a_well_declared_app_passes() {
    check_declarations(&registry()).expect("declared well");
}

#[test]
fn the_boot_refuses_a_kind_given_twice() {
    let problem = refusal(vec![
        Registration::of::<Project>(project_table().into()),
        Registration::of::<Twin>(Memberships::framework()),
    ]);
    assert!(problem.contains("same KIND `project`"), "{problem}");
}

#[test]
fn the_boot_refuses_a_parent_that_is_not_registered() {
    let problem = refusal(vec![Registration::of::<Prototype>(Memberships::root())]);
    assert!(problem.contains("`project` is not registered"), "{problem}");
}

#[test]
fn the_boot_refuses_a_loop_in_the_chain() {
    let problem = refusal(vec![
        Registration::of::<CycleA>(Memberships::root()),
        Registration::of::<CycleB>(Memberships::root()),
    ]);
    assert!(problem.contains("loops"), "{problem}");
}

#[test]
fn the_boot_refuses_a_chain_that_does_not_end_at_its_root() {
    let problem = refusal(vec![
        Registration::of::<Org>(org_memberships()),
        Registration::of::<Project>(project_table().into()),
        Registration::of::<Loose>(Memberships::framework()),
        Registration::of::<Stray>(Memberships::root()),
    ]);
    assert!(problem.contains("ends at `project`"), "{problem}");
}

#[test]
fn the_boot_refuses_a_child_with_memberships_of_its_own_and_a_root_without() {
    let problem = refusal(vec![
        Registration::of::<Org>(org_memberships()),
        Registration::of::<Project>(project_table().into()),
        Registration::of::<Prototype>(Memberships::framework()),
    ]);
    assert!(problem.contains("declare Memberships::root()"), "{problem}");

    let problem = refusal(vec![Registration::of::<Project>(Memberships::root())]);
    assert!(problem.contains("not Memberships::root()"), "{problem}");
}

#[test]
fn the_boot_refuses_the_wrong_role_type_in_inherit() {
    let table = Memberships::table("project_roles")
        .resource("project_id")
        .user("user_id")
        .role("role")
        .inherit::<Org, Stranger>("org_id", |_| Some(Stranger::Other));
    let problem = refusal(vec![
        Registration::of::<Org>(org_memberships()),
        Registration::of::<Project>(table.into()),
    ]);
    assert!(problem.contains("Stranger"), "{problem}");
    assert!(problem.contains(".inherit"), "{problem}");
}

#[test]
fn the_boot_refuses_a_role_that_acts_without_viewing() {
    let problem = refusal(vec![Registration::of::<Gappy>(Memberships::framework())]);
    assert!(
        problem.contains("`manager` may `edit` but not VIEW"),
        "{problem}"
    );
}

#[test]
fn the_boot_refuses_an_admin_that_acts_without_viewing() {
    let problem = refusal(vec![Registration::of::<Blind>(Memberships::framework())]);
    assert!(
        problem.contains("the global admin passes `edit` but not VIEW"),
        "{problem}"
    );
}

#[test]
fn the_boot_refuses_names_that_are_not_names() {
    let problem = refusal(vec![Registration::of::<Odd>(Memberships::framework())]);
    assert!(problem.contains("odd-name"), "{problem}");

    let table = Memberships::table("project_roles")
        .resource("project_id; DROP TABLE x")
        .user("user_id")
        .role("role");
    let problem = refusal(vec![Registration::of::<Project>(table.into())]);
    assert!(problem.contains("project_id; DROP TABLE x"), "{problem}");

    let table = Memberships::table("project_roles").resource("project_id");
    let problem = refusal(vec![Registration::of::<Project>(table.into())]);
    assert!(problem.contains(".user(..)"), "{problem}");
}
