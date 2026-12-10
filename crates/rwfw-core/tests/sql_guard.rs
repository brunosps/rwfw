//! R16: the framework's own code takes values as parameters, the way `assert_sql_is_bound`
//! asks of an app.

#[test]
fn the_workspace_binds_its_sql() {
    rwfw_core::testing::assert_sql_is_bound(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
}
