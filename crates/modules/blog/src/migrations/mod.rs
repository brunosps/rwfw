use rwfw_core::migration::Migration;

pub fn migrations() -> Vec<Migration> {
    vec![
        Migration::with_sqlite(
            "202605060001",
            "create_blog_schema",
            include_str!("202605060001_create_blog_schema.sql"),
            include_str!("202605060001_create_blog_schema.sqlite.sql"),
        )
        .down(include_str!("202605060001_create_blog_schema.down.sql"))
        .down_sqlite("SELECT 1"),
        Migration::with_sqlite(
            "202605060002",
            "create_posts_table",
            include_str!("202605060002_create_posts_table.sql"),
            include_str!("202605060002_create_posts_table.sqlite.sql"),
        )
        .down(include_str!("202605060002_create_posts_table.down.sql")),
    ]
}
