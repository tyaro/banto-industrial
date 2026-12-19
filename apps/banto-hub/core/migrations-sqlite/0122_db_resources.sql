-- #577 / #1580 / #1581. The shared connection tables are migrated separately.
-- Cross-table triggers are installed by run_shared_migrations after banto_tags.
CREATE TABLE hub_db_resources (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT UNIQUE NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('dataset','command')),
    generation INTEGER NOT NULL DEFAULT 1,
    draft INTEGER NOT NULL DEFAULT 1,
    active INTEGER,
    contract_version TEXT UNIQUE,
    CHECK((active IS NULL) = (contract_version IS NULL))
);
CREATE TABLE hub_db_resource_versions (
    resource_id INTEGER NOT NULL REFERENCES hub_db_resources(id) ON DELETE CASCADE,
    version INTEGER NOT NULL,
    connection_id INTEGER NOT NULL,
    definition TEXT NOT NULL CHECK(json_valid(definition)),
    validated INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(resource_id,version)
);
CREATE INDEX hub_db_versions_conn ON hub_db_resource_versions(connection_id);
CREATE VIEW hub_db_refs AS
 SELECT r.id,r.kind,v.connection_id,r.active=v.version AS active
 FROM hub_db_resources r JOIN hub_db_resource_versions v
 ON r.id=v.resource_id AND v.version IN (r.draft,r.active);
-- Do not release a command credential for other uses on resource deletion.
CREATE TABLE hub_db_command_connections (connection_id INTEGER PRIMARY KEY);
CREATE TABLE hub_db_keys (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    secret_hash BLOB NOT NULL UNIQUE,
    expires_at INTEGER NOT NULL,
    grants TEXT NOT NULL CHECK(json_valid(grants)),
    revoked INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE hub_db_audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    at TEXT NOT NULL DEFAULT (datetime('now')),
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    resource_id INTEGER,
    key_id INTEGER,
    previous_generation INTEGER,
    generation INTEGER,
    result TEXT NOT NULL
);
CREATE INDEX hub_db_audit_at ON hub_db_audit(at);
