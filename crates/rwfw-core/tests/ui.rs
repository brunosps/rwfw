//! What `#[input]` refuses to compile, and the rules and checks it takes.

#[test]
fn input_needs_a_rule_it_knows() {
    let cases = trybuild::TestCases::new();
    cases.pass("tests/ui/rules.rs");
    cases.compile_fail("tests/ui/no_authorize.rs");
    cases.compile_fail("tests/ui/bad_rules.rs");
    cases.compile_fail("tests/ui/bad_check.rs");
}
