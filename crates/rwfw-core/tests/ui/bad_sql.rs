use rwfw_core::sql;

struct User {
    name: String,
}

impl User {
    fn name(&self) -> &str {
        &self.name
    }
}

fn main() {
    let id = 1_i64;
    let user = User { name: "a".into() };
    let table = String::from("users");
    let _ = user.name();

    let _ = sql!("SELECT * FROM users WHERE id = {}");
    let _ = sql!("SELECT * FROM users WHERE name = {user.name()}");
    let _ = sql!("SELECT * FROM users WHERE id = {id:foo}");
    let _ = sql!("SELECT * FROM users WHERE id = {id");
    let _ = sql!("SELECT * FROM users WHERE id = id}");
    let _ = sql!("SELECT * FROM users WHERE id = $1");
    let _ = sql!("SELECT * FROM {table:raw} WHERE id = {id}");
}
