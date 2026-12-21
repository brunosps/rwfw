use rwfw_core::migration::Migration;

pub fn migrations() -> Vec<Migration> {
    vec![
        // The progress of each `demo.export`: the job writes it, the page reads it.
        Migration::with_sqlite(
            "202612200001",
            "create_demo_exports",
            include_str!("202612200001_create_demo_exports.sql"),
            include_str!("202612200001_create_demo_exports.sqlite.sql"),
        )
        .down(include_str!("202612200001_create_demo_exports.down.sql")),
        // When the export ended: `ExportFinished`'s listener writes it in the job's transaction.
        Migration::with_sqlite(
            "202612200002",
            "add_finished_at",
            include_str!("202612200002_add_finished_at.sql"),
            include_str!("202612200002_add_finished_at.sqlite.sql"),
        )
        .down(include_str!("202612200002_add_finished_at.down.sql")),
    ]
}
