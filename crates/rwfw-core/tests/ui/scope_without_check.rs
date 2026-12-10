use rwfw_core::app::RwfwApp;
use rwfw_core::config::AppConfig;
use rwfw_core::scope;

fn main() {
    let config = AppConfig::for_test("sqlite::memory:").unwrap();
    let _ = RwfwApp::new(config.clone()).scope(scope::from_path::<uuid::Uuid>("vault_id"));
    let _ = RwfwApp::new(config).scope(scope::from_header::<i64>("x-tenant"));
}
