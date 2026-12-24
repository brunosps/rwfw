-- SQLite's twin: organizations and projects with their members, groups,
-- and the prototypes of a project. The roles are text, as the enums of the code name them.
CREATE TABLE IF NOT EXISTS demo_orgs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS demo_org_members (
    org_id INTEGER NOT NULL,
    user_id BLOB NOT NULL,
    role TEXT NOT NULL,
    PRIMARY KEY (org_id, user_id, role)
);
CREATE INDEX IF NOT EXISTS demo_org_members_user ON demo_org_members (user_id);
CREATE TABLE IF NOT EXISTS demo_groups (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS demo_group_members (
    group_id INTEGER NOT NULL,
    user_id BLOB NOT NULL,
    PRIMARY KEY (group_id, user_id)
);
CREATE INDEX IF NOT EXISTS demo_group_members_user ON demo_group_members (user_id);
CREATE TABLE IF NOT EXISTS demo_projects (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id INTEGER NOT NULL,
    name TEXT NOT NULL,
    archived INTEGER NOT NULL DEFAULT 0,
    releases INTEGER NOT NULL DEFAULT 0
);
-- A row is a person's (`user_id`) or a group's (`group_id`).
CREATE TABLE IF NOT EXISTS demo_project_members (
    project_id INTEGER NOT NULL,
    user_id BLOB,
    group_id INTEGER,
    role TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS demo_project_members_user ON demo_project_members (user_id);
CREATE INDEX IF NOT EXISTS demo_project_members_project ON demo_project_members (project_id);
CREATE INDEX IF NOT EXISTS demo_project_members_group ON demo_project_members (group_id);
CREATE TABLE IF NOT EXISTS demo_prototypes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL,
    title TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS demo_prototypes_project ON demo_prototypes (project_id)
