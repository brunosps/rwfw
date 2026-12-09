// What `#[derive(Factory)]` refuses before it writes any code.
use rwfw_macros::Factory;

#[derive(Factory)]
struct NoTarget {
    name: String,
}

#[derive(Factory)]
#[factory(model = Note, table = "notes")]
struct BothTargets {
    name: String,
}

#[derive(Factory)]
#[factory(model = Note, returns = Note)]
struct ReturnsWithAModel {
    name: String,
}

#[derive(Factory)]
#[factory(table = "notes", schema = "app")]
struct AnUnknownStructKey {
    name: String,
}

#[derive(Factory)]
#[factory(table = "notes")]
struct AnUnknownFieldKey {
    #[factory(sample = "x")]
    name: String,
}

#[derive(Factory)]
#[factory(table = "notes")]
struct TwoSources {
    #[factory(default = String::new(), fake)]
    name: String,
}

#[derive(Factory)]
#[factory(table = "notes")]
struct AKeyWithoutAParent {
    #[factory(key = uuid)]
    author_id: i32,
}

#[derive(Factory)]
#[factory(table = "notes")]
struct AFieldNamedLikeABuilderMethod {
    state: String,
}

#[derive(Factory)]
#[factory(table = "notes")]
struct Tuple(String);

#[derive(Factory)]
#[factory(table = "notes")]
enum NotAStruct {
    A,
}

#[derive(Factory)]
#[factory(table = "notes")]
struct Generic<T> {
    value: T,
}

struct Note;

fn main() {}
