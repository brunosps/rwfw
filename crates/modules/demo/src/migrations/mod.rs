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
        // The fake device of R25's dogfood and its jobs (`src/devices.rs`).
        Migration::with_sqlite(
            "202612210001",
            "create_demo_devices",
            include_str!("202612210001_create_demo_devices.sql"),
            include_str!("202612210001_create_demo_devices.sqlite.sql"),
        )
        .down(include_str!("202612210001_create_demo_devices.down.sql")),
        // The files of `/demo/files` (R27's dogfood, `src/files.rs`).
        Migration::with_sqlite(
            "202612220001",
            "create_demo_files",
            include_str!("202612220001_create_demo_files.sql"),
            include_str!("202612220001_create_demo_files.sqlite.sql"),
        )
        .down(include_str!("202612220001_create_demo_files.down.sql")),
        // The CSV an export writes to the storage (`src/export.rs`): the locator, or NULL.
        Migration::with_sqlite(
            "202612230001",
            "add_file_to_demo_exports",
            include_str!("202612230001_add_file_to_demo_exports.sql"),
            include_str!("202612230001_add_file_to_demo_exports.sqlite.sql"),
        )
        .down(include_str!(
            "202612230001_add_file_to_demo_exports.down.sql"
        )),
        // The chain and the batch of `/demo/batch` (R28's dogfood, `src/batch.rs`).
        Migration::with_sqlite(
            "202612230002",
            "create_demo_batch",
            include_str!("202612230002_create_demo_batch.sql"),
            include_str!("202612230002_create_demo_batch.sqlite.sql"),
        )
        .down(include_str!("202612230002_create_demo_batch.down.sql")),
        // The organizations, projects and prototypes of `/demo/projects` (R33's dogfood,
        // `src/projects.rs`).
        Migration::with_sqlite(
            "202612240002",
            "create_demo_projects",
            include_str!("202612240002_create_demo_projects.sql"),
            include_str!("202612240002_create_demo_projects.sqlite.sql"),
        )
        .down(include_str!("202612240002_create_demo_projects.down.sql")),
    ]
}
