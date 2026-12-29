use rwfw_core::migration::Migration;

pub fn migrations() -> Vec<Migration> {
    vec![
        Migration::with_sqlite(
            "202605060000",
            "enable_pgcrypto",
            include_str!("202605060000_enable_pgcrypto.sql"),
            include_str!("202605060000_enable_pgcrypto.sqlite.sql"),
        ),
        Migration::with_sqlite(
            "202605060001",
            "create_auth_schema",
            include_str!("202605060001_create_auth_schema.sql"),
            include_str!("202605060001_create_auth_schema.sqlite.sql"),
        ),
        Migration::with_sqlite(
            "202605060002",
            "create_users_table",
            include_str!("202605060002_create_users_table.sql"),
            include_str!("202605060002_create_users_table.sqlite.sql"),
        ),
        Migration::with_sqlite(
            "202605060003",
            "create_sessions_table",
            include_str!("202605060003_create_sessions_table.sql"),
            include_str!("202605060003_create_sessions_table.sqlite.sql"),
        ),
        Migration::with_sqlite(
            "202605060004",
            "create_roles_table",
            include_str!("202605060004_create_roles_table.sql"),
            include_str!("202605060004_create_roles_table.sqlite.sql"),
        ),
        Migration::with_sqlite(
            "202605060005",
            "create_permissions_table",
            include_str!("202605060005_create_permissions_table.sql"),
            include_str!("202605060005_create_permissions_table.sqlite.sql"),
        ),
        Migration::with_sqlite(
            "202605060006",
            "create_user_roles_table",
            include_str!("202605060006_create_user_roles_table.sql"),
            include_str!("202605060006_create_user_roles_table.sqlite.sql"),
        ),
        Migration::with_sqlite(
            "202605060007",
            "create_role_permissions_table",
            include_str!("202605060007_create_role_permissions_table.sql"),
            include_str!("202605060007_create_role_permissions_table.sqlite.sql"),
        ),
        Migration::with_sqlite(
            "202605060008",
            "create_oauth_identities_table",
            include_str!("202605060008_create_oauth_identities_table.sql"),
            include_str!("202605060008_create_oauth_identities_table.sqlite.sql"),
        ),
        Migration::with_sqlite(
            "202605060009",
            "create_oauth_login_states_table",
            include_str!("202605060009_create_oauth_login_states_table.sql"),
            include_str!("202605060009_create_oauth_login_states_table.sqlite.sql"),
        ),
        // `ALTER TABLE ... ADD COLUMN` is identical on Postgres and SQLite, so a
        // single body serves both backends.
        Migration::new(
            "202605060010",
            "add_session_oidc",
            include_str!("202605060010_add_session_oidc.sql"),
        ),
        // S01: the session token is stored hashed. Postgres hashes the old
        // rows in place; SQLite has no SHA-256 and drops them.
        Migration::with_sqlite(
            "202612050001",
            "hash_session_tokens",
            include_str!("202612050001_hash_session_tokens.sql"),
            include_str!("202612050001_hash_session_tokens.sqlite.sql"),
        ),
        // R22a: the mark of a proved mailbox and the tokens of the mailed links.
        Migration::with_sqlite(
            "202612180001",
            "auth_tokens_and_email_verified_at",
            include_str!("202612180001_auth_tokens_and_email_verified_at.sql"),
            include_str!("202612180001_auth_tokens_and_email_verified_at.sqlite.sql"),
        ),
        // `CREATE INDEX CONCURRENTLY` refuses a transaction, and goes alone in its migration.
        Migration::with_sqlite(
            "202612180002",
            "auth_users_email_lower",
            include_str!("202612180002_auth_users_email_lower.sql"),
            include_str!("202612180002_auth_users_email_lower.sqlite.sql"),
        )
        .without_transaction(),
        // R34: how and when a session started.
        Migration::with_sqlite(
            "202612250001",
            "auth_sessions_method",
            include_str!("202612250001_auth_sessions_method.sql"),
            include_str!("202612250001_auth_sessions_method.sqlite.sql"),
        ),
        // R39: what a session passed; then the second factor, its recovery codes and its log. Two, so
        // no transaction holds both tables: a request that loads its session would deadlock with it.
        Migration::with_sqlite(
            "202612260001",
            "auth_sessions_second_factor",
            include_str!("202612260001_auth_sessions_second_factor.sql"),
            include_str!("202612260001_auth_sessions_second_factor.sqlite.sql"),
        ),
        Migration::with_sqlite(
            "202612260002",
            "second_factor",
            include_str!("202612260002_second_factor.sql"),
            include_str!("202612260002_second_factor.sqlite.sql"),
        ),
        // R40: a blocked account.
        Migration::with_sqlite(
            "202612270001",
            "auth_users_blocked",
            include_str!("202612270001_auth_users_blocked.sql"),
            include_str!("202612270001_auth_users_blocked.sqlite.sql"),
        ),
        // R36: the sign-in of each organization.
        Migration::with_sqlite(
            "202612290001",
            "org_sso",
            include_str!("202612290001_org_sso.sql"),
            include_str!("202612290001_org_sso.sqlite.sql"),
        ),
    ]
}
