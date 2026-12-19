//! Shared test scaffolding for `banto-hub-host`'s integration tests
//! (`tests/*.rs`, pulled in via `mod common;` - the standard
//! `tests/common/mod.rs` pattern).
//!
//! R2b-0 (docs/hub/driver/banto-driver-api-design.md §2.4): the integration tests that
//! run real SLMP / Modbus sessions through the hub (simulators, the
//! one-socket check, broker routing) moved here from
//! `apps/banto-hub/core/tests/`, because `banto-hub-core` no longer depends on
//! `banto-drivers` at all. They share `TempEnv` / `shutdown_test_app` with the
//! tests that stayed in core, so this module includes core's
//! `tests/common/mod.rs` as is (one copy - see its module doc for why it
//! exists and the leak it fixes) and adds the one thing core cannot have: the
//! built-in drivers.
//!
//! A change to that file is a change under `apps/banto-hub/core`, which
//! already selects this package in CI (`banto-hub-host` depends on core).
#![allow(dead_code)]
pub mod http;

#[path = "../../../core/tests/common/mod.rs"]
mod core_common;

#[allow(unused_imports)] // not every test binary uses every helper
pub use core_common::*;

/// The built-in drivers as the `HubDrivers` an integration test injects into
/// `HubSessions::new` / `HubConfig` (docs/hub/driver/banto-driver-api-design.md §6.4).
pub fn hub_drivers() -> banto_hub_core::broker_glue::HubDrivers {
    let builtin = banto_drivers::builtin();
    // R2b-1a: the host-provided protocols join the built-ins, as a host does.
    let mut registry = builtin.registry;
    banto_hub_core::register_host_provided(&mut registry)
        .expect("host-provided driver ids are distinct from the built-ins");
    banto_hub_core::broker_glue::HubDrivers::new(std::sync::Arc::new(registry))
}

/// 更新前のキーだけを作るテスト用サービス。Hub の新規発行に旧方式の入口を足さない。
pub struct BeforeMigration;
impl banto_api_keys::ApiKeyScopes for BeforeMigration {
    const KEY_PREFIX: &'static str = "bh";
    fn validate_scope(_: &str) -> Result<(), String> {
        Ok(())
    }
}
pub type LegacyKeys = banto_api_keys::ApiKeysService<BeforeMigration>;

pub async fn legacy_key(pool: &sqlx::SqlitePool, name: &str, scopes: &[&str]) -> (String, i64) {
    let key = LegacyKeys::new(pool.clone())
        .issue(name, scopes.iter().map(|s| s.to_string()).collect(), None)
        .await
        .unwrap();
    (key.key, key.id)
}
pub async fn published_key(pool: &sqlx::SqlitePool, name: &str, scopes: &[&str]) -> (String, i64) {
    let key = banto_hub_core::api_keys::ApiKeysService::new(pool.clone())
        .issue(name, scopes.iter().map(|s| s.to_string()).collect(), None)
        .await
        .unwrap();
    (key.key, key.id)
}
