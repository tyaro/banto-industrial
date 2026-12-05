//! #1409: feature `wasm` なしのビルド用の `wasm_plugins`。WASM ドライバ（wasmtime）を
//! 含まないので、`BANTO_WASM_PLUGIN` / `BANTO_WASM_WRITE_PLUGIN` が設定されていたら、
//! 黙って無視せず、プラグインを拒否したときと同じ経路（ログ・Windows の startup message）
//! で知らせて、何も登録しない。設定が無ければ何もしない。

use banto_driver_api::DriverRegistry;

const SELECT_ENV: &str = "BANTO_WASM_PLUGIN";
const WRITE_SELECT_ENV: &str = "BANTO_WASM_WRITE_PLUGIN";

const MESSAGE: &str =
    "WASM plugin rejected: this build does not support WASM drivers (built without feature `wasm`)";

#[cfg(windows)]
static STARTUP_MESSAGE: std::sync::Mutex<Option<(bool, String)>> = std::sync::Mutex::new(None);

#[cfg(windows)]
pub(super) fn take_startup_message() -> Option<(bool, String)> {
    STARTUP_MESSAGE.lock().ok()?.take()
}

pub(super) fn register_from_env(_registry: &mut DriverRegistry) {
    #[cfg(windows)]
    if let Ok(mut slot) = STARTUP_MESSAGE.lock() {
        *slot = None;
    }
    if std::env::var_os(SELECT_ENV).is_none() && std::env::var_os(WRITE_SELECT_ENV).is_none() {
        return;
    }
    #[cfg(windows)]
    if let Ok(mut slot) = STARTUP_MESSAGE.lock() {
        *slot = Some((false, MESSAGE.into()));
    }
    banto_hub_core::hub_log::log_err_line(MESSAGE);
}
