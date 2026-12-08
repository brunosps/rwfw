// The attribute does not look at the type: these fail before it is named.
struct TestApp;

async fn factory() -> TestApp {
    TestApp
}

#[rwfw_macros::test(database = "postgres")]
async fn an_unknown_key(app: TestApp) {}

#[rwfw_macros::test]
fn not_async() {}

#[rwfw_macros::test(app = factory)]
async fn a_factory_without_the_app() {}

#[rwfw_macros::test]
async fn two_parameters(app: TestApp, other: TestApp) {}

#[rwfw_macros::test(flavor = "single")]
async fn an_unknown_flavor(app: TestApp) {}

#[rwfw_macros::test(app)]
async fn a_factory_without_a_path(app: TestApp) {}

fn main() {}
