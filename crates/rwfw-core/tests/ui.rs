//! What `#[input]` refuses to compile, and the rules and checks it takes; what
//! `#[rwfw_macros::test]` refuses.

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
