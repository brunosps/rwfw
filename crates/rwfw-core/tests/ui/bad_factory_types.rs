// What the compiler refuses in the code `#[derive(Factory)]` writes: a field the model does
// not have, a field of another type, and a parent that returns a bare row.
use rwfw_core::testing::Factory;

mod notes {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "notes")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub title: String,
        pub author_id: i32,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

#[derive(Clone, Factory)]
#[factory(model = notes::Model)]
struct NotAColumn {
    subtitle: String,
}

#[derive(Clone, Factory)]
#[factory(model = notes::Model)]
struct AnotherType {
    title: i64,
}

#[derive(Clone, Factory)]
#[factory(table = "authors")]
struct AuthorRow {
    name: String,
}

#[derive(Clone, Factory)]
#[factory(model = notes::Model)]
struct ParentWithoutFields {
    #[factory(belongs_to = AuthorRow)]
    author_id: i32,
}

fn main() {}
