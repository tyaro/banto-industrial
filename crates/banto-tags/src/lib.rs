//! banto-tags: I1 タグレジストリ (docs/plan.md I1, docs/chronogazer/recorder-requirements.md
//! §2 "用語", §3.1 "タグ・収集", §3.2 "表示グループ").
//!
//! Three-tier entity model consumed by the collection engine (I3) and any
//! grid UI built on top of it (`banto_storage::list_query` today; a real
//! grid lands with the ChronoGazer app, R系):
//!
//! - [`PlcConnection`]: one data source. Started as one PLC endpoint
//!   (`"modbus-tcp"` first for debuggability, plan.md §3's I2 decision, then
//!   `"slmp"`); the vocabulary is now `"modbus-tcp"`/`"slmp"`/`"virtual"`/
//!   `"postgres"`/`"push"` ([`ALLOWED_PROTOCOLS`]). The former `"hub"`
//!   protocol (banto-hub as a source for ChronoGazer, #383 段階3) was removed
//!   in #1324 段 5: migration `0028` deletes its rows with their groups and
//!   tags - see [`plc_connection`]'s "`\"hub\"`" section. `"push"` (R2a-2a,
//!   docs/hub/banto-hub-ingest-design.md §3) is a connection banto-hub *receives*
//!   values on: no endpoint either, a JSON `settings` column of its own, and
//!   tags whose `address` is an opaque sender-chosen key - the pure rules
//!   (limits, settings, keys, the bridge's load estimate) live in [`push`]
//! - [`CollectionGroup`]: the unit of periodic PLC bulk read
//!   (recorder-requirements.md §3.1: "収集周期はタグ毎ではなく収集グループ毎")
//! - [`Tag`]: one collection point - address + data type + scaling + unit +
//!   decimals (§2, §3.2). H/HH/L/LL thresholds are **not** part of a tag
//!   (#533, 2026-10-08 owner decision: しきい値は使う側（記録計・SCADA）の
//!   設定) - migration 0018 dropped the `threshold_*` columns
//!
//! - The tag `address` (R2b-2b, docs/hub/driver/banto-hub-driver-address-design.md §3): a service
//!   built with a driver registry ([`TagService::with_registry`],
//!   [`CollectionGroupService::with_registry`]) validates **every** tag's address with its
//!   connection's driver and stores the driver's canonical form ([`normalize_tag_address`]
//!   is the one pure function behind it), and re-parses a connection's / group's tags when
//!   a protocol change or a move changes their driver. The services built with `new`
//!   (ChronoGazer, this crate's tests) keep the old rules: the address is any non-empty
//!   text, saved as typed.
//! - [`settings_json`] (R2b-1c, docs/hub/banto-hub-connection-settings-design.md
//!   §3.5・§4.2・§4.3): a connection's JSON `settings` -> the driver API's
//!   `Settings` ([`settings_to_api`]), the flat-columns <-> `settings` adapter
//!   (`settings_json::legacy`) and validation through a `DriverRegistry`
//!   ([`validate_settings_with_registry`], [`PlcConnectionService::with_registry`]).
//!   Since R2b-1d (migration `0025`) the save path stores `settings` for every protocol
//!   and the flat fields of [`PlcConnection`] are a read-only projection of it.
//! - [`connection_secret`] (R2b-1d, design §3.3・§5.3): the sealed secret rows
//!   (`plc_connection_secrets`) a connection's `settings` refers to with
//!   `{"$secret": "<ref>"}`, written and deleted in the connection's own transaction.
//!   This crate never seals or opens a secret (banto-hub's `secrets` module does) and
//!   refuses a plaintext value under a secret key ([`check_settings_shape`]).
//!   Since R2b-1e (migration `0026`) a trigger counts every delete / rewrite of a
//!   `plain-v1` row in the writing transaction, so the Hub's startup upkeep `VACUUM`s the
//!   plaintext out of free pages and the WAL whichever path removed it (design §6.5).
//! - [`upgrade`] (R2b-1d, design §6.4・§6.7): the app-independent pieces of the run-up to
//!   the irreversible migration `0025` - leftover cleanup, "is `0025` pending", and the
//!   password-free backup (`upgrade::backup_before_0025`) - shared by banto-hub and
//!   ChronoGazer, which call them before [`migrate`].
//! - [`membership`] (#1232 段 2b-1, docs/chronogazer/report-design.md §6.3, owner decision
//!   2026-12-08): the history of which **collection group** (`collection_groups.id`, the id in
//!   tstore's `grp:{id}` key - not a display group) each tag belonged to, so a report can read
//!   a tag's values from its former group after a move (#1437). Table `tag_group_membership`
//!   (migration `0029`: one row per stay `[entered_at_ms, left_at_ms)`, NULL ends = "since
//!   before recording began" / "still there", no FKs so the history outlives the tag; `0029`
//!   seeds every current pair with both ends NULL - moves before that are unknown, accepted).
//!   Written by triggers on `tags` (insert opens, a `collection_group_id` change closes and
//!   opens, delete closes) so every path - single and batch writes, the cascade deletes of a
//!   group or a connection, hand-run SQL - records in the writer's own transaction and a
//!   rollback drops the record too. The triggers live in Rust
//!   ([`membership::MEMBERSHIP_TRIGGERS_SQL`]), not in a migration: [`migrate`] re-installs
//!   them after every run (`DROP TRIGGER IF EXISTS` → `CREATE`, idempotent), so a later
//!   migration that rebuilds `tags` (which drops its triggers) needs no extra step.
//!   [`memberships_of`] answers "which `(tag, group)` pairs has the tag ever belonged to" (not
//!   narrowed by time: the timestamps are wall-clock and a clock that steps back breaks their
//!   order against value times).
//!
//! This crate is also the first real-world proof of consuming `banto-core`/
//! `banto-storage` via a git tag reference rather than a workspace path
//! (banto's `docs/publishing.md`) - see `Cargo.toml`.
//!
//! Migrations are embedded in this crate (`migrations/`) via `sqlx::migrate!`
//! and applied by [`migrate`] - the consuming app calls this once at
//! startup, mirroring `apps/admin-template/core/src/db.rs`'s pattern in the
//! banto template repo, but packaged for reuse instead of being app-local.
//! `banto-tags` never opens its own database connection: v1's ChronoGazer
//! app shares one SQLite database across I1/I2/I3 tables (a single app-data
//! file, plan.md §5), so connecting is the consuming app's job.

pub mod collection_group;
pub mod connection_secret;
pub mod driver_catalog;
pub mod membership;
pub mod plc_connection;
pub mod push;
pub mod scaling;
pub mod settings_json;
pub mod tag;
pub mod upgrade;

// Crate-internal helpers shared by the three entity modules above - not
// part of the public API (see `support.rs`'s doc comment).
mod support;

pub use collection_group::{
    CollectionGroup, CollectionGroupCascadeOutcome, CollectionGroupInput, CollectionGroupService,
    ALLOWED_PERIOD_MS,
};
pub use connection_secret::{
    builtin_secret_keys, check_settings_shape, SealedSecretRow, SecretChange, SecretChanges,
    SecretRefLookup, StoredSecretRow, PASSWORD_KEY, SCHEME_DPAPI_MACHINE_V1, SCHEME_PLAIN_V1,
    SECRET_REF_LEN,
};
pub use membership::{install_membership_triggers, memberships_of};
pub use plc_connection::{
    ConnectionSettingsInput, PlcConnection, PlcConnectionCascadeOutcome, PlcConnectionInput,
    PlcConnectionService, ALLOWED_CPU_TYPES, ALLOWED_PROTOCOLS, ALLOWED_WORD_ORDERS,
    CALC_CONNECTION_NAME, CPU_TYPE_Q, CPU_TYPE_R, MEM_CONNECTION_NAME, MODBUS_PROTOCOL,
    POSTGRES_PROTOCOL, PUSH_PROTOCOL, SLMP_CLOCK_KEYS, VIRTUAL_PROTOCOL, WORD_ORDER_HIGH_LOW,
    WORD_ORDER_LOW_HIGH,
};
pub use push::{
    bridge_load, validate_push_key, validate_push_settings, BridgeColumn, BridgeLoad, BridgeQuery,
    PushBridge, PushLimits, PushSettings, QueryLoad, BRIDGE_KIND_DB, DEFAULT_STALE_TIMEOUT_MS,
    MAX_PUSH_KEY_LEN, MAX_STALE_TIMEOUT_MS, MIN_STALE_TIMEOUT_MS, PUSH_LIMITS,
};
pub use scaling::{scale_raw, unscale, Scaling};
pub use settings_json::{settings_from_schema, settings_to_api, validate_settings_with_registry};
pub use tag::{
    normalize_tag_address, offset_tag_address, parse_tag_address, tag_kind, AddressProbe,
    BatchTagDeleteError, BatchTagDeleteOutcome, BatchTagError, BatchTagOutcome,
    BatchTagUpdateError, BatchTagUpdateOutcome, GroupTagCount, NormalizedAddress, OffsetUnit, Tag,
    TagInput, TagService, TagUpdateError, ALLOWED_DATA_TYPES, ALLOWED_STRING_ENCODINGS,
    ALLOWED_TAG_KINDS, ALLOWED_WRITE_KINDS, COMPUTED_TAG_KIND, DB_TAG_KIND, INTERNAL_TAG_KIND,
    MAX_COLLECTED_TAGS_PER_GROUP, MAX_DB_COLUMN_NAME_LEN, MODBUS_ONLY_DATA_TYPES,
    NUMERIC_DATA_TYPES, PLC_TAG_KIND, STRING_DATA_TYPE, WRITE_KIND_HEARTBEAT, WRITE_KIND_NORMAL,
};

use banto_core::BantoError;
use sqlx::SqlitePool;

/// This crate's migration bookkeeping table. Not the default
/// `_sqlx_migrations`: the consuming app runs its OWN `sqlx::migrate!` on the
/// same pool, and two migrators sharing one bookkeeping table collide on
/// overlapping version numbers (`MigrateError::VersionMismatch`,
/// docs/archive/r1a-readme-gaps.md). sqlx 0.9's `Migrator::dangerous_set_table_name`
/// lets each migrator keep its own table (schema cleanup, 2026-10-02). The `dangerous_`
/// part - a database migrated under the old shared table loses track of what
/// was applied - is accepted because existing alpha databases may be thrown
/// away (2026-10-02 owner decision); the apps refuse such a database before
/// calling [`migrate`] (`apps/*/core/src/db.rs`).
pub const MIGRATIONS_TABLE: &str = "_sqlx_migrations_banto_tags";

/// Run this crate's embedded migrations against `pool`. Idempotent (`sqlx`'s
/// migrator tracks applied versions in [`MIGRATIONS_TABLE`]), so it is safe
/// to call on every app startup, same as banto's `db.rs::init_db`.
///
/// After the migrations it always re-installs the membership-history triggers on `tags`
/// ([`install_membership_triggers`], #1232 段 2b-1): a later migration that rebuilds
/// `tags` (DROP → RENAME) drops them, and this puts them back in the same call.
pub async fn migrate(pool: &SqlitePool) -> Result<(), BantoError> {
    migrator()
        .run(pool)
        .await
        .map_err(|err| BantoError::Storage(err.to_string()))?;
    install_membership_triggers(pool).await
}

/// The embedded migrator with this crate's bookkeeping table.
fn migrator() -> sqlx::migrate::Migrator {
    let mut migrator = sqlx::migrate!("./migrations");
    migrator.dangerous_set_table_name(MIGRATIONS_TABLE);
    migrator
}

/// Run this crate's embedded migrations up to and including `target` only
/// (sqlx's `run_to`). The Hub's dry run (R2b-1d, `upgrade::migrate_before_0025`)
/// brings an older copy (alpha.32 and before: no `settings`, no `cpu_type`...)
/// up to `0024` before it reads the pre-`0025` columns.
pub async fn migrate_to(pool: &SqlitePool, target: i64) -> Result<(), BantoError> {
    migrator()
        .run_to(target, pool)
        .await
        .map_err(|err| BantoError::Storage(err.to_string()))?;
    // No-op below `0029` (no `tag_group_membership` table yet).
    install_membership_triggers(pool).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// End-to-end proof that the embedded migrations actually create all
    /// three tables in the expected order (each entity module's own tests
    /// exercise this too via `migrate`, but this is the one test that
    /// checks the schema shape directly rather than through a service).
    #[tokio::test]
    async fn migrate_creates_all_three_tables() {
        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("connect_sqlite_memory");
        migrate(&pool).await.expect("migrate should succeed");

        let tables: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' \
             AND name NOT LIKE '_sqlx_%' ORDER BY name",
        )
        .fetch_all(&pool)
        .await
        .expect("query tables");

        assert_eq!(
            tables,
            vec![
                "collection_groups".to_string(),
                // R2b-1d (migration 0025): the sealed secrets a connection's
                // `settings` refers to.
                "plc_connection_secrets".to_string(),
                // Migration 0026: the count of plain-v1 secret rows deleted or
                // rewritten since the Hub's last VACUUM (design §6.5).
                "plc_connection_secrets_cleanup".to_string(),
                "plc_connections".to_string(),
                // #1232 段 2b-1 (migration 0029): the tags' collection-group membership history.
                "tag_group_membership".to_string(),
                "tags".to_string(),
            ]
        );
    }

    /// Schema cleanup (2026-10-02): applied versions are recorded in this crate's own
    /// [`MIGRATIONS_TABLE`], never in the shared default `_sqlx_migrations`
    /// that the consuming app's migrator would otherwise collide on.
    #[tokio::test]
    async fn migrate_records_into_its_own_bookkeeping_table() {
        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("connect_sqlite_memory");
        migrate(&pool).await.expect("migrate should succeed");

        let tables: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE '\\_sqlx%' \
             ESCAPE '\\' ORDER BY name",
        )
        .fetch_all(&pool)
        .await
        .expect("query tables");
        assert_eq!(tables, vec![MIGRATIONS_TABLE.to_string()]);

        let applied: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {MIGRATIONS_TABLE}"
        )))
        .fetch_one(&pool)
        .await
        .expect("count applied");
        let embedded = sqlx::migrate!("./migrations").iter().count();
        assert_eq!(applied as usize, embedded);
    }

    /// Calling `migrate` twice on the same pool must not error (spec: apps
    /// call this on every startup).
    #[tokio::test]
    async fn migrate_is_idempotent() {
        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("connect_sqlite_memory");
        migrate(&pool).await.expect("first migrate");
        migrate(&pool)
            .await
            .expect("second migrate should be a no-op, not an error");
    }
}
