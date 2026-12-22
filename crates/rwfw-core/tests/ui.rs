//! What `#[input]` refuses to compile, and the rules and checks it takes; what
//! `#[rwfw_macros::test]` refuses; what `#[derive(Factory)]` refuses; what `sql!` refuses; a
//! tenant from the path or a header without its check; what `#[job]` refuses; what
//! `#[mailable]` refuses; what `#[notification]` refuses; what `#[derive(Event)]` and
//! `#[listener]` refuse.

#[test]
fn input_needs_a_rule_it_knows() {
    let cases = trybuild::TestCases::new();
    cases.pass("tests/ui/rules.rs");
    cases.compile_fail("tests/ui/no_authorize.rs");
    cases.compile_fail("tests/ui/bad_rules.rs");
    cases.compile_fail("tests/ui/bad_check.rs");
}

#[test]
fn the_test_attribute_refuses_what_it_cannot_run() {
    let cases = trybuild::TestCases::new();
    cases.compile_fail("tests/ui/bad_test_attribute.rs");
}

#[test]
fn a_factory_refuses_what_it_cannot_write() {
    let cases = trybuild::TestCases::new();
    cases.compile_fail("tests/ui/bad_factory.rs");
}

/// The derived code names `rwfw_core::testing`, so these need the feature.
#[cfg(feature = "testing")]
#[test]
fn a_factory_field_is_a_column_of_the_model_with_its_type() {
    let cases = trybuild::TestCases::new();
    cases.compile_fail("tests/ui/bad_factory_types.rs");
}

#[test]
fn sql_refuses_what_is_not_a_value_or_static_text() {
    let cases = trybuild::TestCases::new();
    cases.compile_fail("tests/ui/bad_sql.rs");
}

#[test]
fn a_claimed_tenant_needs_its_check() {
    let cases = trybuild::TestCases::new();
    cases.compile_fail("tests/ui/scope_without_check.rs");
}

#[test]
fn a_job_declaration_is_checked_when_it_compiles() {
    let cases = trybuild::TestCases::new();
    cases.pass("tests/ui/job.rs");
    cases.compile_fail("tests/ui/bad_job.rs");
    cases.compile_fail("tests/ui/bad_job_key.rs");
}

#[test]
fn a_mailable_declaration_is_checked_when_it_compiles() {
    let cases = trybuild::TestCases::new();
    cases.compile_fail("tests/ui/bad_mailable.rs");
}

#[test]
fn a_notification_declaration_is_checked_when_it_compiles() {
    let cases = trybuild::TestCases::new();
    cases.compile_fail("tests/ui/bad_notification.rs");
}

#[test]
fn an_event_and_its_listeners_are_checked_when_they_compile() {
    let cases = trybuild::TestCases::new();
    cases.pass("tests/ui/events.rs");
    cases.compile_fail("tests/ui/bad_event.rs");
    cases.compile_fail("tests/ui/bad_listener.rs");
}
