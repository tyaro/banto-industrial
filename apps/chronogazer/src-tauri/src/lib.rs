//! ChronoGazer — Tauri entry point.
//!
//! Thin `tauri::command` adapters only (spec §10): all real logic lives in
//! `chronogazer-core` (`apps/chronogazer/core`) and `banto-server`
//! (`crates/banto-server`), neither of which has a `tauri` dependency, so
//! both are exercised by plain `cargo test` in environments (e.g. CI
//! containers without webkit2gtk) that cannot build this crate. This file
//! CANNOT be compiled in that same environment - keep changes here small,
//! mechanical, and easy to eyeball-verify against the crates it wires
//! together.
//!
//! M6 Phase B (spec §11) adds the embedded LAN server's lifecycle to this
//! crate: `AppState` gains the settings service, the app-wide
//! resource-change broadcast channel, the embedded server's own auth state,
//! and a slot for the currently-running server (if LAN access is enabled).
//! `setup()` forwards every broadcast event onto the webview via Tauri's own
//! event system (`banto://event`) - this is `TauriEventProvider`'s other
//! half (`packages/admin-core/src/events.ts`) - and auto-starts the server
//! if it was left enabled on a previous run.
//!
//! #392 A2 (docs/plan.md §5 H6 の A): the app is **tray-resident** - closing
//! the main window hides it and collection keeps running; the tray's 「終了」
//! (after a confirmation) runs the same exit cleanup as `RunEvent::Exit`
//! exactly once ([`exit_cleanup`]). A second launch focuses the existing
//! window (`tauri-plugin-single-instance`). See the [`tray`] module doc.
//!
//! #392 B1-2 (docs/chronogazer/chronogazer-service-design.md §4): startup and exit are the
//! engine's (`chronogazer_core::engine`, shared with `banto-serve` and the
//! future headless/service hosts). `setup()` runs [`launch_desktop`]: open it
//! (A1 lock → staged restore → `init_db`), decide the LAN auto-start, start it
//! (services → collection → listener), then the desktop-only parts
//! (autologin, `AppState`, window, Acrylic, tray; plus webview event
//! forwarding and the OS keyring). `AppState` holds the engine's service
//! handles (`EngineServices`) and its LAN listener slot; the exit cleanup is
//! the engine's shutdown, run once through the shared
//! `banto_desktop_tray::ExitCleanupOnce` ([`exit_cleanup`]).
//!
//! #392 (2026-10-12 owner decision): a startup failure never panics. It opens
//! an error window - the existing one for "already running" / an old-format
//! DB, otherwise a window that lets the user pick a remedy (choose the data
//! folder again / reset it, restore a backup / recreate the DB keeping the
//! old file, or quit) and then retries [`launch_desktop`] in the same process.
//! See the [`startup`] module.
//!
//! #392 B2-4b (docs/chronogazer/chronogazer-service-design.md §4): the desktop host uses
//! the same data root as `chronogazer-server` (`%ProgramData%\ChronoGazer`,
//! overridable with `CHRONOGAZER_ROOT`; [`startup::LaunchPaths`]; the auto-login
//! password stays in the OS keyring, decision 4), and tells
//! each user once that the old `%APPDATA%\dev.tyaro.chronogazer` data is no
//! longer used ([`legacy_notice`], decision 3 / O10). The old data is never
//! read, moved or deleted (H9).
//!
//! #392 B2-4c (docs/chronogazer/chronogazer-service-design.md §4): `setup()` no longer
//! always starts the in-process engine. [`shell::start`] asks the SCM about
//! the `ChronoGazer` service (and probes its `GET /api/host` when it is
//! `Running`), then picks one of three views with the pure
//! `chronogazer_core::shell_launch::decide`: connect a window to the
//! service's own HTTP UI (`http://127.0.0.1:<port>/`, no `AppState`, no
//! capabilities), run the engine in-process as before ([`launch_desktop`]),
//! or show a fallback window (SCM state, the probe's reason, retry / open
//! logs / quit). The service view is watched every 5 s and falls back when
//! the service goes away; the fallback view reconnects by itself, and only
//! the user's 「再試行」 starts the in-process engine. The tray follows the
//! view (three menus, [`tray`]). The exit cleanup first closes the shell's
//! door and waits for a running transition, so an engine that a retry
//! finishes starting after the exit began is shut down instead of being left
//! running. See the [`shell`] module.
//!
//! After #392 B2-4c (2026-10-15 owner decision): every "may we exit / which
//! state are we in / what to wait for and how long" decision of the shell
//! (transitions, recovery, the tray's quit confirmation, the exit door and its
//! budgets, opening windows) goes through ONE state machine with one lock and
//! one explicit table, [`lifecycle`]. Adding an entry point is adding a row.

// 2026-10-24 オーナー決定「案 A」: デスクトップの診断のログ（標準出力・標準エラー出力を
// 設定モードの間だけ `logs\chronogazer-desktop-YYYY-MM-DD.log` へ向け直す）。
mod diag_log;
mod keyring_store;
// #392 B2-4c の後: シェルのライフサイクルの状態機械（終了・切り替え・復旧の判断の表）。
mod lifecycle;
// #392 B2-4b（決定 3・O10）: 旧データ（`%APPDATA%`）の 1 回だけの案内。
mod desktop_join;
mod legacy_notice;
#[cfg(test)]
#[path = "../../core/tests/support/shared_issuer.rs"]
mod shared_issuer;
// #392 B2-4c: シェルの配線（3 つの画面・見張り・終了との競合）。
mod shell;
// #392（2026-10-12）: 起動に失敗したときの「エラーの窓と対処の選択」。
mod startup;
// #623 PR-4: 設定モード ⇔ 運用モードの切り替えの配線（設定画面・トレイ・Fallback の窓）。
mod switch;
mod tray;

use banto_core::{BantoError, FieldError, ListParams};
use banto_server::routes::AuditActor;
use banto_server::{ServerConfig, ServerEvent};
use chronogazer_core::audit::{AuditEntry, AuditLogList, AuditLogService};
use chronogazer_core::backup::{BackupInfo, PendingRestoreInfo};
use chronogazer_core::server_admin::{
    apply_server_settings, ApplyContext, LanControl, ServerStatusView,
};
use chronogazer_core::ui_settings::{UiSetting, UiSettingRevision, UiSettingsOwner};
// #383 段階2b / R1-C: 収集サービス。C-2 で `collect_*` コマンドと起動時の
// 自動開始を足し、C-3a で読み出し 3 本（現在値・接続状態・イベント一覧）を
// 足した（監査の `resource` も床も REST と共有の定数）。
use chronogazer_core::collect::{
    registry_exclusions, validate_export_request, validate_history_request, CollectEventList,
    CollectExport, CollectHistory, CollectOutcome, CollectorStateView, ConnectionView, EventPage,
    ExclusionView, Readout, StateIntervals, TimingResponse, ValuesResponse, COLLECT_AUDIT_RESOURCE,
    COLLECT_OPERATION_ROLE, COLLECT_READ_ROLE,
};
// #393: 表示グループ。検証・保存は REST と同じ `DisplayGroupService`。
use chronogazer_core::display_groups::{
    audit_detail as display_group_audit_detail, DisplayGroup, DisplayGroupPayload,
    DisplayGroupService, AUDIT_RESOURCE as DISPLAY_GROUPS_RESOURCE,
};
// #1207・#1231 PR 8a: 自由トレンド（REST と同じサービス・同じ検証・同じ権限の決まり）。
use chronogazer_core::free_trends::{
    audit_detail as free_trend_audit_detail, FreeTrend, FreeTrendActor, FreeTrendPayload,
    FreeTrendService, AUDIT_RESOURCE as FREE_TRENDS_RESOURCE,
};
use chronogazer_core::trend_notes::{
    NoteCreate, NoteEdit, NoteList, NoteQuery, NoteVoid, TrendNote, TrendNoteService,
};
// #392 B1-2: 起動と終了は `banto-serve` と共有のエンジン。
use chronogazer_core::engine::{
    EngineConfig, EngineListen, EngineRuntime, EngineServices, RunningEngine, ServerSlot,
};
use chronogazer_core::instance_lock::ChronoGazerHost;
// #532: 記録計の側のタグごとのしきい値。検証・保存は REST と同じ `TagThresholdService`。
use chronogazer_core::reports::compute::{
    parse_report_date, parse_report_month, DailyReportTable, MonthlyReportTable, YearlyReportTable,
};
use chronogazer_core::reports::day_start::settings::{
    ReportDayStartPayload, ReportDayStartSettings, ReportDayStartTimePayload,
};
use chronogazer_core::reports::finals::actions::{
    self as finals, CompleteRequest, FinalDetail, FinalFilter, FinalRow, FinalStatus, FinalTarget,
};
use chronogazer_core::reports::{
    audit_detail as report_audit_detail, Report, ReportDuplicatePayload, ReportPayload,
    ReportService, ReportSummary, AUDIT_RESOURCE as REPORTS_RESOURCE,
};
use chronogazer_core::rest::{alarm_feed, report_day_starts, report_finals, report_print};
use chronogazer_core::rest::{
    plc_connection_audit_detail, update_plc_connection, CollectionGroupPayload,
    PlcConnectionPayload, PlcConnectionResponse, TagPayload,
};
use chronogazer_core::settings::{
    lan_autostart_allowed, AuditSettings, AuthSettings, ServerSettings, SettingsService,
};
use chronogazer_core::tag_address::update_tag_checked;
use chronogazer_core::tag_integration::{
    audit_detail as tag_integration_audit_detail, TagIntegration, TagIntegrationPayload,
    TagIntegrationService, AUDIT_RESOURCE as TAG_INTEGRATION_RESOURCE,
};
use chronogazer_core::tag_thresholds::{
    audit_detail as tag_thresholds_audit_detail, TagThresholdService, TagThresholds,
    TagThresholdsPayload, AUDIT_RESOURCE as TAG_THRESHOLDS_RESOURCE,
};
use chronogazer_core::users::{Role, UserIdentity, UserSummary, UsersService};
// #383 段階2a / R1-B: レジストリ3サービスと行型。`chronogazer_core::lib.rs`の
// re-export 経由（invariant: このクレートは banto-tags を直接 depend
// しない - `db::DbPool` と同じ理由）。
use chronogazer_core::{CollectionGroup, Tag};
// #392 B1-2: 終了の後始末を 1 回に限る入れ物（banto-hub と共有、#586）。
use banto_desktop_tray::{ExitCleanupOnce, ExitCleanupOutcome};
// 待ちの上限と終了の起点は状態機械（[`lifecycle`]）が持つ。
use lifecycle::{ExitTrigger, EXIT_CLEANUP_BUDGET};
use serde::Serialize;
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{Emitter, Manager, State};
use tokio::sync::{broadcast, Mutex as AsyncMutex};

/// App-wide state managed by Tauri (spec §10, §11).
struct AppState {
    join_probe: Option<banto_server::identity::JoinerAdminLoginProbe>,
    /// The webview window's own session identity, set by `auth_login` (and
    /// the no-login mode's synthetic session) and cleared by `auth_logout` -
    /// all called directly via
    /// `invoke()`, never through `/api/auth/login`. `Some` means logged in;
    /// carrying the full `UserIdentity` (not just a bool) lets
    /// `auth_change_password` recover the current `username` without a
    /// second round trip. banto v1.7.0 #204: a [`DesktopSession`], so every
    /// place that establishes a session states which kind it is, and every
    /// read goes through [`current_session`].
    ///
    /// banto v2.0.0（banto #260, banto の docs/design/session-controller-design.md
    /// §5.3, I-11 - admin-template の同名フィールドを写したもの）: wrapped in
    /// an [`AuthSlot`] with a write sequence, so a command that `.await`s
    /// between reading the slot and writing it (login's argon2 verify,
    /// logout's settings read) only writes when nothing re-bound the slot
    /// meanwhile ([`cas_session`]).
    auth: Mutex<AuthSlot>,
    /// The slow `.await`s the session-changing commands make before they
    /// write [`AppState::auth`] (credential verification / first-user setup,
    /// the auth-mode read, and `auth_config_apply`'s save), injected so tests
    /// can hold a command at that point and fix the completion order (banto
    /// design §8.3). Production wraps `services.users`/`services.settings`
    /// ([`AuthIo::production`]).
    auth_io: AuthIo,
    /// Serializes "read the auth-mode settings, decide, act on the decision"
    /// (banto PR #264 re-review P2): [`save_auth_config`] holds it from
    /// its first settings read through the save and the session re-bind,
    /// [`logout_body`] holds it around its post-clear re-read and install,
    /// [`install_account_unless_auth_disabled`] around its mode check and
    /// install, and the autologin toggles around their read-modify-write of
    /// the same settings rows.
    ///
    /// LOCK ORDER: `auth_config_lock` -> [`AppState::auth`]. `auth` is a
    /// std `Mutex` that is never held across an `.await`, so nothing can
    /// hold it while waiting for this lock - the reverse order cannot occur.
    auth_config_lock: AsyncMutex<()>,
    /// The engine's service handles (#392 B1-2: built by
    /// `chronogazer_core::engine::OpenedEngine::start`, shared with
    /// `banto-serve`; each is a `Clone` handle onto the one on-disk SQLite
    /// pool). The webview's Tauri commands and the embedded LAN server's
    /// `/api/*` (`EngineServices::router`) use the SAME handles, so both see
    /// the same accounts (`users` - the webview session and the REST session
    /// check the same credential store, spec §8.2), settings, registry
    /// (#383 R1-B), collection runtime (#383 R1-C, auto-started by the
    /// engine) and audit trail (spec M14: every mutating command below
    /// records its entry with `origin: "tauri"` once it has succeeded, and
    /// [`require_role`] records `denied`).
    ///
    /// `services.rest_auth` is the embedded REST/SSE server's own bearer-token
    /// auth state - deliberately a SEPARATE token space from `auth` above:
    /// the webview window never logs in through `/api/auth/login`, so a LAN
    /// browser client logging in does not implicitly authenticate the
    /// desktop window, and vice versa. `services.events` is the app-wide
    /// resource-change/notice broadcast (spec §3.5), fanned out to the
    /// webview (`banto://event`, `setup()`) and, while the embedded server
    /// runs, to LAN browsers (`GET /api/events`).
    ///
    /// Nothing here is stopped by `AppState`: the exit cleanup stops the
    /// engine itself ([`shutdown_app_state`]).
    services: EngineServices,
    /// The embedded LAN server: `Some` while LAN access is enabled and
    /// successfully bound; `None` otherwise (disabled, or a previous bind
    /// attempt failed - see `server_apply`). The engine's own slot
    /// (`RunningEngine::server_slot`), so the engine's shutdown stops
    /// whatever `server_apply` last put here.
    server: Arc<ServerSlot>,
}

/// Result of `auth_login`. `superseded`/`seq` (banto #260,
/// design §5.3/I-19): `superseded` is `true` when the credentials were
/// valid but another command re-bound the session slot while this one was
/// verifying, so the session was NOT installed ([`cas_session`]); `seq` is
/// the slot's write sequence after this command, so the frontend provider
/// can tell whether the session changed without a second round trip.
#[derive(Debug, Clone, Serialize)]
struct LoginResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<&'static str>,
    success: bool,
    error: Option<String>,
    superseded: bool,
    seq: u64,
}

/// Result of `auth_logout` (banto #260): the slot's write sequence after the
/// command - unchanged when it did nothing (auth-disabled mode, or another
/// command re-bound the slot while the logout was reading settings).
#[derive(Debug, Clone, Serialize)]
struct LogoutResult {
    seq: u64,
}

/// Result of `auth_change_password` (banto #260): the slot's write sequence
/// after the command - advanced when the session was re-bound to the new
/// `auth_epoch`.
#[derive(Debug, Clone, Serialize)]
struct ChangePasswordResult {
    seq: u64,
}

/// Result of `auth_resolve` (banto #260, design §5.3): the whole session in
/// one round trip, tagged with which slot write it is about.
///
/// - `checked`: the slot's `seq` read before the first `.await` (the session
///   this answer validated);
/// - `current`: the `seq` after this call's own settle - `checked + 1` iff
///   this call cleared a revoked session, otherwise `checked`;
/// - `stale`: another command re-bound the slot while this call was reading
///   the store, so nothing was written and the answer is about nothing
///   current (the frontend provider rejects it and asks again).
#[derive(Debug, Clone, Serialize)]
struct AuthResolveResult {
    identity: Option<Identity>,
    /// `"account"` or `"local"` (auth-disabled mode's synthetic session);
    /// `None` when there is no session.
    kind: Option<&'static str>,
    checked: u64,
    current: u64,
    stale: bool,
}

/// The webview session slot (banto #260, design §5.3, I-11).
///
/// このファイルで「design §x」「I-n」「S-n」と書くのは banto リポジトリの
/// `docs/design/session-controller-design.md`（v2.0.0）の節・不変条件・シナリオ番号。
/// 実装は admin-template（`apps/admin-template/src-tauri/src/lib.rs`）の写し。
///
/// `seq` advances on every write that is MEANT to change the binding -
/// login/setup/config-apply installing a session, logout/settle clearing
/// one, `change_own_password` re-binding one - even when the value does not
/// change (a logout of `None` still advances it, so a login that started
/// before it can no longer install). It does NOT advance on a refresh of the
/// same binding (`settle_session` updating role/display name), nor on the
/// auth-disabled-mode logout no-op.
#[derive(Debug, Default)]
struct AuthSlot {
    session: Option<DesktopSession>,
    seq: u64,
}

impl AuthSlot {
    fn new(session: Option<DesktopSession>) -> Self {
        Self { session, seq: 0 }
    }
}

type AuthFuture<T> = futures_util::future::BoxFuture<'static, Result<T, BantoError>>;
/// `auth_login`'s credential check (design §8.3 `CredentialVerifier`).
type CredentialVerifier =
    Arc<dyn Fn(String, String) -> AuthFuture<Option<UserIdentity>> + Send + Sync>;
/// `auth_logout`'s auth-mode read (design §8.3 `AuthModeSource`).
type AuthModeSource = Arc<dyn Fn() -> AuthFuture<AuthSettings> + Send + Sync>;
/// `auth_config_apply`'s settings save. Not in design §8.3's sketch: injected
/// so a test can hold an apply right AFTER it saved (banto PR #264 re-review P2).
type AuthConfigSave = Arc<dyn Fn(AuthSettings) -> AuthFuture<()> + Send + Sync>;

/// アカウント（`users` の行の ID）に「パスワードの変更が必要」の印があるか
/// （`UsersService::password_change_required`）。試験が、この読取りと行の読取りの間で
/// 止められるように差し替えられる（[`read_session_source`]）。
type PasswordChangeSource = Arc<dyn Fn(UsersService, i64) -> AuthFuture<bool> + Send + Sync>;

/// See [`AppState::auth_io`].
struct AuthIo {
    verify: CredentialVerifier,
    auth_mode: AuthModeSource,
    save_auth_config: AuthConfigSave,
    password_change_required: PasswordChangeSource,
}

impl AuthIo {
    fn production(users: &UsersService, settings: &SettingsService) -> Self {
        let verify_users = users.clone();
        let save_settings = settings.clone();
        let settings = settings.clone();
        Self {
            password_change_required: Arc::new(|users, account_id| {
                Box::pin(async move { users.password_change_required(account_id).await })
            }),
            verify: Arc::new(move |username, password| {
                let users = verify_users.clone();
                Box::pin(async move { users.verify(&username, &password).await })
            }),
            auth_mode: Arc::new(move || {
                let settings = settings.clone();
                Box::pin(async move { settings.auth_config().await })
            }),
            save_auth_config: Arc::new(move |config| {
                let settings = save_settings.clone();
                Box::pin(async move { settings.set_auth_config(&config).await })
            }),
        }
    }
}

/// Read the slot's `seq` (and session) under one lock. Session-changing
/// commands call this BEFORE their first `.await` (I-11).
fn read_slot(state: &AppState) -> (Option<DesktopSession>, u64) {
    let slot = state.auth.lock().expect("auth mutex poisoned");
    (slot.session.clone(), slot.seq)
}

/// Compare-and-set the session slot (design §5.3, I-7/I-11): under one lock,
/// write `next` and advance `seq` only when `seq` is still `expected_seq`.
/// Advances even when `next` equals the current value. Returns whether it
/// wrote, and the `seq` after the call.
fn cas_session(state: &AppState, expected_seq: u64, next: Option<DesktopSession>) -> (bool, u64) {
    let mut slot = state.auth.lock().expect("auth mutex poisoned");
    if slot.seq != expected_seq {
        return (false, slot.seq);
    }
    slot.session = next;
    slot.seq += 1;
    (true, slot.seq)
}

#[derive(Debug, Clone, Serialize)]
struct Identity {
    #[serde(rename = "identityLink", skip_serializing_if = "Option::is_none")]
    identity_link: Option<banto_server::identity::IdentityLink>,
    #[serde(skip_serializing_if = "Option::is_none")]
    permissions: Option<Vec<String>>,
    id: String,
    name: String,
    /// Spec M10 RBAC: the account's role, as its lowercase wire string (see
    /// `chronogazer_core::users::Role::as_str`) - kept a plain `String`
    /// here rather than `Role` itself so this wire type does not need
    /// `Role: Deserialize` for a command return value that is only ever
    /// serialized outbound.
    role: String,
    /// banto v8 C3 (#790, ADR-0034 §1): the account's `users.account_uid` -
    /// the screen's owner key `acct:<accountId>`. Not set for the no-login
    /// session (it is not an account).
    #[serde(rename = "accountId", skip_serializing_if = "Option::is_none")]
    account_id: Option<String>,
    /// アカウントのパスワードの変更が必要な間だけ `true`（それ以外は欄が無い）。REST の
    /// `GET /api/auth/identity` と同じ欄。この間 `permissions` は空で、
    /// [`password_change_gate`] の通す口のほかは `Forbidden`。
    #[serde(
        rename = "passwordChangeRequired",
        skip_serializing_if = "std::ops::Not::not"
    )]
    password_change_required: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct AuthStatusResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    user_management: Option<banto_server::identity::UserManagement>,
}

/// `password_change_required`: そのセッションのアカウントに印があるか（[`Gated`] から
/// 取り出した値をそのまま渡す）。
fn identity_from(session: &DesktopSession, password_change_required: bool) -> Identity {
    let user = session.identity();
    // Convention shared with `chronogazer_core::rest` and `banto-serve`:
    // `Identity.id` is the account's `username` (not `UserIdentity.id`'s
    // numeric row id), so any layer holding only an `Identity` can still
    // recover "which account" for things like `change_password`.
    Identity {
        identity_link: match session {
            DesktopSession::Joined(account) => Some(account.link),
            _ => None,
        },
        permissions: match session {
            DesktopSession::Joined(account) => Some(account.permissions.clone()),
            // REST と同じ: 印のある間は空の一覧。
            _ => password_change_required.then(Vec::new),
        },
        id: user.username.clone(),
        name: user.display_name.clone(),
        role: user.role.to_string(),
        account_id: user.account_uid.clone(),
        password_change_required,
    }
}

/// 「先にパスワードを変える」印（`users.must_change_password`）のある人のセッションの扱い
/// （banto v17、admin-template の同名のモジュールの写し。REST の `Authorized` のデスクトップ版）。
///
/// 断るのが既定で、通すのは名指しの口だけ。欄を非公開にするためのモジュールで、[`Gated`] の
/// 中身は [`Gated::enforce`] か [`Gated::allowing_password_change`] でしか取り出せない。
///
/// - [`current_session`] と、その上の [`require_role`]・[`trend_session`]・[`desktop_ui_owner`]
///   などは、印のあるセッションを `BantoError::Forbidden` で断る。REST と同じく監査に
///   `denied` は書かない。セッションは残る。
/// - 答えるのは `auth_check`・`auth_identity`・`auth_resolve`・`auth_change_password` だけ。
///   `auth_logout` はセッションを確かめない。試験が呼び手を固定している。
/// - 印は毎回 DB から、アカウントの行より先に読む（[`read_session_source`]）。認証なしと
///   共通認証のセッションは、この DB にアカウントが無いので対象外（共通認証は、発行元が
///   印のある人のログインと証明の見直しを断る）。
mod password_change_gate {
    use banto_core::BantoError;

    /// セッションのアカウントにパスワードの変更が必要か（行の直前に読んだもの）。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) struct PasswordChangeMark(bool);

    impl PasswordChangeMark {
        /// この DB にアカウントの無いセッション。
        pub(super) const NO_ACCOUNT: Self = Self(false);

        /// `UsersService::password_change_required` の答え。
        pub(super) fn read(required: bool) -> Self {
            Self(required)
        }
    }

    /// 有効なセッションと、そのアカウントの印。
    #[derive(Debug)]
    pub(super) struct Gated<T> {
        value: T,
        mark: PasswordChangeMark,
    }

    impl<T> Gated<T> {
        pub(super) fn new(value: T, mark: PasswordChangeMark) -> Self {
            Self { value, mark }
        }

        /// 印があれば `Forbidden`。通す口のほかは全部これを通る。
        pub(super) fn enforce(self) -> Result<T, BantoError> {
            if self.mark.0 {
                Err(BantoError::Forbidden)
            } else {
                Ok(self.value)
            }
        }

        /// 印があっても取り出す（2 つ目が印の有無）。印のある人がその状態を抜けるのに
        /// 要る口だけが使う。
        pub(super) fn allowing_password_change(self) -> (T, bool) {
            (self.value, self.mark.0)
        }
    }
}
use password_change_gate::{Gated, PasswordChangeMark};

/// `UserIdentity.id` shown for the synthetic auth-disabled-mode ("local")
/// session (spec M11). Display only: whether a session is synthetic is the
/// [`DesktopSession`] variant, never this value (a `users` row could in
/// principle be inserted with id 0).
const LOCAL_SESSION_ID: i64 = 0;

/// Message for a `LoginResult { superseded: true }` (the credentials were
/// valid, but another session was established first).
const SUPERSEDED_LOGIN_MESSAGE: &str =
    "別のセッションが先に確定したため、このログインは適用されませんでした";

/// 個人の画面設定を確かめる。発行元の人は同名の別人と共有しないよう、
/// 名前や数値 ID ではなく、照合済みの証明にある sub だけを使う。
fn subject_owner(identity: &UserIdentity) -> Result<UiSettingsOwner, BantoError> {
    identity
        .account_uid
        .clone()
        .filter(|uid| !uid.is_empty())
        .map(UiSettingsOwner::Subject)
        .ok_or(BantoError::Unauthorized)
}

async fn desktop_ui_owner(state: &AppState) -> Result<UiSettingsOwner, BantoError> {
    match current_session(state)
        .await?
        .ok_or(BantoError::Unauthorized)?
    {
        DesktopSession::AuthDisabledLocal(_) => Ok(UiSettingsOwner::Local),
        DesktopSession::Joined(account) => subject_owner(&account.identity),
        DesktopSession::Account(user) => Ok(UiSettingsOwner::Account(user.id)),
    }
}

/// The synthetic auth-disabled-mode session's username ([`local_identity`]).
/// A reserved name (`chronogazer_core::local_grant::RESERVED_USERNAMES`), so no
/// account can carry it.
const LOCAL_SESSION_USERNAME: &str = "local";

/// Whether `identity` is the synthetic auth-disabled-mode session
/// ([`local_identity`]) - for the audit attribution only (the session itself is
/// told apart by its [`DesktopSession`] variant).
fn is_local_identity(identity: &UserIdentity) -> bool {
    identity.id == LOCAL_SESSION_ID && identity.username == LOCAL_SESSION_USERNAME
}

/// banto v8 (ADR-0034 section 3): who the audit log attributes a desktop
/// command to. An account is itself (`actor_id` = its `users.id`,
/// `actor_uid` = its `users.account_uid` since banto v12, kind
/// `account`); the no-login session is the built-in `admin` (`actor_id` = the
/// built-in row's id read at startup, kind `local`) with the session's own
/// role. In a joining app there is no built-in row and no numeric actor id.
fn desktop_audit_actor(identity: &UserIdentity, builtin_admin_id: Option<i64>) -> AuditActor {
    if is_local_identity(identity) {
        AuditActor {
            username: chronogazer_core::users::BUILTIN_ADMIN_USERNAME.to_string(),
            id: builtin_admin_id,
            uid: None,
            role: identity.role.as_str().to_string(),
            kind: chronogazer_core::audit::ACTOR_KIND_LOCAL.to_string(),
        }
    } else if builtin_admin_id.is_none() {
        AuditActor {
            username: identity.username.clone(),
            id: None,
            uid: identity.account_uid.clone(),
            role: identity.role.as_str().to_string(),
            kind: chronogazer_core::audit::ACTOR_KIND_ACCOUNT.to_string(),
        }
    } else {
        AuditActor::account(
            &identity.username,
            identity.id,
            identity.account_uid.as_deref(),
            identity.role.as_str(),
        )
    }
}

/// `actor_username` of [`desktop_audit_actor`] (for the entries built field by field).
fn desktop_audit_username(identity: &UserIdentity) -> &str {
    if is_local_identity(identity) {
        chronogazer_core::users::BUILTIN_ADMIN_USERNAME
    } else {
        &identity.username
    }
}

/// `actor_id` of [`desktop_audit_actor`].
fn desktop_audit_actor_id(identity: &UserIdentity, builtin_admin_id: Option<i64>) -> Option<i64> {
    if is_local_identity(identity) {
        builtin_admin_id
    } else {
        builtin_admin_id.map(|_| identity.id)
    }
}

/// `actor_kind` of [`desktop_audit_actor`].
fn desktop_audit_actor_kind(identity: &UserIdentity) -> &'static str {
    if is_local_identity(identity) {
        chronogazer_core::audit::ACTOR_KIND_LOCAL
    } else {
        chronogazer_core::audit::ACTOR_KIND_ACCOUNT
    }
}

/// The webview session (banto v1.7.0 #204, admin-template の同名の型を写した
/// もの). An enum rather than a bare `UserIdentity` so there is no way to
/// establish or read a session without saying whether it belongs to a
/// `users` account - and therefore how [`current_session`] re-validates it.
#[derive(Debug, Clone, PartialEq)]
enum DesktopSession {
    Joined(desktop_join::Account),
    /// A `users` account (`auth_login`, autologin): bound to
    /// the row's `id` + `auth_epoch` it was established with and
    /// re-validated against that row on every command.
    Account(UserIdentity),
    /// The synthetic identity of auth-disabled mode (spec M11,
    /// 「認証なしのローカルモード」). There is no account behind it; it is
    /// valid exactly while auth-disabled mode is ON, with that mode's
    /// CURRENT role - re-checked on every command too. Turning the mode OFF
    /// ends it on the next command (the login screen takes over).
    AuthDisabledLocal(UserIdentity),
}

impl DesktopSession {
    fn identity(&self) -> &UserIdentity {
        match self {
            Self::Joined(account) => &account.identity,
            Self::Account(identity) | Self::AuthDisabledLocal(identity) => identity,
        }
    }
}

/// The webview session, re-validated on every command (banto v1.7.0 #204, the Tauri
/// twin of `banto_server::AuthState::authenticate`):
///
/// - no session -> `Ok(None)`;
/// - [`DesktopSession::Account`]: the `users` row is re-read. Account gone,
///   or a different row id (deleted and re-created under the same username)
///   or `auth_epoch` (role change, password change/reset - from EITHER
///   transport) than the session was established with -> the session is
///   cleared and `Ok(None)`; otherwise the account's CURRENT row (role
///   included), which is also written back to the cached session;
/// - [`DesktopSession::AuthDisabledLocal`]: auth-disabled mode is re-read.
///   Turned off -> cleared and `Ok(None)` (the login screen takes over);
///   otherwise the synthetic identity with the mode's CURRENT role.
///
/// A read failure is `Err` and leaves the session in place (a DB hiccup must
/// not log the user out), failing the command instead. The decision after
/// the read is [`settle_session`] (the session may have changed while the
/// read was in flight). The lock is never held across an `.await`.
///
/// banto #260: when the slot was re-bound while the read was in flight
/// ([`Settled::Stale`]), nothing is written and this command decides on the
/// CURRENT session's binding (valid iff `fresh` reports exactly it) - the
/// same answer the pre-#260 `settle_session` gave in that case, so ordinary
/// commands keep their behavior; only `auth_resolve` reports the staleness.
///
/// 印のあるアカウントの有効なセッションは `Err(BantoError::Forbidden)`
/// （[`password_change_gate`]。終わったセッションの「なし」が先）。
async fn current_session(state: &AppState) -> Result<Option<DesktopSession>, BantoError> {
    match gated_session(state).await? {
        Some((gated, _)) => gated.enforce().map(Some),
        None => Ok(None),
    }
}

/// 印があっても今のセッションを返す（2 つ目が印の有無、3 つ目がそれを読んだときの `seq`）。
/// `auth_check`・`auth_identity`・`auth_change_password` だけが使う
/// （[`password_change_gate`]）。ほかは [`current_session`] を使う。
async fn session_allowing_password_change(
    state: &AppState,
) -> Result<Option<(DesktopSession, bool, u64)>, BantoError> {
    Ok(gated_session(state).await?.map(|(gated, seq)| {
        let (session, required) = gated.allowing_password_change();
        (session, required, seq)
    }))
}

/// [`current_session`] の、印の扱いを呼び手に選ばせる形。`seq` は [`settle_session`] の
/// 同じロックの中で読んだもの。
///
/// 読んだ印は、それを読んだセッションとだけ組にする。読んでいる間にスロットが別の結び付き
/// （別の人、同じ人の変更後のログイン）に替わっていたら、その印は使わずに 1 回だけ読み直す。
/// 読み直しの間にもう一度替わったら「セッションなし」（書き込みはしない。画面が聞き直す）。
async fn gated_session(
    state: &AppState,
) -> Result<Option<(Gated<DesktopSession>, u64)>, BantoError> {
    for _ in 0..2 {
        let (cached, seq_at_entry) = read_slot(state);
        let Some(cached) = cached else {
            return Ok(None);
        };
        let SourceRead { fresh, mark } = read_session_source(state, &cached).await?;
        let (session, seq) = match settle_session(state, &cached, fresh, seq_at_entry) {
            Settled::Settled {
                session, seq_after, ..
            } => (session, seq_after),
            Settled::Stale {
                valid_now: Some(now),
                ..
            } if !same_binding(&now, &cached) => continue,
            Settled::Stale { valid_now, seq_now } => (valid_now, seq_now),
        };
        return Ok(session.map(|session| (Gated::new(session, mark), seq)));
    }
    Ok(None)
}

/// [`read_session_source`] が読んだもの: セッションの元と、その直前に読んだ印。
struct SourceRead {
    fresh: Option<DesktopSession>,
    mark: PasswordChangeMark,
}

/// What the store says NOW about the session `cached` stands for: the
/// `users` row for an account session, or - for the synthetic session - the
/// synthetic identity with the mode's current role while auth-disabled mode
/// is on (`None` once it is off).
///
/// アカウントは、印を**先に**、行を後に読む。順を入れ替えない: 印を付ける操作は同じ
/// `UPDATE` で `auth_epoch` を進めるので、印を読んだ後に付いた印は、後から読む行の
/// `auth_epoch` の違いで捕まる（セッションが終わる）。印が読めなければ、行が読めないときと
/// 同じく `Err`（コマンドは失敗し、セッションは残る）。
async fn read_session_source(
    state: &AppState,
    cached: &DesktopSession,
) -> Result<SourceRead, BantoError> {
    Ok(match cached {
        DesktopSession::Joined(account) => SourceRead {
            fresh: account.refresh(state).await?,
            mark: PasswordChangeMark::NO_ACCOUNT,
        },
        DesktopSession::Account(session) => {
            let users = &state.services.users;
            let mark = PasswordChangeMark::read(
                (state.auth_io.password_change_required)(users.clone(), session.id).await?,
            );
            let fresh = users
                .get_by_username(&session.username)
                .await?
                .map(DesktopSession::Account);
            SourceRead { fresh, mark }
        }
        DesktopSession::AuthDisabledLocal(session) => {
            let config = state.services.settings.auth_config().await?;
            let fresh = config.disabled.then(|| {
                DesktopSession::AuthDisabledLocal(UserIdentity {
                    role: config.disabled_role,
                    ..session.clone()
                })
            });
            SourceRead {
                fresh,
                mark: PasswordChangeMark::NO_ACCOUNT,
            }
        }
    })
}

/// 今のセッションにイベントを渡してよいか（[`forward_events`]）。共通認証のセッションは
/// [`current_session`] で確かめると無操作の期限が延びるので、延ばさない確認を使う。
async fn may_receive_events(state: &AppState) -> bool {
    match read_slot(state) {
        (Some(DesktopSession::Joined(account)), seq) => {
            account.is_live(state).await && read_slot(state).1 == seq
        }
        _ => matches!(current_session(state).await, Ok(Some(_))),
    }
}

/// エンジンのイベントを画面へ渡す（チャンネルが閉じるまで）。`GET /api/events` が
/// `require_auth` を通るのと同じく、使えるセッションがある間だけ渡す:
/// ログイン画面、印のある人、DB が答えられない間には渡さない。渡さなかったものは後からも
/// 送らない（画面は開いたときに読む）。
async fn forward_events(
    state: &AppState,
    mut events: broadcast::Receiver<ServerEvent>,
    mut emit: impl FnMut(ServerEvent),
) {
    loop {
        match events.recv().await {
            Ok(event) => {
                if may_receive_events(state).await {
                    emit(event);
                }
            }
            // A slow/absent listener fell behind: skip the gap
            // rather than tearing down the forwarding task.
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}

/// Do `a` and `b` carry the same session binding: the same kind and, for an
/// account, the same row id and `auth_epoch`?
fn same_binding(a: &DesktopSession, b: &DesktopSession) -> bool {
    match (a, b) {
        (DesktopSession::Joined(a), DesktopSession::Joined(b)) => a.same_binding(b),
        (DesktopSession::Account(a), DesktopSession::Account(b)) => {
            a.id == b.id && a.auth_epoch == b.auth_epoch
        }
        (DesktopSession::AuthDisabledLocal(_), DesktopSession::AuthDisabledLocal(_)) => true,
        _ => false,
    }
}

/// Outcome of [`settle_session`] (banto #260, design §5.3).
#[derive(Debug)]
enum Settled {
    /// The slot's `seq` moved since `seq_at_entry` (another command
    /// installed, cleared or re-bound the session while the store was being
    /// read). Nothing was written. `valid_now` is the CURRENT session (the
    /// slot's value, newer than `fresh`) if its own binding is exactly what
    /// `fresh` reports (e.g. a re-bind by `change_own_password` that `fresh`
    /// already reflects), for the
    /// ordinary commands' [`current_session`]; `auth_resolve` reports
    /// `stale` instead of using it. `seq_now` は `valid_now` と同じロックで読んだ `seq`。
    Stale {
        valid_now: Option<DesktopSession>,
        seq_now: u64,
    },
    /// The slot was not re-bound meanwhile, and was settled from `fresh`.
    /// `seq_after == seq_before + 1` iff this call cleared the session.
    Settled {
        session: Option<DesktopSession>,
        seq_before: u64,
        seq_after: u64,
    },
}

/// Decide on `fresh` (read with no lock held) against the session as it is
/// NOW, under one lock:
///
/// - if the slot's `seq` is no longer `seq_at_entry` (read together with
///   `cached`, before the store read), the session was re-bound meanwhile:
///   write nothing and return [`Settled::Stale`] (banto #260, I-11/I-23);
/// - otherwise the slot still holds `cached`'s binding (only same-binding
///   refreshes, which do not move `seq`, can have happened). Valid iff that
///   binding is exactly what `fresh` reports: refreshed to `fresh` (current
///   role and name) WITHOUT advancing `seq`. Not valid (account gone,
///   re-keyed, `auth_epoch` advanced - role change included - or
///   auth-disabled mode turned off): cleared, advancing `seq`.
///
/// This never moves a session to the store's newest epoch on its behalf: a
/// session that was not itself re-bound still ends.
///
/// Why a refresh never writes an old answer back over a newer write: every
/// write to the slot that changes what the session is authorized as advances
/// `seq` - a (re-)bind, a clear, and (re-review of banto #266 P1, S-96) a role
/// change of the synthetic session by [`rebind_local_session`]. So an
/// unchanged `seq` means nothing was written since `cached`/`fresh` were
/// read, and `fresh` is at least as new as the slot. (An account's role
/// change advances its `auth_epoch`, so `fresh` is not the same binding and
/// the session is cleared instead.) The one thing a refresh can still put
/// back is an account's `display_name` (freshness audit of banto #266, P3-1): two
/// concurrent refreshes of the same binding do not move `seq`, so the one
/// that read the store first may write last. That is accepted: the name is
/// display only (authorization reads role/epoch, which a refresh cannot
/// rewind), and the next check refreshes it again; there is no version on
/// the name to compare.
fn settle_session(
    state: &AppState,
    cached: &DesktopSession,
    fresh: Option<DesktopSession>,
    seq_at_entry: u64,
) -> Settled {
    let mut slot = state.auth.lock().expect("auth mutex poisoned");
    let valid = match slot.session.as_ref() {
        Some(now) => fresh.filter(|fresh| same_binding(now, fresh)),
        None => None,
    };
    if slot.seq != seq_at_entry {
        // The slot was written after `fresh` was read, so the slot's own
        // value is the newer one: report IT (not `fresh`) when the binding
        // matches - e.g. a Local role changed by an apply after this read
        // (freshness audit of banto #266, P3-2, S-102).
        let valid_now = valid.and(slot.session.clone());
        return Settled::Stale {
            valid_now,
            seq_now: slot.seq,
        };
    }
    debug_assert!(slot
        .session
        .as_ref()
        .is_some_and(|now| same_binding(now, cached)));
    let seq_before = slot.seq;
    if valid.is_some() {
        slot.session = valid.clone();
    } else {
        slot.session = None;
        slot.seq += 1;
    }
    Settled::Settled {
        session: valid,
        seq_before,
        seq_after: slot.seq,
    }
}

/// Require an active webview session with at least role `min` (spec M10
/// RBAC), returning the caller's [`UserIdentity`] on success so callers that
/// also need "which account is this" (e.g. `users_delete`'s self-deletion
/// guard) do not have to re-lock `state.auth`. No session at all ->
/// `BantoError::Unauthorized` (401-equivalent); a session that exists but is
/// under-privileged -> `BantoError::Forbidden` (403-equivalent) - mirrors
/// `chronogazer_core::rest`'s `require_auth` then `require_role_at_least`
/// distinction on the REST side.
///
/// `resource` (spec M14) tags the audit entry recorded when an
/// AUTHENTICATED session's role is too low - mirrors REST's
/// `RoleGuard`/`require_role_at_least`. The no-session (`Unauthorized`) case
/// is deliberately NOT recorded, same reasoning as the REST side: it means
/// there is nothing resembling a real user to attribute a denial to, not a
/// meaningful RBAC decision.
///
/// `async` (unlike its pre-M14 form) only to `.await` that audit write -
/// every call site is already inside an `async fn` Tauri command. The
/// `state.auth` lock is dropped (via the `identity` clone below) BEFORE the
/// `.await`, since `std::sync::MutexGuard` is `!Send` and holding one across
/// an await point would make the command's future `!Send` (which `tauri`
/// requires).
///
/// banto v1.7.0 #204: the session is re-validated against the `users` table
/// first ([`current_session`]) - the role checked (and the identity
/// returned) is the account's CURRENT one, and a deleted/re-keyed account's
/// session is ended (`Unauthorized`), exactly like REST's `require_auth` +
/// `RoleGuard`.
async fn require_role(
    state: &AppState,
    min: Role,
    resource: &str,
) -> Result<UserIdentity, BantoError> {
    let current = current_session(state)
        .await?
        .map(|session| session.identity().clone());
    match current {
        Some(identity) if identity.role.at_least(min) => Ok(identity),
        Some(identity) => {
            state
                .services
                .audit
                .record(AuditEntry {
                    actor_username: Some(desktop_audit_username(&identity)),
                    actor_id: desktop_audit_actor_id(&identity, state.services.builtin_admin_id),
                    actor_uid: identity.account_uid.as_deref(),
                    actor_role: Some(identity.role.as_str()),
                    actor_kind: Some(desktop_audit_actor_kind(&identity)),
                    action: "denied",
                    resource,
                    entity_id: None,
                    detail: None,
                    origin: "tauri",
                    result: "denied",
                })
                .await;
            Err(BantoError::Forbidden)
        }
        None => Err(BantoError::Unauthorized),
    }
}

/// Record a successful, actor-attributed audit event from a Tauri command
/// (spec M14): `origin` is always `"tauri"` and `result` always `"ok"`.
/// banto v2.0.0 移行で admin-template の同名ヘルパーを写したもの - 認証の
/// コマンド（login/setup/logout、認証モードの切替に伴うセッションの付け替え、
/// autologin・settings_set）だけが使う。それ以外の既存コマンドは従来どおり
/// `AuditEntry` を手で組み立てている（この PR では書き換えない）。
async fn record_ok(
    audit: &AuditLogService,
    actor: &AuditActor,
    action: &str,
    resource: &str,
    entity_id: Option<&str>,
    detail: Option<serde_json::Value>,
) {
    audit
        .record(AuditEntry::by(
            Some(actor),
            "tauri",
            action,
            resource,
            entity_id,
            detail,
            "ok",
        ))
        .await;
}

/// 設定画面の「運用モードに切り替える」（#623 PR-4、[`switch::request_switch_to_operation`]）。
/// admin だけ（サービスの開始と自動開始の設定を伴う）。受け付けたら `Ok`（この後プロセスは
/// 記録エンジンを止めて終わり、新しいシェルが続ける）。断った理由は `BadRequest` の文で返す。
#[tauri::command]
async fn switch_to_operation_mode(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    auto_start: bool,
) -> Result<(), BantoError> {
    require_role(&state, Role::Admin, "settings").await?;
    switch::request_switch_to_operation(&app, auto_start)
        .await
        .map_err(BantoError::BadRequest)
}

/// Smoke-test command used by the frontend to verify the bridge.
#[tauri::command]
fn ping() -> &'static str {
    concat!("banto ", env!("CARGO_PKG_VERSION"))
}

/// 自前のときは従来どおり空。参加のときはログイン画面と設定画面に管理先を知らせる。
#[tauri::command]
async fn auth_status(state: State<'_, AppState>) -> Result<AuthStatusResult, BantoError> {
    Ok(AuthStatusResult {
        user_management: state
            .services
            .joiner
            .as_ref()
            .and_then(|role| role.user_management().cloned()),
    })
}

/// `LoginResult.error` of a login/setup refused because auth-disabled mode is
/// on (S-95).
const AUTH_DISABLED_LOGIN_MESSAGE: &str =
    "ログイン不要モード中はアカウントでログインできません。設定で通常のログインに戻してください";

/// The refusal of a login/setup in auth-disabled mode (owner decision on
/// banto #266, S-95): `success: false`, not `superseded` (no other session won a
/// race - the mode forbids it), nothing written, the current `seq`. An `Ok`
/// result rather than an `Err`, so the TS provider observes the unchanged
/// `seq` and reports nothing (I-19), and the login screen shows `error`.
fn auth_disabled_login_result(state: &AppState) -> LoginResult {
    LoginResult {
        kind: None,
        success: false,
        error: Some(AUTH_DISABLED_LOGIN_MESSAGE.to_string()),
        superseded: false,
        seq: read_slot(state).1,
    }
}

/// Install a verified account session only while auth-disabled mode is off
/// (owner decision on banto #266, S-95): so that
/// `auth.disabled == true <=> DesktopSession::AuthDisabledLocal` holds
/// always. Under `auth_config_lock` (taken AFTER the password check, never
/// held across it), the mode is read and, if it is off, the session is
/// installed with the `seq` compare-and-set ([`install_login`]); if it is on,
/// nothing is written. `auth_config_apply(true)` re-binds under the same lock
/// right after its save, so the two cannot interleave: an apply first leaves
/// Local (this refuses), a login first leaves Account (the apply then
/// replaces it). A failed mode read is an `Err` returned before any slot
/// write (I-19). Lock order: `auth_config_lock` -> `state.auth`.
async fn install_account_unless_auth_disabled(
    state: &AppState,
    seq_at_entry: u64,
    identity: UserIdentity,
) -> Result<LoginResult, BantoError> {
    let _auth_config = state.auth_config_lock.lock().await;
    if state.services.settings.auth_config().await?.disabled {
        return Ok(auth_disabled_login_result(state));
    }
    Ok(install_login(
        state,
        seq_at_entry,
        DesktopSession::Account(identity),
    ))
}

/// Install a verified login/setup session with [`cas_session`] and build the
/// command result: `superseded` when the slot was re-bound after
/// `seq_at_entry`.
fn install_login(state: &AppState, seq_at_entry: u64, session: DesktopSession) -> LoginResult {
    let (written, seq) = cas_session(state, seq_at_entry, Some(session));
    if written {
        LoginResult {
            kind: None,
            success: true,
            error: None,
            superseded: false,
            seq,
        }
    } else {
        LoginResult {
            kind: None,
            success: false,
            error: Some(SUPERSEDED_LOGIN_MESSAGE.to_string()),
            superseded: true,
            seq,
        }
    }
}

/// banto #260 (design §5.3, S-16): the session is installed only if no other
/// command (a logout, another login) re-bound the slot while the password
/// was being verified. The `login` audit entry is still recorded at
/// verification success, before the install (design §1.7, decision 7).
#[tauri::command]
async fn auth_login(
    state: State<'_, AppState>,
    username: String,
    password: String,
) -> Result<LoginResult, BantoError> {
    login_body(&state, username, password).await
}

/// Body of [`auth_login`] (testable with a plain `&AppState`, design §8.3).
/// Slot-clearing errors: none - every `Err` is returned before the slot is
/// written (the TS provider's revision relies on this, design I-19).
async fn login_body(
    state: &AppState,
    username: String,
    password: String,
) -> Result<LoginResult, BantoError> {
    let (_, seq_at_entry) = read_slot(state);
    // Owner decision on banto #266 (S-95): refused in auth-disabled mode - before
    // the (slow) password check, which then records nothing; and again at
    // the install, after the check (see
    // [`install_account_unless_auth_disabled`]).
    if state.services.settings.auth_config().await?.disabled {
        return Ok(auth_disabled_login_result(state));
    }
    if state.services.joiner.is_some() {
        return desktop_join::login(state, seq_at_entry, &username, &password).await;
    }
    match (state.auth_io.verify)(username.clone(), password).await? {
        Some(identity) => {
            // Recorded at verification success, before the install decides
            // (design §1.7, decision 7) - as for a superseded login.
            record_ok(
                &state.services.audit,
                &desktop_audit_actor(&identity, state.services.builtin_admin_id),
                "login",
                "auth",
                None,
                None,
            )
            .await;
            install_account_unless_auth_disabled(state, seq_at_entry, identity).await
        }
        None => {
            state
                .services
                .audit
                .record(AuditEntry {
                    // Bounded like the REST path (banto #278, admin-template
                    // v3.0.0 の `login_body` と同じ形): the name is
                    // caller-supplied and need not be a real account. The
                    // dummy argon2 verify for an over-long name happens inside
                    // `UsersService::verify` (`auth_io.verify`).
                    actor_username: Some(&chronogazer_core::users::bound_username_for_audit(
                        &username,
                    )),
                    actor_id: None,
                    actor_uid: None,
                    actor_role: None,
                    actor_kind: None,
                    action: "login_failed",
                    resource: "auth",
                    entity_id: None,
                    detail: None,
                    origin: "tauri",
                    result: "failed",
                })
                .await;
            Ok(LoginResult {
                kind: None,
                success: false,
                error: Some("ユーザー名またはパスワードが違います".to_string()),
                superseded: false,
                seq: read_slot(state).1,
            })
        }
    }
}

/// No-op while auth-disabled mode is on (spec M11): that mode has no login
/// screen to fall back to, so clearing `state.auth` here would strand the
/// webview with no session at all until the next app restart re-runs the
/// bootstrap in `run()`. Re-synthesizing the identity inline (instead of
/// just refusing to clear it) was considered and rejected as needlessly
/// complex for the same outcome - the simpler "logout does nothing in this
/// mode" reads clearly at the call site and matches auth-disabled mode's
/// framing as "this whole device is trusted, there is no session to log out
/// of". Spec M14: that no-op path deliberately records no `logout` entry
/// either - nothing actually changed.
///
/// banto #260 (design §5.3, S-17/S-67): the slot is cleared only if no other
/// command re-bound it while the auth mode was being read ([`cas_session`]
/// against the `seq` read before the first `.await`, advancing `seq` even
/// when there was no session). A logout overtaken by a login leaves that
/// login's session in place and records no `logout`. The auth-disabled
/// no-op does not advance `seq`. A logout that cleared re-reads the mode
/// and, if auth-disabled mode was switched on meanwhile, installs the
/// synthetic session (banto PR #264 review P1, see [`logout_body`]). Either way
/// the result carries the `seq` after the command.
#[tauri::command]
async fn auth_logout(state: State<'_, AppState>) -> Result<LogoutResult, BantoError> {
    logout_body(&state).await
}

/// Body of [`auth_logout`] (testable with a plain `&AppState`, design §8.3).
/// Slot-clearing errors: none - every `Err` is returned before the slot is
/// written (the TS provider's revision relies on this, design I-19).
async fn logout_body(state: &AppState) -> Result<LogoutResult, BantoError> {
    let (previous, seq_at_entry) = read_slot(state);
    if (state.auth_io.auth_mode)().await?.disabled {
        return Ok(LogoutResult {
            seq: read_slot(state).1,
        });
    }
    let (written, mut seq) = cas_session(state, seq_at_entry, None);
    if !written {
        return Ok(LogoutResult { seq });
    }
    // banto PR #264 review P1: the mode read above may be stale - auth-disabled
    // mode can have been switched on before this clear. (Since the owner
    // review of banto #266 P1 an apply re-binds the session right after its save,
    // which moves `seq` so this clear would not have been written; the
    // re-read is kept as the defense for any path that saves the mode
    // without re-binding.) Re-read the mode and, if it is now disabled, install
    // the synthetic session - but only while the slot is still exactly what
    // this clear left (`seq` unchanged and empty), so a later login or a
    // config-apply that already installed it is never overwritten and the
    // synthetic session is never installed twice ([`rebind_local_session`]
    // with this clear's `seq`: an unchanged `seq` means the slot is still
    // the empty one this clear left).
    //
    // A failed re-read is NOT an error of this logout: the clear has
    // happened (and an `Err` after a slot write would break the TS
    // provider's "errors are returned before the slot is written" contract,
    // design I-19), so the logout reports success and installs nothing. The
    // gap is then filled by the next `auth_config_apply`, or by `run()`'s
    // bootstrap on the next launch.
    //
    // banto PR #264 re-review P2: the re-read and the install run under
    // `auth_config_lock`, so an `apply(false)` cannot complete between the
    // value read here and the install based on it. The FIRST read (the
    // auth-disabled no-op decision above) stays outside the lock: it writes
    // nothing on its own, and a stale "enabled" answer there is exactly what
    // this re-read corrects; a stale "disabled" answer only makes this
    // logout a no-op that the frontend re-resolves.
    let rebind = {
        let _auth_config = state.auth_config_lock.lock().await;
        match (state.auth_io.auth_mode)().await {
            Ok(config) if config.disabled => {
                let (rebind, seq_now) =
                    rebind_local_session(state, config.disabled_role, Some(seq), false);
                seq = seq_now;
                rebind
            }
            Ok(_) => LocalRebind::Skipped,
            Err(err) => {
                eprintln!("banto: ログアウト後の認証モードの再読み込みに失敗しました: {err}");
                LocalRebind::Skipped
            }
        }
    };
    if let Some(session) = previous {
        record_ok(
            &state.services.audit,
            &desktop_audit_actor(session.identity(), state.services.builtin_admin_id),
            "logout",
            "auth",
            None,
            None,
        )
        .await;
    }
    // Only `Installed` can happen here: with `seq` unchanged since the clear,
    // the slot is empty.
    record_local_rebind(
        &state.services.audit,
        state.services.builtin_admin_id,
        &rebind,
    )
    .await;
    Ok(LogoutResult { seq })
}

/// banto v1.7.0 #204: validated like every other command ([`current_session`]), so
/// a session ended by a change to its account reports "logged out" here
/// too, not just on the next guarded command.
///
/// 印のある人のセッションも「ログイン済み」（REST の `GET /api/auth/check` と同じ）。
#[tauri::command]
async fn auth_check(state: State<'_, AppState>) -> Result<bool, BantoError> {
    auth_check_body(&state).await
}

/// Body of [`auth_check`] (testable with a plain `&AppState`).
async fn auth_check_body(state: &AppState) -> Result<bool, BantoError> {
    Ok(session_allowing_password_change(state).await?.is_some())
}

/// banto v1.7.0 #204: the CURRENT identity (role/display name as stored now).
#[tauri::command]
async fn auth_identity(state: State<'_, AppState>) -> Result<Option<Identity>, BantoError> {
    auth_identity_body(&state).await
}

/// Body of [`auth_identity`] (testable with a plain `&AppState`).
async fn auth_identity_body(state: &AppState) -> Result<Option<Identity>, BantoError> {
    Ok(session_allowing_password_change(state)
        .await?
        .map(|(session, required, _)| identity_from(&session, required)))
}

/// banto #260 (design §5.3): the frontend provider's `resolve()` - the
/// session, its kind, and which slot write the answer is about, in one round
/// trip. Validated like [`auth_identity`] (the account row / auth-disabled
/// mode is re-read, so role and display name are current), but the `seq` is
/// read BEFORE the store read and the settle happens under one lock:
/// `current == checked + 1` iff this call cleared a revoked session, and a
/// slot re-bound meanwhile is reported as `stale` with nothing written.
#[tauri::command]
async fn auth_resolve(state: State<'_, AppState>) -> Result<AuthResolveResult, serde_json::Value> {
    resolve_body(&state).await.map_err(desktop_join::wire_error)
}

fn session_kind(session: &DesktopSession) -> &'static str {
    match session {
        DesktopSession::Joined(_) | DesktopSession::Account(_) => "account",
        DesktopSession::AuthDisabledLocal(_) => "local",
    }
}

/// Body of [`auth_resolve`] (testable with a plain `&AppState`, design §8.3).
/// Its `Ok` answer carries any clear it made (`current`); an `Err` is
/// returned before the slot is written.
async fn resolve_body(state: &AppState) -> Result<AuthResolveResult, BantoError> {
    let (cached, seq_at_entry) = read_slot(state);
    let Some(cached) = cached else {
        return Ok(AuthResolveResult {
            identity: None,
            kind: None,
            checked: seq_at_entry,
            current: seq_at_entry,
            stale: false,
        });
    };
    // 印は、この行から確定したセッションとだけ組にする（替わっていれば `stale`）。
    let SourceRead { fresh, mark } = read_session_source(state, &cached).await?;
    Ok(match settle_session(state, &cached, fresh, seq_at_entry) {
        Settled::Stale { .. } => AuthResolveResult {
            identity: None,
            kind: None,
            checked: seq_at_entry,
            current: read_slot(state).1,
            stale: true,
        },
        Settled::Settled {
            session,
            seq_before,
            seq_after,
        } => AuthResolveResult {
            kind: session.as_ref().map(session_kind),
            identity: session.map(|session| {
                let (session, required) = Gated::new(session, mark).allowing_password_change();
                identity_from(&session, required)
            }),
            checked: seq_before,
            current: seq_after,
            stale: false,
        },
    })
}

/// Body of [`auth_change_password`], split out so the audit-recording
/// behavior (spec M14) is testable with a plain `&AppState` in this crate's
/// own `cargo test` - `tauri::State` cannot be constructed outside a running
/// tauri app, but it derefs to `&AppState`, so the command below is a
/// one-line adapter.
///
/// banto v1.7.0 #204: the session is validated first ([`session_allowing_password_change`]). The
/// change advances the account's `auth_epoch`, ending every session of it
/// (REST tokens on other devices included); this webview session is then
/// re-bound to the new epoch - it just proved the current password - unless
/// something else changed the account in between (then it ends too). Same
/// policy as REST's `/api/auth/change-password`.
///
/// banto #260 (design §5.3, I-11, S-68): the re-bind is a write that changes
/// the binding, so it advances the slot's `seq`; the result carries the
/// `seq` after the command (unchanged when the re-bind did not happen).
///
/// Slot-clearing errors: ONLY `BantoError::Unauthorized` can be returned
/// after the slot was written - the session check at the start
/// ([`session_allowing_password_change`]) clears a revoked session (advancing `seq`) and this
/// then fails with `Unauthorized`. Every other `Err` (`Forbidden`, the
/// `Validation` of a wrong current password, storage errors) is returned
/// with the slot unwritten by this command. The TS provider's revision
/// relies on this split (design I-19).
async fn change_own_password(
    state: &AppState,
    current_password: &str,
    new_password: &str,
) -> Result<ChangePasswordResult, BantoError> {
    if state.services.joiner.is_some() {
        return Err(BantoError::Forbidden);
    }
    // 印のある人がその状態を抜ける口なので、印のあるセッションも受ける。変更が成功すると
    // 印は同じ `UPDATE` で消え、下で結び直したセッションは普通に使える。
    let (identity, authorized_seq) = match session_allowing_password_change(state).await? {
        Some((DesktopSession::Account(identity), _, seq)) => (identity, seq),
        // The synthetic auth-disabled session owns no credentials: never let
        // it change a real account that happens to be named "local".
        Some((DesktopSession::Joined(_) | DesktopSession::AuthDisabledLocal(_), _, _)) => {
            return Err(BantoError::Forbidden)
        }
        None => return Err(BantoError::Unauthorized),
    };
    let new_epoch = state
        .services
        .users
        .change_password(&identity.username, current_password, new_password)
        .await?;
    let seq = {
        let mut slot = state.auth.lock().expect("auth mutex poisoned");
        // `seq` も見る: 途中でログアウトして同じ人が入り直すと ID と epoch は同じでも
        // 別のセッションなので、結び直さない。
        if slot.seq == authorized_seq && new_epoch == identity.auth_epoch + 1 {
            let mut rebound = false;
            if let Some(DesktopSession::Account(session)) = slot.session.as_mut() {
                if session.id == identity.id && session.auth_epoch == identity.auth_epoch {
                    session.auth_epoch = new_epoch;
                    rebound = true;
                }
            }
            if rebound {
                slot.seq += 1;
            }
        }
        slot.seq
    };
    // Spec M14: a self-service password change is a security event (it is
    // also what naturally invalidates an M11 autologin credential), so it IS
    // audited - actor and entity are both the caller. `detail` stays `None`:
    // neither the old nor the new password (nor any hash) may ever be
    // recorded.
    record_ok(
        &state.services.audit,
        &desktop_audit_actor(&identity, state.services.builtin_admin_id),
        "password_change",
        "users",
        Some(&identity.id.to_string()),
        None,
    )
    .await;
    Ok(ChangePasswordResult { seq })
}

/// Requires an active webview session (spec §8.2): looks up the logged-in
/// account's `username` from `state.auth` rather than taking it as a
/// parameter, so a caller cannot change a DIFFERENT account's password just
/// by naming it.
#[tauri::command]
async fn auth_change_password(
    state: State<'_, AppState>,
    current_password: String,
    new_password: String,
) -> Result<ChangePasswordResult, BantoError> {
    change_own_password(&state, &current_password, &new_password).await
}

// --- M11: auth-disabled mode + desktop autologin ---------------------------

/// The synthetic identity of auth-disabled mode (spec M11). The ONE
/// definition shared by `run()`'s bootstrap and [`rebind_local_session`]
/// (used by [`save_auth_config`] and [`logout_body`]), so they can
/// never drift apart. `id: 0` is not a
/// real `users` row - nothing ever looks a synthetic session up by id (no
/// change-password/self-deletion flows apply to it), so there is no real
/// row to alias.
fn local_identity(role: Role) -> UserIdentity {
    UserIdentity {
        id: LOCAL_SESSION_ID,
        username: LOCAL_SESSION_USERNAME.to_string(),
        display_name: "ローカルユーザー".to_string(),
        role,
        auth_epoch: 0,
        // banto v8 C3: not an account.
        account_uid: None,
    }
}

/// Spec M14: auth-disabled mode still records a `login` for its synthetic
/// session, same as a normal login would - it is still "someone" starting to
/// use the app, just without a credential check.
async fn record_local_login(
    audit: &AuditLogService,
    builtin_admin_id: Option<i64>,
    identity: &UserIdentity,
) {
    record_ok(
        audit,
        &desktop_audit_actor(identity, builtin_admin_id),
        "login",
        "auth",
        None,
        Some(serde_json::json!({ "mode": "auth_disabled" })),
    )
    .await;
}

/// What [`rebind_local_session`] did to the slot.
#[derive(Debug, Clone, PartialEq)]
enum LocalRebind {
    /// Nothing written: `expected_seq` was given and the slot had moved.
    Skipped,
    /// The slot was empty; the synthetic session was installed (`seq` + 1).
    Installed(UserIdentity),
    /// An account session was replaced by the synthetic one (`seq` + 1). The
    /// caller records the account's end and the synthetic `login`.
    Replaced {
        previous: UserIdentity,
        local: UserIdentity,
    },
    /// The synthetic session was there with another role: its role was
    /// changed (`seq` + 1 - an authorization-context change, re-review of
    /// banto #266 P1, S-96). No session audit (the `settings_change` records it).
    RoleChanged,
    /// The synthetic session was there with this role: nothing written,
    /// `seq` unchanged.
    Unchanged,
}

/// The auth-mode change's session rebind (banto #260 実装-3, owner review of
/// banto #266 P1, design §5.3): make the slot hold the auth-disabled synthetic
/// session for `role`, under ONE lock, so that
/// `auth.disabled == true <=> DesktopSession::AuthDisabledLocal <=>
/// auth_resolve kind == "local"` holds as soon as the mode is saved:
///
/// - `None -> Local` and `Account(A) -> Local`: written, `seq` + 1 (a
///   binding change: a login that read the old `seq` can no longer install
///   over it, S-94);
/// - `Local(r) -> Local(r')` with `r != r'`: the role is written and `seq`
///   advances (re-review of banto #266 P1, S-96). [`same_binding`] treats every
///   synthetic session as one binding, so `seq` is the only thing that tells
///   an in-flight [`settle_session`] that the slot was written after it read
///   the store; without the advance, an `auth_resolve` that had read the old
///   role would write it back over the new one;
/// - `Local(r) -> Local(r)`: nothing written, `seq` unchanged - UNLESS
///   `role_changed` (S-98): the caller's own change of the mode's role,
///   decided from the settings BEFORE its save, not from the slot. Between
///   the save and this call, an `auth_resolve`/`current_session` that does
///   not take `auth_config_lock` can read the new role from the store and
///   refresh the slot to it ([`settle_session`] writes the role but never
///   advances `seq` - advancing there would break "`current != checked` iff
///   this call cleared", I-23). The slot then already holds the new role,
///   yet an even older settle that read the OLD role still sees the same
///   `seq`; so the role change is advanced here regardless of the slot. A
///   settle's refresh writes the role without advancing `seq`; telling
///   in-flight settles about a role change is this forced advance's job.
///
/// With `expected_seq` (the logout's re-read), nothing is written unless
/// `seq` is still that value (the slot is then exactly what the logout's
/// clear left: empty). The guard never lives across an `.await` (banto PR #182 の
/// Copilot review). Returns the outcome and the `seq` after the call.
fn rebind_local_session(
    state: &AppState,
    role: Role,
    expected_seq: Option<u64>,
    role_changed: bool,
) -> (LocalRebind, u64) {
    let mut slot = state.auth.lock().expect("auth mutex poisoned");
    if expected_seq.is_some_and(|seq| seq != slot.seq) {
        return (LocalRebind::Skipped, slot.seq);
    }
    let (outcome, next) = match slot.session.as_ref() {
        Some(DesktopSession::AuthDisabledLocal(local)) if local.role == role && !role_changed => {
            return (LocalRebind::Unchanged, slot.seq);
        }
        Some(DesktopSession::AuthDisabledLocal(local)) => (
            LocalRebind::RoleChanged,
            UserIdentity {
                role,
                ..local.clone()
            },
        ),
        Some(previous) => {
            let previous = previous.identity();
            let local = local_identity(role);
            (
                LocalRebind::Replaced {
                    previous: previous.clone(),
                    local: local.clone(),
                },
                local,
            )
        }
        None => {
            let local = local_identity(role);
            (LocalRebind::Installed(local.clone()), local)
        }
    };
    slot.session = Some(DesktopSession::AuthDisabledLocal(next));
    slot.seq += 1;
    (outcome, slot.seq)
}

/// Make the session follow a saved auth mode (`saved`), compared with the
/// mode before the save (`previous`) - synchronous, under `state.auth`'s
/// lock only (the caller holds `auth_config_lock`):
/// - mode on: [`rebind_local_session`], with `seq` forced to advance when
///   `(disabled, disabled_role)` changed in this save (S-98; freshness audit
///   of banto #266 P2-2: `false -> true` included, even if the slot already holds
///   Local);
/// - mode turned off (`true -> false`): [`end_local_session`] (S-99);
/// - mode off before and after: nothing.
fn apply_mode_to_session(
    state: &AppState,
    previous: &AuthSettings,
    saved: &AuthSettings,
) -> (LocalRebind, Option<UserIdentity>) {
    if state.services.joiner.is_some() {
        use banto_server::auth::AuthMode;
        state
            .services
            .rest_auth
            .switch_auth_mode(if saved.disabled {
                AuthMode::NoLogin
            } else {
                AuthMode::LoginRequired
            });
    }
    if saved.disabled {
        let changed =
            (previous.disabled, previous.disabled_role) != (saved.disabled, saved.disabled_role);
        (
            rebind_local_session(state, saved.disabled_role, None, changed).0,
            None,
        )
    } else if previous.disabled {
        (LocalRebind::Skipped, end_local_session(state))
    } else {
        (LocalRebind::Skipped, None)
    }
}

/// Audit [`apply_mode_to_session`]'s outcome (spec M14): the rebind's
/// entries ([`record_local_rebind`]) and an ended synthetic session's
/// `logout` with `detail: { "reason": "auth_enabled" }` (told apart from a
/// user's logout, whose `detail` is empty).
async fn record_mode_session_change(
    audit: &AuditLogService,
    builtin_admin_id: Option<i64>,
    rebind: &LocalRebind,
    ended_local: Option<UserIdentity>,
) {
    record_local_rebind(audit, builtin_admin_id, rebind).await;
    if let Some(local) = ended_local {
        record_ok(
            audit,
            &desktop_audit_actor(&local, builtin_admin_id),
            "logout",
            "auth",
            None,
            Some(serde_json::json!({ "reason": "auth_enabled" })),
        )
        .await;
    }
}

/// End the auth-disabled synthetic session because the mode was turned off
/// (re-review of banto #266 P1, S-99): under ONE lock, `Local -> None`, advancing
/// `seq`, returning the ended identity (the caller records its end). Anything
/// else is left alone: `None` has nothing to end, and an `Account` is not
/// the mode's session (with `auth.disabled == true <=> AuthDisabledLocal`
/// holding, the slot cannot hold one while the mode was on; were it there,
/// the account's own re-validation decides its fate).
fn end_local_session(state: &AppState) -> Option<UserIdentity> {
    let mut slot = state.auth.lock().expect("auth mutex poisoned");
    let Some(DesktopSession::AuthDisabledLocal(local)) = slot.session.as_ref() else {
        return None;
    };
    let local = local.clone();
    slot.session = None;
    slot.seq += 1;
    Some(local)
}

/// Audit what [`rebind_local_session`] did (spec M14): the synthetic
/// `login` for an install; for a replaced account, that account's session
/// end as `logout` with `detail: { "reason": "auth_disabled" }` (not a
/// logout the user asked for - the detail tells the two apart) and then the
/// synthetic `login`. A role change records nothing here (the synthetic
/// session goes on; the apply's `settings_change` records the change).
async fn record_local_rebind(
    audit: &AuditLogService,
    builtin_admin_id: Option<i64>,
    outcome: &LocalRebind,
) {
    match outcome {
        LocalRebind::Installed(local) => record_local_login(audit, builtin_admin_id, local).await,
        LocalRebind::Replaced { previous, local } => {
            record_ok(
                audit,
                &desktop_audit_actor(previous, builtin_admin_id),
                "logout",
                "auth",
                None,
                Some(serde_json::json!({ "reason": "auth_disabled" })),
            )
            .await;
            record_local_login(audit, builtin_admin_id, local).await;
        }
        LocalRebind::Skipped | LocalRebind::RoleChanged | LocalRebind::Unchanged => {}
    }
}

/// Current auth-mode settings (spec M11): any authenticated role may read
/// this (it only feeds a settings-screen display), and it never carries the
/// autologin password - `AuthSettings` itself has no such field (see its doc
/// comment in `chronogazer_core::settings`).
#[tauri::command]
async fn auth_config_get(state: State<'_, AppState>) -> Result<AuthSettings, BantoError> {
    auth_config_get_body(&state).await
}

/// Body of [`auth_config_get`] (testable with a plain `&AppState`). Viewer
/// floor on purpose: a kiosk's `viewer` synthetic session needs it to show
/// the security screen it uses to turn the mode back off or raise its role
/// (the ESCAPE HATCH of [`save_auth_config`]).
async fn auth_config_get_body(state: &AppState) -> Result<AuthSettings, BantoError> {
    require_role(state, Role::Viewer, "settings").await?;
    state.services.settings.auth_config().await
}

/// Toggle auth-disabled mode and its synthetic-identity role (spec M11).
///
/// Normally `admin`-only, like every other server/settings-mutating command
/// here. ESCAPE HATCH: while auth-disabled mode is CURRENTLY active, this
/// command is allowed regardless of the calling session's role. Reason: in
/// that mode the webview's only session is the synthetic identity `run()`'s
/// bootstrap manufactures from `disabled_role` (see that function) - if an
/// operator had configured `disabled_role` as something below `admin` (e.g.
/// `viewer`, for a kiosk), that synthetic session could never call this
/// command to turn auth back ON again, permanently locking the running app
/// out of re-enabling authentication short of editing the SQLite settings DB
/// by hand. Auth-disabled mode is already documented as "trust the whole
/// device" (spec M11), so not gating the one command that re-locks it down
/// behind a role that mode itself may have suppressed is consistent with
/// that trust model, not a weakening of it.
///
/// admin-template にある「BOOTSTRAP WINDOW」（アカウント 0 件・セッション
/// なしでも呼べる初回画面の「ログインなしで使い始める」経路、banto
/// choiapp-feedback-2026-09 §5）は ChronoGazer には**移植していない**
/// （v2 移行 PR1a の範囲外。この経路の有無はオーナー判断で別に決める）。
/// したがってセッションなしの呼び出しは、従来どおり `Unauthorized`。
///
/// Enabling the mode re-binds the session to the same synthetic local
/// identity `run()`'s bootstrap would create on the next launch (and
/// records the same synthetic `login` entry), so the webview enters the app
/// without a restart - also when an account session was signed in: that
/// session is replaced (owner review of banto #266 P1, [`rebind_local_session`]),
/// so `auth.disabled == true` always goes with the synthetic session.
///
/// Body of [`auth_config_apply`] (spec M14 pattern) so its escape-hatch
/// authz (the actor may be `None`) + audit behavior is testable with a
/// plain `&AppState`.
async fn save_auth_config(
    state: &AppState,
    disabled: bool,
    disabled_role: &str,
    username: Option<&str>,
    password: Option<&str>,
) -> Result<AuthSettings, BantoError> {
    // banto PR #264 re-review P2: held from the first settings read through the
    // save and the synthetic-session install below (see
    // `AppState::auth_config_lock`), so no other apply (or a logout's
    // re-read + install) can interleave with this decision.
    let _auth_config = state.auth_config_lock.lock().await;
    // Read through the injectable `auth_mode` (production: the same
    // `SettingsService::auth_config`) so tests can fix this command's order
    // against a concurrent logout (design §8.3).
    let currently_disabled = (state.auth_io.auth_mode)().await?.disabled;
    // Spec M14: the escape hatch (see this command's doc comment) means
    // `require_role` may not run at all - capture whatever actor identity
    // exists directly in that case, so the audit entry below still has one
    // when possible, instead of skipping the escape-hatch path's write
    // entirely.
    let actor = if currently_disabled {
        // Audit label only (the escape hatch does not authorize by session).
        state
            .auth
            .lock()
            .expect("auth mutex poisoned")
            .session
            .as_ref()
            .map(|session| session.identity().clone())
    } else {
        Some(require_role(state, Role::Admin, "settings").await?)
    };

    // An unrecognized role string falls back to `admin` (same convention as
    // `SettingsService::auth_config`'s own read-time fallback) rather than
    // failing the whole command - a bad value here must never leave the app
    // unable to determine ANY role for the synthetic identity.
    let role = Role::from_str(disabled_role).unwrap_or(Role::Admin);

    let mut config = state.services.settings.auth_config().await?;
    // The settings before this apply (read under `auth_config_lock`, so no
    // other apply changes them meanwhile): a change of the mode's role while
    // the mode stays on always advances `seq` at the rebind below (S-98).
    let previous = config.clone();
    config.disabled = disabled;
    config.disabled_role = role;
    if state.services.joiner.is_some() {
        config.autologin_enabled = false;
        config.autologin_username = None;
    }
    let saved = if !disabled && state.services.joiner.is_some() {
        let probe = state.join_probe.as_ref().ok_or(BantoError::Forbidden)?;
        probe
            .require_login(
                &state.services.settings,
                &config,
                None,
                None,
                username.ok_or(BantoError::Unauthorized)?,
                password.ok_or(BantoError::Unauthorized)?,
            )
            .await
    } else {
        (state.auth_io.save_auth_config)(config.clone()).await
    };
    if let Err(err) = saved {
        // Freshness audit of banto #266 (P2-3, S-104): the save is one transaction
        // (`SettingsService::set_auth_config`), but should any save fail
        // part-way, the session must still follow what IS stored: re-read
        // it and re-bind/end from that, then report the error.
        if let Ok(stored) = state.services.settings.auth_config().await {
            let (rebind, ended_local) = apply_mode_to_session(state, &previous, &stored);
            record_mode_session_change(
                &state.services.audit,
                state.services.builtin_admin_id,
                &rebind,
                ended_local,
            )
            .await;
        }
        return Err(err);
    }
    // Owner review of banto #266 P1 (design §5.3, S-94): turning the mode on
    // re-binds the session to the synthetic one RIGHT after the save, with
    // no `.await` in between (still under `auth_config_lock`), so
    // `auth.disabled == true` is never observable together with an account
    // session. None -> Local and Account -> Local advance `seq` (a login
    // that started before can no longer install over it); Local -> Local
    // advances `seq` only when the role changes (S-96).
    //
    // banto #260 (banto PR #264 review P1, kept): no "`seq` still the one read at
    // entry" condition - a logout that cleared the slot after this command
    // started would otherwise leave the mode with no session at all.
    // [`logout_body`] re-reads the mode after its clear for the other order;
    // both run under `auth_config_lock`, and the rebind is idempotent for
    // `Local`, so the synthetic session is never installed twice.
    //
    // Turning the mode OFF (re-review of banto #266 P1, S-99) ends the synthetic
    // session in the same step as the save (`Local -> None`, `seq` + 1), so
    // `auth.disabled == false` is never observable together with it - an
    // `auth_resolve` that had read `disabled = true` before the save then
    // settles `Stale` instead of confirming `local`. (This used to be left to
    // the next `auth_resolve`, on the grounds that the apply's answer carries
    // no `seq`; the frontend provider absorbs an unobserved `seq` advance
    // anyway - the catch-up of S-84.) Only on a `true -> false` change: a
    // re-save of `false` touches nothing.
    let (rebind, ended_local) = apply_mode_to_session(state, &previous, &config);
    state
        .services
        .audit
        .record(AuditEntry {
            actor_username: actor.as_ref().map(desktop_audit_username),
            actor_id: actor
                .as_ref()
                .and_then(|i| desktop_audit_actor_id(i, state.services.builtin_admin_id)),
            actor_uid: actor.as_ref().and_then(|i| i.account_uid.as_deref()),
            actor_role: actor.as_ref().map(|i| i.role.as_str()),
            actor_kind: actor.as_ref().map(desktop_audit_actor_kind),
            action: "settings_change",
            resource: "settings",
            entity_id: None,
            detail: Some(serde_json::json!({ "authDisabled": disabled })),
            origin: "tauri",
            result: "ok",
        })
        .await;

    // The session change is recorded after the settings change it follows
    // from: from the settings screen, the admin's session end (`logout`,
    // reason `auth_disabled`) and the synthetic `login`.
    record_mode_session_change(
        &state.services.audit,
        state.services.builtin_admin_id,
        &rebind,
        ended_local,
    )
    .await;
    Ok(config)
}

#[tauri::command]
async fn auth_config_apply(
    state: State<'_, AppState>,
    disabled: bool,
    disabled_role: String,
    username: Option<String>,
    password: Option<String>,
) -> Result<AuthSettings, BantoError> {
    save_auth_config(
        &state,
        disabled,
        &disabled_role,
        username.as_deref(),
        password.as_deref(),
    )
    .await
}

/// Enable desktop autologin for `username` (spec M11): verifies the
/// credentials against the same `UsersService` a normal login would (so a
/// caller cannot register autologin for an account/password it does not
/// actually know), stores the password in the OS keyring (never in the
/// settings DB - see `keyring_store`), and flips the setting on. `admin`-only,
/// same floor as every other server/settings-mutating command.
/// Body of [`autologin_enable`] (spec M14 pattern) so its authz + keyring +
/// audit behavior is testable with a plain `&AppState` (the test installs an
/// in-memory keyring so `keyring_store::set_password` does not hit the OS
/// store on a headless runner).
async fn autologin_enable_body(
    state: &AppState,
    username: &str,
    password: &str,
) -> Result<(), BantoError> {
    if state.services.joiner.is_some() {
        return Err(BantoError::Forbidden);
    }
    let actor = require_role(state, Role::Admin, "settings").await?;

    if state
        .services
        .users
        .verify(username, password)
        .await?
        .is_none()
    {
        return Err(BantoError::Validation {
            field_errors: vec![FieldError {
                field: "password".to_string(),
                message: "ユーザー名またはパスワードが違います".to_string(),
            }],
        });
    }

    keyring_store::set_password(username, password)?;

    // The same settings row as `auth_config_apply`: its read-modify-write
    // must not interleave with an apply's (a lost update of `disabled`).
    let auth_config_guard = state.auth_config_lock.lock().await;
    let mut config = state.services.settings.auth_config().await?;
    config.autologin_enabled = true;
    config.autologin_username = Some(username.to_string());
    state.services.settings.set_auth_config(&config).await?;
    drop(auth_config_guard);
    // Spec M14: the target `username` (never the password) is fine to
    // record - it identifies WHICH account autologin now applies to, no
    // different from `users_update`'s `role` detail.
    record_ok(
        &state.services.audit,
        &desktop_audit_actor(&actor, state.services.builtin_admin_id),
        "settings_change",
        "settings",
        None,
        Some(serde_json::json!({ "autologinEnabled": true, "username": username })),
    )
    .await;
    Ok(())
}

#[tauri::command]
async fn autologin_enable(
    state: State<'_, AppState>,
    username: String,
    password: String,
) -> Result<(), BantoError> {
    autologin_enable_body(&state, &username, &password).await
}

/// Disable desktop autologin (spec M11): removes the stored credential from
/// the OS keyring (best-effort - a keyring delete failure is logged, not
/// propagated, so the setting is still turned off even if the OS store is,
/// say, already gone) and clears the setting.
/// Body of [`autologin_disable`] (spec M14 pattern) so its authz + audit
/// behavior is testable with a plain `&AppState`. No keyring is needed when
/// `autologin_username` is unset (the delete is skipped) and is best-effort
/// regardless.
async fn autologin_disable_body(state: &AppState) -> Result<(), BantoError> {
    if state.services.joiner.is_some() {
        return Err(BantoError::Forbidden);
    }
    let actor = require_role(state, Role::Admin, "settings").await?;

    // See `autologin_enable_body`: same row as `auth_config_apply`.
    let auth_config_guard = state.auth_config_lock.lock().await;
    let mut config = state.services.settings.auth_config().await?;
    if let Some(username) = config.autologin_username.take() {
        if let Err(err) = keyring_store::delete_password(&username) {
            eprintln!("banto: 自動ログインの資格情報のキーリング削除に失敗しました: {err}");
        }
    }
    config.autologin_enabled = false;
    state.services.settings.set_auth_config(&config).await?;
    drop(auth_config_guard);
    record_ok(
        &state.services.audit,
        &desktop_audit_actor(&actor, state.services.builtin_admin_id),
        "settings_change",
        "settings",
        None,
        Some(serde_json::json!({ "autologinEnabled": false })),
    )
    .await;
    Ok(())
}

#[tauri::command]
async fn autologin_disable(state: State<'_, AppState>) -> Result<(), BantoError> {
    autologin_disable_body(&state).await
}

/// `server_status`/`server_apply`'s shared response shape - mirrors
/// `src/lib/banto/serverAdmin.ts::ServerStatus` field-for-field. #392 B2-1: moved
/// to `chronogazer_core::server_admin` (the REST `/api/settings/server` returns
/// the same shape); `restartRequired` is always `false` on the desktop.
type ServerStatusResult = ServerStatusView;

/// The desktop's status: `running` is the embedded server's bound address
/// while it runs (`chronogazer_core::server_admin::build_status`).
fn build_status(
    config: &ServerSettings,
    running: Option<std::net::SocketAddr>,
) -> ServerStatusResult {
    chronogazer_core::server_admin::build_status(config, running, false)
}

/// `GET`-ish command: current persisted settings + live running state (spec
/// §11.4's status line). `admin`-only (spec M10: "サーバ制御系 = admin").
#[tauri::command]
async fn server_status(state: State<'_, AppState>) -> Result<ServerStatusResult, BantoError> {
    require_role(&state, Role::Admin, "settings").await?;
    let config = state.services.settings.server_config().await?;
    let running = state
        .server
        .lock()
        .await
        .live
        .as_ref()
        .map(|server| server.local_addr());
    Ok(build_status(&config, running))
}

/// Apply new LAN settings (spec §11.4's 「保存して適用」button). I2b: the
/// order, rollback and audit of admin-template v3.0.0's `server_apply`
/// (banto v2.1.0 #287 / #288 / #294) - before this, ChronoGazer saved first
/// and then stopped/started, so a port in use left the new values saved
/// while the old server was already gone.
///
/// `viewer_public` (閲覧公開, ADR-0012; 2026-10-04 owner decision to use it
/// in ChronoGazer too) is persisted like the other three fields. Whether LAN
/// clients may mint a synthetic `viewer` session is decided per request by
/// `POST /api/auth/grant/publicViewer`, whose condition re-reads the setting,
/// so it needs no restart. The auth-disabled/LAN exclusivity it relaxes is
/// validated in the service layer (`SettingsService::set_server_config`), so
/// an illegal combination is refused (`validate_server_config`) before
/// anything is stopped or started.
///
/// Order and failure contract (banto #287, #294 review): validate -> stop the
/// old server -> `bind` the new listener (a port in use surfaces here,
/// nothing saved yet) -> save the settings (one transaction) -> serve. The new
/// listener answers no request until the save is done, so nothing can observe
/// the new listener together with the old stored settings (e.g. mint a public
/// viewer token under a stale `viewer_public`). Serving a bound listener
/// cannot fail, so there is no state in which the settings are saved but the
/// server did not start. If the bind or the save fails, the listener is
/// dropped, nothing is saved, the previously running server is restarted at
/// the address it was running on (#392 B2-1; before, from the unchanged saved
/// bind/port - the same address), and the command returns the error - so the
/// saved values and the live server never silently diverge. `enabled = false`
/// has no new listener (stop -> save). The attempt is audited as
/// `settings_change` / `result: "failed"` (`detail.saved: false`); a success
/// records the usual `ok` entry. The frontend re-reads `server_status` after
/// an error.
///
/// Lock order (#294 review): `state.server` -> `auth_config_lock` (see
/// `AppState::auth_config_lock`). The final validation + save + token
/// revocation run under `auth_config_lock` (`chronogazer_core::server_admin`'s `save_server_config_locked`),
/// so they are serialized with `auth_config_apply` and the other `auth.*`
/// writers; the lock is NOT held while the old server stops or while binding.
///
/// When the saved `viewer_public` is OFF after a successful apply, every
/// outstanding public viewer token is revoked (`rest_auth` is shared across
/// restarts, so they would otherwise outlive the setting); real login
/// sessions are untouched.
#[tauri::command]
async fn server_apply(
    state: State<'_, AppState>,
    enabled: bool,
    bind: String,
    port: u16,
    viewer_public: bool,
) -> Result<ServerStatusResult, BantoError> {
    server_apply_body(&state, enabled, bind, port, viewer_public).await
}

/// Body of [`server_apply`] over a plain `&AppState`, so the whole apply -
/// authorization, the bind -> save -> serve order, the rollback and the
/// audit - is testable without a Tauri `State` (admin-template v3.0.0 の
/// `server_apply_body` の写しだったもの。#392 B2-1 から本体は
/// `chronogazer_core::server_admin::apply_server_settings` で、REST の
/// `PUT /api/settings/server` と共有する）。
async fn server_apply_body(
    state: &AppState,
    enabled: bool,
    bind: String,
    port: u16,
    viewer_public: bool,
) -> Result<ServerStatusResult, BantoError> {
    let actor = require_role(state, Role::Admin, "settings").await?;
    let config = ServerSettings {
        enabled,
        bind,
        port,
        viewer_public,
    };
    // #392 B2-1: the order, rollback and audit live in
    // `chronogazer_core::server_admin::apply_server_settings`, shared with the
    // REST `PUT /api/settings/server` of `chronogazer-server`. The desktop has no
    // always-on listener, so every change is applied live (never
    // `restartRequired`). Lock order: `state.server` -> `auth_config_lock`.
    let lan = LanControl {
        slot: Arc::clone(&state.server),
        always_on: None,
        router: None,
        published: state.services.lan_status.clone(),
    };
    // The new listener's router: no `localDesktop` grant (the desktop's LAN
    // server is a LAN listener; banto v8 has no first-run setup). The shared
    // `rest_auth` is in `services`, so tokens outlive a restart.
    let router = || state.services.router(false);
    let ctx = ApplyContext {
        joined: state.services.joiner.is_some(),
        settings: &state.services.settings,
        audit: &state.services.audit,
        rest_auth: &state.services.rest_auth,
        lan: &lan,
        router: &router,
        auth_config_lock: &state.auth_config_lock,
        origin: "tauri",
        log_label: "banto",
        // 画面の呼び出しはトークンを持たない（Tauri のセッションは別の仕組み）。
        recheck_token: None,
    };
    apply_server_settings(
        &ctx,
        config,
        Some(&desktop_audit_actor(
            &actor,
            state.services.builtin_admin_id,
        )),
    )
    .await
}

/// `admin`-only (banto v2.0.0 移行で admin-template に揃えた): the settings
/// table holds privileged values (the embedded server's bind/port,
/// `auth.disabled`/`auth.disabled_role`, `auth.autologin.username`, audit
/// retention, and every user's `ui.{username}.*`
/// namespace), so reading an arbitrary key is as privileged as writing one.
/// Without this guard an unauthenticated webview (the login screen is a real
/// webview whose console can `invoke`), or a kiosk's `viewer` synthetic
/// session, could read any of those. The frontend does not call this raw
/// command (UI settings go through the Viewer-gated, caller-scoped
/// `ui_settings_get`).
#[tauri::command]
async fn settings_get(
    state: State<'_, AppState>,
    key: String,
) -> Result<Option<String>, BantoError> {
    settings_get_body(&state, &key).await
}

/// Body of [`settings_get`] (testable with a plain `&AppState`).
async fn settings_get_body(state: &AppState, key: &str) -> Result<Option<String>, BantoError> {
    require_role(state, Role::Admin, "settings").await?;
    state.services.settings.get(key).await
}

/// `admin`-only (spec M10): writing settings (which include the embedded
/// server's enable/bind/port via `server_apply` and, generically, anything
/// else stored through this key/value command) is a privileged action.
#[tauri::command]
async fn settings_set(
    state: State<'_, AppState>,
    key: String,
    value: String,
) -> Result<(), BantoError> {
    let actor = require_role(&state, Role::Admin, "settings").await?;
    settings_set_body(&state, &actor, key, value).await
}

/// 組み込みサーバーの設定キー（`server.enabled`・`server.bind`・`server.port`・
/// `server.viewer_public`）か。banto の `SettingsService` には該当の判定関数が
/// 無い（キーの定数は非公開）ので、`auth.` の `is_auth_key` と同じく接頭辞で
/// 判定する。[`settings_set_body`] が拒否し、変更は [`server_apply`] だけが行う。
fn is_server_key(key: &str) -> bool {
    key.starts_with("server.")
}

/// Body of [`settings_set`]. banto v2.0.0 移行（freshness audit of banto
/// #266, P2-2, S-103 - admin-template の同名関数の写し）: keys in the
/// `auth.` namespace are refused - they are written only by
/// [`auth_config_apply`] (which re-binds the session under
/// `auth_config_lock`, keeping `auth.disabled == true <=> AuthDisabledLocal`)
/// and the `autologin_*` commands. A raw write would bypass both.
/// ChronoGazer 固有のキー（`data.dir`・`retention.days` など）はこれまでどおり
/// 書ける。
async fn settings_set_body(
    state: &AppState,
    actor: &UserIdentity,
    key: String,
    value: String,
) -> Result<(), BantoError> {
    if SettingsService::is_auth_key(&key) {
        return Err(BantoError::BadRequest(format!(
            "設定 {key} はこのコマンドでは変更できません。認証モードは auth_config_apply（自動ログインは autologin_enable/autologin_disable）で変更してください"
        )));
    }
    // I2b: `server.*`（LAN の有効化・バインド・ポート・閲覧公開）は
    // `server_apply` だけが変える。ここから書くと、認証モードとの組み合わせ検証
    // （`auth_server_combination_allowed`）と、閲覧公開 OFF の保存後の閲覧者
    // トークンの失効を通らず、保存と実際の状態がずれる（PR #499 レビュー）。
    // `auth.*` の拒否と同じ形。
    if is_server_key(&key) {
        return Err(BantoError::BadRequest(format!(
            "設定 {key} はこのコマンドでは変更できません。LAN 設定は接続の画面（server_apply）から変更してください"
        )));
    }
    state.services.settings.set(&key, &value).await?;
    // Spec M14: only the KEY is recorded, never the value - this is a
    // generic key/value store and the value could be anything, including
    // something sensitive a future setting might store here.
    record_ok(
        &state.services.audit,
        &desktop_audit_actor(actor, state.services.builtin_admin_id),
        "settings_change",
        "settings",
        None,
        Some(serde_json::json!({ "key": key })),
    )
    .await;
    Ok(())
}

// --- M12: per-user UI settings + window vibrancy ----------------------------

/// 認証済みのどのロールでも、自分の画面設定だけを読み書きできる。
/// ログイン不要のときは端末で共用する（`UiSettingsOwner::Local`）。
#[tauri::command]
async fn ui_settings_get(state: State<'_, AppState>, key: String) -> Result<UiSetting, BantoError> {
    let owner = desktop_ui_owner(&state).await?;
    state.services.settings.ui_get(&owner, &key).await
}

/// Write one of the calling user's OWN UI settings (spec M12). Any
/// authenticated role - deliberately NOT `admin`-gated like `settings_set`,
/// see [`ui_settings_get`]'s doc comment. Spec M14: NOT audited, same
/// reasoning as the REST `/api/ui-settings/*` routes (see `rest.rs`'s module
/// doc comment) - this is each user's own theme/dock-layout preference, not
/// an admin-scoped "settings change".
#[tauri::command]
async fn ui_settings_set(
    state: State<'_, AppState>,
    key: String,
    value: String,
    if_revision: Option<String>,
) -> Result<UiSettingRevision, BantoError> {
    let owner = desktop_ui_owner(&state).await?;
    state
        .services
        .settings
        .ui_put(&owner, &key, &value, if_revision.as_deref())
        .await
}

/// Delete one of the calling session's OWN UI settings (banto v8, Issue
/// #786) - the Tauri twin of REST's `DELETE /api/ui-settings/{key}`: same
/// `ifRevision`, same answer (`{ revision: "0" }`), not audited.
#[tauri::command]
async fn ui_settings_delete(
    state: State<'_, AppState>,
    key: String,
    if_revision: Option<String>,
) -> Result<UiSettingRevision, BantoError> {
    let owner = desktop_ui_owner(&state).await?;
    state
        .services
        .settings
        .ui_delete(&owner, &key, if_revision.as_deref())
        .await
}

/// Settings key for the desktop vibrancy toggle (spec M12): a GLOBAL
/// setting ("true"/"false", default off), not a per-user `ui.*` one - it
/// changes the physical window every user of this desktop install shares.
const KEY_DESKTOP_VIBRANCY: &str = "desktop.vibrancy";

/// `vibrancy_status`'s response shape (spec M12): the persisted toggle
/// state plus whether this build can apply it at all (`supported` is `false`
/// on non-Windows, letting the settings screen hide/disable the toggle
/// instead of showing one that can only error).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct VibrancyStatus {
    enabled: bool,
    supported: bool,
}

/// Apply or clear the Acrylic effect on `window` (Windows only, spec M12).
/// The `(18, 18, 18, 125)` tint keeps the blur legibly dark in both theme
/// modes without fully occluding the backdrop.
#[cfg(target_os = "windows")]
fn set_window_vibrancy(window: &tauri::WebviewWindow, enabled: bool) -> Result<(), BantoError> {
    let result = if enabled {
        window_vibrancy::apply_acrylic(window, Some((18, 18, 18, 125)))
    } else {
        window_vibrancy::clear_acrylic(window)
    };
    result.map_err(|err| {
        BantoError::Other(format!(
            "ウィンドウのAcrylic効果の適用に失敗しました: {err}"
        ))
    })
}

/// Toggle real window translucency (Windows Acrylic) for the main window
/// and persist the choice (spec M12). `admin`-only, same floor as
/// `settings_set` (this writes a global setting). The setting is only
/// persisted AFTER the effect applied successfully - a machine that cannot
/// apply Acrylic (e.g. an old Windows 10 build) keeps its stored value
/// unchanged instead of persisting a state the window does not reflect.
/// Returns the applied state.
///
/// Non-Windows builds always fail with a clear message (Windows のみ, spec
/// M12/docs/roadmap.md §6) - the frontend avoids ever calling this there by
/// checking `vibrancy_status().supported` first.
#[tauri::command]
async fn vibrancy_apply(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<bool, BantoError> {
    let actor = require_role(&state, Role::Admin, "settings").await?;

    #[cfg(target_os = "windows")]
    {
        let window = app
            .get_webview_window("main")
            .ok_or_else(|| BantoError::Other("メインウィンドウが見つかりません".to_string()))?;
        set_window_vibrancy(&window, enabled)?;
        state
            .services
            .settings
            .set(KEY_DESKTOP_VIBRANCY, if enabled { "true" } else { "false" })
            .await?;
        state
            .services
            .audit
            .record(AuditEntry {
                actor_username: Some(desktop_audit_username(&actor)),
                actor_id: desktop_audit_actor_id(&actor, state.services.builtin_admin_id),
                actor_uid: actor.account_uid.as_deref(),
                actor_role: Some(actor.role.as_str()),
                actor_kind: Some(desktop_audit_actor_kind(&actor)),
                action: "settings_change",
                resource: "settings",
                entity_id: None,
                detail: Some(serde_json::json!({ "vibrancyEnabled": enabled })),
                origin: "tauri",
                result: "ok",
            })
            .await;
        Ok(enabled)
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (app, enabled, actor); // parameters only used on Windows
        Err(BantoError::Other(
            "この機能はWindowsでのみ利用できます".to_string(),
        ))
    }
}

/// Current vibrancy state (spec M12): any authenticated role (it only feeds
/// the settings screen's toggle display). Never errors on non-Windows -
/// `supported: false` (with `enabled: false`, regardless of any stored
/// value) is the signal the frontend uses to hide the toggle.
#[tauri::command]
async fn vibrancy_status(state: State<'_, AppState>) -> Result<VibrancyStatus, BantoError> {
    require_role(&state, Role::Viewer, "settings").await?;
    let supported = cfg!(target_os = "windows");
    let enabled = supported
        && state
            .services
            .settings
            .get(KEY_DESKTOP_VIBRANCY)
            .await?
            .map(|value| value == "true")
            .unwrap_or(false);
    Ok(VibrancyStatus { enabled, supported })
}

/// Wire shape returned by `users_create` (spec M10): everything
/// `UserIdentity` carries, `Serialize`d for the Tauri command boundary
/// (`UserIdentity` itself is not `Serialize` - see its doc comment in
/// `chronogazer_core::users`). No `createdAt` (unlike [`UserSummary`],
/// which `users_list`/`users_update` return): `UsersService::create_user`
/// does not read it back from the DB, only the row it just inserted.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct UserIdentityResult {
    id: i64,
    username: String,
    display_name: String,
    role: Role,
}

impl From<UserIdentity> for UserIdentityResult {
    fn from(identity: UserIdentity) -> Self {
        Self {
            id: identity.id,
            username: identity.username,
            display_name: identity.display_name,
            role: identity.role,
        }
    }
}

/// `admin`-only (spec M10): the user-management screen's account list.
#[tauri::command]
async fn users_list(state: State<'_, AppState>) -> Result<Vec<UserSummary>, BantoError> {
    if state.services.joiner.is_some() {
        return Err(BantoError::Forbidden);
    }
    require_role(&state, Role::Admin, "users").await?;
    state.services.users.list_users().await
}

/// `admin`-only (spec M10): create an additional account.
#[tauri::command]
async fn users_create(
    state: State<'_, AppState>,
    username: String,
    password: String,
    display_name: String,
    role: Role,
) -> Result<UserIdentityResult, BantoError> {
    users_create_body(&state, username, password, display_name, role).await
}

/// Body of [`users_create`] (a plain `&AppState`, testable without Tauri).
async fn users_create_body(
    state: &AppState,
    username: String,
    password: String,
    display_name: String,
    role: Role,
) -> Result<UserIdentityResult, BantoError> {
    if state.services.joiner.is_some() {
        return Err(BantoError::Forbidden);
    }
    let actor = require_role(state, Role::Admin, "users").await?;
    // #600 のレビュー: 合成の identity と同じアカウント名は作らせない（REST と同じ）。
    chronogazer_core::local_grant::check_username_not_reserved(&username)?;
    let identity = state
        .services
        .users
        .create_user(&username, &password, &display_name, role)
        .await?;
    state
        .services
        .audit
        .record(AuditEntry {
            actor_username: Some(desktop_audit_username(&actor)),
            actor_id: desktop_audit_actor_id(&actor, state.services.builtin_admin_id),
            actor_uid: actor.account_uid.as_deref(),
            actor_role: Some(actor.role.as_str()),
            actor_kind: Some(desktop_audit_actor_kind(&actor)),
            action: "create",
            resource: "users",
            entity_id: Some(&identity.id.to_string()),
            detail: Some(
                serde_json::json!({ "username": identity.username, "role": identity.role }),
            ),
            origin: "tauri",
            result: "ok",
        })
        .await;
    Ok(identity.into())
}

/// `admin`-only (spec M10): update an account's display name/role. Refuses
/// to demote the last remaining `admin` (`UsersService::update_user`'s
/// guard).
#[tauri::command]
async fn users_update(
    state: State<'_, AppState>,
    id: i64,
    display_name: String,
    role: Role,
) -> Result<UserSummary, BantoError> {
    users_update_body(&state, id, &display_name, role).await
}

/// Body of [`users_update`] (a plain `&AppState` so the banto v1.7.0 #204
/// session-revocation tests can drive the Tauri path end to end - same
/// split as [`change_own_password`]).
async fn users_update_body(
    state: &AppState,
    id: i64,
    display_name: &str,
    role: Role,
) -> Result<UserSummary, BantoError> {
    if state.services.joiner.is_some() {
        return Err(BantoError::Forbidden);
    }
    let actor = require_role(state, Role::Admin, "users").await?;
    let updated = state
        .services
        .users
        .update_user(id, display_name, role)
        .await?;
    state
        .services
        .audit
        .record(AuditEntry {
            actor_username: Some(desktop_audit_username(&actor)),
            actor_id: desktop_audit_actor_id(&actor, state.services.builtin_admin_id),
            actor_uid: actor.account_uid.as_deref(),
            actor_role: Some(actor.role.as_str()),
            actor_kind: Some(desktop_audit_actor_kind(&actor)),
            action: "update",
            resource: "users",
            entity_id: Some(&id.to_string()),
            detail: Some(serde_json::json!({ "role": updated.role })),
            origin: "tauri",
            result: "ok",
        })
        .await;
    Ok(updated)
}

/// `admin`-only (spec M10): reset another account's password without
/// knowing its current one (unlike self-service `auth_change_password`).
#[tauri::command]
async fn users_reset_password(
    state: State<'_, AppState>,
    id: i64,
    new_password: String,
) -> Result<(), BantoError> {
    users_reset_password_body(&state, id, &new_password).await
}

/// Body of [`users_reset_password`] (see [`users_update_body`]).
async fn users_reset_password_body(
    state: &AppState,
    id: i64,
    new_password: &str,
) -> Result<(), BantoError> {
    if state.services.joiner.is_some() {
        return Err(BantoError::Forbidden);
    }
    let actor = require_role(state, Role::Admin, "users").await?;
    state
        .services
        .users
        .reset_password(id, new_password)
        .await?;
    state
        .services
        .audit
        .record(AuditEntry {
            actor_username: Some(desktop_audit_username(&actor)),
            actor_id: desktop_audit_actor_id(&actor, state.services.builtin_admin_id),
            actor_uid: actor.account_uid.as_deref(),
            actor_role: Some(actor.role.as_str()),
            actor_kind: Some(desktop_audit_actor_kind(&actor)),
            action: "password_reset",
            resource: "users",
            entity_id: Some(&id.to_string()),
            detail: None,
            origin: "tauri",
            result: "ok",
        })
        .await;
    Ok(())
}

/// `admin`-only (spec M10): delete an account. Refuses to delete the last
/// remaining `admin` or the caller's own account
/// (`UsersService::delete_user`'s guards) - the acting admin's id comes
/// from the session `require_role` just verified, not from an argument, so
/// a caller cannot spoof a different acting user.
#[tauri::command]
async fn users_delete(state: State<'_, AppState>, id: i64) -> Result<(), BantoError> {
    users_delete_body(&state, id).await
}

/// Body of [`users_delete`] (see [`users_update_body`]).
async fn users_delete_body(state: &AppState, id: i64) -> Result<(), BantoError> {
    if state.services.joiner.is_some() {
        return Err(BantoError::Forbidden);
    }
    let acting = require_role(state, Role::Admin, "users").await?;
    state
        .services
        .users
        .delete_user(id, Some(acting.id))
        .await?;
    state
        .services
        .audit
        .record(AuditEntry {
            actor_username: Some(desktop_audit_username(&acting)),
            actor_id: desktop_audit_actor_id(&acting, state.services.builtin_admin_id),
            actor_uid: acting.account_uid.as_deref(),
            actor_role: Some(acting.role.as_str()),
            actor_kind: Some(desktop_audit_actor_kind(&acting)),
            action: "delete",
            resource: "users",
            entity_id: Some(&id.to_string()),
            detail: None,
            origin: "tauri",
            result: "ok",
        })
        .await;
    Ok(())
}

// --- #383 段階2a / R1-B: レジストリ CRUD（PLC接続・収集グループ・タグ） ----
//
// REST 側（`chronogazer_core::rest::tag_registry_router`）と同じ floor split
// （R0 §3.6: viewer-read / editor-write）・同じ監査内容（`origin: "tauri"`
// のみ異なる）。手本は relay-wright の `src-tauri/src/lib.rs` 同名セクション。

/// Viewer-readable catalog, using the same registry and shape as REST.
async fn drivers_list_body(
    state: &AppState,
) -> Result<Vec<chronogazer_core::driver_catalog::DriverListItem>, BantoError> {
    require_role(state, Role::Viewer, "tags").await?;
    Ok(chronogazer_core::driver_catalog::driver_list(
        state.services.collect.drivers(),
    ))
}

#[tauri::command]
async fn drivers_list(
    state: State<'_, AppState>,
) -> Result<Vec<chronogazer_core::driver_catalog::DriverListItem>, BantoError> {
    drivers_list_body(&state).await
}

/// `viewer`+ (R0 §3.6): list PLC connections.
#[tauri::command]
async fn plc_connections_list(
    state: State<'_, AppState>,
) -> Result<Vec<PlcConnectionResponse>, BantoError> {
    require_role(&state, Role::Viewer, "plc_connections").await?;
    Ok(state
        .services
        .plc_connections
        .list(ListParams::default())
        .await?
        .rows
        .into_iter()
        .map(PlcConnectionResponse::from)
        .collect())
}

/// `viewer`+ (R0 §3.6): fetch one PLC connection.
#[tauri::command]
async fn plc_connections_get(
    state: State<'_, AppState>,
    id: i64,
) -> Result<PlcConnectionResponse, BantoError> {
    require_role(&state, Role::Viewer, "plc_connections").await?;
    Ok(PlcConnectionResponse::from(
        state.services.plc_connections.get(id).await?,
    ))
}

/// Body of [`plc_connections_create`]（spec M14 split-function pattern -
/// `State` を組み立てずにテストから呼ぶため、#413）。
async fn plc_connections_create_body(
    state: &AppState,
    input: PlcConnectionPayload,
) -> Result<PlcConnectionResponse, BantoError> {
    let actor = require_role(state, Role::Editor, "plc_connections").await?;
    chronogazer_core::rest::reject_disallowed_connection_protocol(
        state.services.collect.drivers(),
        &input.protocol,
    )?;
    let created = state
        .services
        .plc_connections
        .create_settings(input.into_create_input())
        .await?;
    state
        .services
        .audit
        .record(AuditEntry {
            actor_username: Some(desktop_audit_username(&actor)),
            actor_id: desktop_audit_actor_id(&actor, state.services.builtin_admin_id),
            actor_uid: actor.account_uid.as_deref(),
            actor_role: Some(actor.role.as_str()),
            actor_kind: Some(desktop_audit_actor_kind(&actor)),
            action: "create",
            resource: "plc_connections",
            entity_id: Some(&created.id.to_string()),
            // REST と同じ helper（#413: `simulation` の切替も残す）。
            detail: Some(plc_connection_audit_detail(&created)),
            origin: "tauri",
            result: "ok",
        })
        .await;
    Ok(PlcConnectionResponse::from(created))
}

/// `editor`+ (R0 §3.6): create a PLC connection. `input.simulation`
/// （#413、作成での省略は `false`。更新での省略は既存の値を保つ -
/// `update_plc_connection`）は `chronogazer_core::rest::PlcConnectionPayload`
/// の doc のとおり REST と同じ扱い。
#[tauri::command]
async fn plc_connections_create(
    state: State<'_, AppState>,
    input: PlcConnectionPayload,
) -> Result<PlcConnectionResponse, BantoError> {
    plc_connections_create_body(&state, input).await
}

/// Body of [`plc_connections_update`]（#413、同上）。
async fn plc_connections_update_body(
    state: &AppState,
    id: i64,
    input: PlcConnectionPayload,
) -> Result<PlcConnectionResponse, BantoError> {
    let actor = require_role(state, Role::Editor, "plc_connections").await?;
    chronogazer_core::rest::reject_disallowed_connection_protocol(
        state.services.collect.drivers(),
        &input.protocol,
    )?;
    // #417 監査 P2: `simulation` の省略は既存行の値を保つ（REST と同じ関数）。
    let updated = update_plc_connection(&state.services.plc_connections, id, input).await?;
    state
        .services
        .audit
        .record(AuditEntry {
            actor_username: Some(desktop_audit_username(&actor)),
            actor_id: desktop_audit_actor_id(&actor, state.services.builtin_admin_id),
            actor_uid: actor.account_uid.as_deref(),
            actor_role: Some(actor.role.as_str()),
            actor_kind: Some(desktop_audit_actor_kind(&actor)),
            action: "update",
            resource: "plc_connections",
            entity_id: Some(&id.to_string()),
            detail: Some(plc_connection_audit_detail(&updated)),
            origin: "tauri",
            result: "ok",
        })
        .await;
    Ok(PlcConnectionResponse::from(updated))
}

/// `editor`+ (R0 §3.6): update a PLC connection. `simulation` の切替は
/// 走っている収集には「収集を再起動」まで反映されない（C-2 の決定）。
#[tauri::command]
async fn plc_connections_update(
    state: State<'_, AppState>,
    id: i64,
    input: PlcConnectionPayload,
) -> Result<PlcConnectionResponse, BantoError> {
    plc_connections_update_body(&state, id, input).await
}

/// Body of [`config_exclusions_list`]（#414 段階2）。
async fn config_exclusions_list_body(state: &AppState) -> Result<Vec<ExclusionView>, BantoError> {
    require_role(state, Role::Viewer, "tags").await?;
    registry_exclusions(
        &state.services.plc_connections,
        &state.services.collection_groups,
        &state.services.tags,
        state.services.collect.drivers(),
    )
    .await
}

/// `viewer`+（#414 段階2）: 今のレジストリで収集を開始したら外される接続・
/// グループ・タグ（`/tags` の印）。REST の `GET /api/config-exclusions` と
/// 同じ `chronogazer_core::collect::registry_exclusions` を呼ぶ（判定は
/// 収集の開始と同じ `banto_collect::build_config_lenient_from`）。読み取り
/// なので監査しない。
#[tauri::command]
async fn config_exclusions_list(
    state: State<'_, AppState>,
) -> Result<Vec<ExclusionView>, BantoError> {
    config_exclusions_list_body(&state).await
}

/// `editor`+ (R0 §3.6): delete a PLC connection. Refuses (friendly
/// Validation error) when a collection group still references it
/// (`PlcConnectionService::delete`'s guard).
#[tauri::command]
async fn plc_connections_delete(state: State<'_, AppState>, id: i64) -> Result<(), BantoError> {
    let actor = require_role(&state, Role::Editor, "plc_connections").await?;
    state.services.plc_connections.delete(id).await?;
    state
        .services
        .audit
        .record(AuditEntry {
            actor_username: Some(desktop_audit_username(&actor)),
            actor_id: desktop_audit_actor_id(&actor, state.services.builtin_admin_id),
            actor_uid: actor.account_uid.as_deref(),
            actor_role: Some(actor.role.as_str()),
            actor_kind: Some(desktop_audit_actor_kind(&actor)),
            action: "delete",
            resource: "plc_connections",
            entity_id: Some(&id.to_string()),
            detail: None,
            origin: "tauri",
            result: "ok",
        })
        .await;
    Ok(())
}

/// `viewer`+ (R0 §3.6): list collection groups.
#[tauri::command]
async fn collection_groups_list(
    state: State<'_, AppState>,
) -> Result<Vec<CollectionGroup>, BantoError> {
    require_role(&state, Role::Viewer, "collection_groups").await?;
    Ok(state
        .services
        .collection_groups
        .list(ListParams::default())
        .await?
        .rows)
}

/// `viewer`+ (R0 §3.6): fetch one collection group.
#[tauri::command]
async fn collection_groups_get(
    state: State<'_, AppState>,
    id: i64,
) -> Result<CollectionGroup, BantoError> {
    require_role(&state, Role::Viewer, "collection_groups").await?;
    state.services.collection_groups.get(id).await
}

/// `editor`+ (R0 §3.6): create a collection group.
#[tauri::command]
async fn collection_groups_create(
    state: State<'_, AppState>,
    input: CollectionGroupPayload,
) -> Result<CollectionGroup, BantoError> {
    let actor = require_role(&state, Role::Editor, "collection_groups").await?;
    let created = state
        .services
        .collection_groups
        .create(input.into())
        .await?;
    state
        .services
        .audit
        .record(AuditEntry {
            actor_username: Some(desktop_audit_username(&actor)),
            actor_id: desktop_audit_actor_id(&actor, state.services.builtin_admin_id),
            actor_uid: actor.account_uid.as_deref(),
            actor_role: Some(actor.role.as_str()),
            actor_kind: Some(desktop_audit_actor_kind(&actor)),
            action: "create",
            resource: "collection_groups",
            entity_id: Some(&created.id.to_string()),
            detail: Some(serde_json::json!({ "name": created.name, "enabled": created.enabled })),
            origin: "tauri",
            result: "ok",
        })
        .await;
    Ok(created)
}

/// `editor`+ (R0 §3.6): update a collection group.
#[tauri::command]
async fn collection_groups_update(
    state: State<'_, AppState>,
    id: i64,
    input: CollectionGroupPayload,
) -> Result<CollectionGroup, BantoError> {
    collection_groups_update_body(&state, id, input).await
}

/// Body of [`collection_groups_update`]（spec M14 split-function pattern -
/// #414 段階1 のテストがコマンドの本体を直接呼ぶため）。
async fn collection_groups_update_body(
    state: &AppState,
    id: i64,
    input: CollectionGroupPayload,
) -> Result<CollectionGroup, BantoError> {
    let actor = require_role(state, Role::Editor, "collection_groups").await?;
    let updated = state
        .services
        .collection_groups
        .update(id, input.into())
        .await?;
    state
        .services
        .audit
        .record(AuditEntry {
            actor_username: Some(desktop_audit_username(&actor)),
            actor_id: desktop_audit_actor_id(&actor, state.services.builtin_admin_id),
            actor_uid: actor.account_uid.as_deref(),
            actor_role: Some(actor.role.as_str()),
            actor_kind: Some(desktop_audit_actor_kind(&actor)),
            action: "update",
            resource: "collection_groups",
            entity_id: Some(&id.to_string()),
            detail: Some(serde_json::json!({ "name": updated.name, "enabled": updated.enabled })),
            origin: "tauri",
            result: "ok",
        })
        .await;
    Ok(updated)
}

/// `editor`+ (R0 §3.6): delete a collection group. Refuses (friendly
/// Validation error) when a tag still references it
/// (`CollectionGroupService::delete`'s guard).
#[tauri::command]
async fn collection_groups_delete(state: State<'_, AppState>, id: i64) -> Result<(), BantoError> {
    let actor = require_role(&state, Role::Editor, "collection_groups").await?;
    state.services.collection_groups.delete(id).await?;
    state
        .services
        .audit
        .record(AuditEntry {
            actor_username: Some(desktop_audit_username(&actor)),
            actor_id: desktop_audit_actor_id(&actor, state.services.builtin_admin_id),
            actor_uid: actor.account_uid.as_deref(),
            actor_role: Some(actor.role.as_str()),
            actor_kind: Some(desktop_audit_actor_kind(&actor)),
            action: "delete",
            resource: "collection_groups",
            entity_id: Some(&id.to_string()),
            detail: None,
            origin: "tauri",
            result: "ok",
        })
        .await;
    Ok(())
}

/// `viewer`+ (R0 §3.6): list tags.
#[tauri::command]
async fn tags_list(state: State<'_, AppState>) -> Result<Vec<Tag>, BantoError> {
    require_role(&state, Role::Viewer, "tags").await?;
    Ok(state.services.tags.list(ListParams::default()).await?.rows)
}

/// `viewer`+ (R0 §3.6): fetch one tag.
#[tauri::command]
async fn tags_get(state: State<'_, AppState>, id: i64) -> Result<Tag, BantoError> {
    require_role(&state, Role::Viewer, "tags").await?;
    state.services.tags.get(id).await
}

/// `editor`+ (R0 §3.6): create a tag.
#[tauri::command]
async fn tags_create(state: State<'_, AppState>, input: TagPayload) -> Result<Tag, BantoError> {
    tags_create_body(&state, input).await
}

/// Body of [`tags_create`]（spec M14 split-function pattern - #414 段階1 の
/// テストがコマンドの本体を直接呼ぶため）。
async fn tags_create_body(state: &AppState, input: TagPayload) -> Result<Tag, BantoError> {
    let actor = require_role(state, Role::Editor, "tags").await?;
    // #532: しきい値は記録計の側の設定。値付きで送られたら断る（REST と同じ）。
    input.reject_thresholds()?;
    input.reject_string_type()?;
    let created = state.services.tags.create(input.into()).await?;
    state
        .services
        .audit
        .record(AuditEntry {
            actor_username: Some(desktop_audit_username(&actor)),
            actor_id: desktop_audit_actor_id(&actor, state.services.builtin_admin_id),
            actor_uid: actor.account_uid.as_deref(),
            actor_role: Some(actor.role.as_str()),
            actor_kind: Some(desktop_audit_actor_kind(&actor)),
            action: "create",
            resource: "tags",
            entity_id: Some(&created.id.to_string()),
            detail: Some(serde_json::json!({ "name": created.name, "enabled": created.enabled })),
            origin: "tauri",
            result: "ok",
        })
        .await;
    Ok(created)
}

/// `editor`+ (R0 §3.6): update a tag.
#[tauri::command]
async fn tags_update(
    state: State<'_, AppState>,
    id: i64,
    input: TagPayload,
) -> Result<Tag, BantoError> {
    tags_update_body(&state, id, input).await
}

/// Body of [`tags_update`]（spec M14 split-function pattern - #414 段階1 の
/// テストがコマンドの本体を直接呼ぶため）。
async fn tags_update_body(state: &AppState, id: i64, input: TagPayload) -> Result<Tag, BantoError> {
    let actor = require_role(state, Role::Editor, "tags").await?;
    // #532: しきい値は記録計の側の設定。値付きで送られたら断る（REST と同じ）。
    input.reject_thresholds()?;
    input.reject_string_type()?;
    let updated =
        update_tag_checked(&state.services.pool, &state.services.tags, id, input.into()).await?;
    state
        .services
        .audit
        .record(AuditEntry {
            actor_username: Some(desktop_audit_username(&actor)),
            actor_id: desktop_audit_actor_id(&actor, state.services.builtin_admin_id),
            actor_uid: actor.account_uid.as_deref(),
            actor_role: Some(actor.role.as_str()),
            actor_kind: Some(desktop_audit_actor_kind(&actor)),
            action: "update",
            resource: "tags",
            entity_id: Some(&id.to_string()),
            detail: Some(serde_json::json!({ "name": updated.name, "enabled": updated.enabled })),
            origin: "tauri",
            result: "ok",
        })
        .await;
    Ok(updated)
}

/// `editor`+ (R0 §3.6): delete a tag.
#[tauri::command]
async fn tags_delete(state: State<'_, AppState>, id: i64) -> Result<(), BantoError> {
    tags_delete_body(&state, id).await
}

/// Body of [`tags_delete`]（#393 のテストがコマンドの本体を直接呼ぶため）。
async fn tags_delete_body(state: &AppState, id: i64) -> Result<(), BantoError> {
    let actor = require_role(state, Role::Editor, "tags").await?;
    // #393（§3.7.9 の 8）: REST の `tags_delete` と同じく、表示グループの
    // ペンに割り当てられたタグは参照元を並べて削除を拒否する。
    display_groups_service(state)
        .delete_tag_unless_referenced(&state.services.tags, id)
        .await?;
    state
        .services
        .audit
        .record(AuditEntry {
            actor_username: Some(desktop_audit_username(&actor)),
            actor_id: desktop_audit_actor_id(&actor, state.services.builtin_admin_id),
            actor_uid: actor.account_uid.as_deref(),
            actor_role: Some(actor.role.as_str()),
            actor_kind: Some(desktop_audit_actor_kind(&actor)),
            action: "delete",
            resource: "tags",
            entity_id: Some(&id.to_string()),
            detail: None,
            origin: "tauri",
            result: "ok",
        })
        .await;
    Ok(())
}

// --- #393: 表示グループ ------------------------------------------------------

/// 表示グループのサービス（エンジンのハンドル、#392 B1-2）。
fn display_groups_service(state: &AppState) -> DisplayGroupService {
    state.services.display_groups.clone()
}

/// 書き込みの監査（REST の `record_write` と同じ中身、`origin: "tauri"`）。
async fn record_display_group_write(
    state: &AppState,
    actor: &UserIdentity,
    action: &str,
    entity_id: Option<&str>,
    detail: Option<serde_json::Value>,
) {
    record_ok(
        &state.services.audit,
        &desktop_audit_actor(actor, state.services.builtin_admin_id),
        action,
        DISPLAY_GROUPS_RESOURCE,
        entity_id,
        detail,
    )
    .await;
}

/// `viewer`+ (R0 §3.6): 表示グループの一覧（並び順）。
#[tauri::command]
async fn display_groups_list(state: State<'_, AppState>) -> Result<Vec<DisplayGroup>, BantoError> {
    display_groups_list_body(&state).await
}

async fn display_groups_list_body(state: &AppState) -> Result<Vec<DisplayGroup>, BantoError> {
    require_role(state, Role::Viewer, DISPLAY_GROUPS_RESOURCE).await?;
    display_groups_service(state).list().await
}

/// `viewer`+ (R0 §3.6): 表示グループを 1 つ。
#[tauri::command]
async fn display_groups_get(
    state: State<'_, AppState>,
    id: i64,
) -> Result<DisplayGroup, BantoError> {
    require_role(&state, Role::Viewer, DISPLAY_GROUPS_RESOURCE).await?;
    display_groups_service(&state).get(id).await
}

/// 表示グループの作成・更新の後処理（REST・MCP の `DisplayGroupOps::after_save` と
/// 同じ）: 表示グループの監査。
async fn display_groups_save_after(
    state: &AppState,
    actor: &UserIdentity,
    action: &str,
    saved: &DisplayGroup,
) {
    record_display_group_write(
        state,
        actor,
        action,
        Some(&saved.id.to_string()),
        Some(display_group_audit_detail(saved)),
    )
    .await;
}

/// `editor`+ (R0 §3.6): 表示グループの作成。検証は REST と同じ
/// `validate_display_group`（サービスの中）。
#[tauri::command]
async fn display_groups_create(
    state: State<'_, AppState>,
    input: DisplayGroupPayload,
) -> Result<DisplayGroup, BantoError> {
    display_groups_create_body(&state, input).await
}

async fn display_groups_create_body(
    state: &AppState,
    input: DisplayGroupPayload,
) -> Result<DisplayGroup, BantoError> {
    let actor = require_role(state, Role::Editor, DISPLAY_GROUPS_RESOURCE).await?;
    let saved = display_groups_service(state).create(&input).await?;
    display_groups_save_after(state, &actor, "create", &saved).await;
    Ok(saved)
}

/// `editor`+ (R0 §3.6): 表示グループの更新。版の食い違いは REST の `409` と
/// 同じ本文の検証エラー（`field_errors` の `expectedRevision`）。
#[tauri::command]
async fn display_groups_update(
    state: State<'_, AppState>,
    id: i64,
    input: DisplayGroupPayload,
) -> Result<DisplayGroup, BantoError> {
    display_groups_update_body(&state, id, input).await
}

async fn display_groups_update_body(
    state: &AppState,
    id: i64,
    input: DisplayGroupPayload,
) -> Result<DisplayGroup, BantoError> {
    let actor = require_role(state, Role::Editor, DISPLAY_GROUPS_RESOURCE).await?;
    let saved = display_groups_service(state).update(id, &input).await?;
    display_groups_save_after(state, &actor, "update", &saved).await;
    Ok(saved)
}

/// `editor`+ (R0 §3.6): 表示グループの削除。
#[tauri::command]
async fn display_groups_delete(state: State<'_, AppState>, id: i64) -> Result<(), BantoError> {
    display_groups_delete_body(&state, id).await
}

async fn display_groups_delete_body(state: &AppState, id: i64) -> Result<(), BantoError> {
    let actor = require_role(state, Role::Editor, DISPLAY_GROUPS_RESOURCE).await?;
    let deleted = display_groups_service(state).delete(id).await?;
    record_display_group_write(
        state,
        &actor,
        "delete",
        Some(&id.to_string()),
        Some(serde_json::json!({ "name": deleted.name })),
    )
    .await;
    Ok(())
}

/// `editor`+ (R0 §3.6): 表示グループの並べ替え（`ids` は全グループを新しい
/// 順で 1 回ずつ）。
#[tauri::command]
async fn display_groups_reorder(
    state: State<'_, AppState>,
    ids: Vec<i64>,
) -> Result<Vec<DisplayGroup>, BantoError> {
    display_groups_reorder_body(&state, ids).await
}

async fn display_groups_reorder_body(
    state: &AppState,
    ids: Vec<i64>,
) -> Result<Vec<DisplayGroup>, BantoError> {
    let actor = require_role(state, Role::Editor, DISPLAY_GROUPS_RESOURCE).await?;
    let groups = display_groups_service(state).reorder(&ids).await?;
    record_display_group_write(
        state,
        &actor,
        "reorder",
        None,
        Some(serde_json::json!({ "ids": ids })),
    )
    .await;
    Ok(groups)
}

// --- #1207・#1231 PR 8a: 自由トレンド ----------------------------------------------

/// 自由トレンドのサービス。`tag_thresholds_service` と同じく `AppState` の pool から都度組む。
fn free_trends_service(state: &AppState) -> FreeTrendService {
    FreeTrendService::new(state.services.pool.clone())
}

/// 自由トレンドとメモの操作の主体（`chronogazer_core::free_trends` のモジュール doc「権限」）。
/// viewer 以上のセッションが要り（無ければ `Unauthorized`、足りなければ `denied` を監査して
/// `Forbidden` - [`require_role`] と同じ）、主体の種類は**デスクトップのセッションの種類**で
/// 決める: アカウント（[`DesktopSession::Account`]）は作れて、作った人か editor 以上が変えられる。
/// ログイン不要モードの合成のセッション（[`DesktopSession::AuthDisabledLocal`]）は役割に
/// 関わらず開くだけ（名前の `local` では見分けない。同じ名前のアカウントがありうるため）。
async fn trend_session(
    state: &AppState,
    resource: &str,
) -> Result<(UserIdentity, FreeTrendActor), BantoError> {
    let Some(session) = current_session(state).await? else {
        return Err(BantoError::Unauthorized);
    };
    let identity = session.identity().clone();
    if !identity.role.at_least(Role::Viewer) {
        record_trend_denied(state, &identity, resource).await;
        return Err(BantoError::Forbidden);
    }
    let actor = match session {
        // 作った人はアカウントの ID で見分ける（名前を同じにして作り直したアカウントは別人）。
        DesktopSession::Account(account) => FreeTrendActor::Account {
            user_id: account.id,
            username: account.username,
            role: account.role,
        },
        DesktopSession::Joined(account) => FreeTrendActor::from_subject(
            &account.identity.username,
            account.identity.role.as_str(),
            account.identity.account_uid.as_deref(),
        ),
        DesktopSession::AuthDisabledLocal(_) => FreeTrendActor::ReadOnly,
    };
    Ok((identity, actor))
}

/// 断った書き込みの `denied`（[`require_role`] と同じ形、`origin: "tauri"`）。
async fn record_trend_denied(state: &AppState, identity: &UserIdentity, resource: &str) {
    state
        .services
        .audit
        .record(AuditEntry {
            actor_username: Some(desktop_audit_username(identity)),
            actor_id: desktop_audit_actor_id(identity, state.services.builtin_admin_id),
            actor_uid: identity.account_uid.as_deref(),
            actor_role: Some(identity.role.as_str()),
            actor_kind: Some(desktop_audit_actor_kind(identity)),
            action: "denied",
            resource,
            entity_id: None,
            detail: None,
            origin: "tauri",
            result: "denied",
        })
        .await;
}

/// サービスの結果が `Forbidden` なら `denied` を監査する（作った人の確認はサービスの
/// トランザクションの中なので、拒否はその結果で知る。REST の `FreeTrendOps` と同じ）。
async fn free_trend_denied_on_forbidden<T>(
    state: &AppState,
    identity: &UserIdentity,
    result: Result<T, BantoError>,
) -> Result<T, BantoError> {
    if matches!(result, Err(BantoError::Forbidden)) {
        record_trend_denied(state, identity, FREE_TRENDS_RESOURCE).await;
    }
    result
}

const TREND_NOTES_RESOURCE: &str = "trend_notes";

fn trend_notes_service(state: &AppState) -> TrendNoteService {
    TrendNoteService::new(state.services.collect.clone())
}

#[tauri::command]
async fn trend_notes_list(
    state: State<'_, AppState>,
    query: NoteQuery,
) -> Result<NoteList, BantoError> {
    let (_, actor) = trend_session(&state, TREND_NOTES_RESOURCE).await?;
    trend_notes_service(&state).list(&actor, &query).await
}

#[tauri::command]
async fn trend_notes_history(
    state: State<'_, AppState>,
    id: String,
) -> Result<Vec<TrendNote>, BantoError> {
    let (_, actor) = trend_session(&state, TREND_NOTES_RESOURCE).await?;
    trend_notes_service(&state).history(&actor, &id).await
}

/// 本文と値は監査に複製せず、どのメモの何版を操作したかだけを残す。
async fn audit_note_change(
    state: &AppState,
    identity: &UserIdentity,
    action: &str,
    result: Result<TrendNote, BantoError>,
) -> Result<TrendNote, BantoError> {
    match &result {
        Ok(note) => {
            record_ok(
                &state.services.audit,
                &desktop_audit_actor(identity, state.services.builtin_admin_id),
                action,
                TREND_NOTES_RESOURCE,
                Some(&note.id),
                Some(serde_json::json!({"revision": note.revision, "tagId": note.tag_id})),
            )
            .await
        }
        Err(BantoError::Forbidden) => {
            record_trend_denied(state, identity, TREND_NOTES_RESOURCE).await
        }
        Err(_) => {}
    }
    result
}

#[tauri::command]
async fn trend_notes_create(
    state: State<'_, AppState>,
    input: NoteCreate,
) -> Result<TrendNote, BantoError> {
    let (identity, actor) = trend_session(&state, TREND_NOTES_RESOURCE).await?;
    let result = trend_notes_service(&state).create(&actor, &input).await;
    audit_note_change(&state, &identity, "create", result).await
}

#[tauri::command]
async fn trend_notes_edit(
    state: State<'_, AppState>,
    id: String,
    input: NoteEdit,
) -> Result<TrendNote, BantoError> {
    let (identity, actor) = trend_session(&state, TREND_NOTES_RESOURCE).await?;
    let result = trend_notes_service(&state).edit(&actor, &id, &input).await;
    audit_note_change(&state, &identity, "update", result).await
}

#[tauri::command]
async fn trend_notes_void(
    state: State<'_, AppState>,
    id: String,
    input: NoteVoid,
) -> Result<TrendNote, BantoError> {
    let (identity, actor) = trend_session(&state, TREND_NOTES_RESOURCE).await?;
    let result = trend_notes_service(&state).void(&actor, &id, &input).await;
    audit_note_change(&state, &identity, "void", result).await
}

/// `viewer`+: 自由トレンドの一覧（名前順。各件に今の主体の `canEdit`）。
#[tauri::command]
async fn free_trends_list(state: State<'_, AppState>) -> Result<Vec<FreeTrend>, BantoError> {
    free_trends_list_body(&state).await
}

async fn free_trends_list_body(state: &AppState) -> Result<Vec<FreeTrend>, BantoError> {
    let (_, actor) = trend_session(state, FREE_TRENDS_RESOURCE).await?;
    free_trends_service(state).list(&actor).await
}

/// `viewer`+: 自由トレンドを 1 つ。
#[tauri::command]
async fn free_trends_get(state: State<'_, AppState>, id: i64) -> Result<FreeTrend, BantoError> {
    free_trends_get_body(&state, id).await
}

async fn free_trends_get_body(state: &AppState, id: i64) -> Result<FreeTrend, BantoError> {
    let (_, actor) = trend_session(state, FREE_TRENDS_RESOURCE).await?;
    free_trends_service(state).get(&actor, id).await
}

/// 自由トレンドの作成（viewer 以上のアカウント。ログイン不要モードは `Forbidden`）。
#[tauri::command]
async fn free_trends_create(
    state: State<'_, AppState>,
    input: FreeTrendPayload,
) -> Result<FreeTrend, BantoError> {
    free_trends_create_body(&state, input).await
}

async fn free_trends_create_body(
    state: &AppState,
    input: FreeTrendPayload,
) -> Result<FreeTrend, BantoError> {
    let (identity, actor) = trend_session(state, FREE_TRENDS_RESOURCE).await?;
    let result = free_trends_service(state).create(&actor, &input).await;
    let created = free_trend_denied_on_forbidden(state, &identity, result).await?;
    record_ok(
        &state.services.audit,
        &desktop_audit_actor(&identity, state.services.builtin_admin_id),
        "create",
        FREE_TRENDS_RESOURCE,
        Some(&created.id.to_string()),
        Some(free_trend_audit_detail(&created)),
    )
    .await;
    Ok(created)
}

/// 自由トレンドの更新（作った人か editor 以上。版の食い違いは REST の `409` と同じ本文の検証エラー）。
#[tauri::command]
async fn free_trends_update(
    state: State<'_, AppState>,
    id: i64,
    input: FreeTrendPayload,
) -> Result<FreeTrend, BantoError> {
    free_trends_update_body(&state, id, input).await
}

async fn free_trends_update_body(
    state: &AppState,
    id: i64,
    input: FreeTrendPayload,
) -> Result<FreeTrend, BantoError> {
    let (identity, actor) = trend_session(state, FREE_TRENDS_RESOURCE).await?;
    let result = free_trends_service(state).update(&actor, id, &input).await;
    let updated = free_trend_denied_on_forbidden(state, &identity, result).await?;
    record_ok(
        &state.services.audit,
        &desktop_audit_actor(&identity, state.services.builtin_admin_id),
        "update",
        FREE_TRENDS_RESOURCE,
        Some(&id.to_string()),
        Some(free_trend_audit_detail(&updated)),
    )
    .await;
    Ok(updated)
}

/// 自由トレンドの削除（作った人か editor 以上）。
#[tauri::command]
async fn free_trends_delete(state: State<'_, AppState>, id: i64) -> Result<(), BantoError> {
    free_trends_delete_body(&state, id).await
}

async fn free_trends_delete_body(state: &AppState, id: i64) -> Result<(), BantoError> {
    let (identity, actor) = trend_session(state, FREE_TRENDS_RESOURCE).await?;
    let result = free_trends_service(state).delete(&actor, id).await;
    let deleted = free_trend_denied_on_forbidden(state, &identity, result).await?;
    record_ok(
        &state.services.audit,
        &desktop_audit_actor(&identity, state.services.builtin_admin_id),
        "delete",
        FREE_TRENDS_RESOURCE,
        Some(&id.to_string()),
        Some(serde_json::json!({ "name": deleted.name })),
    )
    .await;
    Ok(())
}

// --- #532: 記録計の側のタグごとのしきい値 ---------------------------------------

/// しきい値のサービス。`display_groups_service` と同じく `AppState` の pool から
/// 都度組む（テストの `AppState` の組み立てを増やさないため）。
fn tag_thresholds_service(state: &AppState) -> TagThresholdService {
    TagThresholdService::new(state.services.pool.clone())
}

/// `viewer`+ (R0 §3.6): 設定のあるタグのしきい値の一覧（タグ ID 順）。
#[tauri::command]
async fn tag_thresholds_list(state: State<'_, AppState>) -> Result<Vec<TagThresholds>, BantoError> {
    tag_thresholds_list_body(&state).await
}

async fn tag_thresholds_list_body(state: &AppState) -> Result<Vec<TagThresholds>, BantoError> {
    require_role(state, Role::Viewer, TAG_THRESHOLDS_RESOURCE).await?;
    tag_thresholds_service(state).list().await
}

/// `viewer`+ (R0 §3.6): 1 つのタグのしきい値（設定が無ければ版 0 の「設定なし」）。
#[tauri::command]
async fn tag_thresholds_get(
    state: State<'_, AppState>,
    tag_id: i64,
) -> Result<TagThresholds, BantoError> {
    require_role(&state, Role::Viewer, TAG_THRESHOLDS_RESOURCE).await?;
    tag_thresholds_service(&state).get(tag_id).await
}

/// `editor`+ (R0 §3.6): しきい値の保存（全項目置換）。版の食い違いは REST の
/// `409` と同じ本文の検証エラー（`field_errors` の `expectedRevision`）。
#[tauri::command]
async fn tag_thresholds_update(
    state: State<'_, AppState>,
    tag_id: i64,
    input: TagThresholdsPayload,
) -> Result<TagThresholds, BantoError> {
    tag_thresholds_update_body(&state, tag_id, input).await
}

async fn tag_thresholds_update_body(
    state: &AppState,
    tag_id: i64,
    input: TagThresholdsPayload,
) -> Result<TagThresholds, BantoError> {
    let actor = require_role(state, Role::Editor, TAG_THRESHOLDS_RESOURCE).await?;
    let updated = tag_thresholds_service(state).update(tag_id, &input).await?;
    record_ok(
        &state.services.audit,
        &desktop_audit_actor(&actor, state.services.builtin_admin_id),
        "update",
        TAG_THRESHOLDS_RESOURCE,
        Some(&tag_id.to_string()),
        Some(tag_thresholds_audit_detail(&updated)),
    )
    .await;
    Ok(updated.thresholds)
}

// --- #1306 段 2b ②: 記録計の側のタグごとの積算の設定 -----------------------------

/// 積算の設定のサービス（`tag_thresholds_service` と同じく `AppState` の pool から都度組む）。
fn tag_integration_service(state: &AppState) -> TagIntegrationService {
    TagIntegrationService::new(state.services.pool.clone())
}

/// `viewer`+: 設定のあるタグの積算の設定の一覧（タグ ID 順）。
#[tauri::command]
async fn tag_integration_list(
    state: State<'_, AppState>,
) -> Result<Vec<TagIntegration>, BantoError> {
    tag_integration_list_body(&state).await
}

async fn tag_integration_list_body(state: &AppState) -> Result<Vec<TagIntegration>, BantoError> {
    require_role(state, Role::Viewer, TAG_INTEGRATION_RESOURCE).await?;
    tag_integration_service(state).list().await
}

/// `viewer`+: 1 つのタグの積算の設定（設定が無ければ版 0 の `none`）。
#[tauri::command]
async fn tag_integration_get(
    state: State<'_, AppState>,
    tag_id: i64,
) -> Result<TagIntegration, BantoError> {
    require_role(&state, Role::Viewer, TAG_INTEGRATION_RESOURCE).await?;
    tag_integration_service(&state).get(tag_id).await
}

/// `editor`+: 積算の設定の保存（全項目置換）。版の食い違いは REST の `409` と同じ本文の
/// 検証エラー（`field_errors` の `expectedRevision`）。
#[tauri::command]
async fn tag_integration_update(
    state: State<'_, AppState>,
    tag_id: i64,
    input: TagIntegrationPayload,
) -> Result<TagIntegration, BantoError> {
    tag_integration_update_body(&state, tag_id, input).await
}

async fn tag_integration_update_body(
    state: &AppState,
    tag_id: i64,
    input: TagIntegrationPayload,
) -> Result<TagIntegration, BantoError> {
    let actor = require_role(state, Role::Editor, TAG_INTEGRATION_RESOURCE).await?;
    let updated = tag_integration_service(state)
        .update(tag_id, &input)
        .await?;
    record_ok(
        &state.services.audit,
        &desktop_audit_actor(&actor, state.services.builtin_admin_id),
        "update",
        TAG_INTEGRATION_RESOURCE,
        Some(&tag_id.to_string()),
        Some(tag_integration_audit_detail(&updated)),
    )
    .await;
    Ok(updated.integration)
}

// --- #1232 段 1a: 帳票（日報・月報・年報）の定義 ---------------------------------

#[tauri::command]
async fn reports_finals_list(
    state: State<'_, AppState>,
    filter: FinalFilter,
) -> Result<Vec<FinalRow>, BantoError> {
    require_role(&state, Role::Viewer, report_finals::RESOURCE).await?;
    finals::list(&state.services.pool, filter).await
}

#[tauri::command]
async fn reports_final_get(
    state: State<'_, AppState>,
    target: FinalTarget,
    revision: i64,
) -> Result<FinalDetail, BantoError> {
    require_role(&state, Role::Viewer, report_finals::RESOURCE).await?;
    finals::get(&state.services.pool, target, revision).await
}

#[tauri::command]
async fn reports_final_status(
    state: State<'_, AppState>,
    target: FinalTarget,
) -> Result<FinalStatus, BantoError> {
    require_role(&state, Role::Viewer, report_finals::RESOURCE).await?;
    state.services.collect.report_final_status(target).await
}

/// `viewer`+: 帳票の 1 日の始まりの設定（#1628）。変えた人の名前は `admin` のログインだけに返す。
#[tauri::command]
async fn report_day_starts_list(
    state: State<'_, AppState>,
) -> Result<ReportDayStartSettings, BantoError> {
    report_day_starts_list_body(&state).await
}

async fn report_day_starts_list_body(
    state: &AppState,
) -> Result<ReportDayStartSettings, BantoError> {
    let (_, actor) = trend_session(state, report_day_starts::RESOURCE).await?;
    report_day_starts::list_as(&state.services.collect, &actor).await
}

/// `admin` のログインだけ: 適用開始日の追加。版の食い違いは REST の `409` と同じ本文の検証エラー。
#[tauri::command]
async fn report_day_starts_add(
    state: State<'_, AppState>,
    input: ReportDayStartPayload,
) -> Result<ReportDayStartSettings, BantoError> {
    report_day_starts_add_body(&state, input).await
}

async fn report_day_starts_add_body(
    state: &AppState,
    input: ReportDayStartPayload,
) -> Result<ReportDayStartSettings, BantoError> {
    let (identity, actor) = trend_session(state, report_day_starts::RESOURCE).await?;
    report_day_starts::add_as(
        &state.services.collect,
        &state.services.audit,
        &desktop_audit_actor(&identity, state.services.builtin_admin_id),
        &actor,
        "tauri",
        &input,
    )
    .await
}

/// `admin` のログインだけ: 既にある適用開始日の時刻の変更。
#[tauri::command]
async fn report_day_starts_update(
    state: State<'_, AppState>,
    apply_from: String,
    input: ReportDayStartTimePayload,
) -> Result<ReportDayStartSettings, BantoError> {
    report_day_starts_update_body(&state, &apply_from, input).await
}

async fn report_day_starts_update_body(
    state: &AppState,
    apply_from: &str,
    input: ReportDayStartTimePayload,
) -> Result<ReportDayStartSettings, BantoError> {
    let (identity, actor) = trend_session(state, report_day_starts::RESOURCE).await?;
    report_day_starts::replace_as(
        &state.services.collect,
        &state.services.audit,
        &desktop_audit_actor(&identity, state.services.builtin_admin_id),
        &actor,
        "tauri",
        apply_from,
        &input,
    )
    .await
}

/// `admin` のログインだけ: 適用開始日の取り消し。
#[tauri::command]
async fn report_day_starts_remove(
    state: State<'_, AppState>,
    apply_from: String,
    expected_revision: Option<i64>,
) -> Result<ReportDayStartSettings, BantoError> {
    report_day_starts_remove_body(&state, &apply_from, expected_revision).await
}

async fn report_day_starts_remove_body(
    state: &AppState,
    apply_from: &str,
    expected_revision: Option<i64>,
) -> Result<ReportDayStartSettings, BantoError> {
    let (identity, actor) = trend_session(state, report_day_starts::RESOURCE).await?;
    report_day_starts::remove_as(
        &state.services.collect,
        &state.services.audit,
        &desktop_audit_actor(&identity, state.services.builtin_admin_id),
        &actor,
        "tauri",
        apply_from,
        expected_revision,
    )
    .await
}

#[tauri::command]
async fn get_alarm_feed(
    state: State<'_, AppState>,
) -> Result<chronogazer_core::alarm_feed::Status, BantoError> {
    let (_, actor) = trend_session(&state, alarm_feed::RESOURCE).await?;
    alarm_feed::get_as(&state.services.alarm_feed, &actor).await
}

#[tauri::command]
async fn set_alarm_feed(
    state: State<'_, AppState>,
    input: serde_json::Value,
) -> Result<chronogazer_core::alarm_feed::Status, BantoError> {
    let (identity, actor) = trend_session(&state, alarm_feed::RESOURCE).await?;
    alarm_feed::set_as(
        &state.services.alarm_feed,
        &state.services.audit,
        &desktop_audit_actor(&identity, state.services.builtin_admin_id),
        &actor,
        "tauri",
        input,
    )
    .await
}

#[tauri::command]
async fn reports_print_overview(
    state: State<'_, AppState>,
) -> Result<chronogazer_core::reports::print::Overview, BantoError> {
    if state.services.joiner.is_some() {
        return Err(BantoError::Forbidden);
    }
    let (_, actor) = trend_session(&state, report_print::RESOURCE).await?;
    report_print::overview_as(&state.services.pool, &actor).await
}

#[tauri::command]
async fn reports_print_configure(
    state: State<'_, AppState>,
    report_id: i64,
    printer: serde_json::Value,
) -> Result<(), BantoError> {
    // 引数の欠落で印刷設定を消さないように、明示的な null と文字列だけを許可。
    let printer = match &printer {
        serde_json::Value::Null => None,
        serde_json::Value::String(s) => Some(s.as_str()),
        _ => {
            return Err(BantoError::Validation {
                field_errors: vec![banto_core::FieldError {
                    field: "printer".into(),
                    message: "プリンター名または null を指定してください".into(),
                }],
            })
        }
    };
    reports_print_configure_body(&state, report_id, printer).await
}

async fn reports_print_configure_body(
    state: &AppState,
    report_id: i64,
    printer: Option<&str>,
) -> Result<(), BantoError> {
    if state.services.joiner.is_some() {
        return Err(BantoError::Forbidden);
    }
    let (identity, actor) = trend_session(state, report_print::RESOURCE).await?;
    report_print::configure_as(
        &state.services.pool,
        &state.services.audit,
        &desktop_audit_actor(&identity, state.services.builtin_admin_id),
        &actor,
        "tauri",
        report_id,
        printer,
    )
    .await
}

#[tauri::command]
async fn reports_complete(
    state: State<'_, AppState>,
    request: CompleteRequest,
) -> Result<FinalRow, BantoError> {
    reports_complete_body(&state, request).await
}

async fn reports_complete_body(
    state: &AppState,
    request: CompleteRequest,
) -> Result<FinalRow, BantoError> {
    let (identity, actor) = trend_session(state, report_finals::RESOURCE).await?;
    report_finals::complete_as(
        &state.services.collect,
        &state.services.audit,
        &desktop_audit_actor(&identity, state.services.builtin_admin_id),
        &actor,
        "tauri",
        request,
    )
    .await
}

/// 帳票のサービス（`tag_integration_service` と同じく `AppState` の pool から都度組む）。
fn reports_service(state: &AppState) -> ReportService {
    ReportService::new(state.services.pool.clone())
}

/// `viewer`+: 帳票の一覧（名前順）。
#[tauri::command]
async fn reports_list(state: State<'_, AppState>) -> Result<Vec<ReportSummary>, BantoError> {
    reports_list_body(&state).await
}

async fn reports_list_body(state: &AppState) -> Result<Vec<ReportSummary>, BantoError> {
    require_role(state, Role::Viewer, REPORTS_RESOURCE).await?;
    reports_service(state).list().await
}

/// `viewer`+: 帳票 1 件（ページ・項目つき）。
#[tauri::command]
async fn reports_get(state: State<'_, AppState>, id: i64) -> Result<Report, BantoError> {
    reports_get_body(&state, id).await
}

async fn reports_get_body(state: &AppState, id: i64) -> Result<Report, BantoError> {
    require_role(state, Role::Viewer, REPORTS_RESOURCE).await?;
    reports_service(state).get(id).await
}

/// `editor`+: 帳票の作成。
#[tauri::command]
async fn reports_create(
    state: State<'_, AppState>,
    input: ReportPayload,
) -> Result<Report, BantoError> {
    reports_create_body(&state, input).await
}

async fn reports_create_body(state: &AppState, input: ReportPayload) -> Result<Report, BantoError> {
    let actor = require_role(state, Role::Editor, REPORTS_RESOURCE).await?;
    let created = reports_service(state).create(&input).await?;
    record_ok(
        &state.services.audit,
        &desktop_audit_actor(&actor, state.services.builtin_admin_id),
        "create",
        REPORTS_RESOURCE,
        Some(&created.id.to_string()),
        Some(report_audit_detail(&created)),
    )
    .await;
    Ok(created)
}

/// `editor`+: 帳票の保存（全項目置換）。版の食い違いは REST の `409` と同じ本文の検証エラー
/// （`field_errors` の `expectedRevision`）。
#[tauri::command]
async fn reports_update(
    state: State<'_, AppState>,
    id: i64,
    input: ReportPayload,
) -> Result<Report, BantoError> {
    reports_update_body(&state, id, input).await
}

async fn reports_update_body(
    state: &AppState,
    id: i64,
    input: ReportPayload,
) -> Result<Report, BantoError> {
    let actor = require_role(state, Role::Editor, REPORTS_RESOURCE).await?;
    let updated = reports_service(state).update(id, &input).await?;
    record_ok(
        &state.services.audit,
        &desktop_audit_actor(&actor, state.services.builtin_admin_id),
        "update",
        REPORTS_RESOURCE,
        Some(&id.to_string()),
        Some(report_audit_detail(&updated)),
    )
    .await;
    Ok(updated)
}

/// `editor`+: 帳票の削除（ページ・項目も消える）。
#[tauri::command]
async fn reports_delete(state: State<'_, AppState>, id: i64) -> Result<(), BantoError> {
    reports_delete_body(&state, id).await
}

async fn reports_delete_body(state: &AppState, id: i64) -> Result<(), BantoError> {
    let actor = require_role(state, Role::Editor, REPORTS_RESOURCE).await?;
    let name = reports_service(state).delete(id).await?;
    record_ok(
        &state.services.audit,
        &desktop_audit_actor(&actor, state.services.builtin_admin_id),
        "delete",
        REPORTS_RESOURCE,
        Some(&id.to_string()),
        Some(serde_json::json!({ "name": name })),
    )
    .await;
    Ok(())
}

/// `viewer`+: 日報の帳票 `id` の `date`（ローカルの日付 `YYYY-MM-DD`）の表。
/// `GET /api/reports/{id}/daily` と同じメソッドを通る双子（2 段目つき・長い読み出しの絞り、
/// #1232 段 2c-1）。
#[tauri::command]
async fn reports_daily(
    state: State<'_, AppState>,
    id: i64,
    date: String,
) -> Result<DailyReportTable, BantoError> {
    reports_daily_body(&state, id, date).await
}

async fn reports_daily_body(
    state: &AppState,
    id: i64,
    date: String,
) -> Result<DailyReportTable, BantoError> {
    require_role(state, Role::Viewer, REPORTS_RESOURCE).await?;
    let date = parse_report_date(&date)?;
    Ok(state.services.collect.report_daily(id, date).await?)
}

/// `viewer`+: 月報の帳票 `id` の `month`（ローカルの年月 `YYYY-MM`）の表。
/// `GET /api/reports/{id}/monthly` と同じメソッドを通る双子（#1232 段 3b）。
#[tauri::command]
async fn reports_monthly(
    state: State<'_, AppState>,
    id: i64,
    month: String,
) -> Result<MonthlyReportTable, BantoError> {
    reports_monthly_body(&state, id, month).await
}

async fn reports_monthly_body(
    state: &AppState,
    id: i64,
    month: String,
) -> Result<MonthlyReportTable, BantoError> {
    require_role(state, Role::Viewer, REPORTS_RESOURCE).await?;
    let (year, month) = parse_report_month(&month)?;
    Ok(state
        .services
        .collect
        .report_monthly(id, year, month)
        .await?)
}

/// `viewer`+: 年報の帳票 `id` の `year` 年度（始まりの月がある年、`YYYY`）の表。
/// `GET /api/reports/{id}/yearly?year=YYYY` と同じメソッドを通る双子（#1232 段 3b）。
/// 年は数値で受ける（範囲の誤りは REST と同じ `year` の 422）。
#[tauri::command]
async fn reports_yearly(
    state: State<'_, AppState>,
    id: i64,
    year: i32,
) -> Result<YearlyReportTable, BantoError> {
    reports_yearly_body(&state, id, year).await
}

async fn reports_yearly_body(
    state: &AppState,
    id: i64,
    year: i32,
) -> Result<YearlyReportTable, BantoError> {
    require_role(state, Role::Viewer, REPORTS_RESOURCE).await?;
    Ok(state.services.collect.report_yearly(id, year).await?)
}

/// `editor`+: 帳票の定義の写し（名前を変えて複製）。
#[tauri::command]
async fn reports_duplicate(
    state: State<'_, AppState>,
    id: i64,
    input: ReportDuplicatePayload,
) -> Result<Report, BantoError> {
    reports_duplicate_body(&state, id, input).await
}

async fn reports_duplicate_body(
    state: &AppState,
    id: i64,
    input: ReportDuplicatePayload,
) -> Result<Report, BantoError> {
    let actor = require_role(state, Role::Editor, REPORTS_RESOURCE).await?;
    let copy = reports_service(state).duplicate(id, &input.name).await?;
    let mut detail = report_audit_detail(&copy);
    detail["copiedFrom"] = serde_json::json!(id);
    record_ok(
        &state.services.audit,
        &desktop_audit_actor(&actor, state.services.builtin_admin_id),
        "create",
        REPORTS_RESOURCE,
        Some(&copy.id.to_string()),
        Some(detail),
    )
    .await;
    Ok(copy)
}

/// Body of [`audit_log_list`], split out so the `asOfId`-gated prune
/// (#463) is testable with a plain `&AppState` in this crate's own
/// `cargo test` - same reasoning as [`change_own_password`] (`tauri::State`
/// cannot be constructed outside a running tauri app, but it derefs to
/// `&AppState`, so the command below is a one-line adapter).
///
/// `admin`-only (spec M14): the audit-log viewer's filtered/sorted/
/// paginated read. Also opportunistically prunes first - same reasoning as
/// `chronogazer_core::rest::audit_log_list` (see that function's doc
/// comment).
///
/// `asOfId`（任意、#410）はスナップショット境界 - REST の
/// `POST /api/audit-log/list?asOfId=` と同じ意味（
/// `chronogazer_core::audit::AuditLogService::list_as_of` の doc）。省略すると
/// 従来どおり全行が対象。床（`admin`）は変えていない。
///
/// **`asOfId` 付きの取得（世代の 2 ブロック目以降）では剪定しない**（#463、
/// `chronogazer_core::rest::audit_log_list` と同じ理由）。剪定は `asOfId`
/// なしの取得（世代の最初・「再読み込み」）と、起動時の剪定に任せる（ChronoGazer
/// に監査ログ専用の周期タスクは無い）。
async fn audit_log_list_body(
    state: &AppState,
    params: ListParams,
    as_of_id: Option<i64>,
) -> Result<AuditLogList, BantoError> {
    require_role(state, Role::Admin, "audit_log").await?;
    if as_of_id.is_none() {
        if let Ok(config) = state.services.settings.audit_config().await {
            let _ = state
                .services
                .audit
                .prune(config.retention_days, config.retention_rows)
                .await;
        }
    }
    state.services.audit.list_as_of(params, as_of_id).await
}

/// See [`audit_log_list_body`] for the actual logic and the doc comment
/// (this is a one-line adapter so that body is unit-testable outside tauri).
#[tauri::command]
async fn audit_log_list(
    state: State<'_, AppState>,
    params: ListParams,
    as_of_id: Option<i64>,
) -> Result<AuditLogList, BantoError> {
    audit_log_list_body(&state, params, as_of_id).await
}

/// Current audit-log retention policy (spec M14 Phase B). Any authenticated
/// role may read this (same rationale as `auth_config_get`: it only feeds a
/// settings-screen display) - only `audit_config_apply` below is
/// `admin`-only.
/// #437: 監査の保留の状態（`GET /api/audit-log/spool` と同じ内容）。
/// `admin` 限定（監査ログ画面の警告帯が読む）。
#[tauri::command]
async fn audit_spool_status(
    state: State<'_, AppState>,
) -> Result<chronogazer_core::audit_spool::AuditSpoolStatus, BantoError> {
    require_role(&state, Role::Admin, "audit_log").await?;
    Ok(chronogazer_core::audit_spool::spool_status(
        &state.services.audit,
    ))
}

#[tauri::command]
async fn audit_config_get(state: State<'_, AppState>) -> Result<AuditSettings, BantoError> {
    require_role(&state, Role::Viewer, "settings").await?;
    state.services.settings.audit_config().await
}

/// `admin`-only (spec M14 Phase B): persist a new retention policy. `None`
/// on either field means unlimited on that dimension
/// (`SettingsService::set_audit_config`/`normalize_retention`) - the
/// pruning itself still only runs opportunistically from `audit_log_list`/
/// `crate::rest::audit_log_list`, not from this command.
#[tauri::command]
async fn audit_config_apply(
    state: State<'_, AppState>,
    retention_days: Option<i64>,
    retention_rows: Option<i64>,
) -> Result<AuditSettings, BantoError> {
    let actor = require_role(&state, Role::Admin, "settings").await?;
    let config = AuditSettings {
        retention_days,
        retention_rows,
    };
    state.services.settings.set_audit_config(&config).await?;
    state
        .services
        .audit
        .record(AuditEntry {
            actor_username: Some(desktop_audit_username(&actor)),
            actor_id: desktop_audit_actor_id(&actor, state.services.builtin_admin_id),
            actor_uid: actor.account_uid.as_deref(),
            actor_role: Some(actor.role.as_str()),
            actor_kind: Some(desktop_audit_actor_kind(&actor)),
            action: "settings_change",
            resource: "settings",
            entity_id: None,
            detail: Some(serde_json::json!({
                "retentionDays": config.retention_days,
                "retentionRows": config.retention_rows,
            })),
            origin: "tauri",
            result: "ok",
        })
        .await;
    // Re-read rather than echo `config` back directly: `set_audit_config`/
    // `audit_config` round-trip a non-positive value as `None` (spec:
    // "0以下は「無制限」" - see `normalize_retention`), so if the caller
    // passed e.g. `Some(0)` the echoed struct would show `Some(0)` while a
    // subsequent `audit_config_get` would show `None` for the same field.
    // Re-reading keeps this command's response identical to what every
    // other reader of the setting sees.
    state.services.settings.audit_config().await
}

// --- M17: SQLite backup/restore ---------------------------------------------

/// Body of [`backups_create`], split out the same way [`change_own_password`]
/// is (spec M14 pattern) so the audit-recording behavior is testable with a
/// plain `&AppState` in this crate's own `cargo test` - `tauri::State`
/// cannot be constructed outside a running tauri app.
async fn backups_create_body(state: &AppState) -> Result<BackupInfo, BantoError> {
    let actor = require_role(state, Role::Admin, "backups").await?;
    let info = state.services.backup.create().await?;
    state
        .services
        .audit
        .record(AuditEntry {
            actor_username: Some(desktop_audit_username(&actor)),
            actor_id: desktop_audit_actor_id(&actor, state.services.builtin_admin_id),
            actor_uid: actor.account_uid.as_deref(),
            actor_role: Some(actor.role.as_str()),
            actor_kind: Some(desktop_audit_actor_kind(&actor)),
            action: "backup",
            resource: "backups",
            entity_id: Some(&info.file_name),
            detail: Some(serde_json::json!({ "sizeBytes": info.size_bytes })),
            origin: "tauri",
            result: "ok",
        })
        .await;
    Ok(info)
}

/// `admin`-only (spec M17): create a new backup (`VACUUM INTO`).
#[tauri::command]
async fn backups_create(state: State<'_, AppState>) -> Result<BackupInfo, BantoError> {
    backups_create_body(&state).await
}

/// `admin`-only (spec M17): list existing backups, newest first. Read-only,
/// so - like `backups_pending`/`server_status` - not audited.
#[tauri::command]
async fn backups_list(state: State<'_, AppState>) -> Result<Vec<BackupInfo>, BantoError> {
    require_role(&state, Role::Admin, "backups").await?;
    state.services.backup.list().await
}

/// `backups_open_folder`'s response shape (spec M17): `path` is always the
/// resolved `backups/<DB file name>/` directory (banto #280); `opened`
/// tells the frontend whether an actual file-explorer window was launched,
/// so it can show a fallback
/// message (e.g. "このOSでは非対応です。手動で開いてください: {path}") on
/// platforms this command deliberately does not attempt to support.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct OpenFolderResult {
    opened: bool,
    path: String,
}

/// `admin`-only (spec M17): open the `backups/` directory in the OS file
/// explorer. **Windows-only** by design (spec: "非Windowsはエラーでなく
/// no-op + その旨返す") - every other platform this workspace targets
/// (macOS/Linux, spec §6) gets `opened: false` instead of an `Err`, since
/// "please go look at a folder" is not worth failing the command over; the
/// frontend is expected to show `path` as a fallback instead. Not audited -
/// this only opens a window, it does not touch any data.
#[tauri::command]
async fn backups_open_folder(state: State<'_, AppState>) -> Result<OpenFolderResult, BantoError> {
    require_role(&state, Role::Admin, "backups").await?;
    let path = state.services.backup.backups_dir_display();

    #[cfg(target_os = "windows")]
    {
        // Best-effort: `explorer` returning a non-zero exit status (e.g. the
        // directory does not exist yet because no backup has ever been
        // created) is still reported as `opened: false` rather than an
        // `Err` - same non-fatal framing as every other OS in this command.
        let opened = std::process::Command::new("explorer")
            .arg(&path)
            .spawn()
            .is_ok();
        Ok(OpenFolderResult { opened, path })
    }

    #[cfg(not(target_os = "windows"))]
    {
        Ok(OpenFolderResult {
            opened: false,
            path,
        })
    }
}

/// Body of [`backups_stage_restore`] (spec M14 split-function pattern, see
/// [`backups_create_body`]).
async fn backups_stage_restore_body(state: &AppState, file_name: &str) -> Result<(), BantoError> {
    let actor = require_role(state, Role::Admin, "backups").await?;
    state
        .services
        .backup
        .stage_restore_from_file(file_name)
        .await?;
    state
        .services
        .audit
        .record(AuditEntry {
            actor_username: Some(desktop_audit_username(&actor)),
            actor_id: desktop_audit_actor_id(&actor, state.services.builtin_admin_id),
            actor_uid: actor.account_uid.as_deref(),
            actor_role: Some(actor.role.as_str()),
            actor_kind: Some(desktop_audit_actor_kind(&actor)),
            action: "restore_staged",
            resource: "backups",
            entity_id: None,
            detail: Some(serde_json::json!({ "source": "existing", "fileName": file_name })),
            origin: "tauri",
            result: "ok",
        })
        .await;
    Ok(())
}

/// `admin`-only (spec M17): stage a restore from an existing backup already
/// in `backups/`.
#[tauri::command]
async fn backups_stage_restore(
    state: State<'_, AppState>,
    file_name: String,
) -> Result<(), BantoError> {
    backups_stage_restore_body(&state, &file_name).await
}

/// `admin`-only (spec M17): the currently-staged restore, if any. Read-only,
/// not audited.
#[tauri::command]
async fn backups_pending(
    state: State<'_, AppState>,
) -> Result<Option<PendingRestoreInfo>, BantoError> {
    require_role(&state, Role::Admin, "backups").await?;
    Ok(state.services.backup.pending_restore().await)
}

/// Body of [`backups_cancel_restore`] (spec M14 split-function pattern).
async fn backups_cancel_restore_body(state: &AppState) -> Result<(), BantoError> {
    let actor = require_role(state, Role::Admin, "backups").await?;
    state.services.backup.cancel_pending_restore().await?;
    state
        .services
        .audit
        .record(AuditEntry {
            actor_username: Some(desktop_audit_username(&actor)),
            actor_id: desktop_audit_actor_id(&actor, state.services.builtin_admin_id),
            actor_uid: actor.account_uid.as_deref(),
            actor_role: Some(actor.role.as_str()),
            actor_kind: Some(desktop_audit_actor_kind(&actor)),
            action: "restore_cancelled",
            resource: "backups",
            entity_id: None,
            detail: None,
            origin: "tauri",
            result: "ok",
        })
        .await;
    Ok(())
}

/// `admin`-only (spec M17): cancel a staged restore.
#[tauri::command]
async fn backups_cancel_restore(state: State<'_, AppState>) -> Result<(), BantoError> {
    backups_cancel_restore_body(&state).await
}

// --- #383 段階2b / R1-C（C-2）: 収集の操作 -----------------------------------

/// Role check shared by the three **変更**コマンド
/// （`collect_start`/`collect_stop`/`collect_restart`）。**`editor` 以上**
/// （`admin` ではない）。読み取りだけは [`require_collect_reader`]（`viewer`
/// 以上）で、床が 2 段に分かれているのは `chronogazer_core::rest` の
/// `collect_router` とまったく同じ - どちらの床も**同じ定数**
/// （[`COLLECT_OPERATION_ROLE`] / [`COLLECT_READ_ROLE`]）から来ているので、
/// 経路によって割れようがない。
///
/// **根拠**: `docs/chronogazer/recorder-requirements.md` §3.6「収集の開始/停止は editor
/// 以上」と、そこに追記された **2026-09-18 のオーナー決定** - 「banto-hub は
/// 同種の制御（自動書き込みエンジンの arm/disarm 等）を admin 限定にして
/// いるが、chronogazer は別プロダクトであり R0 本文のこの決定を継承する。
/// **banto-hub の先例に引きずられて admin 限定へ変更しない**」。
///
/// 拒否の `resource` は [`COLLECT_AUDIT_RESOURCE`]、つまり **REST と同じ
/// 定数**。経路ごとに `resource` が割れると（#397 P2-D）、資源ごとに拒否を抽出する
/// フィルタが片方を取りこぼすので、1 つの定数を両方から参照して割れようがなくして
/// ある。**成功側の `resource` も同じ `"collect"`**。
/// **床を 2 段に分けても `resource` は分けない。**
///
/// **3 つの変更コマンドは全部ここを通る** - 「変更操作は editor 以上」が 1 か所で決まり、
/// 次に操作を足しても床が散らない。
async fn require_collect_editor(state: &AppState) -> Result<UserIdentity, BantoError> {
    require_role(state, COLLECT_OPERATION_ROLE, COLLECT_AUDIT_RESOURCE).await
}

/// Role check for the **読み取り**コマンド（`collect_status`）。**`viewer`
/// 以上**（2026-09-20 オーナー決定、#407 レビュー。当初は変更と同じ `editor`
/// にしていた）。
///
/// **根拠**: R0 §3.6 の viewer は「**閲覧のみ**」であって「何も見えない」では
/// ない。収集が動いているかどうかは**監視画面（C-3 / R1-D）の基本情報**で、
/// この床で公開する [`CollectorStateView`] には機微な情報が何も入っていない
/// （接続先もキーもファイルパスも無い）ので、viewer に見せて困るものが無い。
/// **内部の `CollectorState` をそのまま返さないのがその前提**（#407 レビュー
/// P2-2）- 内部の型は `StartFailed { reason }` を持っていて、その理由には
/// 接続先や `data.dir` の絶対パスが載りうる。
/// 読み取りまで `admin` の口（接続先やキーの情報を扱うもの）とは性質が違う -
/// 先例に引きずられない、という 2026-09-18 の決定と同じ考え方。
///
/// 拒否の `resource` は変更側と同じ [`COLLECT_AUDIT_RESOURCE`]。
async fn require_collect_reader(state: &AppState) -> Result<UserIdentity, BantoError> {
    require_role(state, COLLECT_READ_ROLE, COLLECT_AUDIT_RESOURCE).await
}

/// 成功した収集操作を監査に 1 本記録する（`collect_*` 共通）。`detail` は
/// **結果の状態と `pending` だけ** - 接続先・ファイルパス・
/// `CollectorState::StartFailed` の理由といった内部の詳細は入れない
/// （`CollectorState::as_str` の doc）。`chronogazer_core::rest` の
/// `record_collect_operation` と対で、`origin` だけが違う。
///
/// **ここへ来るのは「確かに受け付けた操作」だけ**（#407 レビュー P2-1）:
/// 混雑でキューに入れられなかった依頼は `CollectorService` がエラーを返し、
/// 呼び出し側の `?` がここへ届く前に抜けるので、**未受付が `result: "ok"` /
/// `pending: true` で残ることはない**。
async fn record_collect_operation(
    state: &AppState,
    actor: &UserIdentity,
    action: &'static str,
    outcome: &CollectOutcome,
) {
    state
        .services
        .audit
        .record(AuditEntry {
            actor_username: Some(desktop_audit_username(actor)),
            actor_id: desktop_audit_actor_id(actor, state.services.builtin_admin_id),
            actor_uid: actor.account_uid.as_deref(),
            actor_role: Some(actor.role.as_str()),
            actor_kind: Some(desktop_audit_actor_kind(actor)),
            action,
            resource: COLLECT_AUDIT_RESOURCE,
            entity_id: None,
            detail: Some(serde_json::json!({
                "collectState": outcome.status.as_str(),
                "pending": outcome.pending,
            })),
            origin: "tauri",
            result: "ok",
        })
        .await;
}

/// Body of [`collect_status`]（spec M14 split-function pattern: コマンド本体を
/// 合成 [`AppState`] に対して単体テストできるようにする）。
///
/// 返すのは**公開用の [`CollectorStateView`]**（#407 レビュー P2-2）。変換は
/// `CollectorService::state_view` の 1 箇所だけで、`chronogazer_core::rest` の
/// `collect_status_handler` も**同じものを通る** - 経路によって公開する情報が
/// 割れないようにするため（`COLLECT_AUDIT_RESOURCE` や床の定数と同じ作法）。
async fn collect_status_body(state: &AppState) -> Result<CollectorStateView, BantoError> {
    require_collect_reader(state).await?;
    Ok(state.services.collect.state_view())
}

/// `GET`-ish command: 収集の現在の状態。**`viewer` 以上**
/// （[`require_collect_reader`] - 変更操作より 1 段低い床。理由はそちらの doc）。
///
/// **ネットワークもディスクも DB も触らない**（メモリ上の状態を読むだけ）
/// ので、画面はこれをポーリングしてよい。読み取りなので監査しない。
///
/// **起動失敗の理由はここからは見えない**（`startFailed` としか答えない）。
/// 理由が利用者へ伝わるのは [`collect_start`] の**戻り値のエラー**で、
/// 画面を再読み込みすると分からなくなるという制約が残る - 詳しくは
/// `chronogazer_core::collect` のモジュール doc
/// 「理由はどこで利用者に伝わるか」。
#[tauri::command]
async fn collect_status(state: State<'_, AppState>) -> Result<CollectorStateView, BantoError> {
    collect_status_body(&state).await
}

/// 収集の開始。`editor` 以上。
///
/// **`CollectOutcome::pending` は「失敗」ではない** - 上限
/// （`chronogazer_core::collect::COLLECT_OPERATION_TIMEOUT`）で待つのを
/// やめただけで、開始処理はアプリ側で続いている。画面は「失敗しました」では
/// なく「まだ終わっていません」と出し、続きは `collect_status` で追うこと
/// （#400 で確立した言い分けと同じ）。
///
/// **その裏返し**（#407 レビュー P2-1）: 依頼がライフサイクルタスクのキューに
/// 入らなかったときは `pending` ではなく**エラー**が返る（「処理が混み合って
/// います…この操作は実行されていません」）。`pending: true` は「後から必ず
/// 実行される」という約束なので、混雑の言い換えに使わない。**開始に失敗した
/// ときの理由もこの戻り値のエラーで伝わる** - `collect_status` は
/// `startFailed` としか答えない（`chronogazer_core::collect` のモジュール doc
/// 「理由はどこで利用者に伝わるか」）。
/// Body of [`collect_start`]（spec M14 split-function pattern）。
async fn collect_start_body(state: &AppState) -> Result<CollectOutcome, BantoError> {
    let actor = require_collect_editor(state).await?;
    let outcome = state.services.collect.start().await?;
    record_collect_operation(state, &actor, "start", &outcome).await;
    Ok(outcome)
}

#[tauri::command]
async fn collect_start(state: State<'_, AppState>) -> Result<CollectOutcome, BantoError> {
    collect_start_body(&state).await
}

/// 収集の停止。`editor` 以上。走っていなければ何もしない（冪等）。
/// Body of [`collect_stop`]（spec M14 split-function pattern）。
async fn collect_stop_body(state: &AppState) -> Result<CollectOutcome, BantoError> {
    let actor = require_collect_editor(state).await?;
    let outcome = state.services.collect.stop().await?;
    record_collect_operation(state, &actor, "stop", &outcome).await;
    Ok(outcome)
}

#[tauri::command]
async fn collect_stop(state: State<'_, AppState>) -> Result<CollectOutcome, BantoError> {
    collect_stop_body(&state).await
}

/// 収集の再起動。`editor` 以上。**レジストリ（PLC接続・収集グループ・タグ）の
/// 変更を収集へ反映する唯一の口**で、CRUD コマンドが自動でこれを呼ぶことは
/// しない - 理由は `chronogazer_core::collect` のモジュール doc
/// 「起動時の自動開始と、「収集を再起動」だけが反映の口であること」。
/// Body of [`collect_restart`]（spec M14 split-function pattern）。
async fn collect_restart_body(state: &AppState) -> Result<CollectOutcome, BantoError> {
    let actor = require_collect_editor(state).await?;
    let outcome = state.services.collect.restart().await?;
    record_collect_operation(state, &actor, "restart", &outcome).await;
    Ok(outcome)
}

#[tauri::command]
async fn collect_restart(state: State<'_, AppState>) -> Result<CollectOutcome, BantoError> {
    collect_restart_body(&state).await
}

// --- #383 段階2b / R1-C（C-3a）: 収集の読み出し ------------------------------
//
// 3 本とも **`viewer` 以上**（[`require_collect_reader`] - 状態の読み取りと
// 同じ床・同じ定数）で、**監査しない**（読み取りは監査しない、という全体の
// 規約）。返す型は 3 本とも `Readout` で、「**走っていない**」「**読めな
// かった**」「**読めて 0 件**」を別の値にする - 空のオブジェクトを返して
// 3 つを潰さないため（`chronogazer_core::collect` のモジュール doc
// 「読み出しの 3 つの口」）。**これらは `crate::rest` の
// `/api/collect/values|connections|events` と同じサービスの同じメソッドを
// 通る双子**なので、経路によって形も床も割れない。

/// Body of [`collect_values`]（spec M14 split-function pattern）。
///
/// 応答には `serverNowMs`（応答を作った時点のサーバーの時刻、D-3b）が添わる
/// （REST と同じ [`ValuesResponse`]）。
async fn collect_values_body(state: &AppState) -> Result<ValuesResponse, BantoError> {
    require_collect_reader(state).await?;
    Ok(state.services.collect.values_response())
}

/// `GET`-ish command: タグごとの現在値。**`viewer` 以上**。
///
/// **キューもディスクも DB も触らない**（葉に公開してある現在値ハンドルの
/// `snapshot()` だけ）ので、画面はこれをポーリングしてよい - 遅い
/// `collect_start` の後ろで待たされない（#400 で潰した「画面が固まる」型を
/// 再発させないための形。`chronogazer_core::collect` のモジュール doc
/// 「現在値はキューから外して葉に公開する」）。
///
/// **品質（`good`/`bad`/`stale`）と時刻を必ず載せる** - 値だけでは「通信
/// エラーで古い値を出し続けている」のか「今読めた値」なのかを画面が言えない。
#[tauri::command]
async fn collect_values(state: State<'_, AppState>) -> Result<ValuesResponse, BantoError> {
    collect_values_body(&state).await
}

/// Body of [`collect_connections`]（spec M14 split-function pattern）。
async fn collect_connections_body(
    state: &AppState,
) -> Result<Readout<HashMap<String, ConnectionView>>, BantoError> {
    require_collect_reader(state).await?;
    Ok(state.services.collect.connections().await)
}

/// `GET`-ish command: 接続ごとの状態。**`viewer` 以上**。
///
/// **3 つの結末を返しうる唯一の口**（走っていない / 読めなかった / 読めて
/// 0 件）。こちらはライフサイクルタスクのキューを通る（`banto-collect` が
/// 状態のハンドルを外に出していない）ので、遅い操作の最中は
/// `chronogazer_core::collect::COLLECT_READ_TIMEOUT` で打ち切って
/// `unavailable` を返す - 画面は「失敗しました」ではなく「**今は読めません
/// でした**」と出すこと。
#[tauri::command]
async fn collect_connections(
    state: State<'_, AppState>,
) -> Result<Readout<HashMap<String, ConnectionView>>, BantoError> {
    collect_connections_body(&state).await
}

/// Body of [`collect_timing`]（spec M14 split-function pattern）。
async fn collect_timing_body(state: &AppState) -> Result<TimingResponse, BantoError> {
    require_collect_reader(state).await?;
    Ok(state.services.collect.timing_response())
}

/// `GET`-ish command: グループごとの収集の遅れと、値の保存の状態。**`viewer` 以上**。
/// [`collect_values`] と同じくキューを通らない。
#[tauri::command]
async fn collect_timing(state: State<'_, AppState>) -> Result<TimingResponse, BantoError> {
    collect_timing_body(&state).await
}

/// Body of [`collect_events_list`]（spec M14 split-function pattern）。
async fn collect_events_list_body(
    state: &AppState,
    page: EventPage,
) -> Result<Readout<CollectEventList>, BantoError> {
    require_collect_reader(state).await?;
    page.validate_period()?;
    Ok(state.services.collect.events(page).await)
}

/// `GET`-ish command: 収集・上下限の出来事の 1 ページ（**新しい順**）。
/// **`viewer` 以上**。
///
/// 総件数は `totalCount` で返す - [`audit_log_list`]（監査ログ
/// 一覧）と同じ綴りで、既定の取得件数も同じ 50
/// （docs/archive/r1-plan.md の R1-C「`collect_events` のイベント一覧ページ
/// （banto 監査ログページの流儀）」）。
///
/// **`asOfId` は任意のスナップショット境界**（#409 レビュー P2-2。
/// `chronogazer_core::collect::EventPage` の doc）: 件数も行も
/// `id <= asOfId` で絞る。省略するとその時点の最大 `id` が境界になり、
/// 使った境界が応答の `asOfId` に入る。画面は 1 つの世代の最初の応答で
/// これを固定し、同じ世代の後続ブロックすべてに渡す - そうしないと、
/// ブロック取得の合間に足されたイベントで `offset` がずれ、境界で行が
/// 重複し末尾が漏れる。
///
/// **`detail` 列は返さない**（`chronogazer_core::collect::CollectEventRow` の
/// doc）: 自由文で、切断理由（接続先を含みうる）や書き込みエラー（ファイル
/// パスを含みうる）が入っている列なので、型でも SQL でも落としてある。
///
/// **収集が止まっていても読める**（`notRunning` を返さない）- 過去の記録で
/// あって、走っているエンジンの覗き窓ではないため。
#[tauri::command]
async fn collect_events_list(
    state: State<'_, AppState>,
    offset: Option<u64>,
    limit: Option<u64>,
    as_of_id: Option<i64>,
    from_ms: Option<i64>,
    to_ms: Option<i64>,
) -> Result<Readout<CollectEventList>, BantoError> {
    collect_events_list_body(
        &state,
        EventPage::new(offset, limit)
            .as_of(as_of_id)
            .in_period(from_ms, to_ms),
    )
    .await
}

/// Body of [`collect_history`]（spec M14 split-function pattern）。
/// 床を先に見る（未認証・権限不足なら検証の誤りより先に拒否する - REST の
/// `RoleGuard` が先に効くのと同じ順）。
async fn collect_history_body(
    state: &AppState,
    tag_ids: Vec<i64>,
    from_ms: i64,
    to_ms: i64,
    bins: u64,
) -> Result<Readout<CollectHistory>, BantoError> {
    require_collect_reader(state).await?;
    let request = validate_history_request(&tag_ids, from_ms, to_ms, bins)?;
    Ok(state.services.collect.history(&request).await)
}

/// `GET`-ish command: タグごとの直近の履歴（R1-D の D-3a。間引いた最小・
/// 最大）。**`viewer` 以上**、監査しない。`chronogazer_core::rest` の
/// `GET /api/collect/history` と**同じ検証・同じメソッド**を通る双子。
///
/// **収集が止まっていても読める**（`notRunning` を返さない）。読めなかった
/// ときは `unavailable` で、理由（ファイルのパスを含みうる）は返さない。
/// 収集の操作キューは通らない。上限（タグ 16 本・期間 31 日・`bins`）と
/// 割り切り（タグを別グループへ移す前の区間は欠測、など）は
/// `chronogazer_core::collect` の `history` モジュールの doc。
#[tauri::command]
async fn collect_history(
    state: State<'_, AppState>,
    tag_ids: Vec<i64>,
    from_ms: i64,
    to_ms: i64,
    bins: u64,
) -> Result<Readout<CollectHistory>, BantoError> {
    collect_history_body(&state, tag_ids, from_ms, to_ms, bins).await
}

async fn collect_state_intervals_body(
    state: &AppState,
    tag_id: i64,
    from_ms: i64,
    to_ms: i64,
    running_values: Vec<i64>,
) -> Result<Readout<StateIntervals>, BantoError> {
    require_collect_reader(state).await?;
    state
        .services
        .collect
        .state_intervals(tag_id, from_ms, to_ms, running_values)
        .await
}

#[tauri::command]
async fn collect_state_intervals(
    state: State<'_, AppState>,
    tag_id: i64,
    from_ms: i64,
    to_ms: i64,
    running_values: Vec<i64>,
) -> Result<Readout<StateIntervals>, BantoError> {
    collect_state_intervals_body(&state, tag_id, from_ms, to_ms, running_values).await
}

/// Body of [`collect_export`]（spec M14 split-function pattern）。床を先に見る
/// （[`collect_history_body`] と同じ順）。
async fn collect_export_body(
    state: &AppState,
    tag_ids: Vec<i64>,
    from_ms: i64,
    to_ms: i64,
    mode: String,
    interval_ms: Option<i64>,
    stat: Option<String>,
) -> Result<Readout<CollectExport>, BantoError> {
    require_collect_reader(state).await?;
    let request = validate_export_request(
        &tag_ids,
        from_ms,
        to_ms,
        &mode,
        interval_ms,
        stat.as_deref(),
    )?;
    state.services.collect.export(&request).await
}

/// 期間指定 CSV 出力の値（#1207 R3。横持ちの表）。**`viewer` 以上**、監査しない。
/// `chronogazer_core::rest` の `GET /api/collect/export` と**同じ検証・同じ
/// メソッド**を通る双子。`mode` は `raw`（生の値）か `interval`（`intervalMs` 以上
/// 1000 で揃える）。行数が 10 万を超えると `Validation`（`toMs`）。形・上限・割り切りは
/// `chronogazer_core::collect` の `export` モジュールの doc。
#[tauri::command]
async fn collect_export(
    state: State<'_, AppState>,
    tag_ids: Vec<i64>,
    from_ms: i64,
    to_ms: i64,
    mode: String,
    interval_ms: Option<i64>,
    stat: Option<String>,
) -> Result<Readout<CollectExport>, BantoError> {
    collect_export_body(&state, tag_ids, from_ms, to_ms, mode, interval_ms, stat).await
}

/// [`save_csv_file`] の結果。**ファイル名だけ**を返す（フルパスは画面に渡さない）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct SaveCsvResult {
    /// 保存した（取り消しなら `false`）。
    saved: bool,
    /// 利用者が選んだファイルの名前（ディレクトリは含まない）。
    file_name: Option<String>,
    /// 単位の注記のファイル（`notes` を渡したとき）を CSV の隣に保存した名前。
    notes_file_name: Option<String>,
    /// 単位の注記のファイルを書けなかった（CSV は保存した）。
    notes_failed: bool,
    /// 選んだ CSV の隣に単位の注記のファイルと同じ名前のファイルが既にあったので、CSV も注記も
    /// 書かずに断った（その名前）。前の出力の注記を今回のものと取り違えないよう、画面は名前の
    /// 選び直しを案内する（`saved` は `false`）。
    notes_conflict: Option<String>,
}

/// 単位の注記のファイルの名前（#1306、PR #1458 のオーナーのレビュー）: 保存した CSV の名前の
/// 拡張子より前に `_単位の注記.csv` を付ける。CSV の名前は利用者が選んだもの（Rust 側の
/// ダイアログ）なので、画面から名前やパスは受け取らない。
fn unit_notes_file_name(csv_file_name: &str) -> String {
    let stem = match csv_file_name.len().checked_sub(4) {
        Some(at)
            if csv_file_name.is_char_boundary(at)
                && csv_file_name[at..].eq_ignore_ascii_case(".csv") =>
        {
            &csv_file_name[..at]
        }
        _ => csv_file_name,
    };
    format!("{stem}_単位の注記.csv")
}

/// 保存ダイアログの既定のファイル名を整える: ディレクトリの区切りより後ろだけを
/// 使い、制御文字と Windows で使えない文字を除き、末尾の空白・ドットを落とし、
/// 拡張子は `.csv` に揃える。空になったら `export.csv`。
fn sanitize_csv_file_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !"<>:\"|?*".contains(*c))
        .collect();
    let cleaned = cleaned.trim().trim_end_matches('.').trim();
    let stem = match cleaned.len().checked_sub(4) {
        Some(at) if cleaned.is_char_boundary(at) && cleaned[at..].eq_ignore_ascii_case(".csv") => {
            &cleaned[..at]
        }
        _ => cleaned,
    };
    let stem: String = stem.trim_end_matches('.').chars().take(100).collect();
    let stem = stem.trim();
    if stem.is_empty() {
        "export.csv".to_string()
    } else {
        format!("{stem}.csv")
    }
}

/// [`save_csv_file`] が受け取る内容の上限（バイト）。正当な CSV の最大は
/// 10 万行（`EXPORT_MAX_ROWS`）× （時刻列 約 23 文字 + 8 タグ × f64 の文字列 最大
/// 約 25 文字 + 区切り）+ ヘッダ + BOM で約 23 MB。64 MiB はその全部を余裕を持って通し、
/// 画面から差し込まれた巨大な文字列は通さない。
const SAVE_CSV_MAX_BYTES: usize = 64 * 1024 * 1024;

/// 内容が上限を超えていたらエラー（ダイアログを開く前に判定する）。
fn check_csv_size(len: usize) -> Result<(), BantoError> {
    if len > SAVE_CSV_MAX_BYTES {
        return Err(BantoError::Other(format!(
            "CSV が大きすぎて保存できません（上限 {} MB）。期間を狭めてください",
            SAVE_CSV_MAX_BYTES / (1024 * 1024)
        )));
    }
    Ok(())
}

/// `path` を壊さずに置き換える: 同じディレクトリの一時ファイルへ書いて
/// `sync_all` し、`rename` で差し替える。途中で失敗したら**この呼び出しが作った**
/// 一時ファイルだけを消し、元のファイルは触らない。`write` は一時ファイルへ書く手順
/// （失敗の試験用に差し替え可）。
fn write_replacing_with(
    path: &std::path::Path,
    bytes: &[u8],
    write: impl FnOnce(&mut std::fs::File, &[u8]) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = dir.join(format!(".{name}.{}.{nanos}.tmp", std::process::id()));
    write_replacing_via(path, &tmp, bytes, write)
}

/// [`write_replacing_with`] の本体。一時ファイルの名前 `tmp` を外から決める（試験で
/// 衝突を再現するため）。`create_new` が失敗した（名前の衝突など）ときは、自分が作って
/// いない既存のファイルを消さないよう、一時ファイルには触れない。
fn write_replacing_via(
    path: &std::path::Path,
    tmp: &std::path::Path,
    bytes: &[u8],
    write: impl FnOnce(&mut std::fs::File, &[u8]) -> std::io::Result<()>,
) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(tmp)?;
    // ここから先は、この呼び出しが `tmp` を作った。
    let result = (|| {
        write(&mut file, bytes)?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}

fn write_replacing(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    write_replacing_with(path, bytes, |file, bytes| {
        use std::io::Write as _;
        file.write_all(bytes)
    })
}

/// 選んだ CSV の場所へ書く（[`save_csv_file`] の本体）。**何も書く前に**、CSV の隣に
/// [`unit_notes_file_name`] の名前のファイルがあるかを確かめる（注記を書くかどうかに関わらず毎回。
/// 注記なしで本体だけ上書きしても、前の出力の古い注記が隣に残って今回のものと取り違えられる）。
/// あれば CSV も注記も書かず `notes_conflict` で返す。既にあるファイルは消さない。
fn save_csv_with_notes(
    path: &std::path::Path,
    content: &[u8],
    notes: Option<&str>,
) -> Result<SaveCsvResult, String> {
    let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned());
    let notes_name = file_name.as_deref().map(unit_notes_file_name);
    if let Some(name) = &notes_name {
        let exists = path
            .with_file_name(name)
            .try_exists()
            .map_err(|err| format!("単位の注記のファイルの有無を確かめられません: {err}"))?;
        if exists {
            return Ok(SaveCsvResult {
                saved: false,
                file_name,
                notes_file_name: None,
                notes_failed: false,
                notes_conflict: notes_name,
            });
        }
    }
    write_replacing(path, content).map_err(|err| format!("書き込めません: {err}"))?;
    let mut notes_file_name = None;
    let mut notes_failed = false;
    if let (Some(notes), Some(name)) = (notes, notes_name) {
        match write_replacing(&path.with_file_name(&name), notes.as_bytes()) {
            Ok(()) => notes_file_name = Some(name),
            Err(err) => {
                // パスを含みうる理由はログだけ。
                eprintln!("banto: 単位の注記のファイルの保存に失敗しました: {err}");
                notes_failed = true;
            }
        }
    }
    Ok(SaveCsvResult {
        saved: true,
        file_name,
        notes_file_name,
        notes_failed,
        notes_conflict: None,
    })
}

/// CSV を**ネイティブの保存ダイアログ**で選んだ場所へ書く（#1207 R3 PR2）。
///
/// **パスを画面（webview）から受け取らない**のが要点: 受け取るのは既定の
/// ファイル名と内容だけで、保存先は Rust 側で開いたダイアログで利用者が選ぶ。
/// 画面（または画面に差し込まれたスクリプト）が任意のパスへ書く口にならない。
/// 返すのも**ファイル名だけ**（フルパスは返さない）。取り消しは `saved: false`。
/// 内容の大きさは出力の行数の上限（10 万行）で決まる。**`viewer` 以上**
/// （[`collect_export`] と同じ床）。ダイアログは同期 API なので、非同期ランタイムを
/// 止めないよう `spawn_blocking` の中で開く。
///
/// `notes`（#1306、単位の注記のファイルの内容）があれば、CSV を保存した後に**同じフォルダ**へ
/// [`unit_notes_file_name`] の名前で書く（ダイアログを 2 回開かない。同じ名前があれば書き込む前に断る。
/// 名前は Rust 側で決めるので、画面が任意のパスへ書く口にはならない）。書けなくても CSV は
/// 保存済みなので誤りにせず `notes_failed` で返す。**同じ名前の注記のファイルが既にあれば何も書かず**
/// `notes_conflict` で返し、画面が名前の選び直しを案内する（[`save_csv_with_notes`]）。
#[tauri::command]
async fn save_csv_file(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    default_name: String,
    content: String,
    notes: Option<String>,
) -> Result<SaveCsvResult, BantoError> {
    require_collect_reader(&state).await?;
    check_csv_size(content.len())?;
    if let Some(notes) = &notes {
        check_csv_size(notes.len())?;
    }
    let name = sanitize_csv_file_name(&default_name);
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        use tauri_plugin_dialog::DialogExt;
        let Some(picked) = app
            .dialog()
            .file()
            .add_filter("CSV", &["csv"])
            .set_file_name(name)
            .blocking_save_file()
        else {
            return Ok(SaveCsvResult {
                saved: false,
                file_name: None,
                notes_file_name: None,
                notes_failed: false,
                notes_conflict: None,
            });
        };
        let path = picked
            .into_path()
            .map_err(|err| format!("保存先を解釈できません: {err}"))?;
        save_csv_with_notes(&path, content.as_bytes(), notes.as_deref())
    })
    .await;
    match outcome {
        Ok(Ok(result)) => Ok(result),
        Ok(Err(detail)) => {
            // パスを含みうる理由はログだけ。
            eprintln!("banto: CSV の保存に失敗しました: {detail}");
            Err(BantoError::Other(
                "ファイルを保存できませんでした".to_string(),
            ))
        }
        Err(join) => {
            eprintln!("banto: CSV の保存のタスクが途中で終わりました: {join}");
            Err(BantoError::Other(
                "ファイルを保存できませんでした".to_string(),
            ))
        }
    }
}

/// The running engine (#392 B1-2), managed so the exit cleanup can stop it.
/// Never dropped before the process ends (Tauri's managed state), which is
/// also what keeps the A1 instance lock (held by the engine) until then.
struct DesktopEngine(Arc<RunningEngine>);

/// What [`shutdown_app_state`] could not finish, so the tray's 「終了」 can
/// tell the user instead of claiming everything was stopped cleanly (#392 A2).
/// The `RunEvent::Exit` path (window-less, OS shutdown) only logs it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ExitCleanupReport {
    /// `CollectorService::stop` の失敗（最終 flush）の文言。
    pub(crate) collect_stop_error: Option<String>,
    /// [`EXIT_CLEANUP_BUDGET`] 以内に終わらず、途中で切り上げた。
    pub(crate) timed_out: bool,
    /// 切り上げたときの予算（秒）。文言に出すため。
    pub(crate) budget_secs: u64,
}

/// The app's exit cleanup body: the engine's own shutdown
/// (`chronogazer_core::engine::RunningEngine::shutdown`, #392 B1-2), mapped
/// onto [`ExitCleanupReport`]. The order and the reasons for it live in that
/// module's doc (「終了の順序」): 収集の取り消せない終了の印（予算の外）→
/// 監査の保留の定期の流し込みの abort と保持期間の掃除への止める合図（予算の外）→
/// LAN サーバー（消費者。停止を待つのは予算の 4 分の 1・最大 1 秒まで）→
/// 収集（書き手、最終 flush と `collection_stopped`）→ 保持期間の掃除の終わり
/// （abort しない。収集の後、pool の前 - #598）→ SQLite の pool（みんなが書き込む先）.
///
/// `budget` is what is left of the exit deadline ([`ExitCleanupOnce`] hands
/// the first caller's deadline to the body). `budget_secs` in the report is
/// rounded UP to whole seconds, so a budget of 4.99 s that ran out still
/// reads 「5 秒以内に終わらなかった」.
async fn shutdown_app_state(engine: &RunningEngine, budget: Duration) -> ExitCleanupReport {
    let report = engine.shutdown(budget).await;
    ExitCleanupReport {
        collect_stop_error: report.collect_stop_error,
        timed_out: report.timed_out,
        budget_secs: if report.timed_out {
            ceil_secs(report.budget)
        } else {
            0
        },
    }
}

/// `duration` in whole seconds, rounded up.
fn ceil_secs(duration: Duration) -> u64 {
    duration.as_secs() + u64::from(duration.subsec_nanos() > 0)
}

/// 終了の後始末を 1 回に限るための入れ物（#392 A2 → B1-2 で banto-hub と共有の
/// `banto_desktop_tray::ExitCleanupOnce` に寄せた）。`run()` が manage する。
struct ExitOnce(ExitCleanupOnce<ExitCleanupReport, ExitTrigger>);

/// アプリの後始末（[`shutdown_app_state`]）を**プロセスで 1 回だけ**行う。
/// 呼び口は 2 つ:
///
/// - トレイの「終了」（[`tray`]）: 確認の後、`AppHandle::exit` の**前**に
///   ここを待ち、結果（[`ExitCleanupReport`]）で失敗を利用者に知らせる。
/// - `RunEvent::Exit`（[`run`]）: `exit` の後に必ず来るほか、**OS の
///   シャットダウン・ログオフ**でも来る（tao が `WM_ENDSESSION` を受けて
///   イベントループを畳み、その直後に `std::process::exit` する）。
///
/// 2 つ目以降の呼び出しは、1 つ目の後始末が**終わるのを待ってから**同じ
/// 結果を返す（`ExitCleanupOnce::run_or_wait`。待つ上限は [`EXIT_CLEANUP_BUDGET`]、
/// 先行の期限を超えては待たない）。トレイの「終了」の後始末の最中に OS の
/// シャットダウンが来ても、後始末を二重に走らせず、途中で見捨てもしない。
/// 本体は専用のスレッドで走り、呼び出し元は条件変数で待つ（**ブロックする**ので、
/// tokio のワーカーから呼ばないこと。トレイは専用のスレッドから呼ぶ）。
///
/// 待ちが期限で切れたとき（本体は裏で続く）も、トレイが知らせられるよう
/// `timed_out` の [`ExitCleanupReport`] にして返す（[`exit_report_for_caller`]）。
///
/// エンジンが無い（旧形式の DB・同じ DB の使用中で起動を止めた）ときは
/// 閉じるものが無いので `None`。
///
/// 2026-10-24 オーナー決定「案 A」: 後始末の本体（エンジンの停止と結果の記録）の**後で**、
/// デスクトップの診断のログを封じる（流しきる → 閉じる。[`diag_log`]）。運用モードへの
/// 切り替え（`switch::hand_off`）もここを通るので、サービスが `logs\` を締める前に外れている。
fn exit_cleanup(app: &tauri::AppHandle, trigger: ExitTrigger) -> Option<ExitCleanupReport> {
    diag_log::run_then_seal(diag_log::global(), diag_log::FLUSH_WAIT, || {
        exit_cleanup_body(app, trigger)
    })
}

/// [`exit_cleanup`] の本体（診断のログを封じる前）。
fn exit_cleanup_body(app: &tauri::AppHandle, trigger: ExitTrigger) -> Option<ExitCleanupReport> {
    // #392 B2-4c: 先にシェルの扉を閉じ（以後の移り変わりと、エンジンを置くことを
    // 断る）、走っている移り変わり（Fallback の「再試行」の Desktop の起動）の終わりを
    // 待つ。待った後にエンジンを探すので、移り変わりの中で置かれたエンジンも
    // 止める。置く前に扉が閉じたエンジンは `launch_desktop` がその場で止める
    // （`lifecycle::Lifecycle::admit`）。待つか・待ちの上限（起点で分ける。PR #608 の
    // 全体監査 F2・F3）は状態機械の表が決める（`lifecycle::Lifecycle::begin_exit`。
    // OS の終了でエンジンが既に置かれていれば待たない）。
    let started = std::time::Instant::now();
    let mut budgets = lifecycle::exit_budgets(trigger);
    if let Some(lifecycle) = shell::lifecycle(app) {
        let plan = lifecycle.begin_exit(trigger);
        budgets = plan.budgets;
        if let Some(wait) = plan.transition_wait {
            if !lifecycle.wait_idle(wait) {
                eprintln!(
                    "banto: シェルの切り替えが {} 秒以内に終わらなかったため、待たずに終了処理へ進みます（{}）",
                    ceil_secs(wait),
                    trigger.label()
                );
            }
        }
    }
    let engine = Arc::clone(&app.try_state::<DesktopEngine>()?.0);
    let once = app.try_state::<ExitOnce>()?;
    Some(run_exit_cleanup(
        &once.0,
        trigger,
        budgets.cleanup_after(started.elapsed()),
        move |deadline| {
            let budget = deadline.saturating_duration_since(std::time::Instant::now());
            tauri::async_runtime::block_on(shutdown_app_state(&engine, budget))
        },
        log_sink(),
    ))
}

/// [`exit_cleanup`] が記録する 1 行（重さつき）。
#[derive(Debug, PartialEq, Eq)]
enum ExitLogLine {
    Info(String),
    Error(String),
}

/// 記録先。本番は標準エラー出力（[`log_sink`]）、テストは差し替えて数える。
type ExitSink = Arc<dyn Fn(ExitLogLine) + Send + Sync>;

fn log_sink() -> ExitSink {
    Arc::new(|line| match line {
        ExitLogLine::Info(line) | ExitLogLine::Error(line) => eprintln!("{line}"),
    })
}

/// 終了の後始末を 1 回に限って走らせ、記録する（[`exit_cleanup`] の本体。
/// banto-hub の `run_exit_cleanup` と同じ形、#586 のオーナーレビュー P2）。
///
/// 記録は 2 か所に分かれる:
///
/// - **後始末の本体の結果**は、本体を走らせた側の**ワーカーの中で、結果を
///   公開する前に** 1 回だけ記録する（[`body_log_line`]）。公開してから
///   呼び出し元が記録する作りだと、先行より先に結果を受け取った後続
///   （OS の終了）が即座に戻り、`RunEvent::Exit` から戻った直後にプロセスが
///   終わって、先行の診断が 1 行も残らないことがある。後続が受け取っただけの
///   ときは出さない（二重にならない）。
/// - **呼び出し元の待ちの打ち切り**（自分の予算・先行の期限切れ）は、各呼び出しが
///   自分で記録する（[`wait_log_line`]）。
///
/// 戻り値はトレイが利用者に知らせるための [`ExitCleanupReport`]
/// （[`exit_report_for_caller`]）。
fn run_exit_cleanup(
    once: &ExitCleanupOnce<ExitCleanupReport, ExitTrigger>,
    trigger: ExitTrigger,
    budget: Duration,
    work: impl FnOnce(std::time::Instant) -> ExitCleanupReport + Send + 'static,
    sink: ExitSink,
) -> ExitCleanupReport {
    let body_sink = Arc::clone(&sink);
    let waited = once.run_or_wait(trigger, budget, move |deadline| {
        let result = work(deadline);
        // 結果を公開する前に記録する（この関数の doc）。
        body_sink(body_log_line(trigger, &result));
        result
    });
    if let Some(line) = wait_log_line(trigger, budget, &waited) {
        sink(line);
    }
    exit_report_for_caller(&waited, budget)
}

/// 後始末の本体の結果の記録（本体を走らせた経路 `origin` の名で、1 回だけ）。
/// 失敗の中身（最終 flush の失敗・予算切れ）は、エンジンがその場で標準エラー
/// 出力に出している（`RunningEngine::shutdown`）。
fn body_log_line(origin: ExitTrigger, result: &ExitCleanupReport) -> ExitLogLine {
    if result.timed_out || result.collect_stop_error.is_some() {
        ExitLogLine::Error(format!(
            "banto: 終了の後始末を終えましたが、完全には済みませんでした（{}）",
            origin.label()
        ))
    } else {
        ExitLogLine::Info(format!(
            "banto: 終了の後始末が完了しました（{}）",
            origin.label()
        ))
    }
}

/// 呼び出し元の**待ち**の結果から、その呼び出しが記録する文言を決める純関数
/// （banto-hub の `wait_log_line` と同じ区別）:
///
/// - 本体の完了を受け取った（`RanWork(Finished)`・`ReceivedPrior`）: 何も出さない
///   （本体の結果は [`body_log_line`] がワーカーで記録済み）。
/// - 自分が本体を走らせて自分の予算で切った（`RanWork(TimedOut)`）: 自分の上限を出す。
/// - 後から来て待てなかったときは、**どちらの上限で**やめたかを区別する。
fn wait_log_line(
    trigger: ExitTrigger,
    budget: Duration,
    waited: &banto_desktop_tray::ExitCleanupReport<ExitCleanupReport, ExitTrigger>,
) -> Option<ExitLogLine> {
    use banto_desktop_tray::ExitCleanupReport as Waited;
    match waited {
        Waited::RanWork(ExitCleanupOutcome::Finished(_)) | Waited::ReceivedPrior { .. } => None,
        Waited::RanWork(ExitCleanupOutcome::TimedOut) => Some(ExitLogLine::Error(format!(
            "banto: 終了の後始末が期限までに終わらなかったため、待たずに終了します（この経路の上限{}秒、{}）",
            budget.as_secs(),
            trigger.label()
        ))),
        Waited::PriorExpired { origin } => Some(ExitLogLine::Error(format!(
            "banto: 先行の終了の後始末（{}）が期限までに終わっていなかったため、待たずに終了します（{}）",
            origin.label(),
            trigger.label()
        ))),
        Waited::OwnBudgetExpired { origin } => Some(ExitLogLine::Error(format!(
            "banto: 先行の終了の後始末（{}）がまだ終わっていませんが、この経路の上限{}秒で待つのをやめ、待たずに終了します（{}）",
            origin.label(),
            budget.as_secs(),
            trigger.label()
        ))),
    }
}

/// 呼び出し元に返す [`ExitCleanupReport`]。本体の結果を受け取れたらそれ
/// （先行の結果でも、最終 flush の失敗はそのまま伝わる）、待ちが期限で切れたら
/// `timed_out`（トレイが「途中で切り上げました」を知らせる。#585 の情報を
/// 落とさない）。
fn exit_report_for_caller(
    waited: &banto_desktop_tray::ExitCleanupReport<ExitCleanupReport, ExitTrigger>,
    budget: Duration,
) -> ExitCleanupReport {
    match waited.outcome() {
        ExitCleanupOutcome::Finished(report) => report,
        ExitCleanupOutcome::TimedOut => ExitCleanupReport {
            collect_stop_error: None,
            timed_out: true,
            budget_secs: ceil_secs(budget),
        },
    }
}

/// メインの窓の label（tauri.conf.json・capabilities と一致させる）。
const MAIN_WINDOW_LABEL: &str = "main";

/// tauri.conf.json の `app.windows` のうち label が `main` の窓を、その設定の
/// まま作る。設定側は `create: false`（Tauri が setup の前に自動で作らない）。
fn create_main_window(app: &tauri::AppHandle) -> tauri::Result<()> {
    // tauri.conf.json で定義済みなので見つからないことは無いはずだが、無くても
    // panic せず起動の失敗としてエラーの窓に出す（#392）。
    let config = app
        .config()
        .app
        .windows
        .iter()
        .find(|window| window.label == MAIN_WINDOW_LABEL)
        .cloned()
        .ok_or_else(|| tauri::Error::WindowNotFound)?;
    tauri::WebviewWindowBuilder::from_config(app, &config)?.build()?;
    Ok(())
}

/// 旧形式の DB を拒否したときの窓の label。capabilities（`main` だけ）の
/// 対象外なので、この窓からはコマンドを呼べない。
const LEGACY_DB_WINDOW_LABEL: &str = "legacy-db";

/// 起動を止めるときに出す文（`static/legacy-db.html` が表示する）。旧形式の
/// DB の拒否（[`StartupErrorNotice::new`]）と、同じ DB を別のプロセスが使用中
/// （[`StartupErrorNotice::already_running`]、#392 A1）の 2 通りで使う。窓の
/// label・ページ名・JS のグローバル名は旧形式の DB 用に付けたまま共用している。
#[derive(Debug, Serialize, PartialEq, Eq)]
struct StartupErrorNotice {
    title: String,
    message: String,
    path: String,
    steps: String,
    closing: String,
}

/// A1 の診断ファイルの host の種別が `chronogazer-server`（コンソール・サービス）か
/// （#392 B2-4b。「既に起動しています」の窓で名指しするため）。
fn is_server_host_kind(host_kind: &str) -> bool {
    host_kind == ChronoGazerHost::Server.as_str() || host_kind == ChronoGazerHost::Service.as_str()
}

impl StartupErrorNotice {
    fn new(legacy: &chronogazer_core::db::LegacyDatabase) -> Self {
        Self {
            title: "ChronoGazer を起動できません".to_string(),
            message: legacy.to_string(),
            path: legacy.path.display().to_string(),
            steps: concat!(
                "ChronoGazer を終了してから、上のファイルを（同じ場所に「-wal」「-shm」が",
                "付いたファイルがあれば一緒に）削除するか別の名前へ退避し、起動し直して",
                "ください。新しい DB はログインなし（組み込みの admin）で始まり、",
                "アカウントも接続・タグも空です。"
            )
            .to_string(),
            closing: "このウィンドウを閉じると ChronoGazer は終了します。".to_string(),
        }
    }

    /// #392 A1: 同じ DB を別のプロセスが使用中のとき。DB には触れずに出す。
    fn already_running(failure: &chronogazer_core::instance_lock::InstanceLockFailure) -> Self {
        use chronogazer_core::instance_lock::InstanceLockFailure;
        let (title, message, path, steps) = match failure {
            // #392 B2-4b: デスクトップも `chronogazer-server` と同じデータのルートを使う
            // ので、同じ PC のサービス・コンソール版が使っていれば止まる。診断ファイルの
            // host の種別からそれと分かるときは名指しする。
            InstanceLockFailure::AlreadyRunning { db, owner }
                if owner
                    .as_ref()
                    .is_some_and(|owner| is_server_host_kind(&owner.host_kind)) =>
            {
                (
                    "この PC で ChronoGazer のサービス（またはコンソール版）が同じデータを使っています",
                    concat!(
                        "このデータは、この PC で動いている ChronoGazer のサービス",
                        "（ChronoGazer 記録エンジン）またはコンソール版（chronogazer-server）が使用中です。",
                        "同じデータを 2 つのプロセスで開くと時系列データが二重に書き込まれて",
                        "壊れるため、デスクトップ版の起動を中止しました。"
                    )
                    .to_string(),
                    chronogazer_core::instance_lock::display_path(db),
                    concat!(
                        "コンソール版を動かしているときは、そのウィンドウで Ctrl-C を押して止めてから、",
                        "サービスとして動かしているときはサービスを止めてから、もう一度起動してください。"
                    ),
                )
            }
            InstanceLockFailure::AlreadyRunning { db, .. } => (
                "ChronoGazer は既に起動しています",
                concat!(
                    "このデータベースは既に別の ChronoGazer（デスクトップ版・サービス・コンソール版）",
                    "または banto-serve が使用中です。",
                    "同じデータベースを 2 つのプロセスで開くと時系列データが二重に書き込まれて",
                    "壊れるため、起動を中止しました。"
                )
                .to_string(),
                chronogazer_core::instance_lock::display_path(db),
                concat!(
                    "先に起動している ChronoGazer（タスクトレイ・タスクバーを確認してください。",
                    "サービス・コンソール版のこともあります）",
                    "または banto-serve を終了してから、もう一度起動してください。"
                ),
            ),
            InstanceLockFailure::SymlinkDbPath { db } => (
                "ChronoGazer を起動できません",
                "DB ファイルのパスにシンボリックリンクは使えません。実体のパスを指定してください。"
                    .to_string(),
                chronogazer_core::instance_lock::display_path(db),
                "リンクではなく実体のファイルのパスを指定して、起動し直してください。",
            ),
            InstanceLockFailure::Io { db, source } => (
                "ChronoGazer を起動できません",
                format!("起動の排他を取得できませんでした: {source}"),
                chronogazer_core::instance_lock::display_path(db),
                "ディレクトリの権限や空き容量を確認して、起動し直してください。",
            ),
        };
        Self {
            title: title.to_string(),
            message,
            path,
            steps: steps.to_string(),
            closing: "このウィンドウを閉じると、この起動は終了します。".to_string(),
        }
    }

    /// ページを読む前に走らせる JS（`window.__CHRONOGAZER_LEGACY_DB__` に入れる）。
    /// JSON はそのまま JS の式として有効で、ページ側は `textContent` で入れる
    /// ので、パスにどんな文字が入っても HTML として解釈されない。
    fn initialization_script(&self) -> String {
        let json = serde_json::to_string(self).expect("StartupErrorNotice serializes");
        format!("window.__CHRONOGAZER_LEGACY_DB__ = {json};")
    }
}

/// [`open_startup_error_window`] を開き、開けなければ終了する（#392 A1・旧形式の
/// DB。[`startup::show_failure`] から）。
fn show_startup_notice(app: &tauri::AppHandle, notice: &StartupErrorNotice) {
    if let Err(err) = open_startup_error_window(app, notice) {
        eprintln!("banto: エラー表示の窓を開けませんでした: {err}");
        std::process::exit(1);
    }
}

/// 起動を止めたことを、メインの窓の代わりに小さな窓で見せる。
fn open_startup_error_window(
    app: &tauri::AppHandle,
    notice: &StartupErrorNotice,
) -> tauri::Result<()> {
    tauri::WebviewWindowBuilder::new(
        app,
        LEGACY_DB_WINDOW_LABEL,
        tauri::WebviewUrl::App("legacy-db.html".into()),
    )
    .title(notice.title.clone())
    .inner_size(620.0, 360.0)
    .resizable(true)
    .center()
    .initialization_script(notice.initialization_script())
    .build()?;
    Ok(())
}

/// M11 bootstrap (`setup()`): the webview's starting session, in priority
/// order -
///   1. auth-disabled mode ("ログイン不要モード") - a synthetic identity, no
///      login screen at all.
///   2. desktop autologin - verify a keyring-stored credential against
///      `users`, same as a normal login.
///   3. neither - the ordinary login screen (`None`).
///
/// Split out of `setup()` in #392 B1-2 (unchanged otherwise): it takes the
/// engine's service handles, because the engine now builds them.
async fn initial_desktop_session(
    services: &EngineServices,
    auth_config: &AuthSettings,
) -> Option<DesktopSession> {
    let audit = &services.audit;
    if auth_config.disabled {
        // The ONE definition of the synthetic identity and its `login` entry,
        // shared with `auth_config_apply_body` / `logout_body` (banto v2.0.0
        // 移行): `local_identity` / `record_local_login`.
        let local_identity = local_identity(auth_config.disabled_role);
        record_local_login(audit, services.builtin_admin_id, &local_identity).await;
        return Some(DesktopSession::AuthDisabledLocal(local_identity));
    }
    if services.joiner.is_some() || !auth_config.autologin_enabled {
        return None;
    }
    let username = auth_config.autologin_username.as_ref()?;
    let password = match keyring_store::get_password(username) {
        Ok(password) => password,
        Err(err) => {
            // Keyring entry missing / backend unavailable - safe degrade to
            // the login screen (spec M11).
            eprintln!("banto: 自動ログインの資格情報の取得に失敗しました: {err}");
            return None;
        }
    };
    match services.users.verify(username, &password).await {
        Ok(Some(identity)) => {
            audit
                .record(AuditEntry {
                    actor_username: Some(desktop_audit_username(&identity)),
                    actor_id: desktop_audit_actor_id(&identity, services.builtin_admin_id),
                    actor_uid: identity.account_uid.as_deref(),
                    actor_role: Some(identity.role.as_str()),
                    actor_kind: Some(desktop_audit_actor_kind(&identity)),
                    action: "login",
                    resource: "auth",
                    entity_id: None,
                    detail: Some(serde_json::json!({ "via": "autologin" })),
                    origin: "tauri",
                    result: "ok",
                })
                .await;
            Some(DesktopSession::Account(identity))
        }
        Ok(None) => {
            // Credentials no longer valid (e.g. the password was changed
            // since autologin was set up) - spec M11: do NOT auto-disable the
            // setting, just fall through to the login screen.
            eprintln!(
                "banto: 自動ログインの資格情報が無効です（パスワード変更等）。ログイン画面を表示します。"
            );
            record_autologin_failed(audit, username).await;
            None
        }
        Err(err) => {
            eprintln!("banto: 自動ログインの検証に失敗しました: {err}");
            record_autologin_failed(audit, username).await;
            None
        }
    }
}

/// [`initial_desktop_session`]'s `login_failed` entry for the autologin.
async fn record_autologin_failed(audit: &AuditLogService, username: &str) {
    audit
        .record(AuditEntry {
            actor_username: Some(username),
            actor_id: None,
            actor_uid: None,
            actor_role: None,
            actor_kind: None,
            action: "login_failed",
            resource: "auth",
            entity_id: None,
            detail: Some(serde_json::json!({ "via": "autologin" })),
            origin: "tauri",
            result: "failed",
        })
        .await;
}

/// デスクトップのエンジンの設定（#392 B1-2）。
fn desktop_engine_config_for(paths: &startup::LaunchPaths) -> EngineConfig {
    EngineConfig {
        drivers: EngineConfig::builtin_drivers(),
        db_path: paths.db_path.clone(),
        // `data.dir` の相対パスは**データのルート基準**（#392 B2-4b。既定 `"./data"` を
        // プロセスの作業ディレクトリに作らない。`chronogazer-server` と同じ）。
        data_base: paths.data_dir.clone(),
        service_data_root: None,
        db_pin: chronogazer_core::engine::DbPin::Off,
        host: ChronoGazerHost::Desktop,
        // LAN の自動起動は DB を開けた後に設定から決める（[`launch_desktop`]）。
        listen: EngineListen::Disabled,
        seed_viewer_public: false,
        log_label: "banto",
        audit_origin: "tauri",
        // 保存設定（`data.dir`）を読めなければ起動を止める（B1-1 より
        // 前からのデスクトップの扱い。既定値で続けると、別の場所を設定
        // していた利用者の時系列データを違う場所へ書き始める）。止めた後は
        // 対処の窓で保存先を選び直せる（#392、[`startup`]）。
        store_config_required: true,
        // 起動時に保存先へ書き込めるかを確かめ、書けなければ対処の窓（#392、
        // 2026-10-12 オーナー決定）。
        store_dir_check_required: true,
    }
}

/// デスクトップの起動の本体（`setup()` の最初の起動と、対処の窓で対処を選んだ後の
/// やり直しの両方が呼ぶ。#392、2026-10-12）。
///
/// # 順序
///
/// 1. `EngineRuntime::open`（A1 の排他 → リストア予約の適用 → `init_db`）。
/// 2. `prelude`（対処の窓で選ばれたもの）: 保存先の書き換え（DB を開けた後・
///    `start` の前）か、済んだ対処の監査の記録の予約。
/// 3. webview へのイベントの転送（`start` より前に購読して取りこぼさない）。
/// 4. LAN の自動起動の判定（[`lan_autostart_allowed`]）→ `with_listen`。
/// 5. `OpenedEngine::start`（サービス → 収集 → LAN → 監査の流し込み）。
/// 6. 自動ログイン（[`initial_desktop_session`]）→ `AppState`・エンジンを manage。
/// 7. **メインの窓**（× で隠す）→ Acrylic → トレイ。
///
/// メインの窓は B1-2 では `open` と `start` の間に作っていたが、**エンジンが
/// 動き `AppState` を manage した後**に移した（#392）: `start` の失敗（保存設定の
/// 読み取り）でメインの画面を出してから対処の窓に切り替える
/// ことがないように。旧形式の DB で空の画面を先に出さない、という B1-2 の
/// 理由もそのまま満たす（画面のコマンドが `AppState` より先に呼ばれることも
/// 無くなる）。
///
/// 失敗はすべて `Err`（panic しない）。`open` の後の失敗は pool と A1 の排他を
/// 返してから戻る（`start` の失敗はエンジンが、それより前は
/// `OpenedEngine::close` が返す）ので、同じプロセスでやり直せる。
/// [`startup::LaunchError::Window`]（エンジンが動いた後に画面を作れない）は、作りかけの
/// メインの窓を破棄しエンジンを終了処理で止めてから戻る（[`abandon_after_window_failure`]、
/// #594 のレビュー P2）。呼び出し側は「終了」だけの窓を出す。
async fn launch_desktop(
    app: &tauri::AppHandle,
    paths: &startup::LaunchPaths,
    prelude: startup::Prelude,
) -> Result<(), startup::LaunchError> {
    let result = launch_desktop_inner(app, paths, prelude).await;
    if let Err(err) = &result {
        if stops_diag_log_on_launch_error(err) {
            // 2026-10-24 オーナー決定「案 A」: 起動に失敗したら診断のログの向け直しを外す
            // （[`diag_log`]。同じプロセスのやり直しでまた始める）。
            diag_log::global().stop(diag_log::FLUSH_WAIT);
        }
    }
    result
}

/// 起動の失敗で診断のログの向け直しを外すか。`Exiting` は外さない（#825 のレビュー P2）:
/// 終了の後始末がもう始まっていて、エンジンを登録した後でもこれが返る（登録後の初期化を
/// 待つ間にトレイの「終了」）。ここで外すと、その後に後始末が止めるエンジンの停止・最終の
/// 書き出しの失敗・後始末の結果の行がログに残らない。封じるのは後始末（[`exit_cleanup`] の
/// `diag_log::run_then_seal`）に任せる。
fn stops_diag_log_on_launch_error(err: &startup::LaunchError) -> bool {
    !matches!(err, startup::LaunchError::Exiting)
}

/// [`launch_desktop`] の本体（失敗したときの診断のログの片付けは呼び出し側）。
async fn launch_desktop_inner(
    app: &tauri::AppHandle,
    paths: &startup::LaunchPaths,
    prelude: startup::Prelude,
) -> Result<(), startup::LaunchError> {
    use startup::{LaunchError, Prelude};

    // #392 B2-4c: 終了に入っていたら起動しない（Fallback の「再試行」・対処の窓の
    // やり直しが終了と重なったとき。`lifecycle` の表の「起動を続けてよいか」の行）。
    if !shell::launch_may_proceed(app) {
        return Err(LaunchError::Exiting);
    }

    // 対処の後なら、対処の**前に**取った A1 の排他をそのまま引き継ぐ（取り直さない。
    // #594 のオーナーレビュー P1）。
    let cfg = desktop_engine_config_for(paths);
    let mut store_dir = None;
    let mut recovery_note = None;
    let opened = match prelude {
        Prelude::None => EngineRuntime::open(cfg).await,
        Prelude::Noted(note) => {
            recovery_note = Some(note);
            EngineRuntime::open(cfg).await
        }
        Prelude::StoreDir(choice) => {
            store_dir = Some(choice);
            EngineRuntime::open(cfg).await
        }
        Prelude::Recovered { lock, note } => {
            recovery_note = Some(note);
            EngineRuntime::open_with_recovery_lock(cfg, lock).await
        }
    }
    .map_err(LaunchError::Engine)?;
    // 2026-10-24 オーナー決定「案 A」: A1 の排他を取った後（= サービスが `logs\` を締め
    // られない間）に、標準出力・標準エラー出力を診断のログへ向け直す（[`diag_log`]。失敗しても
    // 起動は続ける）。
    diag_log::global().start(&paths.layout.logs_dir());
    let mut opened = match recovery_note {
        Some(note) => opened.with_recovery_note(note),
        None => opened,
    };
    if let Some(choice) = store_dir {
        match chronogazer_core::startup_recovery::apply_store_dir(
            &opened.settings(),
            &paths.data_dir,
            &choice,
        )
        .await
        {
            Ok(note) => opened = opened.with_recovery_note(note),
            Err(err) => {
                opened.close().await;
                return Err(LaunchError::Recovery(err));
            }
        }
    }

    // Forward every resource-change/notice event onto the webview
    // (spec §3.5's TauriEventProvider side: the webview has no
    // network, so it cannot use the SSE endpoint a LAN browser
    // client uses - `banto://event` is the in-process equivalent,
    // fed by the SAME broadcast channel the REST server's SSE route
    // fans out to browsers while running). Subscribed BEFORE
    // `start()` so nothing the engine broadcasts while starting is
    // missed. 渡し始めるのは `AppState` を置いた後（[`forward_events`] がセッションを見る）。
    let events_rx = opened.events().subscribe();

    // If LAN access was left enabled on a previous run, start the
    // server immediately (spec §11.4) - from here on, the settings
    // screen only needs to *change* state via `server_apply`.
    //
    // Spec M11 exclusivity is enforced at write-time
    // (`SettingsService::set_server_config`/`set_auth_config`), but a
    // hand-edited settings DB could still leave both
    // `auth.disabled` and `server.enabled` set to `true` at once
    // without `server.viewer_public` (the one combination the guards
    // refuse, `auth_server_combination_allowed`, banto #288) - if so,
    // refuse to auto-start the (would-be unauthenticated) LAN server
    // rather than trust a state the app itself would never have
    // written, and leave the inconsistency for the user to resolve
    // from the settings screen (this does NOT rewrite either
    // setting). I2b: the decision is [`lan_autostart_allowed`].
    //
    // The bind is best-effort (`EngineListen::BestEffort`): the desktop
    // app itself works fine with no LAN access, so a failure (e.g. the
    // persisted port now being in use) only goes to the log; the
    // settings screen's `server_status` reports `running: false` and
    // the user can pick a different port via `server_apply`.
    //
    // #392: reading these settings can fail (the settings DB is
    // unreadable) - that is a startup failure shown in the recovery
    // window, not a panic. The pool is closed first.
    let settings = opened.settings();
    let configs = match settings.auth_config().await {
        Ok(auth_config) => match settings.server_config().await {
            Ok(server_config) => Ok((auth_config, server_config)),
            Err(err) => Err(err),
        },
        Err(err) => Err(err),
    };
    let (auth_config, server_config) = match configs {
        Ok(configs) => configs,
        Err(err) => {
            opened.close().await;
            return Err(LaunchError::Settings(err));
        }
    };
    // 参加中は保存済みの設定も検査する。平文のログインを LAN に出さない（D8）。
    let unsafe_bind = opened.is_joiner()
        && !server_config
            .bind
            .parse::<std::net::IpAddr>()
            .is_ok_and(|addr| addr.is_loopback());
    let autostart = !unsafe_bind && lan_autostart_allowed(&auth_config, &server_config);
    if server_config.enabled && unsafe_bind {
        eprintln!("banto: 共通認証を使用中は、この PC からだけ接続できるアドレスで起動してください。LAN サーバーの自動起動を停止しました。");
    } else if server_config.enabled && !autostart {
        eprintln!(
            "banto: 認証無効モードとLANアクセスが閲覧公開なしで同時に有効な不整合な設定を検出したため、LANサーバーの自動起動をスキップしました。設定画面でどちらかを無効にするか、閲覧公開を有効にしてください。"
        );
    }
    let opened = opened.with_listen(if autostart {
        EngineListen::BestEffort(ServerConfig {
            bind: server_config.bind.clone(),
            port: server_config.port,
        })
    } else {
        EngineListen::Disabled
    });
    // #392 B2-4c: 収集・LAN を始める前に、もう一度終了を確かめる（窓を狭める。最後の
    // 確かめは下の `admit`）。
    if !shell::launch_may_proceed(app) {
        opened.close().await;
        return Err(LaunchError::Exiting);
    }

    // 後半（`OpenedEngine::start`）: サービス・監査の保留の流し込み・
    // 監査ログの剪定 → 収集 → LAN の bind → 収集の自動開始・
    // 保持期間の掃除（どれも spawn して投げっぱなし。失敗しても起動は
    // 止めず、理由は状態に残る）→ LAN の serve → 監査の保留の定期の
    // 流し込み。順序の理由は `chronogazer_core::engine` のモジュール doc。
    // 保存設定の読み取りの失敗は `Err`（エンジンが pool を閉じてから返す）。
    // #392 B2-4c（PR #608 の全体監査 F2）: `start()` の直後にエンジンを置く（扉と同じ
    // ロックの中、[`start_and_register`]）。`start()` は収集の自動開始を起こすので、
    // ここから先で終了が始まっても後始末がエンジンを見つけて止められる。扉が既に閉じて
    // いれば置かずにその場で止める。
    let lifecycle = shell::lifecycle(app);
    let engine = start_and_register(opened, lifecycle.as_deref(), |engine| {
        app.manage(DesktopEngine(engine));
    })
    .await?;
    let services = engine.services().clone();
    // 診断のログの保持日数（`chronogazer-server` と同じ設定。読めなければ消さない）。
    match services
        .settings
        .get(chronogazer_core::server_host::LOG_RETENTION_KEY)
        .await
    {
        Ok(raw) => diag_log::global().set_retention(
            chronogazer_core::server_host::parse_log_retention(raw.as_deref()),
        ),
        Err(err) => {
            eprintln!("banto: ログの保持日数を読めなかったため、古い診断のログを消しません: {err}")
        }
    }

    // M11 bootstrap: decide the webview's starting session (see
    // [`initial_desktop_session`]). #392 B1-2: this now runs after the
    // engine has started (collection autostart). It is
    // spawned and never awaited, and `AppState` (so every Tauri
    // command) does not exist until below, so nothing observable
    // changes.
    let initial_auth = initial_desktop_session(&services, &auth_config).await;

    app.manage(AppState {
        auth: Mutex::new(AuthSlot::new(initial_auth)),
        join_probe: services
            .joiner
            .as_ref()
            .map(|role| role.admin_login_probe(vec![], "tauri")),
        auth_io: AuthIo::production(&services.users, &services.settings),
        auth_config_lock: AsyncMutex::new(()),
        server: Arc::clone(engine.server_slot()),
        services: services.clone(),
    });
    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app_handle.state::<AppState>();
        forward_events(&state, events_rx, |event| {
            let _ = app_handle.emit("banto://event", event);
        })
        .await;
    });
    // 終了が始まっていたら画面を作らない（エンジンは置いてあるので、後始末が止める）。
    if !shell::launch_may_proceed(app) {
        return Err(LaunchError::Exiting);
    }

    // メインの窓は tauri.conf.json で `create: false` にしてあり、エンジンが
    // 動いた後にだけここで作る（上の doc「順序」）。設定は tauri.conf.json の
    // 定義をそのまま使う。
    if let Err(err) = create_main_window(app) {
        return Err(abandon_after_window_failure(app, err).await);
    }
    // #392 A2: × は終了ではなく隠す（収集は続く）。初回だけ通知する。
    if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        banto_desktop_tray::hide_to_tray_on_close(&window, tray::TRAY_HINT);
    }

    // M12: re-apply the persisted vibrancy (Windows Acrylic) choice
    // on launch. Best-effort by design - a failure (old Windows 10
    // build, missing window) must never block startup, so it is
    // logged and otherwise ignored; the settings screen's
    // `vibrancy_status`/`vibrancy_apply` remain the way to
    // observe/repair the state.
    #[cfg(target_os = "windows")]
    {
        let vibrancy_enabled = services
            .settings
            .get(KEY_DESKTOP_VIBRANCY)
            .await
            .unwrap_or_else(|err| {
                eprintln!("banto: vibrancy設定の読み取りに失敗しました: {err}");
                None
            })
            .map(|value| value == "true")
            .unwrap_or(false);
        if vibrancy_enabled {
            match app.get_webview_window(MAIN_WINDOW_LABEL) {
                Some(window) => {
                    if let Err(err) = set_window_vibrancy(&window, true) {
                        eprintln!(
                            "banto: 起動時のウィンドウAcrylic効果の適用に失敗しました: {err}"
                        );
                    }
                }
                None => eprintln!(
                    "banto: メインウィンドウが見つからないため、起動時のAcrylic効果の適用をスキップしました"
                ),
            }
        }
    }

    // #392 A2: トレイ（収集の状態・開く・終了）。`AppState` を manage
    // した後に作る（状態の表示と「終了」が `AppState` を読むため）。
    if let Err(err) = install_tray(app) {
        return Err(abandon_after_window_failure(app, err).await);
    }

    // #392 B2-4b（決定 3・O10）: 旧データ（`%APPDATA%\dev.tyaro.chronogazer`）が
    // 残っていれば、利用者ごとに 1 回だけ案内する（起動に成功した後だけ。読まない・
    // 移さない・消さない）。
    legacy_notice::show_once(app, &paths.layout);

    Ok(())
}

/// エンジンを始め、その直後に終了の扉と同じロックの中で置く（`install`。本番は
/// `DesktopEngine` の manage。PR #608 の全体監査 F2）。終了の後始末
/// （[`exit_cleanup`]）がエンジンを止める。プロセスの終わりまで drop されない（A1 の
/// 排他もそこまで持つ）。扉が既に閉じていたら置かずに、ここで止めて
/// `Err(Exiting)`（後始末はもう始まっていて、このエンジンを見ない。banto-hub の
/// `discard_started_hub` と同じ考え）。`gate` が無い（テスト）ならそのまま置く。
/// 扉の確認と置くことは状態機械の表の「エンジンを置く」の行（`lifecycle::Lifecycle::admit`）。
async fn start_and_register(
    opened: chronogazer_core::engine::OpenedEngine,
    gate: Option<&lifecycle::Lifecycle>,
    install: impl FnOnce(Arc<RunningEngine>),
) -> Result<Arc<RunningEngine>, startup::LaunchError> {
    let engine = Arc::new(opened.start().await.map_err(startup::LaunchError::Engine)?);
    let to_install = Arc::clone(&engine);
    let admitted = match gate {
        Some(gate) => gate.admit(|| install(to_install)),
        None => {
            install(to_install);
            true
        }
    };
    if !admitted {
        eprintln!("banto: 終了処理中のため、起動し終えた記録エンジンを使わずに停止します");
        let report = shutdown_app_state(&engine, EXIT_CLEANUP_BUDGET).await;
        if report != ExitCleanupReport::default() {
            eprintln!("banto: 起動し終えた記録エンジンの停止: {report:?}");
        }
        return Err(startup::LaunchError::Exiting);
    }
    Ok(engine)
}

/// トレイを作る。デバッグビルドだけ、環境変数 `CHRONOGAZER_TEST_FAIL_TRAY` で失敗を
/// 注入できる（#594 のレビュー P2 の実機確認用。リリースビルドには入らない）。
fn install_tray(app: &tauri::AppHandle) -> tauri::Result<()> {
    #[cfg(debug_assertions)]
    if std::env::var_os("CHRONOGAZER_TEST_FAIL_TRAY").is_some() {
        return Err(tauri::Error::AssetNotFound(
            "試験用に注入したトレイの作成の失敗".to_string(),
        ));
    }
    tray::install(app)
}

/// エンジンが動いた後に画面（メインの窓・トレイ）を作れなかったときの片付け
/// （#594 のレビュー P2）: 作りかけのメインの窓を破棄し、エンジンを終了処理で
/// 止めてから戻る。呼び出し側は「終了」だけの窓を出す - その窓が最後の窓なので、
/// 閉じればプロセスが終わる（メインの窓が残って × で隠れるだけになったり、トレイも
/// 無いまま収集だけが動き続けたりしない）。エンジンの終了は `RunningEngine::shutdown`
/// を直接待つ（`exit_cleanup` は条件変数で待つので非同期の文脈から呼ばない）。後で
/// `RunEvent::Exit` の後始末がもう一度呼ぶが、止めるものが残っていないだけ
/// （`shutdown` は何度呼んでもよい）。
async fn abandon_after_window_failure(
    app: &tauri::AppHandle,
    err: tauri::Error,
) -> startup::LaunchError {
    eprintln!("banto: 画面を作れなかったため、収集を止めて終了の窓を出します: {err}");
    if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        if let Err(destroy_err) = window.destroy() {
            eprintln!("banto: メインの窓を破棄できませんでした: {destroy_err}");
        }
    }
    let engine = app
        .try_state::<DesktopEngine>()
        .map(|engine| Arc::clone(&engine.0));
    if let Some(engine) = engine {
        let report = shutdown_app_state(&engine, EXIT_CLEANUP_BUDGET).await;
        eprintln!("banto: 画面の作成の失敗による収集の停止: {report:?}");
    }
    startup::LaunchError::Window(err)
}

pub fn run() {
    // #623 PR-4: 設定画面の「運用モードへ」から引き継いだ新しいシェルは、前のプロセス（記録
    // エンジンを止めて終わる途中）が終わるのを待ってから始める。single-instance の判定（下の
    // プラグイン）より前に待たないと、前のプロセスへ引数を渡して自分が終わってしまう。
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let handoff = chronogazer_core::mode_switch::parse_handoff(args.iter().map(String::as_str));
        if let Some(pid) = handoff.wait_pid {
            if !chronogazer_core::mode_switch::wait_for_process_exit(
                pid,
                chronogazer_core::mode_switch::HANDOFF_WAIT_LIMIT,
            ) {
                eprintln!(
                    "banto: 前の ChronoGazer（pid {pid}）が {} 秒以内に終わりませんでした。そのまま起動します",
                    chronogazer_core::mode_switch::HANDOFF_WAIT_LIMIT.as_secs()
                );
            }
        }
    }
    let builder = tauri::Builder::default()
        // #392 A2: 2 つ目の起動は既存の窓を前に出し、2 つ目のプロセスは
        // プラグインの setup の中で（下の `setup()`・A1 の排他・DB に触れる前に）
        // 終わる。プラグインは「他のプラグインより先に登録する」決まりなので
        // 最初に置く（banto-hub と同じ）。単位はアプリの identifier で、
        // Windows ではログオンセッションごと（#392 B2-4b からデータのルートは
        // `%ProgramData%\ChronoGazer` で PC に 1 つなので、単位は DB と一致しない）。
        // 別のセッションから同じ DB を開こうとした場合や、`banto-serve`・
        // `chronogazer-server`（コンソール・サービス）が先に使っている場合は、
        // A1 の排他（下）が受け止めてエラーの窓を出す - 2 つ目の起動でそのエラーの
        // 窓が前に出る（`tray::open_main_window`）。
        //
        // #392 B3-4: 2 つ目の起動の引数が `--quit-for-update`（インストーラからの終了の
        // 要求）なら、窓を開かずに確認なしの終了へ（[`tray::request_quit_for_update`]）。
        // `args` は 2 つ目のプロセスの argv（プログラム名を含む）。
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if chronogazer_core::mode_switch::wants_quit_for_update(args.iter().map(String::as_str))
            {
                tray::request_quit_for_update(app);
            } else {
                tray::open_main_window(app);
            }
        }));
    // #392 A2: トレイの「終了」の確認と、× で隠した初回の通知
    // （`banto-desktop-tray` が Rust 側から呼ぶ。JS 側の権限は使わない）。画面の
    // `window.confirm` を差し替えさせないため、dialog は共通の関数で登録する。
    banto_desktop_tray::register_dialog(builder)
        .plugin(tauri_plugin_notification::init())
        // #392 B2-4c の後: シェルのライフサイクルの状態機械（トレイの終了の確認の段階・
        // 移り変わり・復旧・終了の扉。`QuitGate` の代わりもこれ）。`setup()` より前に
        // 置く（起動の判定の前は Starting）。
        .manage(lifecycle::Lifecycle::new())
        .manage(ExitOnce(ExitCleanupOnce::new()))
        // #392: 起動に失敗したときの対処の窓の状態（[`startup`]）。
        .manage(startup::RecoveryGate::default())
        // #392 B3-4: 起動の途中に届いたインストーラからの終了の要求の受け皿（PR #970 の
        // レビュー P2）。`shell::start` が起動の判定を終えた直後に開く
        // （`tray::open_quit_for_update_inbox`）。
        .manage(lifecycle::QuitForUpdateInbox::default())
        .setup(|app| {
            // #392 B3-4: `--quit-for-update` で起動されたのにここへ来た = 終わらせる相手の
            // シェルが居ない（居れば single-instance のプラグインの setup が引数を渡して
            // このプロセスを終えている）。昇格したインストーラから起動されるので、何も
            // 始めずに終わる: ここは A1 の排他・データのルート・DB・窓・トレイのどれにも
            // 触れる前（`shell::start` の前）で、single-instance の判定より後に置ける最初の
            // 場所。`AppHandle::exit` はイベントループを一度回すので、使わずにそのまま終わる
            // （`AppState` は無く、後始末に止めるものも無い）。
            let args: Vec<String> = std::env::args().skip(1).collect();
            if chronogazer_core::mode_switch::wants_quit_for_update(
                args.iter().map(String::as_str),
            ) {
                eprintln!("banto: 終わらせる ChronoGazer が動いていないので、何もせずに終わります（--quit-for-update）");
                std::process::exit(0);
            }
            let handle = app.handle().clone();
            // #392（2026-10-12 オーナー決定）: 起動を止める失敗は panic せず、
            // エラーの窓を出す（[`startup`] のモジュール doc）。データの置き場所を
            // 決められない・作れないときは「終了」だけの窓。
            // #392 B2-4b: データのルート（既定 `%ProgramData%\ChronoGazer`、
            // `CHRONOGAZER_ROOT` で上書き）。使えない・作れないときも「終了」だけの窓。
            // #392 B2-4c: SCM と health を見て、サービスへつなぐ・プロセスの中で
            // 起動する（[`launch_desktop`]、今までの起動）・接続できない状態を見せる、の
            // どれかで始める（[`shell::start`]）。Desktop の起動の失敗は、既に起動中
            // （A1）・旧形式の DB なら今までのエラーの窓、それ以外は対処を選ぶ窓
            // （[`startup::show_failure`]）。どちらの窓もコマンドを呼ばない静的
            // ページで、`AppState` は manage しない - 閉じると最後の窓なので
            // プロセスが終わる（`RunEvent::Exit` の後始末は `try_state` で何もしない）。
            shell::start(&handle);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            ping,
            switch_to_operation_mode,
            auth_status,
            auth_login,
            auth_logout,
            auth_check,
            auth_identity,
            auth_resolve,
            auth_change_password,
            auth_config_get,
            auth_config_apply,
            autologin_enable,
            autologin_disable,
            server_status,
            server_apply,
            settings_get,
            settings_set,
            ui_settings_get,
            ui_settings_set,
            ui_settings_delete,
            vibrancy_apply,
            vibrancy_status,
            users_list,
            users_create,
            users_update,
            users_reset_password,
            users_delete,
            audit_log_list,
            audit_config_get,
            audit_config_apply,
            audit_spool_status,
            backups_create,
            backups_list,
            backups_open_folder,
            backups_stage_restore,
            backups_pending,
            backups_cancel_restore,
            drivers_list,
            plc_connections_list,
            plc_connections_get,
            plc_connections_create,
            plc_connections_update,
            plc_connections_delete,
            collection_groups_list,
            collection_groups_get,
            collection_groups_create,
            collection_groups_update,
            collection_groups_delete,
            tags_list,
            tags_get,
            tags_create,
            tags_update,
            tags_delete,
            display_groups_list,
            display_groups_get,
            display_groups_create,
            display_groups_update,
            display_groups_delete,
            display_groups_reorder,
            free_trends_list,
            free_trends_get,
            free_trends_create,
            free_trends_update,
            free_trends_delete,
            trend_notes_list,
            trend_notes_history,
            trend_notes_create,
            trend_notes_edit,
            trend_notes_void,
            tag_thresholds_list,
            tag_thresholds_get,
            tag_thresholds_update,
            tag_integration_list,
            tag_integration_get,
            tag_integration_update,
            reports_list,
            reports_get,
            reports_create,
            reports_update,
            reports_delete,
            reports_duplicate,
            reports_daily,
            reports_monthly,
            reports_yearly,
            reports_finals_list,
            reports_final_get,
            reports_final_status,
            reports_complete,
            report_day_starts_list,
            report_day_starts_add,
            report_day_starts_update,
            report_day_starts_remove,
            get_alarm_feed,
            set_alarm_feed,
            reports_print_overview,
            reports_print_configure,
            config_exclusions_list,
            collect_status,
            collect_start,
            collect_stop,
            collect_restart,
            collect_values,
            collect_connections,
            collect_timing,
            collect_events_list,
            collect_history,
            collect_state_intervals,
            collect_export,
            save_csv_file,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app_handle, event| {
            // #383 R1-C の前提: アプリの event loop が終わるときに、この
            // プロセスが持っている外向きの資源を明示的に閉じる。エンジン
            // （`DesktopEngine`）は Tauri の managed state なので**プロセス終了で
            // Drop が走らない** - ここを通らない限り、LAN サーバーは graceful shutdown せず、SQLite の
            // `-wal`/`-shm` が残る。収集エンジンを同じプロセスに載せる
            // オーナー決定（2026-09-18、docs/chronogazer/recorder-requirements.md §4）の
            // 下では、**ここが唯一の「止める場所」**になる。
            //
            // Best effort: `try_state` が `None`（`setup()` がエンジンを
            // `app.manage(..)` する前に起動を止めた）なら閉じるものは無い。
            // 全体の上限は [`EXIT_CLEANUP_BUDGET`]。
            //
            // **テストの範囲**（#396 のレビュー C で訂正）:
            //
            // * 後始末の中身は `shutdown_app_state` の単体テスト
            //   （`exit_cleanup_closes_the_pool`、本物のエンジン相手）と
            //   エンジンの終了の順序のテスト（`chronogazer_core::engine`）、
            //   1 回に限る・記録の仕方は `run_exit_cleanup` のテストで押さえてある。
            // * `tauri::RunEvent::Exit` **自体は構築できる**（`#[non_exhaustive]`
            //   が付いているのは enum であって `Exit` variant ではない。
            //   このクレートで `let e = tauri::RunEvent::Exit;` が通ることを
            //   実際に確かめた）。したがってイベントハンドラを切り出して
            //   `Exit` を渡すテストは**書ける**。書いていないのは費用対効果の
            //   判断: 切り出した関数は `AppHandle` を要求し、それを作るには
            //   `tauri::test` のモックランタイム（このクレートでは未有効）で
            //   アプリを組み立てる必要がある一方、確かめられるのは
            //   「`Exit` のときだけ `exit_cleanup` を呼ぶ」という
            //   3 行の分岐だけになる。
            // * 「OS の終了 → Tauri のイベントループ → このコールバック」と
            //   いう**経路全体**は、どのみち通常の unit test では再現できない
            //   （このクレートは CI の Linux コンテナでビルドすらできない）。
            //   そこは実機確認の領域 - relay-wright の W3-B2 と同じ状況。
            //
            // #392 A2 / B1-2: 後始末は [`exit_cleanup`]（共有の
            // `ExitCleanupOnce`）が 1 回に限る。トレイの「終了」は `exit` の前に
            // 後始末を済ませてあるので、ここは済んだ結果を受け取るだけ
            // （記録もしない）。OS のシャットダウン・ログオフでは tao が
            // `WM_ENDSESSION` でここ（`Exit`）を呼んでから `process::exit`
            // するので、窓を隠したまま（トレイ常駐中）でも収集はここで止まる。
            if let tauri::RunEvent::Exit = event {
                exit_cleanup(app_handle, ExitTrigger::RunEventExit);
            }
        });
}

#[cfg(test)]
mod tests {
    /// `tauri-plugin-dialog` を直接登録すると、画面の `window.confirm` が非同期に
    /// 差し替えられ、削除などが確認なしで進む（`banto_desktop_tray::register_dialog` の
    /// モジュールの doc）。
    #[test]
    fn dialog_plugin_is_registered_only_through_register_dialog() {
        let direct = concat!("tauri_plugin_dialog", "::init");
        let shared = concat!("banto_desktop_tray", "::register_dialog(");
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut shared_calls = 0;
        for entry in std::fs::read_dir(&src).unwrap() {
            let path = entry.unwrap().path();
            assert!(!path.is_dir(), "サブディレクトリも調べること: {path:?}");
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(
                !text.contains(direct),
                "{path:?} が {direct} を直接呼んでいる"
            );
            shared_calls += text.matches(shared).count();
        }
        assert_eq!(shared_calls, 1);
    }

    async fn auth_config_apply_body(
        state: &AppState,
        disabled: bool,
        disabled_role: &str,
    ) -> Result<AuthSettings, BantoError> {
        save_auth_config(state, disabled, disabled_role, None, None).await
    }

    use super::*;
    use banto_server::AuthState;

    /// #825 のレビュー P2: 終了が始まった（`Exiting`）起動の失敗では診断のログを外さず、
    /// 後始末の封じに任せる。それ以外の起動の失敗では外す（同じプロセスのやり直しのため）。
    #[test]
    fn a_launch_cut_short_by_exit_leaves_the_diag_log_to_exit_cleanup() {
        assert!(!stops_diag_log_on_launch_error(
            &startup::LaunchError::Exiting
        ));
        assert!(stops_diag_log_on_launch_error(
            &startup::LaunchError::Settings(BantoError::Unauthorized)
        ));
    }
    use chronogazer_core::backup::BackupService;
    use chronogazer_core::collect::CollectorService;
    use chronogazer_core::db::Db;
    use chronogazer_core::events::event_channel;
    use chronogazer_core::{CollectionGroupService, PlcConnectionService, TagService};

    /// DB スキーマの整理（2026-10-02）: 旧形式の DB を拒否したときの窓に出す
    /// 文は、DB のパスと対処（削除または退避して起動し直す）を含み、ページへ
    /// 渡す JS は `window.__CHRONOGAZER_LEGACY_DB__ = <JSON>;` の形で、パスに
    /// 引用符や `</script>` が入っても JSON として読み戻せる。
    #[test]
    fn legacy_db_notice_carries_the_path_and_what_to_do() {
        let legacy = chronogazer_core::db::LegacyDatabase {
            path: std::path::PathBuf::from(r#"C:\Users\a "b"\</script>\chronogazer.sqlite3"#),
            kind: chronogazer_core::db::LegacyKind::BeforeSchemaReset,
        };
        let notice = StartupErrorNotice::new(&legacy);
        assert_eq!(notice.path, legacy.path.display().to_string());
        assert!(notice.message.contains("旧形式"), "{}", notice.message);
        assert!(notice.message.contains(&notice.path), "{}", notice.message);
        assert!(
            notice.message.contains("削除または退避"),
            "{}",
            notice.message
        );
        assert!(notice.steps.contains("起動し直して"), "{}", notice.steps);
        assert!(notice.closing.contains("終了"), "{}", notice.closing);

        let script = notice.initialization_script();
        let json = script
            .strip_prefix("window.__CHRONOGAZER_LEGACY_DB__ = ")
            .and_then(|rest| rest.strip_suffix(';'))
            .expect("script shape");
        let parsed: serde_json::Value = serde_json::from_str(json).expect("valid JSON");
        assert_eq!(parsed["path"], notice.path);
        assert_eq!(parsed["message"], notice.message);
        assert_eq!(parsed["steps"], notice.steps);
    }

    /// #392 A1: 同じ DB を別のプロセスが使用中のときの窓の文は、DB のパスと
    /// 対処（先に起動している側を終了する）を含み、ページへ渡す JS は旧形式の
    /// DB の拒否と同じ形（同じ静的ページで表示する）。
    #[test]
    fn already_running_notice_carries_the_path_and_what_to_do() {
        use chronogazer_core::instance_lock::{acquire_for_db, ChronoGazerHost};
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("chronogazer.sqlite3");
        let _first = acquire_for_db(&db, ChronoGazerHost::Serve).expect("first ok");
        let failure = acquire_for_db(&db, ChronoGazerHost::Desktop)
            .err()
            .expect("second must fail");

        let notice = StartupErrorNotice::already_running(&failure);
        assert!(notice.title.contains("既に起動"), "{}", notice.title);
        assert!(notice.message.contains("使用中"), "{}", notice.message);
        assert!(
            notice.path.contains("chronogazer.sqlite3"),
            "{}",
            notice.path
        );
        assert!(notice.steps.contains("終了"), "{}", notice.steps);
        let script = notice.initialization_script();
        assert!(script.starts_with("window.__CHRONOGAZER_LEGACY_DB__ = "));
        // DB には触れていない（ロックは DB ファイルを作らない）。
        assert!(!db.exists());
        // 診断ファイルが banto-serve を指すときは、サービス向けの文ではない。
        assert!(!notice.title.contains("サービス"), "{}", notice.title);
    }

    /// #392 B2-4b: 同じデータのルートを `chronogazer-server`（コンソール・サービス）が
    /// 使っているときは、それと分かる見出しと止め方を出す。
    #[test]
    fn already_running_notice_names_the_service_or_console_server() {
        use chronogazer_core::instance_lock::{acquire_for_db, ChronoGazerHost};
        for holder in [ChronoGazerHost::Server, ChronoGazerHost::Service] {
            let dir = tempfile::tempdir().unwrap();
            let layout = chronogazer_core::paths::DataLayout::new(dir.path());
            let _first = acquire_for_db(&layout.db_path(), holder).expect("first ok");
            let failure = acquire_for_db(&layout.db_path(), ChronoGazerHost::Desktop)
                .err()
                .expect("second must fail");
            let notice = StartupErrorNotice::already_running(&failure);
            assert_eq!(
                notice.title,
                "この PC で ChronoGazer のサービス（またはコンソール版）が同じデータを使っています",
                "{holder:?}"
            );
            assert!(notice.message.contains("使用中"), "{}", notice.message);
            assert!(
                notice.steps.contains("サービスを止めて"),
                "{}",
                notice.steps
            );
            assert!(notice.steps.contains("Ctrl-C"), "{}", notice.steps);
            assert!(
                notice.path.contains("chronogazer.sqlite3"),
                "{}",
                notice.path
            );
        }
        assert!(is_server_host_kind("server"));
        assert!(is_server_host_kind("service"));
        assert!(!is_server_host_kind("desktop"));
        assert!(!is_server_host_kind("serve"));
        assert!(!is_server_host_kind(""));
    }

    /// #392 B2-4b: デスクトップのエンジンは `chronogazer-server` と同じ配置
    /// （DB はルートの直下、`data.dir` の基準はルート）を使う。
    #[test]
    fn desktop_engine_config_uses_the_data_root_layout() {
        let layout = chronogazer_core::paths::DataLayout::new(r"C:\ProgramData\ChronoGazer");
        let paths = startup::LaunchPaths::from_layout(layout.clone());
        let cfg = desktop_engine_config_for(&paths);
        assert_eq!(cfg.db_path, layout.db_path());
        assert_eq!(cfg.data_base, layout.root());
        assert_eq!(cfg.host, ChronoGazerHost::Desktop);
    }

    /// エラー専用のページは Tauri のコマンドを呼ばない（そのとき `AppState`
    /// は manage されていない）、文は `textContent` で入れる、の 2 点を
    /// ページの中身で固定する。
    #[test]
    fn legacy_db_page_calls_no_commands_and_inserts_text_only() {
        let page = include_str!("../../static/legacy-db.html");
        assert!(page.contains("__CHRONOGAZER_LEGACY_DB__"));
        for forbidden in ["invoke", "__TAURI", "innerHTML"] {
            assert!(!page.contains(forbidden), "page must not use {forbidden}");
        }
    }

    /// メインの窓は tauri.conf.json で自動作成を止め、DB を開けた後に
    /// `create_main_window` で作る（旧形式の DB で空の画面が先に出ないように）。
    #[test]
    fn main_window_is_not_created_by_tauri_before_setup() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).expect("tauri.conf.json");
        let windows = conf["app"]["windows"].as_array().expect("windows");
        let main = windows
            .iter()
            .find(|window| window["label"] == "main")
            .expect("main window");
        assert_eq!(main["create"], false);
        assert_eq!(windows.len(), 1);
    }

    /// #505: 窓（WebView）の CSP は、組み込みサーバーの応答の CSP（banto の
    /// `CONTENT_SECURITY_POLICY`、#500）に Tauri の IPC（`connect-src` の
    /// `ipc: http://ipc.localhost`、`TAURI_IPC_CONNECT_SRC`）を足しただけのものに
    /// する（admin-template の `tauri.conf.json` と同じ形）。ChronoGazer の窓は
    /// Tauri のアセットを表示し、組み込みサーバーの画面へは移らないので、
    /// 組み込みサーバーの応答の CSP は厳格なまま（広げない）。banto が応答の CSP を変えたら、ここが落ちて窓の側を
    /// 揃え忘れないようにする。期待値は banto の `SecurityHeaders` で組み立てる
    /// （banto v5.0.0。文字列の置き換えはしない）。
    #[test]
    fn window_csp_is_the_served_csp_plus_tauri_ipc() -> Result<(), banto_server::InvalidCspSource> {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).expect("tauri.conf.json");
        let window_csp = conf["app"]["security"]["csp"]
            .as_str()
            .expect("app.security.csp is set");

        let expected = banto_server::SecurityHeaders::new()
            .extra_connect_src(banto_server::TAURI_IPC_CONNECT_SRC)?
            .content_security_policy();
        assert_ne!(expected, banto_server::CONTENT_SECURITY_POLICY);
        assert_eq!(window_csp, expected);
        Ok(())
    }
    use std::path::PathBuf;

    impl AppState {
        /// Install `session` as if a session-changing command had written it
        /// (advancing `seq`, banto #260 I-11).
        fn set_session_for_test(&self, session: Option<DesktopSession>) {
            let mut slot = self.auth.lock().expect("auth mutex poisoned");
            slot.session = session;
            slot.seq += 1;
        }
    }

    /// A retry-cleanup temp dir wrapper - see `chronogazer_core`'s
    /// `crate::test_support` module doc (this crate's `AppState` tests hit
    /// the exact same Windows WAL-close-timing leak: measured, one
    /// `cargo test -p chronogazer --lib` run left directories behind, one
    /// per [`app_state_with_tempdir`] call). Plain `tempfile::TempDir`'s
    /// single, non-retrying `remove_dir_all` (which also silently swallows
    /// its error) cannot reliably clean up here. Requires a multi-thread
    /// tokio runtime with >= 2 workers, same reasoning as that module.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir").keep();
            Self(dir)
        }

        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    const TEMP_DIR_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(50);
    const TEMP_DIR_MAX_ATTEMPTS: u32 = 40;

    impl Drop for TempDir {
        fn drop(&mut self) {
            for attempt in 1..=TEMP_DIR_MAX_ATTEMPTS {
                match std::fs::remove_dir_all(&self.0) {
                    Ok(()) => return,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
                    Err(_) if attempt < TEMP_DIR_MAX_ATTEMPTS => {
                        std::thread::sleep(TEMP_DIR_RETRY_DELAY);
                    }
                    Err(err) => {
                        eprintln!(
                            "TempDir: giving up removing {:?} after {attempt} attempts: {err}",
                            self.0
                        );
                    }
                }
            }
        }
    }

    /// A minimal [`AppState`] over an in-memory DB, no running server, and a
    /// dummy REST verifier - just enough state to exercise command bodies
    /// (like [`change_own_password`]) that only touch the service handles.
    async fn app_state() -> AppState {
        let pool = chronogazer_core::db::init_db_memory()
            .await
            .expect("init_db_memory");
        app_state_on(pool).await
    }

    /// [`app_state`] over a given pool. banto v1.7.0 #204: several
    /// `AppState`s on ONE pool stand for several desktop windows/processes
    /// sharing the same `users` table (each with its own webview session and
    /// its own REST token space).
    async fn app_state_on(pool: chronogazer_core::db::DbPool) -> AppState {
        // 収集は起動しないので `data_dir` は使われない（`backup` の
        // `"unused-in-tests"` と同じ扱い）。
        let services = services_on(
            pool,
            PathBuf::from("unused-in-tests").join("chronogazer.sqlite3"),
            PathBuf::from("unused-in-tests"),
        )
        .await;
        app_state_from(services)
    }

    /// The engine's service handles over `pool`, built the way
    /// `chronogazer_core::engine::OpenedEngine::start` builds them but
    /// without starting anything (no collection autostart, no
    /// listener) - #392 B1-2: `AppState` takes `EngineServices`, and the
    /// command bodies under test only touch the handles.
    async fn services_on(
        pool: chronogazer_core::db::DbPool,
        db_path: PathBuf,
        data_dir: PathBuf,
    ) -> EngineServices {
        test_services(pool, db_path, data_dir, None).await
    }

    async fn test_services(
        pool: chronogazer_core::db::DbPool,
        db_path: PathBuf,
        data_dir: PathBuf,
        joiner: Option<banto_server::identity::JoinerRole>,
    ) -> EngineServices {
        let drivers = EngineConfig::builtin_drivers();
        let users = UsersService::new(Db::Sqlite(pool.clone()));
        let audit = AuditLogService::new(Db::Sqlite(pool.clone()));
        let (builtin_admin_id, settings, rest_auth, manifest) = if let Some(role) = &joiner {
            let auth = role.auth_state();
            auth.switch_auth_mode(banto_server::AuthMode::NoLogin);
            (
                None,
                SettingsService::new(Db::Sqlite(pool.clone())).without_local_accounts(),
                auth,
                chronogazer_core::db::sqlite_restore_manifest_joiner(&db_path),
            )
        } else {
            let settings = SettingsService::new(Db::Sqlite(pool.clone()));

            // banto v8: 組み込みの `admin` の行（新しい DB に 1 行ある）。本物は
            // `chronogazer_core::db::startup_check` が返す。
            let builtin_admin_id: i64 =
                sqlx::query_scalar("SELECT id FROM users WHERE kind = 'builtin'")
                    .fetch_one(&pool)
                    .await
                    .expect("組み込みの admin の行");
            // banto v8 の新しい DB はログインなしで始まる（migration 0015）。ここの試験は前の
            // 既定（ログイン必須）を前提に書いてあるので、ログイン必須に戻しておく（本物は
            // `set_auth_config` で切り替え、管理者のアカウントが要る。ログインなしを確かめる
            // 試験は各自で `disabled: true` にする）。
            settings
                .set("auth.disabled", "false")
                .await
                .expect("auth.disabled");
            let auth = chronogazer_core::rest::user_auth_state(users.clone(), audit.clone())
                .with_builtin_admin_id(builtin_admin_id);
            (
                Some(builtin_admin_id),
                settings,
                auth,
                chronogazer_core::db::sqlite_restore_manifest(),
            )
        };
        EngineServices {
            alarm_feed: Default::default(),
            users,
            settings,
            audit,
            backup: BackupService::new(db_path, Db::Sqlite(pool.clone())).with_migrations(manifest),
            plc_connections: PlcConnectionService::with_registry(pool.clone(), drivers.clone()),
            collection_groups: CollectionGroupService::with_registry(pool.clone(), drivers.clone()),
            tags: TagService::with_registry(pool.clone(), drivers.clone()),
            display_groups: DisplayGroupService::new(pool.clone()),
            collect: CollectorService::new(pool.clone(), data_dir, drivers),
            rest_auth,
            builtin_admin_id,
            joiner,
            events: event_channel(),
            pool,
            host: chronogazer_core::host_info::HostInfo::new(
                chronogazer_core::instance_lock::ChronoGazerHost::Desktop,
                "test",
            ),
            lan_slot: Arc::new(ServerSlot::default()),
            always_on: None,
            local_grant: chronogazer_core::local_grant::LocalGrantStart::Unsupported,
            settings_lock: Arc::new(AsyncMutex::new(())),
            backup_gate: Arc::new(chronogazer_core::engine::BackupGate::default()),
            log_label: "banto",
            lan_status: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    /// An [`AppState`] over `services` with no session and no running server.
    fn app_state_from(services: EngineServices) -> AppState {
        AppState {
            auth: Mutex::new(AuthSlot::default()),
            auth_config_lock: AsyncMutex::new(()),
            join_probe: services
                .joiner
                .as_ref()
                .map(|role| role.admin_login_probe(vec![], "tauri")),
            auth_io: AuthIo::production(&services.users, &services.settings),
            server: Arc::clone(&services.lan_slot),
            services,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn joined_desktop_requires_fresh_admin_and_uses_issuer_subject() {
        use chronogazer_core::identity::HubIdentity;
        let dir = TempDir::new();
        let password = "password123";
        let (keys, aud, transport, sub) =
            shared_issuer::open(dir.path(), password, chronogazer_core::permission_catalog()).await;
        let identity = HubIdentity::with_transport(keys, aud, transport);
        let path = dir.path().join("joined.db");
        let pool = chronogazer_core::db::init_db_joiner(&path).await.unwrap();
        let joiner = identity.joiner(AuditLogService::new(Db::Sqlite(pool.clone())));
        let services = test_services(pool, path, dir.path().to_owned(), Some(joiner)).await;
        let state = app_state_from(services);
        let settings = &state.services.settings;
        let initial = settings.auth_config().await.unwrap();
        assert!(initial.disabled);
        state.set_session_for_test(initial_desktop_session(&state.services, &initial).await);
        assert_eq!(resolve_body(&state).await.unwrap().kind, Some("local"));
        assert!(matches!(
            save_auth_config(&state, false, "admin", Some("reader"), Some(password)).await,
            Err(BantoError::Forbidden)
        ));
        assert!(settings.auth_config().await.unwrap().disabled);
        save_auth_config(&state, false, "admin", Some("owner"), Some(password))
            .await
            .unwrap();
        assert!(resolve_body(&state).await.unwrap().identity.is_none());
        assert!(
            login_body(&state, "owner".into(), password.into())
                .await
                .unwrap()
                .success
        );
        let resolved = resolve_body(&state).await.unwrap();
        assert_eq!(resolved.kind, Some("account"));
        let user = resolved.identity.unwrap();
        assert_eq!(user.account_id.as_deref(), Some(sub.as_str()));
        assert!(matches!(
            reports_print_configure_body(&state, 999, Some("事務所")).await,
            Err(BantoError::Forbidden)
        ));
        assert!(user.permissions.unwrap().is_empty());
        assert_eq!(
            user.identity_link.unwrap().state,
            banto_server::identity::IdentityLinkState::Verified
        );
        // 共通認証は印の対象外（発行元が断る）。イベントの確認は、ログインの間だけ通る。
        assert!(may_receive_events(&state).await);
        let owner = desktop_ui_owner(&state).await.unwrap();
        settings
            .ui_put(&owner, "theme", "dark", None)
            .await
            .unwrap();
        assert_eq!(
            settings
                .ui_get(&UiSettingsOwner::Subject(sub), "theme")
                .await
                .unwrap()
                .value
                .as_deref(),
            Some("dark")
        );
        assert!(settings
            .ui_get(&UiSettingsOwner::Local, "theme")
            .await
            .unwrap()
            .value
            .is_none());
        assert!(matches!(
            users_delete_body(&state, 1).await,
            Err(BantoError::Forbidden)
        ));
        assert!(matches!(
            change_own_password(&state, password, "password456").await,
            Err(BantoError::Forbidden)
        ));
        assert!(matches!(
            autologin_enable_body(&state, "owner", password).await,
            Err(BantoError::Forbidden)
        ));
        // 既に管理者でログイン済みでも、再保存のたびに新しいログインが必要。
        assert!(matches!(
            save_auth_config(
                &state,
                false,
                "viewer",
                Some("owner"),
                Some("wrong-password")
            )
            .await,
            Err(BantoError::Unauthorized)
        ));
        assert!(matches!(
            auth_config_apply_body(&state, false, "viewer").await,
            Err(BantoError::Unauthorized)
        ));
        let saved = auth_config_apply_body(&state, true, "viewer")
            .await
            .unwrap();
        assert!(saved.disabled && !saved.autologin_enabled && saved.autologin_username.is_none());
        assert_eq!(resolve_body(&state).await.unwrap().kind, Some("local"));
        assert_eq!(
            state.services.rest_auth.auth_mode(),
            banto_server::AuthMode::NoLogin
        );
        state.services.pool.close().await;
    }

    /// 発行元が「パスワードの変更が必要」と答えたログインは断り、発行元で変えるよう案内する。
    /// セッションは作らず、監査は banto の参加の側が理由つきで 1 行だけ残す。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn joined_desktop_refuses_an_account_that_must_change_its_password() {
        use chronogazer_core::identity::HubIdentity;
        let dir = TempDir::new();
        let password = "password123";
        let (keys, aud, transport, _) =
            shared_issuer::open(dir.path(), password, chronogazer_core::permission_catalog()).await;
        let identity = HubIdentity::with_transport(keys, aud, transport);
        let path = dir.path().join("joined.db");
        let pool = chronogazer_core::db::init_db_joiner(&path).await.unwrap();
        let joiner = identity.joiner(AuditLogService::new(Db::Sqlite(pool.clone())));
        let services = test_services(pool, path, dir.path().to_owned(), Some(joiner)).await;
        let state = app_state_from(services);
        save_auth_config(&state, false, "admin", Some("owner"), Some(password))
            .await
            .unwrap();

        let issuer = banto_storage::connect_sqlite(dir.path().join("test-issuer.db"))
            .await
            .unwrap();
        let users = UsersService::new(Db::Sqlite(issuer.clone()));
        let reader = users.get_by_username("reader").await.unwrap().unwrap();
        users
            .set_must_change_password(reader.id, true, None, None)
            .await
            .unwrap();

        let refused = login_body(&state, "reader".into(), password.into())
            .await
            .unwrap();
        assert!(!refused.success);
        assert_eq!(refused.kind, None);
        assert_eq!(
            refused.error.as_deref(),
            Some(banto_server::LOGIN_PASSWORD_CHANGE_REQUIRED_MESSAGE)
        );
        assert!(resolve_body(&state).await.unwrap().identity.is_none());
        let audited: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT actor_username, detail FROM audit_log WHERE action = 'login_failed'",
        )
        .fetch_all(&state.services.pool)
        .await
        .unwrap();
        assert_eq!(
            audited,
            vec![(
                "reader".to_owned(),
                Some(r#"{"reason":"password_change_required"}"#.to_owned())
            )]
        );
        issuer.close().await;
        state.services.pool.close().await;
    }

    /// Like [`app_state`], but backed by a REAL on-disk db in a fresh temp
    /// directory rather than `:memory:` - required for the M17 backup tests
    /// below, since `BackupService::create`'s `VACUUM INTO` silently writes
    /// nothing when its source pool is `:memory:` (see
    /// `banto_admin_services::backup`'s test module doc comment for the
    /// empirically-verified reason). The returned `TempDir` guard must be
    /// kept alive by the caller for as long as `AppState` is still in use.
    ///
    /// Returns `(dir, state)` - **dir first, state last** - not the more
    /// natural-looking `(state, dir)`. Every call site destructures this
    /// directly, and a tuple's bindings from one `let` pattern drop in
    /// *reverse* of how they're listed - `state` (which holds the pool)
    /// must be listed last so it drops before `dir`'s cleanup runs. Getting
    /// this order backwards silently leaks the temp dir on every run
    /// (measured before this fix).
    async fn app_state_with_tempdir() -> (TempDir, AppState) {
        let dir = TempDir::new();
        let db_path = dir.path().join("chronogazer.sqlite3");
        let pool = chronogazer_core::db::init_db(&db_path)
            .await
            .expect("init_db");
        let services = services_on(pool, db_path, dir.path().join("data")).await;
        (dir, app_state_from(services))
    }

    /// The desktop's engine configuration (`setup()`) over a temp directory.
    fn desktop_engine_config(dir: &std::path::Path) -> EngineConfig {
        EngineConfig {
            drivers: EngineConfig::builtin_drivers(),
            db_path: dir.join("chronogazer.sqlite3"),
            data_base: dir.to_path_buf(),
            service_data_root: None,
            db_pin: chronogazer_core::engine::DbPin::Off,
            host: ChronoGazerHost::Desktop,
            listen: EngineListen::Disabled,
            seed_viewer_public: false,
            log_label: "banto",
            audit_origin: "tauri",
            store_config_required: true,
            store_dir_check_required: true,
        }
    }

    /// #383 R1-C's prerequisite: the exit cleanup closes the pool (and does
    /// not hang doing it). This covers the BODY of the exit hook only - see
    /// [`run`]'s comment for exactly what is and is not tested around it
    /// (corrected in #396's review C). #392 B1-2: the body is the engine's
    /// shutdown, so this runs against a real engine started the way
    /// `setup()` starts it (the order itself is tested in
    /// `chronogazer_core::engine`).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn exit_cleanup_closes_the_pool() {
        let dir = TempDir::new();
        let engine = EngineRuntime::start(desktop_engine_config(dir.path()))
            .await
            .expect("engine start");
        let services = engine.services().clone();
        assert!(
            !services.pool.is_closed(),
            "前提: 起動中はプールが開いている"
        );

        // The budget is the outer bound; nothing here should take anywhere
        // near it, so a plain call is enough to catch a hang (the test would
        // never finish) as well as the wrong end state.
        let report = shutdown_app_state(&engine, EXIT_CLEANUP_BUDGET).await;
        // #392 A2: 何も失敗していなければ、トレイの「終了」は黙って終わる。
        assert_eq!(report, ExitCleanupReport::default(), "後始末は全部済んだ");

        assert!(services.pool.is_closed(), "DBプールが閉じている");
        // #383 段階2b / R1-C: 収集も止まっている（レジストリが空なので、
        // 自動開始は何も起こさない）。
        assert!(
            !services.collect.state().is_collecting(),
            "収集は止まっている: {:?}",
            services.collect.state()
        );
        drop(engine);
    }

    /// PR #608 の全体監査 F2: エンジンは `start()` の直後に、扉が開いていれば置かれる
    /// （置いた時点で動いている）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn start_and_register_installs_a_running_engine_right_after_start() {
        let dir = TempDir::new();
        let opened = EngineRuntime::open(desktop_engine_config(dir.path()))
            .await
            .expect("open");
        let gate = lifecycle::Lifecycle::started(shell::ShellView::Desktop);
        let mut installed: Option<Arc<RunningEngine>> = None;
        let engine = start_and_register(opened, Some(gate.as_ref()), |engine| {
            // 置かれた時点でエンジンは動いている（pool が開いている）。
            assert!(!engine.services().pool.is_closed());
            installed = Some(engine);
        })
        .await
        .expect("registered");
        let installed = installed.expect("start の直後に置かれる");
        assert!(Arc::ptr_eq(&installed, &engine));
        // 置いたエンジンは後始末が止める（ここでは直接止める）。
        let report = shutdown_app_state(&engine, EXIT_CLEANUP_BUDGET).await;
        assert_eq!(report, ExitCleanupReport::default());
        assert!(engine.services().pool.is_closed());
    }

    /// 扉が閉じた後に起動し終えたエンジンは置かずにその場で止める（pool が閉じる）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn start_and_register_discards_when_the_door_is_closed() {
        let dir = TempDir::new();
        let opened = EngineRuntime::open(desktop_engine_config(dir.path()))
            .await
            .expect("open");
        let gate = lifecycle::Lifecycle::started(shell::ShellView::Desktop);
        gate.begin_exit(ExitTrigger::TrayQuit);
        let mut installed = false;
        let result = start_and_register(opened, Some(gate.as_ref()), |_| installed = true).await;
        assert!(matches!(result, Err(startup::LaunchError::Exiting)));
        assert!(!installed);
        // A1 の排他も返っている: 同じ DB をもう一度開ける。
        let reopened = EngineRuntime::start(desktop_engine_config(dir.path()))
            .await
            .expect("止めた後は同じ DB を開ける");
        shutdown_app_state(&reopened, EXIT_CLEANUP_BUDGET).await;
    }

    /// 終了の報告: 予算切れの秒数は切り上げる（期限の残り 4.99 秒で切れても
    /// 「5 秒」と知らせる）。成功では 0。
    #[test]
    fn exit_report_budget_is_rounded_up() {
        assert_eq!(ceil_secs(Duration::from_millis(4_990)), 5);
        assert_eq!(ceil_secs(Duration::from_secs(5)), 5);
        assert_eq!(ceil_secs(Duration::ZERO), 0);
    }

    /// 数えられる記録先（banto-hub の `counting_sink` と同じ）。`slow_body` なら、
    /// 本体の行を記録する前に少し止まる（記録が遅い先行を作る）。
    fn counting_sink(slow_body: bool) -> (ExitSink, Arc<Mutex<Vec<ExitLogLine>>>) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink_lines = Arc::clone(&lines);
        let sink: ExitSink = Arc::new(move |line| {
            let is_body = match &line {
                ExitLogLine::Info(text) => text.contains("完了しました"),
                ExitLogLine::Error(text) => text.contains("完全には済みませんでした"),
            };
            if slow_body && is_body {
                std::thread::sleep(Duration::from_millis(300));
            }
            sink_lines.lock().unwrap().push(line);
        });
        (sink, lines)
    }

    /// 普通のトレイの終了: 完了の記録は 1 行だけ。後から来る `RunEvent::Exit`
    /// は結果を受け取るだけで記録しない。後始末の本体は 1 回だけ走る。
    #[test]
    fn a_plain_tray_quit_logs_one_completion_line() {
        let once = ExitCleanupOnce::<ExitCleanupReport, ExitTrigger>::new();
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (sink, lines) = counting_sink(false);
        let count = |runs: &Arc<std::sync::atomic::AtomicUsize>| {
            let runs = Arc::clone(runs);
            move |_deadline| {
                runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                ExitCleanupReport::default()
            }
        };
        let tray = run_exit_cleanup(
            &once,
            ExitTrigger::TrayQuit,
            EXIT_CLEANUP_BUDGET,
            count(&runs),
            Arc::clone(&sink),
        );
        let exit = run_exit_cleanup(
            &once,
            ExitTrigger::RunEventExit,
            EXIT_CLEANUP_BUDGET,
            count(&runs),
            sink,
        );
        assert_eq!(tray, ExitCleanupReport::default());
        assert_eq!(exit, ExitCleanupReport::default());
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
        let lines = lines.lock().unwrap();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(matches!(&lines[0], ExitLogLine::Info(text) if text.contains("トレイの終了")));
    }

    /// #586 のオーナーレビュー P2 と同じ: 先行（トレイ）の記録が遅くても、結果を
    /// 先に受け取った後続（OS の終了）が戻る時点で、本体の記録は済んでいる。
    /// 記録を結果の公開より後（呼び出し元）に置く作りだと、後続が戻った時点で
    /// 0 行になる（`RunEvent::Exit` から戻るとプロセスが終わるので、診断が残らない）。
    #[test]
    fn the_body_is_recorded_before_a_waiting_caller_gets_the_result() {
        let once = Arc::new(ExitCleanupOnce::<ExitCleanupReport, ExitTrigger>::new());
        let (sink, lines) = counting_sink(true);
        let tray = {
            let (once, sink) = (Arc::clone(&once), Arc::clone(&sink));
            std::thread::spawn(move || {
                run_exit_cleanup(
                    &once,
                    ExitTrigger::TrayQuit,
                    EXIT_CLEANUP_BUDGET,
                    |_| ExitCleanupReport::default(),
                    sink,
                )
            })
        };
        while !once.has_started() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let os = run_exit_cleanup(
            &once,
            ExitTrigger::RunEventExit,
            EXIT_CLEANUP_BUDGET,
            |_| panic!("the second work must not run"),
            Arc::clone(&sink),
        );
        assert_eq!(os, ExitCleanupReport::default());
        // 後続が結果を受け取って戻った時点で、本体の記録はもうある。
        assert_eq!(lines.lock().unwrap().len(), 1);
        tray.join().unwrap();
        assert_eq!(lines.lock().unwrap().len(), 1, "no duplicate line");
    }

    /// #585 の情報を落とさない: 最終 flush の失敗は、本体を走らせたトレイにも、
    /// 結果を受け取っただけの後続にも、そのまま届く（トレイはダイアログで
    /// 知らせる）。本体の記録は失敗の文言で 1 行。
    #[test]
    fn a_flush_failure_reaches_every_caller() {
        let once = ExitCleanupOnce::<ExitCleanupReport, ExitTrigger>::new();
        let (sink, lines) = counting_sink(false);
        let failed = ExitCleanupReport {
            collect_stop_error: Some("disk full".into()),
            ..ExitCleanupReport::default()
        };
        let tray = {
            let failed = failed.clone();
            run_exit_cleanup(
                &once,
                ExitTrigger::TrayQuit,
                EXIT_CLEANUP_BUDGET,
                move |_| failed,
                Arc::clone(&sink),
            )
        };
        assert_eq!(tray, failed);
        let message = tray::cleanup_failure_message(&tray).expect("失敗は知らせる");
        assert!(message.contains("disk full"), "{message}");
        let exit = run_exit_cleanup(
            &once,
            ExitTrigger::RunEventExit,
            EXIT_CLEANUP_BUDGET,
            |_| ExitCleanupReport::default(),
            sink,
        );
        assert_eq!(exit, failed);
        let lines = lines.lock().unwrap();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(matches!(&lines[0], ExitLogLine::Error(text) if text.contains("トレイの終了")));
    }

    /// 待ちが期限で切れたとき（本体は裏で続く）も、トレイには「途中で切り
    /// 上げた」（`timed_out`、予算の秒数つき）が届き、待ちの打ち切りを記録する。
    /// 後から来た `RunEvent::Exit` は先行の期限切れを受け取り、自分の上限を
    /// 名乗らない。
    #[test]
    fn a_timed_out_wait_is_reported_as_timed_out() {
        let once = ExitCleanupOnce::<ExitCleanupReport, ExitTrigger>::new();
        let (sink, lines) = counting_sink(false);
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let tray = run_exit_cleanup(
            &once,
            ExitTrigger::TrayQuit,
            Duration::from_millis(50),
            move |_| {
                release_rx.recv().ok();
                ExitCleanupReport::default()
            },
            Arc::clone(&sink),
        );
        assert_eq!(
            tray,
            ExitCleanupReport {
                collect_stop_error: None,
                timed_out: true,
                budget_secs: 1,
            }
        );
        assert!(tray::cleanup_failure_message(&tray).is_some());
        let exit = run_exit_cleanup(
            &once,
            ExitTrigger::RunEventExit,
            EXIT_CLEANUP_BUDGET,
            |_| ExitCleanupReport::default(),
            Arc::clone(&sink),
        );
        assert!(exit.timed_out);
        {
            let lines = lines.lock().unwrap();
            assert_eq!(lines.len(), 2, "{lines:?}");
            assert!(
                matches!(&lines[0], ExitLogLine::Error(text) if text.contains("この経路の上限0秒") && text.contains("トレイの終了"))
            );
            assert!(
                matches!(&lines[1], ExitLogLine::Error(text) if text.contains("先行の終了の後始末（トレイの終了）") && !text.contains("上限"))
            );
        }
        drop(release_tx);
    }

    /// #463: `asOfId` 付きの取得（2 ブロック目以降）では剪定しない - 保持
    /// 件数の上限に張り付いた状態でも、読み込みの途中で行が消えて失効しない
    /// （`chronogazer_core::rest::audit_log_list` の同じ回帰テストと対の
    /// Tauri 側）。`tauri::State` はこのテストのように tauri アプリを起動
    /// せずには作れないので、[`audit_log_list_body`]（両方が委譲する共有の
    /// 層）を直接呼ぶ - `#[tauri::command]` の薄いラッパ自身は
    /// [`change_own_password`] と同じパターンでテストしない。`asOfId` なし
    /// （世代の最初・再読み込み）では従来どおり剪定する。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn audit_log_list_body_with_as_of_id_does_not_prune() {
        let state = app_state().await;
        let owner = state
            .services
            .users
            .create_user(
                "owner",
                "password123",
                "オーナー",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .expect("setup_first_user");
        state.set_session_for_test(Some(DesktopSession::Account(owner)));

        for action in ["a", "b", "c", "d", "e"] {
            state
                .services
                .audit
                .try_record(AuditEntry {
                    actor_username: Some("owner"),
                    actor_id: None,
                    actor_uid: None,
                    actor_role: Some("admin"),
                    actor_kind: None,
                    action,
                    resource: "items",
                    entity_id: None,
                    detail: None,
                    origin: "tauri",
                    result: "ok",
                })
                .await
                .unwrap();
        }
        // #setup_first_user 自体は監査に残らないので、ここまでで 5 行。
        state
            .services
            .settings
            .set_audit_config(&AuditSettings {
                retention_days: None,
                retention_rows: Some(2),
            })
            .await
            .expect("set_audit_config");

        let count = || async {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM audit_log")
                .fetch_one(&state.services.pool)
                .await
                .unwrap()
        };
        let before = count().await;
        assert_eq!(before, 5);
        let max_id: i64 = sqlx::query_scalar("SELECT MAX(id) FROM audit_log")
            .fetch_one(&state.services.pool)
            .await
            .unwrap();

        // `asOfId` 付き: 上限を超えていても消さない（件数も境界の集合のまま）。
        let pinned = audit_log_list_body(&state, ListParams::default(), Some(max_id))
            .await
            .expect("audit_log_list_body (asOfId 付き)");
        assert_eq!(pinned.total_count, before as u64, "{pinned:?}");
        assert_eq!(count().await, before, "asOfId 付きの取得で剪定された");

        // `asOfId` なし: 従来どおり剪定する。
        let fresh = audit_log_list_body(&state, ListParams::default(), None)
            .await
            .expect("audit_log_list_body (asOfId なし)");
        assert_eq!(fresh.total_count, 2);
        assert_eq!(count().await, 2, "asOfId なしの取得で剪定されない");
    }

    /// Spec M14: the Tauri-side self-service password change must be
    /// recorded as `password_change` (actor = entity = the caller), and the
    /// entry's `detail` must never carry the password.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn change_own_password_is_recorded_as_password_change() {
        let state = app_state().await;
        let owner = state
            .services
            .users
            .create_user(
                "owner",
                "password123",
                "オーナー",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .expect("setup_first_user");
        let owner_id = owner.id;
        let owner_uid = owner.account_uid.clone().expect("account uid");
        state.set_session_for_test(Some(DesktopSession::Account(owner)));

        change_own_password(&state, "password123", "newpassword1")
            .await
            .expect("change_own_password should succeed");

        let result = state
            .services
            .audit
            .list(ListParams::default())
            .await
            .expect("audit list");
        let entry = result
            .rows
            .iter()
            .find(|r| r.action == "password_change")
            .unwrap_or_else(|| panic!("expected a password_change entry, got {:?}", result.rows));
        assert_eq!(entry.actor_username.as_deref(), Some("owner"));
        assert_eq!(entry.actor_uid.as_deref(), Some(owner_uid.as_str()));
        assert_eq!(entry.actor_role.as_deref(), Some("admin"));
        assert_eq!(entry.resource, "users");
        assert_eq!(
            entry.entity_id.as_deref(),
            Some(owner_id.to_string().as_str())
        );
        assert_eq!(entry.origin, "tauri");
        assert_eq!(entry.result, "ok");
        assert_eq!(entry.detail, None, "detail must never carry the password");
    }

    /// A FAILED password change (wrong current password) must record
    /// nothing - only the success path is a completed security event.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_change_own_password_records_nothing() {
        let state = app_state().await;
        let owner = state
            .services
            .users
            .create_user(
                "owner",
                "password123",
                "オーナー",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .expect("setup_first_user");
        state.set_session_for_test(Some(DesktopSession::Account(owner)));

        change_own_password(&state, "not-the-password", "newpassword1")
            .await
            .expect_err("wrong current password should fail");

        let result = state
            .services
            .audit
            .list(ListParams::default())
            .await
            .expect("audit list");
        assert!(
            result.rows.iter().all(|r| r.action != "password_change"),
            "a failed change must not be recorded as password_change: {:?}",
            result.rows
        );
    }

    // --- M17: SQLite backup/restore -------------------------------------------

    /// `admin` can create a backup, and it is recorded as `action: "backup"`
    /// with `entityId` = the created file name (spec M17).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn backups_create_records_a_backup_audit_entry() {
        let (_dir, state) = app_state_with_tempdir().await;
        let admin = state
            .services
            .users
            .create_user("testadmin", "password123", "管理者", Role::Admin)
            .await
            .expect("create_user");
        let admin_uid = admin.account_uid.clone().expect("account uid");
        state.set_session_for_test(Some(DesktopSession::Account(admin)));

        let info = backups_create_body(&state)
            .await
            .expect("backups_create_body should succeed");
        assert!(info.file_name.starts_with("banto-"));
        assert!(info.size_bytes > 0);

        let listed = state.services.backup.list().await.expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].file_name, info.file_name);

        let audit = state
            .services
            .audit
            .list(ListParams::default())
            .await
            .expect("audit list");
        let entry = audit
            .rows
            .iter()
            .find(|r| r.action == "backup")
            .unwrap_or_else(|| panic!("expected a backup entry, got {:?}", audit.rows));
        assert_eq!(entry.actor_username.as_deref(), Some("testadmin"));
        assert_eq!(entry.actor_uid.as_deref(), Some(admin_uid.as_str()));
        assert_eq!(entry.resource, "backups");
        assert_eq!(entry.entity_id.as_deref(), Some(info.file_name.as_str()));
        assert_eq!(entry.origin, "tauri");
        assert_eq!(entry.result, "ok");
    }

    /// A `viewer` cannot create a backup (spec M17: "admin以外は全API 403"
    /// on the Tauri side too).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn viewer_cannot_create_backups() {
        let (_dir, state) = app_state_with_tempdir().await;
        let viewer = state
            .services
            .users
            .create_user("viewer", "password123", "閲覧者", Role::Viewer)
            .await
            .expect("create_user");
        state.set_session_for_test(Some(DesktopSession::Account(viewer)));

        let err = backups_create_body(&state).await.unwrap_err();
        assert!(matches!(err, BantoError::Forbidden));
        assert!(state.services.backup.list().await.unwrap().is_empty());
    }

    /// Stage a restore from an existing backup, then confirm it shows up as
    /// pending - the round trip `backups_create` -> `backups_stage_restore`
    /// -> `backups_pending` (spec M17), plus the `restore_staged` audit
    /// entry.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stage_restore_then_pending_reports_it() {
        let (_dir, state) = app_state_with_tempdir().await;
        let admin = state
            .services
            .users
            .create_user("testadmin", "password123", "管理者", Role::Admin)
            .await
            .expect("create_user");
        state.set_session_for_test(Some(DesktopSession::Account(admin)));

        let info = backups_create_body(&state).await.expect("create");
        assert!(state.services.backup.pending_restore().await.is_none());

        backups_stage_restore_body(&state, &info.file_name)
            .await
            .expect("stage_restore should succeed");

        let pending = state
            .services
            .backup
            .pending_restore()
            .await
            .expect("should now be pending");
        assert!(pending.size_bytes > 0);

        let audit = state
            .services
            .audit
            .list(ListParams::default())
            .await
            .expect("audit list");
        let entry = audit
            .rows
            .iter()
            .find(|r| r.action == "restore_staged")
            .unwrap_or_else(|| panic!("expected a restore_staged entry, got {:?}", audit.rows));
        assert_eq!(entry.actor_username.as_deref(), Some("testadmin"));
        assert_eq!(entry.resource, "backups");
        assert_eq!(entry.origin, "tauri");
        assert_eq!(entry.result, "ok");

        backups_cancel_restore_body(&state)
            .await
            .expect("cancel_restore should succeed");
        assert!(state.services.backup.pending_restore().await.is_none());

        let audit_after_cancel = state
            .services
            .audit
            .list(ListParams::default())
            .await
            .unwrap();
        assert!(
            audit_after_cancel
                .rows
                .iter()
                .any(|r| r.action == "restore_cancelled"),
            "expected a restore_cancelled entry, got {:?}",
            audit_after_cancel.rows
        );
    }

    // --- #383 段階2b / R1-C（C-2）: 収集の操作 -------------------------------

    /// 収集の床は **2 段**: 状態の**読み取りは `viewer` 以上**、
    /// **変更（開始・停止・再起動）は `editor` 以上**（`admin` ではない）。
    /// 2026-09-20 オーナー決定（#407 レビュー）と
    /// docs/chronogazer/recorder-requirements.md §3.6 + 2026-09-18 のオーナー決定が根拠
    /// （[`require_collect_reader`] / [`require_collect_editor`] の doc）。
    ///
    /// **これは `chronogazer_core::rest` 側の双子のテストと対**になっていて、
    /// 両方が同じことを主張する = **両経路の床が一致している**ことの固定。
    /// 床を分けても拒否は **`resource: "collect"`** のまま（#397 P2-D の
    /// 再発防止）。
    ///
    /// 3 つの変更コマンドは全部 [`require_collect_editor`]、読み取りは
    /// [`require_collect_reader`] を通るので、ここを押さえれば全部の
    /// 呼び出し口が決まる。
    ///
    /// 反証（回帰の検出）: `require_collect_reader` を
    /// `require_collect_editor` に戻すと viewer の `collect_status` が
    /// `Forbidden` になって落ちる。`require_collect_editor` の床を
    /// `COLLECT_READ_ROLE` に下げると viewer の `collect_start` が通って
    /// 落ちる。`resource` を `"settings"` 等に変えると綴りの `assert_eq!` が
    /// 落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn collect_reads_are_viewer_and_operations_are_editor_all_under_the_collect_resource() {
        let state = app_state().await;
        let viewer = state
            .services
            .users
            .create_user("viewer", "password123", "閲覧者", Role::Viewer)
            .await
            .expect("create_user");
        state
            .services
            .users
            .create_user("editor", "password123", "編集者", Role::Editor)
            .await
            .expect("create_user");

        state.set_session_for_test(Some(DesktopSession::Account(viewer)));
        // **viewer は状態を読める**（R0 §3.6 の「閲覧のみ」は「何も見えない」
        // ではない）。
        assert_eq!(
            collect_status_body(&state)
                .await
                .expect("a viewer must be able to read the collection state"),
            CollectorStateView::Stopped
        );
        // が、変更はできない。
        for outcome in [
            collect_start_body(&state).await,
            collect_stop_body(&state).await,
            collect_restart_body(&state).await,
        ] {
            assert!(matches!(
                outcome.expect_err("a viewer must not operate collection"),
                BantoError::Forbidden
            ));
        }

        let audit = state
            .services
            .audit
            .list(ListParams::default())
            .await
            .expect("audit list");
        let denials: Vec<_> = audit.rows.iter().filter(|r| r.action == "denied").collect();
        assert_eq!(
            denials.len(),
            3,
            "変更 3 件だけが拒否される（読み取りは通る）: {:?}",
            audit.rows
        );
        for entry in denials {
            assert_eq!(
                entry.resource, "collect",
                "床を分けても resource は分けない（REST 側と同じ綴り）"
            );
            assert_eq!(entry.actor_username.as_deref(), Some("viewer"));
            assert_eq!(entry.origin, "tauri");
            assert_eq!(entry.result, "denied");
        }

        // editor は変更も通る - `admin` へ引き上げていないこと。
        let editor = state
            .services
            .users
            .get_by_username("editor")
            .await
            .expect("get_by_username")
            .expect("editor exists");
        state.set_session_for_test(Some(DesktopSession::Account(editor)));
        require_collect_editor(&state)
            .await
            .expect("an editor must pass the collect operation guard");
    }

    /// **収集対象 0 件で `collect_start` を呼んでもエラーにならない**
    /// （`NoTargets` が返る）。あわせて、**成功時の監査**が
    /// 「操作者 + 結果の状態」で残ることと、`resource` が拒否と同じ
    /// `"collect"` であることを固定する。
    ///
    /// 反証（回帰の検出）: `collect_start_body` の
    /// `record_collect_operation` を消すと `expect` が落ちる。`resource` を
    /// `"settings"` に変えても落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn collect_start_with_no_targets_is_ok_and_audited() {
        let state = app_state().await;
        let editor = state
            .services
            .users
            .create_user("editor", "password123", "編集者", Role::Editor)
            .await
            .expect("create_user");
        state.set_session_for_test(Some(DesktopSession::Account(editor)));

        let outcome = collect_start_body(&state)
            .await
            .expect("収集対象 0 件は「エラー」ではない");
        assert_eq!(
            outcome.status,
            chronogazer_core::collect::CollectorState::NoTargets { exclusions: vec![] }
        );
        assert!(
            !outcome.pending,
            "上限に掛かっていないのに pending: {outcome:?}"
        );
        assert_eq!(
            collect_status_body(&state).await.expect("collect_status"),
            CollectorStateView::NoTargets { exclusions: vec![] }
        );

        let audit = state
            .services
            .audit
            .list(ListParams::default())
            .await
            .expect("audit list");
        let entry = audit
            .rows
            .iter()
            .find(|r| r.action == "start")
            .unwrap_or_else(|| panic!("expected a start entry, got {:?}", audit.rows));
        assert_eq!(entry.resource, "collect");
        assert_eq!(entry.actor_username.as_deref(), Some("editor"));
        assert_eq!(entry.actor_role.as_deref(), Some("editor"));
        assert_eq!(entry.origin, "tauri");
        assert_eq!(entry.result, "ok");
        let detail: serde_json::Value =
            serde_json::from_str(entry.detail.as_deref().expect("detail が空"))
                .expect("detail は JSON");
        assert_eq!(detail["collectState"], "noTargets");
        assert_eq!(detail["pending"], false);
    }

    /// **#407 レビュー P2-2 の受入条件（Tauri 側）**: 起動に失敗した後、
    /// **viewer が `collect_status` を読んでも失敗理由が見えない**。
    ///
    /// `chronogazer_core::rest` の
    /// `a_viewer_reading_the_state_never_sees_why_the_start_failed` と
    /// **対になる双子のテスト**で、両方が同じことを主張する = **両経路が
    /// 同じ公開用の形を通している**ことの固定（床の定数・`resource` と
    /// 同じ作法）。
    ///
    /// `data.dir` の場所に**ファイル**を置いて tstore の書き手を開けなくし
    /// （`Collector::start` が失敗する）、**editor に返った理由の文言そのもの**
    /// を目印にして、viewer の状態取得に出てこないことを確かめる（#414
    /// 段階2 で不正なアドレスのタグは「そのタグだけ外す」になり、起動の
    /// 失敗ではなくなったので、以前の「目印をアドレスに埋める」形から
    /// 変えた。REST 側の双子も同じ形）。**内部の `CollectorState` を
    /// 返していれば、同じ文言が必ず出てくる**。
    ///
    /// あわせて、**理由がどこで利用者に伝わるか**も押さえる - 起動を実行した
    /// editor には [`collect_start`] の**戻り値のエラー**として理由が届く
    /// （状態の読み取りから落とした分の埋め合わせが本当に存在すること）。
    ///
    /// 反証（回帰の検出）: `collect_status_body` を
    /// `Ok(state.collect.state())`（内部の型）に戻すと、`reason` キーと
    /// 目印の両方が JSON に出て 2 つの `assert!` が落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_viewer_reading_the_state_never_sees_why_the_start_failed() {
        const MARKER: &str = "CHRONOGAZER-LEAK-CANARY";
        let dir = TempDir::new();
        let blocked_data_dir = dir.path().join(MARKER);
        std::fs::write(&blocked_data_dir, b"not a directory").expect("block data dir");
        let mut state = app_state().await;
        state.services.collect = CollectorService::new(
            state.services.pool.clone(),
            blocked_data_dir,
            EngineConfig::builtin_drivers(),
        );

        // 収集対象を 1 件だけ作る（`data.dir` がファイル = 起動が失敗する）。
        let conn = state
            .services
            .plc_connections
            .create_settings(
                PlcConnectionPayload {
                    name: "plc1".to_string(),
                    protocol: "modbus-tcp".to_string(),
                    enabled: true,
                    simulation: None,
                    settings: serde_json::from_value(serde_json::json!({
                        "host": "192.168.11.200", "port": 502
                    }))
                    .unwrap(),
                }
                .into_create_input(),
            )
            .await
            .expect("create plc connection");
        let group = state
            .services
            .collection_groups
            .create(
                CollectionGroupPayload {
                    name: "group1".to_string(),
                    plc_connection_id: conn.id,
                    period_ms: 1000,
                    enabled: true,
                }
                .into(),
            )
            .await
            .expect("create collection group");
        state
            .services
            .tags
            .create(
                TagPayload {
                    name: "tag1".to_string(),
                    collection_group_id: group.id,
                    address: "40001".to_string(),
                    data_type: "i16".to_string(),
                    raw_lo: None,
                    raw_hi: None,
                    eng_lo: None,
                    eng_hi: None,
                    unit: None,
                    decimals: 0,
                    threshold_h: None,
                    threshold_hh: None,
                    threshold_l: None,
                    threshold_ll: None,
                    enabled: true,
                    expected_revision: None,
                }
                .into(),
            )
            .await
            .expect("create tag");

        let editor = state
            .services
            .users
            .create_user("editor", "password123", "編集者", Role::Editor)
            .await
            .expect("create_user");
        let viewer = state
            .services
            .users
            .create_user("viewer", "password123", "閲覧者", Role::Viewer)
            .await
            .expect("create_user");

        // 起動した本人（editor）には、エラーとして理由が届く。
        state.set_session_for_test(Some(DesktopSession::Account(editor)));
        let err = collect_start_body(&state)
            .await
            .expect_err("前提が崩れている: 起動が失敗していない");
        let reason = err.to_string();
        assert!(
            reason.contains("時系列ストレージエラー"),
            "起動を実行した本人にも理由が伝わっていない（埋め合わせが無い）: {err}"
        );

        // viewer が状態を読む: 状態そのものは返るが、理由は返らない。
        state.set_session_for_test(Some(DesktopSession::Account(viewer)));
        let view = collect_status_body(&state)
            .await
            .expect("viewer は状態を読めること");
        assert_eq!(view, CollectorStateView::StartFailed);
        let json = serde_json::to_value(&view).expect("serialize");
        assert_eq!(json["state"], "startFailed");
        assert!(
            json.get("reason").is_none(),
            "`reason` フィールドがワイヤに出ている: {json}"
        );
        let wire = json.to_string();
        assert!(
            !wire.contains(&reason) && !wire.contains(MARKER),
            "起動失敗の理由が viewer に漏れている: {json}"
        );
    }

    // --- #383 段階2b / R1-C（C-3a）: 収集の読み出し ---------------------------

    /// C-3a の 3 本（現在値・接続状態・イベント一覧）も**状態の読み取りと
    /// 同じ床**（`viewer` 以上 - [`require_collect_reader`]）で、**セッションが
    /// 無ければ拒否**。`chronogazer_core::rest` の
    /// `collect_readouts_are_viewer_readable_and_never_collapse_not_running_into_zero`
    /// と**対になる双子のテスト**で、両方が同じことを主張する = 両経路の床が
    /// 一致している。
    ///
    /// あわせて、**収集が走っていないときの 3 本の答え**も固定する:
    /// 現在値と接続状態は `notRunning`（**空のオブジェクトではない**）、
    /// イベント一覧は**それでも読める** `ready` で 0 件。
    ///
    /// **行の中身（新しい順・`totalCount`・`detail` を返さないこと）は
    /// `chronogazer_core` 側のテストが固定している** - 両経路とも
    /// `CollectorService::events` という**同じ 1 つのメソッド**を通るので、
    /// 経路によって形が割れようがない（`state_view` と同じ「変換は 1 箇所」の
    /// 作法）。ここで同じことを繰り返さないのは、このクレートが
    /// **依存を増やさない**invariant を持っていて、`collect_events` へ直接
    /// 行を入れる（= `sqlx` を名指しする）ことができないため。
    ///
    /// 反証（回帰の検出）: `collect_values_body` などの
    /// `require_collect_reader` を `require_collect_editor` に変えると viewer の
    /// 呼び出しが `Forbidden` になって落ちる。ガードを外すと未認証の
    /// `expect_err` が落ちる。走っていないときに空の `Ready` を返す実装に
    /// すると `notRunning` の `assert_eq!` が落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn collect_readouts_are_viewer_readable_and_never_collapse_not_running_into_zero() {
        let state = app_state().await;

        // セッションが無い = 未認証。3 本とも拒否される。
        collect_values_body(&state)
            .await
            .expect_err("未認証で現在値が読めている");
        collect_connections_body(&state)
            .await
            .expect_err("未認証で接続状態が読めている");
        collect_timing_body(&state)
            .await
            .expect_err("未認証で収集の遅れが読めている");
        collect_events_list_body(&state, EventPage::default())
            .await
            .expect_err("未認証でイベント一覧が読めている");

        let viewer = state
            .services
            .users
            .create_user("viewer", "password123", "閲覧者", Role::Viewer)
            .await
            .expect("create_user");
        state.set_session_for_test(Some(DesktopSession::Account(viewer)));

        // viewer は 3 本とも読める。走っていないときの答えは
        // 「走っていない」であって「0 件」ではない。
        let values = collect_values_body(&state)
            .await
            .expect("viewer は現在値を読めること");
        assert_eq!(
            values.readout,
            Readout::NotRunning,
            "「走っていない」を「0 件」に潰している: {values:?}"
        );
        // D-3b: REST と同じく、応答を作った時点のサーバーの時刻が添わる。
        assert!(values.server_now_ms > 0, "{values:?}");
        let connections = collect_connections_body(&state)
            .await
            .expect("viewer は接続状態を読めること");
        assert_eq!(connections, Readout::NotRunning, "{connections:?}");
        let timing = collect_timing_body(&state)
            .await
            .expect("viewer は収集の遅れを読めること");
        assert_eq!(timing.readout, Readout::NotRunning, "{timing:?}");

        // イベント一覧は走っていなくても読める（0 件という事実が返る）。
        let events = collect_events_list_body(&state, EventPage::default())
            .await
            .expect("viewer はイベント一覧を読めること");
        assert_eq!(
            events.as_str(),
            "ready",
            "過去の記録の一覧を「走っていない」で隠している: {events:?}"
        );
        let page = events.data().expect("ready");
        assert!(page.rows.is_empty());
        assert_eq!(page.total_count, 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn collect_event_period_validation_preserves_the_reader_guard() {
        let state = app_state().await;
        let reversed = EventPage::default().in_period(Some(2), Some(1));
        assert!(matches!(
            collect_events_list_body(&state, reversed).await,
            Err(BantoError::Unauthorized)
        ));
        let viewer = state
            .services
            .users
            .create_user("viewer", "password123", "閲覧者", Role::Viewer)
            .await
            .unwrap();
        state.set_session_for_test(Some(DesktopSession::Account(viewer)));
        for page in [
            reversed,
            EventPage::default().in_period(Some(-62_135_510_400_001), None),
            EventPage::default().in_period(None, Some(253_402_214_400_001)),
        ] {
            assert!(matches!(
                collect_events_list_body(&state, page).await,
                Err(BantoError::BadRequest(_))
            ));
        }
        for page in [
            EventPage::default().in_period(Some(2), Some(2)),
            EventPage::default().in_period(Some(-62_135_510_400_000), None),
            EventPage::default().in_period(None, Some(253_402_214_400_000)),
        ] {
            let events = collect_events_list_body(&state, page).await.unwrap();
            assert_eq!(events.as_str(), "ready");
        }
    }

    /// R1-D の D-3a: 履歴も**読み取りと同じ床**（`viewer` 以上・セッションが
    /// 無ければ拒否）で、収集が走っていなくても `ready`。上限外は
    /// `Validation`。`chronogazer_core::rest` の
    /// `collect_history_is_viewer_readable_validated_and_ready_without_collection`
    /// と対になる双子のテスト（系列の中身は `chronogazer_core` 側が固定）。
    ///
    /// 反証: `collect_history_body` の `require_collect_reader` を外すと
    /// 未認証の `expect_err` が落ちる。`require_collect_editor` にすると viewer
    /// の呼び出しが `Forbidden` で落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn collect_history_is_viewer_readable_and_validated() {
        let state = app_state().await;

        collect_history_body(&state, vec![1], 0, 1000, 10)
            .await
            .expect_err("未認証で履歴が読めている");
        let denied = collect_state_intervals_body(&state, 1, 0, 1000, vec![])
            .await
            .unwrap_err();
        assert!(!matches!(denied, BantoError::Validation { .. }));

        let viewer = state
            .services
            .users
            .create_user("viewer", "password123", "閲覧者", Role::Viewer)
            .await
            .expect("create_user");
        state.set_session_for_test(Some(DesktopSession::Account(viewer)));

        let history = collect_history_body(&state, vec![42], 0, 60_000, 60)
            .await
            .expect("viewer は履歴を読めること");
        let invalid = collect_state_intervals_body(&state, 1, 0, 1000, vec![])
            .await
            .unwrap_err();
        assert!(matches!(invalid, BantoError::Validation { .. }));
        let data = history.data().expect("走っていなくても ready");
        assert!(data.series.is_empty());
        assert_eq!(data.unknown_tag_ids, vec![42]);

        let err = collect_history_body(&state, vec![1], 0, 2_678_400_001, 10)
            .await
            .expect_err("31 日を超える期間は拒否する");
        assert!(
            matches!(err, BantoError::Validation { .. }),
            "検証の誤りになっていない: {err:?}"
        );
    }

    /// `collect_export_body` も履歴と同じ床（未認証は拒否・viewer は読める）と
    /// 同じ検証を通る（`chronogazer_core` の検証表の双子）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn collect_export_is_viewer_readable_and_validated() {
        let state = app_state().await;
        collect_export_body(&state, vec![1], 0, 1000, "raw".into(), None, None)
            .await
            .expect_err("未認証で出力が読めている");

        let viewer = state
            .services
            .users
            .create_user("viewer", "password123", "閲覧者", Role::Viewer)
            .await
            .expect("create_user");
        state.set_session_for_test(Some(DesktopSession::Account(viewer)));

        let export = collect_export_body(&state, vec![42], 0, 60_000, "raw".into(), None, None)
            .await
            .expect("viewer は出力を読めること");
        let data = export.data().expect("走っていなくても ready");
        assert!(data.tags.is_empty() && data.rows.is_empty());
        assert_eq!(data.unknown_tag_ids, vec![42]);

        let err = collect_export_body(&state, vec![1], 0, 1000, "interval".into(), None, None)
            .await
            .expect_err("interval に intervalMs が無い");
        assert!(matches!(err, BantoError::Validation { .. }), "{err:?}");
        let err = collect_export_body(
            &state,
            vec![1],
            0,
            1000,
            "interval".into(),
            Some(1000),
            None,
        )
        .await
        .expect_err("interval に stat が無い");
        assert!(matches!(err, BantoError::Validation { .. }), "{err:?}");
        collect_export_body(
            &state,
            vec![42],
            0,
            2000,
            "interval".into(),
            Some(1000),
            Some("min".into()),
        )
        .await
        .expect("interval + stat は通る");
    }

    /// 保存ダイアログの既定名: 区切りより後ろだけ・禁則文字を除く・`.csv` に揃える。
    #[test]
    fn csv_default_file_names_are_sanitized() {
        for (raw, expected) in [
            ("report", "report.csv"),
            ("report.csv", "report.csv"),
            ("Report.CSV", "Report.csv"),
            ("..\\..\\evil/path/data.csv", "data.csv"),
            ("C:\\Users\\x\\a:b*c?.txt", "abc.txt.csv"),
            ("", "export.csv"),
            ("   ...  ", "export.csv"),
            ("dir/", "export.csv"),
            (".csv", "export.csv"),
            ("日報 2026-11.csv", "日報 2026-11.csv"),
        ] {
            assert_eq!(sanitize_csv_file_name(raw), expected, "入力: {raw:?}");
        }
        assert!(sanitize_csv_file_name(&"a".repeat(500)).len() <= 104);
    }

    /// 単位の注記のファイルの名前は保存した CSV の名前の拡張子より前に付ける（#1306）。
    #[test]
    fn unit_notes_file_names_follow_the_saved_csv_name() {
        for (csv, expected) in [
            ("report.csv", "report_単位の注記.csv"),
            ("Report.CSV", "Report_単位の注記.csv"),
            ("日報 2026-11.csv", "日報 2026-11_単位の注記.csv"),
            ("no-ext", "no-ext_単位の注記.csv"),
        ] {
            assert_eq!(unit_notes_file_name(csv), expected, "入力: {csv:?}");
        }
    }

    /// 同じ名前の注記のファイルが隣にあれば、注記ありでも注記なしでも何も書かず断る（#1306）。
    #[test]
    fn a_colliding_unit_notes_file_stops_the_save_before_anything_is_written() {
        for notes in [Some("new notes"), None] {
            let dir = tempfile::tempdir().unwrap();
            let csv = dir.path().join("report.csv");
            let notes_path = dir.path().join("report_単位の注記.csv");
            std::fs::write(&csv, b"old csv").unwrap();
            std::fs::write(&notes_path, b"old notes").unwrap();
            let result = save_csv_with_notes(&csv, b"new csv", notes).unwrap();
            assert!(!result.saved);
            assert_eq!(
                result.notes_conflict.as_deref(),
                Some("report_単位の注記.csv")
            );
            assert_eq!(std::fs::read(&csv).unwrap(), b"old csv");
            assert_eq!(std::fs::read(&notes_path).unwrap(), b"old notes");
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
        }
    }

    #[test]
    fn without_a_collision_the_csv_and_the_notes_are_written() {
        let dir = tempfile::tempdir().unwrap();
        let csv = dir.path().join("report.csv");
        let with = save_csv_with_notes(&csv, b"csv", Some("notes")).unwrap();
        assert!(with.saved && !with.notes_failed && with.notes_conflict.is_none());
        assert_eq!(
            with.notes_file_name.as_deref(),
            Some("report_単位の注記.csv")
        );
        assert_eq!(
            std::fs::read(dir.path().join("report_単位の注記.csv")).unwrap(),
            b"notes"
        );
        // 注記なしで、隣に注記が無ければ本体だけ書く。
        let other = dir.path().join("other.csv");
        let only = save_csv_with_notes(&other, b"csv2", None).unwrap();
        assert!(only.saved && only.notes_file_name.is_none() && only.notes_conflict.is_none());
        assert_eq!(std::fs::read(&other).unwrap(), b"csv2");
    }

    #[test]
    fn save_csv_size_cap_is_checked_before_anything_else() {
        assert!(check_csv_size(SAVE_CSV_MAX_BYTES).is_ok());
        assert!(check_csv_size(SAVE_CSV_MAX_BYTES + 1).is_err());
    }

    #[test]
    fn save_csv_write_replaces_existing_content() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.csv");
        std::fs::write(&path, b"old").unwrap();
        write_replacing(&path, b"new content").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new content");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn save_csv_failed_write_keeps_original_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.csv");
        std::fs::write(&path, b"original").unwrap();
        let err = write_replacing_with(&path, b"new", |_, _| {
            Err(std::io::Error::other("disk full"))
        });
        assert!(err.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn save_csv_temp_name_collision_keeps_the_existing_file_and_target() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.csv");
        std::fs::write(&path, b"original").unwrap();
        let tmp = dir.path().join(".a.csv.fixed.tmp");
        std::fs::write(&tmp, b"someone else's").unwrap();
        let err = write_replacing_via(&path, &tmp, b"new", |_, _| Ok(())).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        // 自分が作っていない一時ファイルは消さない。出力先も触らない。
        assert_eq!(std::fs::read(&tmp).unwrap(), b"someone else's");
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
    }

    // --- #413: 接続単位シミュレーション -------------------------------------

    fn sim_payload(name: &str, simulation: Option<bool>) -> PlcConnectionPayload {
        PlcConnectionPayload {
            name: name.to_string(),
            protocol: "modbus-tcp".to_string(),
            enabled: true,
            simulation,
            settings: serde_json::from_value(serde_json::json!({
                "host": "192.168.11.200", "port": 502
            }))
            .unwrap(),
        }
    }

    /// **Tauri 経路**で `simulation: true` が保存・返却され、監査の `detail`
    /// に切替が残る。viewer の変更は `Forbidden`。viewer は範囲外の判定を
    /// 読める。`chronogazer_core::rest` の
    /// `plc_connection_simulation_is_saved_returned_and_audited_over_rest`
    /// と**対になる双子のテスト**（両経路が同じことを主張する）。
    ///
    /// **省略した更新は既存の `true` を保ち**、明示の `false` で `false` に
    /// なる（#417 監査 P2。REST 側の双子のテストと同じ主張）。
    ///
    /// 反証（回帰の検出）: `plc_connections_create_body` の監査を
    /// `json!({ "name", "enabled" })`（#413 の前）に戻すと `detail["simulation"]`
    /// の `assert_eq!` が落ちる。`update_plc_connection` を通さず
    /// `None` を `false` にすると「省略した更新」の `assert!` が落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn plc_connection_simulation_is_saved_returned_and_audited_over_tauri() {
        let state = app_state().await;
        let editor = state
            .services
            .users
            .create_user("editor", "password123", "編集者", Role::Editor)
            .await
            .expect("create_user");
        let viewer = state
            .services
            .users
            .create_user("viewer", "password123", "閲覧者", Role::Viewer)
            .await
            .expect("create_user");

        state.set_session_for_test(Some(DesktopSession::Account(editor)));
        let created = plc_connections_create_body(&state, sim_payload("sim-plc", Some(true)))
            .await
            .expect("editor は作れる");
        assert!(created.simulation, "作成の応答に出る");
        assert!(
            state
                .services
                .plc_connections
                .get(created.id)
                .await
                .expect("get")
                .simulation,
            "保存されている"
        );

        let kept = plc_connections_update_body(&state, created.id, sim_payload("renamed", None))
            .await
            .expect("editor は更新できる");
        assert_eq!(kept.name, "renamed", "他の項目は置き換わる");
        assert!(kept.simulation, "省略した更新で実機に戻った");

        let updated =
            plc_connections_update_body(&state, created.id, sim_payload("renamed", Some(false)))
                .await
                .expect("editor は切り替えられる");
        assert!(!updated.simulation);

        // 明示の切替（false）の後に届いた省略更新は、その切替を取り消さない
        // （UPDATE の時点の値を保つ。REST 側の双子と同じ主張）。
        let after_toggle =
            plc_connections_update_body(&state, created.id, sim_payload("renamed", None))
                .await
                .expect("editor は更新できる");
        assert!(
            !after_toggle.simulation,
            "省略更新が先行する明示の切替を取り消した"
        );

        let missing = plc_connections_update_body(&state, 999_999, sim_payload("x", None)).await;
        assert!(
            matches!(missing, Err(BantoError::NotFound { .. })),
            "存在しない id は従来どおり NotFound: {missing:?}"
        );

        let audit = state
            .services
            .audit
            .list(ListParams::default())
            .await
            .expect("audit list");
        // 並び順に依存しないよう、action ごとに simulation の値を集める。
        let simulations_of = |action: &str| -> Vec<serde_json::Value> {
            let mut values: Vec<serde_json::Value> = audit
                .rows
                .iter()
                .filter(|r| r.action == action && r.resource == "plc_connections")
                .map(|entry| {
                    assert_eq!(entry.origin, "tauri");
                    let detail: serde_json::Value =
                        serde_json::from_str(entry.detail.as_deref().expect("detail"))
                            .expect("JSON");
                    detail["simulation"].clone()
                })
                .collect();
            values.sort_by_key(|v| v.as_bool());
            values
        };
        assert_eq!(simulations_of("create"), vec![serde_json::json!(true)]);
        // 省略した更新（保たれた true）・明示の false・切替後の省略更新（false）。
        assert_eq!(
            simulations_of("update"),
            vec![
                serde_json::json!(false),
                serde_json::json!(false),
                serde_json::json!(true)
            ]
        );

        state.set_session_for_test(Some(DesktopSession::Account(viewer)));
        let denied =
            plc_connections_update_body(&state, created.id, sim_payload("renamed", Some(true)))
                .await;
        assert!(matches!(denied, Err(BantoError::Forbidden)), "{denied:?}");
        assert!(
            !state
                .services
                .plc_connections
                .get(created.id)
                .await
                .expect("get")
                .simulation,
            "拒否された切替は保存されない"
        );
    }

    #[tokio::test]
    async fn drivers_list_is_viewer_readable_over_tauri() {
        let state = app_state().await;
        assert!(drivers_list_body(&state).await.is_err());
        let viewer = state
            .services
            .users
            .create_user("driver-viewer", "password123", "閲覧者", Role::Viewer)
            .await
            .unwrap();
        state.set_session_for_test(Some(DesktopSession::Account(viewer)));
        let catalog = serde_json::to_value(drivers_list_body(&state).await.unwrap()).unwrap();
        assert_eq!(catalog[0]["id"], "slmp");
        assert_eq!(catalog[1]["id"], "modbus-tcp");
        assert!(catalog[0]["settingsSchema"]["fields"].is_array());
    }

    /// #414 段階2: `config_exclusions_list` は viewer 以上で読め（REST の
    /// `GET /api/config-exclusions` と同じ床）、未ログインは拒否する。
    /// 中身（不正なタグが載ること・JSON の形）は同じ関数
    /// （`chronogazer_core::collect::registry_exclusions`）を叩く core 側の
    /// テストと REST の `config_exclusions_are_viewer_readable_and_carry_no_host`
    /// が固定している（このクレートは banto-tags に依存しないので、検証を
    /// くぐった行をここでは作れない）。
    #[tokio::test]
    async fn config_exclusions_list_is_viewer_readable() {
        let state = app_state().await;
        assert!(
            config_exclusions_list_body(&state).await.is_err(),
            "未ログインで読めてしまう"
        );

        let viewer = state
            .services
            .users
            .create_user("viewer", "password123", "閲覧者", Role::Viewer)
            .await
            .expect("create_user");
        state.set_session_for_test(Some(DesktopSession::Account(viewer)));
        assert_eq!(
            config_exclusions_list_body(&state)
                .await
                .expect("viewer は読める"),
            Vec::<ExclusionView>::new()
        );
    }

    // --- #414 段階1: タグのアドレス検査 -----------------------------------

    fn tag_payload(name: &str, collection_group_id: i64, address: &str) -> TagPayload {
        TagPayload {
            name: name.to_string(),
            collection_group_id,
            address: address.to_string(),
            data_type: "i16".to_string(),
            raw_lo: None,
            raw_hi: None,
            eng_lo: None,
            eng_hi: None,
            unit: None,
            decimals: 0,
            threshold_h: None,
            threshold_hh: None,
            threshold_l: None,
            threshold_ll: None,
            enabled: true,
            expected_revision: None,
        }
    }

    fn connection_payload(name: &str, protocol: &str) -> PlcConnectionPayload {
        PlcConnectionPayload {
            name: name.to_string(),
            protocol: protocol.to_string(),
            enabled: true,
            // #417: 省略 = 作成では false、更新では既存の値を保つ。
            simulation: None,
            settings: serde_json::from_value(serde_json::json!({
                "host": "192.168.11.200", "port": 502
            }))
            .unwrap(),
        }
    }

    fn only_field_error(err: BantoError) -> FieldError {
        match err {
            BantoError::Validation { mut field_errors } => {
                assert_eq!(field_errors.len(), 1, "{field_errors:?}");
                field_errors.remove(0)
            }
            other => panic!("検証エラーではない: {other:?}"),
        }
    }

    /// **#525 / #532（Tauri 経路）**: 古い `expectedRevision` の更新は
    /// `expectedRevision` の検証エラー（REST の 409 と同じ中身）で拒否される。
    /// しきい値はタグで受け取らない（#532: 記録計の側の設定）- 値付きの作成は
    /// 断られ、タグの列は空のまま。
    ///
    /// 反証: `tags_update_body` を `state.tags.update` に戻すと、
    /// `is_revision_conflict` が落ちる（`Other` のまま返る）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tag_commands_refuse_thresholds_and_enforce_the_expected_revision() {
        let state = app_state().await;
        let editor = state
            .services
            .users
            .create_user("editor", "password123", "編集者", Role::Editor)
            .await
            .expect("create_user");
        state.set_session_for_test(Some(DesktopSession::Account(editor)));
        let conn = state
            .services
            .plc_connections
            .create_settings(connection_payload("modbus", "modbus-tcp").into_create_input())
            .await
            .expect("create connection");
        let group = state
            .services
            .collection_groups
            .create(
                CollectionGroupPayload {
                    name: "g".to_string(),
                    plc_connection_id: conn.id,
                    period_ms: 1000,
                    enabled: true,
                }
                .into(),
            )
            .await
            .expect("create collection group");

        let payload = tag_payload("t", group.id, "40001");
        let mut with_threshold = payload.clone();
        with_threshold.threshold_h = Some(8.0);
        let err = tags_create_body(&state, with_threshold)
            .await
            .expect_err("しきい値付きのタグが作れてしまった");
        assert_eq!(only_field_error(err).field, "thresholdH");

        let tag = tags_create_body(&state, payload.clone())
            .await
            .expect("create");

        let mut ok = payload.clone();
        ok.unit = Some("kPa".to_string());
        ok.expected_revision = Some(tag.revision);
        let updated = tags_update_body(&state, tag.id, ok).await.expect("update");
        assert_eq!(updated.unit.as_deref(), Some("kPa"));

        // 古い版での更新は食い違いとして拒否され、保存は変わらない。
        let mut stale = payload;
        stale.unit = Some("MPa".to_string());
        stale.expected_revision = Some(tag.revision);
        let err = tags_update_body(&state, tag.id, stale)
            .await
            .expect_err("古い版の更新が通ってしまった");
        assert!(
            chronogazer_core::tag_address::is_revision_conflict(&err),
            "{err:?}"
        );
        assert_eq!(
            state
                .services
                .tags
                .get(tag.id)
                .await
                .unwrap()
                .unit
                .as_deref(),
            Some("kPa")
        );

        // 削除済みのタグへの古い版の更新は NotFound（競合でも汎用エラーでもない）。
        state.services.tags.delete(tag.id).await.expect("delete");
        let mut gone = tag_payload("t", group.id, "40001");
        gone.expected_revision = Some(tag.revision);
        let err = tags_update_body(&state, tag.id, gone)
            .await
            .expect_err("削除済みのタグが更新できてしまった");
        assert!(matches!(err, BantoError::NotFound { .. }), "{err:?}");
    }

    /// **#414 段階1（Tauri 経路）**: REST と同じ検査が、コマンドの本体にも
    /// 入っている（片方だけに書くと、もう片方の経路から通ってしまう）。
    /// タグの作成・更新（所属グループの変更を含む）と接続のプロトコル変更。
    ///
    /// 反証: 3 つの `*_body` から `ensure_*` の呼び出しを消すと、
    /// 3 つの `expect_err` が落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tag_commands_refuse_an_address_the_connection_cannot_read() {
        let state = app_state().await;
        let editor = state
            .services
            .users
            .create_user("editor", "password123", "編集者", Role::Editor)
            .await
            .expect("create_user");
        state.set_session_for_test(Some(DesktopSession::Account(editor)));

        let modbus = state
            .services
            .plc_connections
            .create_settings(connection_payload("modbus", "modbus-tcp").into_create_input())
            .await
            .expect("create modbus connection");
        let slmp = state
            .services
            .plc_connections
            .create_settings(connection_payload("slmp", "slmp").into_create_input())
            .await
            .expect("create slmp connection");
        let mut group_ids = Vec::new();
        for (name, conn) in [("modbus-group", modbus.id), ("slmp-group", slmp.id)] {
            let group = state
                .services
                .collection_groups
                .create(
                    CollectionGroupPayload {
                        name: name.to_string(),
                        plc_connection_id: conn,
                        period_ms: 1000,
                        enabled: true,
                    }
                    .into(),
                )
                .await
                .expect("create collection group");
            group_ids.push(group.id);
        }
        let (modbus_group, slmp_group) = (group_ids[0], group_ids[1]);

        // 作成: Modbus の下の D3000 は `address` で拒否、40001 は通る。
        let err = tags_create_body(&state, tag_payload("melsec", modbus_group, "D3000"))
            .await
            .expect_err("Modbus の下の D3000 が保存できてしまった");
        assert_eq!(only_field_error(err).field, "address");
        let tag = tags_create_body(&state, tag_payload("modbus", modbus_group, "40001"))
            .await
            .expect("Modbus の下の 40001 は保存できること");

        // 更新で SLMP のグループへ移す: 40001 は SLMP では読めないので拒否。
        let err = tags_update_body(&state, tag.id, tag_payload("modbus", slmp_group, "40001"))
            .await
            .expect_err("SLMP のグループへ 40001 のまま移せてしまった");
        assert_eq!(only_field_error(err).field, "address");
        // アドレスも直して移すなら通る。
        tags_update_body(&state, tag.id, tag_payload("modbus", slmp_group, "D100"))
            .await
            .expect("アドレスを直して移すのは通ること");

        // 接続のプロトコル変更: SLMP の下に D100 があるので Modbus へは変えられない。
        let err =
            plc_connections_update_body(&state, slmp.id, connection_payload("slmp", "modbus-tcp"))
                .await
                .expect_err("配下のタグが読めなくなるプロトコル変更が通ってしまった");
        let field_error = only_field_error(err);
        assert_eq!(field_error.field, "protocol");
        assert!(
            field_error.message.contains("「modbus」（D100:"),
            "どのタグが妨げているかが分からない: {}",
            field_error.message
        );
        // プロトコルを変えない更新（名前の変更）は通る。
        plc_connections_update_body(&state, slmp.id, connection_payload("slmp-renamed", "slmp"))
            .await
            .expect("プロトコルを変えない更新は通ること");
    }

    /// **#414 段階1（Tauri 経路、グループの接続変更）**: 配下のタグが新しい
    /// 接続のプロトコルで読めなくなる移動は `plcConnectionId` で拒否され、
    /// 同じプロトコルの接続への移動は通り、存在しない接続は従来どおり
    /// `CollectionGroupService` 自身のエラー（「指定されたPLC接続が見つかり
    /// ません」）になる。
    ///
    /// 登録簿モードの `CollectionGroupService` が移動先のドライバで再検査する。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn group_update_refuses_a_move_that_leaves_tags_unreadable() {
        let state = app_state().await;
        let editor = state
            .services
            .users
            .create_user("editor", "password123", "編集者", Role::Editor)
            .await
            .expect("create_user");
        state.set_session_for_test(Some(DesktopSession::Account(editor)));

        let mut ids = Vec::new();
        for (name, protocol) in [
            ("modbus", "modbus-tcp"),
            ("modbus2", "modbus-tcp"),
            ("slmp", "slmp"),
        ] {
            let conn = state
                .services
                .plc_connections
                .create_settings(connection_payload(name, protocol).into_create_input())
                .await
                .expect("create connection");
            ids.push(conn.id);
        }
        let (modbus, modbus2, slmp) = (ids[0], ids[1], ids[2]);
        let group_payload = |plc_connection_id: i64| CollectionGroupPayload {
            name: "group".to_string(),
            plc_connection_id,
            period_ms: 1000,
            enabled: true,
        };
        let group = state
            .services
            .collection_groups
            .create(group_payload(modbus).into())
            .await
            .expect("create collection group");
        // 無効なタグも調べる対象。
        let mut disabled = tag_payload("modbus-tag", group.id, "40001");
        disabled.enabled = false;
        tags_create_body(&state, disabled)
            .await
            .expect("Modbus の下の 40001 は保存できること");

        // SLMP の接続へ移す: 40001 が読めなくなるので拒否、保存もされない。
        let err = collection_groups_update_body(&state, group.id, group_payload(slmp))
            .await
            .expect_err("タグが読めなくなるグループの移動が通ってしまった");
        let field_error = only_field_error(err);
        assert_eq!(field_error.field, "plcConnectionId");
        assert!(
            field_error.message.contains("「modbus-tag」（400001")
                && field_error.message.contains("slmp"),
            "どのタグが妨げているかが分からない: {}",
            field_error.message
        );
        let unchanged = state
            .services
            .collection_groups
            .get(group.id)
            .await
            .expect("get group");
        assert_eq!(unchanged.plc_connection_id, modbus);

        // 同じプロトコルの接続への移動は通る。
        let moved = collection_groups_update_body(&state, group.id, group_payload(modbus2))
            .await
            .expect("同じプロトコルの接続への移動は通ること");
        assert_eq!(moved.plc_connection_id, modbus2);

        // 存在しない接続は従来どおり CollectionGroupService のエラー。
        let field_error = only_field_error(
            collection_groups_update_body(&state, group.id, group_payload(9999))
                .await
                .expect_err("存在しない接続への移動が通ってしまった"),
        );
        assert_eq!(field_error.field, "plcConnectionId");
        assert_eq!(field_error.message, "指定されたPLC接続が見つかりません");
    }

    /// **#418 オーナーレビュー P2 の回帰固定（Tauri 経路）**: 検査より前に
    /// 保存された不正タグを、読む場所を変えずに無効化するだけの更新は通り、
    /// 保存され、その後の `build_config` が成功して正常なタグだけが残る。
    /// アドレスを直さずに再有効化すると、引き続き拒否される。
    ///
    /// 登録簿モードの `TagService` は、読む場所を変えない無効化では再検査しない。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disabling_a_legacy_bad_tag_is_allowed_and_reenabling_is_refused() {
        let state = app_state().await;
        let editor = state
            .services
            .users
            .create_user("editor", "password123", "編集者", Role::Editor)
            .await
            .expect("create_user");
        state.set_session_for_test(Some(DesktopSession::Account(editor)));

        let conn = state
            .services
            .plc_connections
            .create_settings(connection_payload("modbus", "modbus-tcp").into_create_input())
            .await
            .expect("create connection");
        let group = state
            .services
            .collection_groups
            .create(
                CollectionGroupPayload {
                    name: "group".to_string(),
                    plc_connection_id: conn.id,
                    period_ms: 1000,
                    enabled: true,
                }
                .into(),
            )
            .await
            .expect("create collection group");
        // 正常なタグと、検査より前に保存された不正なタグ（既存データ）。
        state
            .services
            .tags
            .create(tag_payload("good", group.id, "40001").into())
            .await
            .expect("create good tag");
        let legacy = TagService::new(state.services.pool.clone())
            .create(tag_payload("legacy", group.id, "D3000").into())
            .await
            .expect("create legacy tag");
        assert!(
            banto_collect::build_config(&state.services.pool, &EngineConfig::builtin_drivers())
                .await
                .is_err(),
            "前提が崩れている: 不正タグがあるのに build_config が通る"
        );

        // 無効化するだけの更新は通り、保存される。
        let mut disable = tag_payload("legacy", group.id, "D3000");
        disable.enabled = false;
        tags_update_body(&state, legacy.id, disable)
            .await
            .expect("無効化だけの更新が拒否された");
        assert!(!state.services.tags.get(legacy.id).await.unwrap().enabled);

        // その後の build_config は成功し、正常なタグだけが収集対象に残る。
        let config =
            banto_collect::build_config(&state.services.pool, &EngineConfig::builtin_drivers())
                .await
                .expect("不正タグを無効化した後は build_config が通ること");
        assert_eq!(config.tag_count(), 1);

        // アドレスを直さずに再有効化すると、引き続き拒否される。
        let err = tags_update_body(&state, legacy.id, tag_payload("legacy", group.id, "D3000"))
            .await
            .expect_err("アドレスを直さない再有効化が通った");
        assert_eq!(only_field_error(err).field, "address");
        assert!(!state.services.tags.get(legacy.id).await.unwrap().enabled);
    }

    // --- banto v1.7.0 #204: session revocation (Tauri + REST) ---------------

    /// What was changed about the target account.
    #[derive(Debug, Clone, Copy)]
    enum AccountChange {
        Delete,
        Demote,
        PasswordChange,
        PasswordReset,
    }

    /// Which transport made the change.
    #[derive(Debug, Clone, Copy)]
    enum Via {
        Tauri,
        Rest,
    }

    /// Everyone's sessions before the change. `admin`'s `rest_auth` is "the
    /// LAN server" every REST token below lives in; the other `AppState`s
    /// stand for other desktop windows/processes on the same DB.
    struct Sessions {
        admin: AppState,
        /// The target's desktop session that makes its own password change
        /// (`Via::Tauri` + `PasswordChange`); an ordinary target session
        /// otherwise.
        alice: AppState,
        /// Another desktop session of the target ("別の端末").
        alice_other: AppState,
        /// A bystander's desktop session.
        bob: AppState,
        router: axum::Router,
        admin_rest: String,
        alice_rest: String,
        alice_rest_remember: String,
        /// The target's REST session that makes its own password change
        /// (`Via::Rest` + `PasswordChange`); an ordinary one otherwise.
        alice_self_rest: String,
        bob_rest: String,
        alice_id: i64,
        _pool: chronogazer_core::db::DbPool,
    }

    async fn desktop_login(pool: &chronogazer_core::db::DbPool, username: &str) -> AppState {
        let state = app_state_on(pool.clone()).await;
        let identity = state
            .services
            .users
            .verify(username, "password123")
            .await
            .unwrap()
            .expect("verify");
        state.set_session_for_test(Some(DesktopSession::Account(identity)));
        state
    }

    async fn rest_login(auth: &AuthState, username: &str, remember: bool) -> String {
        match auth
            .login_rate_limited(None, username, "password123", remember)
            .await
        {
            banto_server::LoginOutcome::Success(token) => token,
            other => panic!("REST login for {username} failed: {other:?}"),
        }
    }

    fn router_for(state: &AppState) -> axum::Router {
        chronogazer_core::rest::api_router(
            state.services.users.clone(),
            state.services.settings.clone(),
            state.services.audit.clone(),
            state.services.backup.clone(),
            state.services.plc_connections.clone(),
            state.services.collection_groups.clone(),
            state.services.tags.clone(),
            state.services.collect.clone(),
            display_groups_service(state),
            state.services.rest_auth.clone(),
            state.services.events.clone(),
            chronogazer_core::rest::HostAccess::closed(),
        )
    }

    fn rest_request(
        method: &str,
        path: &str,
        token: &str,
        body: Option<serde_json::Value>,
    ) -> axum::http::Request<axum::body::Body> {
        let builder = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("X-Banto-Client", "banto")
            .header("Authorization", format!("Bearer {token}"));
        match body {
            Some(body) => builder
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body.to_string()))
                .unwrap(),
            None => builder.body(axum::body::Body::empty()).unwrap(),
        }
    }

    async fn rest_status(
        router: &axum::Router,
        request: axum::http::Request<axum::body::Body>,
    ) -> axum::http::StatusCode {
        use tower::ServiceExt;
        router.clone().oneshot(request).await.unwrap().status()
    }

    /// A protected route any role may read (viewer+).
    async fn rest_can_read(router: &axum::Router, token: &str) -> axum::http::StatusCode {
        rest_status(router, rest_request("GET", "/api/tags", token, None)).await
    }

    async fn sessions() -> Sessions {
        let pool = chronogazer_core::db::init_db_memory()
            .await
            .expect("init_db_memory");
        let users = UsersService::new(Db::Sqlite(pool.clone()));
        users
            .create_user(
                "testadmin",
                "password123",
                "管理者",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        let alice = users
            .create_user("alice", "password123", "Alice", Role::Editor)
            .await
            .unwrap();
        users
            .create_user("bob", "password123", "Bob", Role::Editor)
            .await
            .unwrap();

        let admin = desktop_login(&pool, "testadmin").await;
        let router = router_for(&admin);
        let admin_rest = rest_login(&admin.services.rest_auth, "testadmin", false).await;
        let alice_rest = rest_login(&admin.services.rest_auth, "alice", false).await;
        let alice_rest_remember = rest_login(&admin.services.rest_auth, "alice", true).await;
        let alice_self_rest = rest_login(&admin.services.rest_auth, "alice", false).await;
        let bob_rest = rest_login(&admin.services.rest_auth, "bob", true).await;
        Sessions {
            alice: desktop_login(&pool, "alice").await,
            alice_other: desktop_login(&pool, "alice").await,
            bob: desktop_login(&pool, "bob").await,
            admin,
            router,
            admin_rest,
            alice_rest,
            alice_rest_remember,
            alice_self_rest,
            bob_rest,
            alice_id: alice.id,
            _pool: pool,
        }
    }

    async fn apply_change(s: &Sessions, change: AccountChange, via: Via) {
        let id = s.alice_id;
        match (change, via) {
            (AccountChange::Delete, Via::Tauri) => {
                users_delete_body(&s.admin, id).await.unwrap();
            }
            (AccountChange::Demote, Via::Tauri) => {
                users_update_body(&s.admin, id, "Alice", Role::Viewer)
                    .await
                    .unwrap();
            }
            (AccountChange::PasswordReset, Via::Tauri) => {
                users_reset_password_body(&s.admin, id, "reset-password1")
                    .await
                    .unwrap();
            }
            (AccountChange::PasswordChange, Via::Tauri) => {
                change_own_password(&s.alice, "password123", "changed-password1")
                    .await
                    .unwrap();
            }
            (AccountChange::Delete, Via::Rest) => {
                let status = rest_status(
                    &s.router,
                    rest_request("DELETE", &format!("/api/users/{id}"), &s.admin_rest, None),
                )
                .await;
                assert_eq!(status, axum::http::StatusCode::NO_CONTENT);
            }
            (AccountChange::Demote, Via::Rest) => {
                let status = rest_status(
                    &s.router,
                    rest_request(
                        "PUT",
                        &format!("/api/users/{id}"),
                        &s.admin_rest,
                        Some(serde_json::json!({ "displayName": "Alice", "role": "viewer" })),
                    ),
                )
                .await;
                assert_eq!(status, axum::http::StatusCode::OK);
            }
            (AccountChange::PasswordReset, Via::Rest) => {
                let status = rest_status(
                    &s.router,
                    rest_request(
                        "POST",
                        &format!("/api/users/{id}/reset-password"),
                        &s.admin_rest,
                        Some(serde_json::json!({ "newPassword": "reset-password1" })),
                    ),
                )
                .await;
                assert_eq!(status, axum::http::StatusCode::OK);
            }
            (AccountChange::PasswordChange, Via::Rest) => {
                let status = rest_status(
                    &s.router,
                    rest_request(
                        "POST",
                        "/api/auth/change-password",
                        &s.alice_self_rest,
                        Some(serde_json::json!({
                            "currentPassword": "password123",
                            "newPassword": "changed-password1",
                        })),
                    ),
                )
                .await;
                assert_eq!(status, axum::http::StatusCode::OK);
            }
        }
    }

    /// Is the desktop session still accepted by a protected command?
    async fn desktop_allowed(state: &AppState) -> Result<(), BantoError> {
        require_role(state, Role::Viewer, "test").await.map(|_| ())
    }

    /// banto v1.7.0 #204 completion table: for each change (delete, demote,
    /// password change, password reset) made over EACH transport, every
    /// session the target held elsewhere - a normal REST token, a
    /// "Remember me" REST token, and other desktop sessions - is refused by
    /// protected routes/commands, while the bystander's and the acting
    /// admin's sessions are untouched, and the session that changed its OWN
    /// password keeps working.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn account_changes_end_the_accounts_other_sessions_on_both_transports() {
        use axum::http::StatusCode;
        for change in [
            AccountChange::Delete,
            AccountChange::Demote,
            AccountChange::PasswordChange,
            AccountChange::PasswordReset,
        ] {
            for via in [Via::Tauri, Via::Rest] {
                let case = format!("{change:?} via {via:?}");
                let s = sessions().await;
                // Precondition: every session works before the change.
                for token in [
                    &s.alice_rest,
                    &s.alice_rest_remember,
                    &s.alice_self_rest,
                    &s.bob_rest,
                ] {
                    assert_eq!(
                        rest_can_read(&s.router, token).await,
                        StatusCode::OK,
                        "{case}"
                    );
                }
                desktop_allowed(&s.alice).await.unwrap();
                desktop_allowed(&s.alice_other).await.unwrap();

                apply_change(&s, change, via).await;

                let self_change = matches!(change, AccountChange::PasswordChange);
                // The target's other sessions end - REST (normal and
                // Remember me) and desktop.
                assert_eq!(
                    rest_can_read(&s.router, &s.alice_rest).await,
                    StatusCode::UNAUTHORIZED,
                    "{case}: normal REST session"
                );
                assert_eq!(
                    rest_can_read(&s.router, &s.alice_rest_remember).await,
                    StatusCode::UNAUTHORIZED,
                    "{case}: Remember me REST session"
                );
                assert!(
                    matches!(
                        desktop_allowed(&s.alice_other).await,
                        Err(BantoError::Unauthorized)
                    ),
                    "{case}: other desktop session"
                );
                assert!(
                    s.alice_other.auth.lock().unwrap().session.is_none(),
                    "{case}: the ended desktop session is cleared"
                );
                // The session that changed its own password stays; for every
                // other change the target's sessions all end.
                let alice_self_rest = rest_can_read(&s.router, &s.alice_self_rest).await;
                let alice_desktop = desktop_allowed(&s.alice).await;
                match (change, via) {
                    (AccountChange::PasswordChange, Via::Rest) => {
                        assert_eq!(alice_self_rest, StatusCode::OK, "{case}: changer (REST)");
                        assert!(
                            matches!(alice_desktop, Err(BantoError::Unauthorized)),
                            "{case}"
                        );
                    }
                    (AccountChange::PasswordChange, Via::Tauri) => {
                        assert!(alice_desktop.is_ok(), "{case}: changer (desktop)");
                        assert_eq!(alice_self_rest, StatusCode::UNAUTHORIZED, "{case}");
                    }
                    _ => {
                        assert!(!self_change);
                        assert_eq!(alice_self_rest, StatusCode::UNAUTHORIZED, "{case}");
                        assert!(
                            matches!(alice_desktop, Err(BantoError::Unauthorized)),
                            "{case}"
                        );
                    }
                }
                // Untouched accounts keep their sessions.
                assert_eq!(
                    rest_can_read(&s.router, &s.bob_rest).await,
                    StatusCode::OK,
                    "{case}: bystander REST"
                );
                desktop_allowed(&s.bob)
                    .await
                    .unwrap_or_else(|err| panic!("{case}: bystander desktop: {err:?}"));
                assert_eq!(
                    rest_status(
                        &s.router,
                        rest_request("GET", "/api/users", &s.admin_rest, None)
                    )
                    .await,
                    StatusCode::OK,
                    "{case}: acting admin REST"
                );
                require_role(&s.admin, Role::Admin, "test")
                    .await
                    .unwrap_or_else(|err| panic!("{case}: acting admin desktop: {err:?}"));
            }
        }
    }

    /// #204: a demoted account that logs in again is authorized with its NEW
    /// role (the re-read row), on both transports - the fresh session is not
    /// ended, and an admin-only command/route is now refused as `Forbidden`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_fresh_session_after_a_demotion_uses_the_new_role() {
        let s = sessions().await;
        apply_change(&s, AccountChange::Demote, Via::Tauri).await;
        let again = desktop_login(&s._pool, "alice").await;
        assert_eq!(
            require_role(&again, Role::Viewer, "test")
                .await
                .unwrap()
                .role,
            Role::Viewer
        );
        assert!(matches!(
            require_role(&again, Role::Editor, "test").await,
            Err(BantoError::Forbidden)
        ));
        let token = rest_login(&s.admin.services.rest_auth, "alice", false).await;
        assert_eq!(
            rest_can_read(&s.router, &token).await,
            axum::http::StatusCode::OK
        );
    }

    /// #204: when the DB cannot answer the re-check, the command fails but
    /// the session is KEPT (a DB hiccup must not log anyone out), on both
    /// transports; it works again once the DB answers.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_recheck_fails_the_request_but_keeps_the_session() {
        let s = sessions().await;
        sqlx_rename_users(&s._pool, "users", "users_away").await;

        let err = desktop_allowed(&s.alice).await.expect_err("DB is gone");
        assert!(
            !matches!(err, BantoError::Unauthorized),
            "a DB failure is not 'logged out': {err:?}"
        );
        assert!(
            s.alice.auth.lock().unwrap().session.is_some(),
            "session kept"
        );
        assert!(
            s.admin
                .services
                .rest_auth
                .authenticate(&s.alice_rest)
                .await
                .is_err(),
            "REST re-check fails too"
        );
        assert_eq!(
            rest_can_read(&s.router, &s.alice_rest).await,
            axum::http::StatusCode::INTERNAL_SERVER_ERROR
        );

        sqlx_rename_users(&s._pool, "users_away", "users").await;
        desktop_allowed(&s.alice).await.expect("session resumes");
        assert_eq!(
            rest_can_read(&s.router, &s.alice_rest).await,
            axum::http::StatusCode::OK
        );
    }

    /// Make the `users` table unreadable (and readable again) - the
    /// simplest way to have the account store fail the re-check.
    async fn sqlx_rename_users(pool: &chronogazer_core::db::DbPool, from: &str, to: &str) {
        let sql = match (from, to) {
            ("users", "users_away") => "ALTER TABLE users RENAME TO users_away",
            ("users_away", "users") => "ALTER TABLE users_away RENAME TO users",
            _ => unreachable!(),
        };
        sqlx::query(sql).execute(pool).await.unwrap();
    }

    /// #204 + spec M11: the auth-disabled-mode ("認証なしのローカルモード")
    /// synthetic session is valid only while the mode is ON. Turning it OFF
    /// ends the session on the next command (the login screen takes over),
    /// and the synthetic session can never change a real account's password.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_auth_disabled_session_ends_when_the_mode_is_turned_off() {
        let state = app_state().await;
        let mut config = state.services.settings.auth_config().await.unwrap();
        config.disabled = true;
        config.disabled_role = Role::Editor;
        state
            .services
            .settings
            .set_auth_config(&config)
            .await
            .unwrap();
        state.set_session_for_test(Some(DesktopSession::AuthDisabledLocal(UserIdentity {
            id: LOCAL_SESSION_ID,
            username: "local".to_string(),
            display_name: "ローカルユーザー".to_string(),
            role: Role::Editor,
            auth_epoch: 0,
            account_uid: None,
        })));
        assert_eq!(
            require_role(&state, Role::Editor, "test")
                .await
                .unwrap()
                .role,
            Role::Editor
        );
        assert!(matches!(
            change_own_password(&state, "x", "new-password1").await,
            Err(BantoError::Forbidden)
        ));

        // banto v8（ADR-0034 §6）: ログイン必須へ戻すには管理者のアカウントが要る。
        state
            .services
            .users
            .create_user("keeper", "password123", "管理者", Role::Admin)
            .await
            .expect("create admin");
        config.disabled = false;
        state
            .services
            .settings
            .set_auth_config(&config)
            .await
            .unwrap();
        assert!(matches!(
            require_role(&state, Role::Viewer, "test").await,
            Err(BantoError::Unauthorized)
        ));
        assert!(
            state.auth.lock().unwrap().session.is_none(),
            "session cleared"
        );
    }

    // --- banto v2.0.0 移行: 認証コマンドの監査（admin-template から移植） ---

    /// [`save_auth_config`]'s normal (non-escape-hatch) path records a
    /// `settings_change`/`settings` entry attributed to the admin, with an
    /// `{authDisabled}` detail (banto M-review 2026-08 M-5).
    #[tokio::test]
    async fn auth_config_apply_is_recorded_as_settings_change() {
        let state = app_state().await;
        let admin = state
            .services
            .users
            .create_user(
                "testadmin",
                "password123",
                "管理者",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .expect("setup_first_user");
        state.set_session_for_test(Some(DesktopSession::Account(admin)));

        auth_config_apply_body(&state, true, "viewer")
            .await
            .expect("auth_config_apply should succeed");

        let audit = state
            .services
            .audit
            .list(ListParams::default())
            .await
            .expect("audit list");
        let entry = audit
            .rows
            .iter()
            .find(|r| r.action == "settings_change" && r.resource == "settings")
            .unwrap_or_else(|| panic!("expected a settings_change entry, got {:?}", audit.rows));
        assert_eq!(entry.actor_username.as_deref(), Some("testadmin"));
        assert_eq!(entry.actor_role.as_deref(), Some("admin"));
        assert_eq!(entry.entity_id, None);
        assert_eq!(entry.origin, "tauri");
        assert_eq!(entry.result, "ok");
        let detail: serde_json::Value =
            serde_json::from_str(entry.detail.as_deref().expect("detail present"))
                .expect("detail is json");
        assert_eq!(detail, serde_json::json!({ "authDisabled": true }));
    }

    /// [`autologin_enable_body`] records a `settings_change`/`settings` entry
    /// with an `{autologinEnabled,username}` detail (banto M-review 2026-08 M-5).
    /// Installs the in-memory keyring first so `keyring_store::set_password`
    /// does not hit the OS secret service on a headless CI runner (the Linux
    /// leg has no D-Bus/secret-service).
    #[tokio::test]
    async fn autologin_enable_is_recorded_as_settings_change() {
        keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
        let state = app_state().await;
        let admin = state
            .services
            .users
            .create_user(
                "testadmin",
                "password123",
                "管理者",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .expect("setup_first_user");
        state.set_session_for_test(Some(DesktopSession::Account(admin)));

        autologin_enable_body(&state, "testadmin", "password123")
            .await
            .expect("autologin_enable should succeed");

        let audit = state
            .services
            .audit
            .list(ListParams::default())
            .await
            .expect("audit list");
        let entry = audit
            .rows
            .iter()
            .find(|r| r.action == "settings_change" && r.resource == "settings")
            .unwrap_or_else(|| panic!("expected a settings_change entry, got {:?}", audit.rows));
        assert_eq!(entry.actor_username.as_deref(), Some("testadmin"));
        assert_eq!(entry.entity_id, None);
        assert_eq!(entry.result, "ok");
        let detail: serde_json::Value =
            serde_json::from_str(entry.detail.as_deref().expect("detail present"))
                .expect("detail is json");
        assert_eq!(
            detail,
            serde_json::json!({ "autologinEnabled": true, "username": "testadmin" })
        );
    }

    /// [`autologin_disable_body`] records a `settings_change`/`settings` entry
    /// with an `{autologinEnabled:false}` detail (banto M-review 2026-08 M-5). No
    /// keyring is touched: with `autologin_username` unset the delete is
    /// skipped.
    #[tokio::test]
    async fn autologin_disable_is_recorded_as_settings_change() {
        let state = app_state().await;
        let admin = state
            .services
            .users
            .create_user(
                "testadmin",
                "password123",
                "管理者",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .expect("setup_first_user");
        state.set_session_for_test(Some(DesktopSession::Account(admin)));

        autologin_disable_body(&state)
            .await
            .expect("autologin_disable should succeed");

        let audit = state
            .services
            .audit
            .list(ListParams::default())
            .await
            .expect("audit list");
        let entry = audit
            .rows
            .iter()
            .find(|r| r.action == "settings_change" && r.resource == "settings")
            .unwrap_or_else(|| panic!("expected a settings_change entry, got {:?}", audit.rows));
        assert_eq!(entry.actor_username.as_deref(), Some("testadmin"));
        assert_eq!(entry.entity_id, None);
        assert_eq!(entry.result, "ok");
        let detail: serde_json::Value =
            serde_json::from_str(entry.detail.as_deref().expect("detail present"))
                .expect("detail is json");
        assert_eq!(detail, serde_json::json!({ "autologinEnabled": false }));
    }

    // --- banto #260: the session slot's seq and compare-and-set ------------
    //
    // docs/design/session-controller-design.md §4.3/§8.3: the command BODIES are
    // driven with their slow `.await` (verify / first-user setup / auth-mode
    // read) held at an injected gate, so the completion order is fixed by
    // the test, not by the scheduler.

    use tokio::sync::oneshot;

    const SLOT_PASSWORD: &str = "password123";

    /// The test's end of a one-shot gate: `entered` resolves once the held
    /// command reached the injected `.await`; sending on `release` lets it
    /// continue.
    struct Hold {
        entered: oneshot::Receiver<()>,
        release: oneshot::Sender<()>,
    }

    type GateSlot = Arc<Mutex<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>>;

    fn gate() -> (GateSlot, Hold) {
        let (entered_tx, entered_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        (
            Arc::new(Mutex::new(Some((entered_tx, release_rx)))),
            Hold {
                entered: entered_rx,
                release: release_tx,
            },
        )
    }

    /// The FIRST caller through `gate` stops here until released; later
    /// callers pass straight through.
    async fn pass_gate(gate: &GateSlot) {
        let taken = gate.lock().expect("gate mutex").take();
        if let Some((entered, release)) = taken {
            let _ = entered.send(());
            let _ = release.await;
        }
    }

    /// Hold the first `auth_login` verification of `state`.
    fn hold_verify(state: &mut AppState) -> Hold {
        let (slot, hold) = gate();
        let users = state.services.users.clone();
        state.auth_io.verify = Arc::new(move |username, password| {
            let slot = slot.clone();
            let users = users.clone();
            Box::pin(async move {
                pass_gate(&slot).await;
                users.verify(&username, &password).await
            })
        });
        hold
    }

    /// Hold the first `auth_logout` auth-mode read of `state`.
    fn hold_auth_mode(state: &mut AppState) -> Hold {
        let (slot, hold) = gate();
        let settings = state.services.settings.clone();
        state.auth_io.auth_mode = Arc::new(move || {
            let slot = slot.clone();
            let settings = settings.clone();
            Box::pin(async move {
                pass_gate(&slot).await;
                settings.auth_config().await
            })
        });
        hold
    }

    /// Hold the `nth` (1-based) auth-mode read of `state` - whichever command
    /// makes it - either before the settings read (`after_read: false`, the
    /// held read sees what is stored when it is released) or after it
    /// (`true`, the held command carries the value read BEFORE the hold).
    fn hold_auth_mode_call(state: &mut AppState, nth: usize, after_read: bool) -> Hold {
        let (slot, hold) = gate();
        let settings = state.services.settings.clone();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        state.auth_io.auth_mode = Arc::new(move || {
            let (slot, settings, calls) = (slot.clone(), settings.clone(), calls.clone());
            Box::pin(async move {
                let this = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                if this != nth {
                    return settings.auth_config().await;
                }
                if after_read {
                    let config = settings.auth_config().await;
                    pass_gate(&slot).await;
                    config
                } else {
                    pass_gate(&slot).await;
                    settings.auth_config().await
                }
            })
        });
        hold
    }

    fn is_local(session: &Option<DesktopSession>) -> bool {
        matches!(session, Some(DesktopSession::AuthDisabledLocal(user)) if user.username == "local")
    }

    async fn audit_action_count(state: &AppState, action: &str) -> usize {
        state
            .services
            .audit
            .list(ListParams::default())
            .await
            .expect("audit list")
            .rows
            .iter()
            .filter(|row| row.action == action)
            .count()
    }

    /// Poll `$fut` until the command reaches its gate (it must not finish
    /// first).
    macro_rules! run_until_held {
        ($fut:expr, $hold:expr) => {{
            tokio::select! {
                biased;
                out = &mut $fut => panic!("finished before reaching the gate: {out:?}"),
                _ = &mut $hold.entered => {}
            }
        }};
    }

    fn is_account(session: &Option<DesktopSession>, username: &str) -> bool {
        matches!(session, Some(DesktopSession::Account(user)) if user.username == username)
    }

    /// admin-template のテストが「BOOTSTRAP WINDOW」（アカウント 0 件・
    /// セッションなしの `auth_config_apply`）で認証なしモードを入れている箇所の
    /// 置き換え。ChronoGazer にはその経路が無い（`auth_config_apply_body` の
    /// doc）ので、管理者アカウント `admin` を作ってそのセッションから入れる。
    /// 結果は同じ `Local(role)` だが、監査には `logout`（管理者の、reason
    /// `auth_disabled`。S-94 の付け替え）が 1 件増える。
    async fn enable_local_from_an_admin_session(state: &AppState, role: &str) {
        let admin = state
            .services
            .users
            .create_user(
                "testadmin",
                SLOT_PASSWORD,
                "Admin",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .expect("setup_first_user");
        state.set_session_for_test(Some(DesktopSession::Account(admin)));
        auth_config_apply_body(state, true, role)
            .await
            .expect("enable auth-disabled mode from the admin's session");
        assert!(is_local(&read_slot(state).0));
    }

    /// S-16: a login whose verification is overtaken by a completed logout
    /// must not revive a session (design §1.3 order 1).
    #[tokio::test]
    async fn s16_a_slow_login_does_not_undo_a_completed_logout() {
        let mut state = app_state().await;
        state
            .services
            .users
            .create_user(
                "b",
                SLOT_PASSWORD,
                "B",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        let mut hold = hold_verify(&mut state);

        let login = login_body(&state, "b".to_string(), SLOT_PASSWORD.to_string());
        tokio::pin!(login);
        run_until_held!(login, hold);

        let logout = logout_body(&state).await.expect("logout");
        assert_eq!(logout.seq, 1, "a logout of no session still advances seq");
        hold.release.send(()).unwrap();
        let result = login.await.expect("login");

        assert!(!result.success);
        assert!(result.superseded);
        assert_eq!(result.seq, 1);
        assert_eq!(read_slot(&state), (None, 1));
        assert_eq!(audit_action_count(&state, "login").await, 1, "verified");
        assert_eq!(audit_action_count(&state, "logout").await, 0);
    }

    /// S-16 (wiring): the login must compare against the seq read BEFORE its
    /// first `.await` - any seq advance while it is held makes it superseded.
    #[tokio::test]
    async fn s16_login_reads_seq_before_its_first_await() {
        let mut state = app_state().await;
        state
            .services
            .users
            .create_user(
                "b",
                SLOT_PASSWORD,
                "B",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        let mut hold = hold_verify(&mut state);

        let login = login_body(&state, "b".to_string(), SLOT_PASSWORD.to_string());
        tokio::pin!(login);
        run_until_held!(login, hold);

        let (_, seq) = read_slot(&state);
        assert_eq!(cas_session(&state, seq, None), (true, seq + 1));
        hold.release.send(()).unwrap();
        let result = login.await.expect("login");

        assert!(result.superseded);
        assert_eq!(read_slot(&state), (None, seq + 1));
    }

    /// S-16 (control): the same login with nothing in between installs the
    /// session and advances seq; a failed login leaves the slot alone.
    #[tokio::test]
    async fn s16_an_uncontested_login_installs_and_advances_seq() {
        let state = app_state().await;
        state
            .services
            .users
            .create_user(
                "b",
                SLOT_PASSWORD,
                "B",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();

        let result = login_body(&state, "b".to_string(), SLOT_PASSWORD.to_string())
            .await
            .expect("login");

        assert!(result.success);
        assert!(!result.superseded);
        assert_eq!(result.seq, 1);
        let (session, seq) = read_slot(&state);
        assert_eq!(seq, 1);
        assert!(is_account(&session, "b"));

        let failed = login_body(&state, "b".to_string(), "wrong-password".to_string())
            .await
            .expect("login");
        assert!(!failed.success);
        assert!(!failed.superseded);
        assert_eq!(failed.seq, 1, "a failed login does not touch the slot");
    }

    /// S-17: a logout whose settings read is overtaken by a completed login
    /// must not clear that login's session, and records no `logout`.
    #[tokio::test]
    async fn s17_a_slow_logout_does_not_clear_a_later_login() {
        let mut state = app_state().await;
        state
            .services
            .users
            .create_user(
                "b",
                SLOT_PASSWORD,
                "B",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        let mut hold = hold_auth_mode(&mut state);

        let logout = logout_body(&state);
        tokio::pin!(logout);
        run_until_held!(logout, hold);

        let login = login_body(&state, "b".to_string(), SLOT_PASSWORD.to_string())
            .await
            .expect("login");
        assert!(login.success);
        hold.release.send(()).unwrap();
        let result = logout.await.expect("logout");

        assert_eq!(
            result.seq, login.seq,
            "the overtaken logout changes nothing"
        );
        let (session, seq) = read_slot(&state);
        assert_eq!(seq, login.seq);
        assert!(is_account(&session, "b"));
        assert_eq!(audit_action_count(&state, "logout").await, 0);
    }

    /// S-17 (wiring): the logout compares against the seq read before its
    /// first `.await` - a re-bind while it is held (even to the same
    /// account) keeps the session.
    #[tokio::test]
    async fn s17_logout_reads_seq_before_its_first_await() {
        let mut state = app_state().await;
        let a = state
            .services
            .users
            .create_user(
                "a",
                SLOT_PASSWORD,
                "A",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        state.set_session_for_test(Some(DesktopSession::Account(a.clone())));
        let mut hold = hold_auth_mode(&mut state);

        let logout = logout_body(&state);
        tokio::pin!(logout);
        run_until_held!(logout, hold);

        let (_, seq) = read_slot(&state);
        let rebound = Some(DesktopSession::Account(a));
        assert_eq!(cas_session(&state, seq, rebound.clone()), (true, seq + 1));
        hold.release.send(()).unwrap();
        let result = logout.await.expect("logout");

        assert_eq!(result.seq, seq + 1);
        assert_eq!(read_slot(&state), (rebound, seq + 1));
    }

    /// S-17 (control): an uncontested logout clears, advances seq, and is
    /// audited.
    #[tokio::test]
    async fn s17_an_uncontested_logout_clears_and_advances_seq() {
        let state = app_state().await;
        let a = state
            .services
            .users
            .create_user(
                "a",
                SLOT_PASSWORD,
                "A",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        state.set_session_for_test(Some(DesktopSession::Account(a)));

        let result = logout_body(&state).await.expect("logout");

        assert_eq!(result.seq, 2);
        assert_eq!(read_slot(&state), (None, 2));
        assert_eq!(audit_action_count(&state, "logout").await, 1);
    }

    /// S-54: re-resolving the same session - including after a display-name
    /// edit (a refresh of the same binding) - never advances seq.
    #[tokio::test]
    async fn s54_resolving_the_same_session_does_not_advance_seq() {
        let state = app_state().await;
        let a = state
            .services
            .users
            .create_user(
                "a",
                SLOT_PASSWORD,
                "A",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        let login = login_body(&state, "a".to_string(), SLOT_PASSWORD.to_string())
            .await
            .expect("login");

        for _ in 0..3 {
            let answer = resolve_body(&state).await.expect("resolve");
            assert!(!answer.stale);
            assert_eq!((answer.checked, answer.current), (login.seq, login.seq));
            assert_eq!(answer.kind, Some("account"));
            assert_eq!(answer.identity.expect("active").name, "A");
        }

        state
            .services
            .users
            .update_user(a.id, "A（改名）", Role::Admin)
            .await
            .unwrap();
        let answer = resolve_body(&state).await.expect("resolve");
        assert!(!answer.stale);
        assert_eq!((answer.checked, answer.current), (login.seq, login.seq));
        assert_eq!(answer.identity.expect("still active").name, "A（改名）");
        assert_eq!(read_slot(&state).1, login.seq);
    }

    /// S-64: a role change advances `auth_epoch` (ADR-0014), so the next
    /// resolve reports no session and advances seq (the clear) - unlike the
    /// display-name refresh of S-54.
    #[tokio::test]
    async fn s64_a_role_change_resolves_to_none_and_advances_seq() {
        let state = app_state().await;
        state
            .services
            .users
            .create_user(
                "owner",
                SLOT_PASSWORD,
                "オーナー",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        let a = state
            .services
            .users
            .create_user("a", SLOT_PASSWORD, "A", Role::Editor)
            .await
            .unwrap();
        let login = login_body(&state, "a".to_string(), SLOT_PASSWORD.to_string())
            .await
            .expect("login");
        assert!(resolve_body(&state).await.unwrap().identity.is_some());

        state
            .services
            .users
            .update_user(a.id, "A", Role::Viewer)
            .await
            .unwrap();
        let answer = resolve_body(&state).await.expect("resolve");

        assert!(!answer.stale);
        assert!(answer.identity.is_none(), "not the new role's session");
        assert_eq!(answer.kind, None);
        assert_eq!(answer.checked, login.seq);
        assert_eq!(answer.current, login.seq + 1, "this call cleared it");
        assert_eq!(read_slot(&state), (None, login.seq + 1));
    }

    /// S-77 (Rust half): a settle whose slot was re-bound after its entry
    /// read writes nothing and reports `Stale`; `auth_resolve` of no session
    /// answers `checked == current`.
    #[tokio::test]
    async fn s77_a_settle_overtaken_by_a_rebind_writes_nothing() {
        let state = app_state().await;
        let empty = resolve_body(&state).await.expect("resolve");
        assert!(empty.identity.is_none() && !empty.stale);
        assert_eq!((empty.checked, empty.current), (0, 0));

        let a = state
            .services
            .users
            .create_user(
                "a",
                SLOT_PASSWORD,
                "A",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        state.set_session_for_test(Some(DesktopSession::Account(a)));
        let (cached, seq_at_entry) = read_slot(&state);
        let cached = cached.unwrap();
        let fresh = read_session_source(&state, &cached).await.unwrap().fresh;
        // Another command re-binds the slot while the read was "in flight".
        assert!(cas_session(&state, seq_at_entry, None).0);

        assert!(matches!(
            settle_session(&state, &cached, fresh, seq_at_entry),
            Settled::Stale {
                valid_now: None,
                ..
            }
        ));
        assert_eq!(read_slot(&state), (None, seq_at_entry + 1));
    }

    /// S-47 / S-67: auth-disabled mode's synthetic session resolves as
    /// `kind: "local"` with the mode's CURRENT role, and its logout is a
    /// no-op that does not advance seq.
    #[tokio::test]
    async fn s47_s67_the_auth_disabled_session_resolves_local_and_logout_keeps_seq() {
        let state = app_state().await;
        let set_mode = |role: Role| {
            let settings = state.services.settings.clone();
            async move {
                let config = settings.auth_config().await.unwrap();
                settings
                    .set_auth_config(&AuthSettings {
                        disabled: true,
                        disabled_role: role,
                        ..config
                    })
                    .await
                    .unwrap();
            }
        };
        set_mode(Role::Viewer).await;
        state.set_session_for_test(Some(DesktopSession::AuthDisabledLocal(UserIdentity {
            id: LOCAL_SESSION_ID,
            username: "local".to_string(),
            display_name: "ローカルユーザー".to_string(),
            role: Role::Viewer,
            auth_epoch: 0,
            account_uid: None,
        })));
        let (_, seq) = read_slot(&state);

        let answer = resolve_body(&state).await.expect("resolve");
        assert_eq!(answer.kind, Some("local"));
        assert_eq!(answer.identity.expect("active").role, "viewer");
        set_mode(Role::Editor).await;
        let answer = resolve_body(&state).await.expect("resolve");
        assert_eq!(answer.kind, Some("local"));
        assert_eq!(answer.identity.expect("active").role, "editor");
        assert_eq!((answer.checked, answer.current), (seq, seq));

        let logout = logout_body(&state).await.expect("logout");
        assert_eq!(logout.seq, seq, "S-67: the no-op does not advance seq");
        assert!(read_slot(&state).0.is_some());
    }

    /// S-68: a self-service password change re-binds the session and
    /// advances seq; the result carries the new seq.
    #[tokio::test]
    async fn s68_change_password_rebinds_and_advances_seq() {
        let state = app_state().await;
        state
            .services
            .users
            .create_user(
                "a",
                SLOT_PASSWORD,
                "A",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        let login = login_body(&state, "a".to_string(), SLOT_PASSWORD.to_string())
            .await
            .expect("login");

        let result = change_own_password(&state, SLOT_PASSWORD, "newpassword1")
            .await
            .expect("change password");

        assert_eq!(result.seq, login.seq + 1);
        let (session, seq) = read_slot(&state);
        assert_eq!(seq, result.seq);
        assert!(matches!(session, Some(DesktopSession::Account(ref u)) if u.auth_epoch == 1));
        let answer = resolve_body(&state).await.expect("resolve");
        assert_eq!((answer.checked, answer.current), (result.seq, result.seq));
        assert!(answer.identity.is_some());
    }

    // admin-template の `drive_until!` は、ここでは移植しなかった
    // `s67_config_apply_installs_local_after_a_logout_advanced_seq` のほかに
    // `server_apply_is_serialized_with_auth_config_writes`（I2b）が使うので、
    // そちらのテスト群の先頭で定義している。

    /// Poll `$fut` for a while and assert it is still pending (waiting on
    /// `auth_config_lock`).
    macro_rules! assert_stays_pending {
        ($fut:expr) => {{
            for _ in 0..30 {
                tokio::select! {
                    biased;
                    out = &mut $fut => panic!("expected to wait, but finished: {out:?}"),
                    _ = tokio::task::yield_now() => {}
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }};
    }

    /// Hold the first `auth_config_apply` of `state` right AFTER its settings
    /// save (the apply still holds `auth_config_lock`).
    fn hold_after_save(state: &mut AppState) -> Hold {
        let (slot, hold) = gate();
        let settings = state.services.settings.clone();
        state.auth_io.save_auth_config = Arc::new(move |config| {
            let (slot, settings) = (slot.clone(), settings.clone());
            Box::pin(async move {
                settings.set_auth_config(&config).await?;
                pass_gate(&slot).await;
                Ok(())
            })
        });
        hold
    }

    /// Auth-mode reads for a logout that races an `apply(true)`: the FIRST
    /// read returns what is stored (`disabled = false`) and then stores
    /// `disabled = true` - an apply(true) that completed right after it -
    /// and the SECOND read (the logout's post-clear re-read, under
    /// `auth_config_lock`) is held before reading. Later reads pass.
    fn mode_turned_on_after_first_read_and_reread_held(state: &mut AppState) -> Hold {
        let (slot, hold) = gate();
        let settings = state.services.settings.clone();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        state.auth_io.auth_mode = Arc::new(move || {
            let (slot, settings, calls) = (slot.clone(), settings.clone(), calls.clone());
            Box::pin(async move {
                match calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                    0 => {
                        let config = settings.auth_config().await?;
                        settings
                            .set_auth_config(&AuthSettings {
                                disabled: true,
                                ..config.clone()
                            })
                            .await?;
                        Ok(config)
                    }
                    1 => {
                        pass_gate(&slot).await;
                        settings.auth_config().await
                    }
                    _ => settings.auth_config().await,
                }
            })
        });
        hold
    }

    // admin-template の `s67_config_apply_installs_local_after_a_logout_advanced_seq`
    // は移植しない: 「セッションなし・アカウント 0 件の `auth_config_apply`」
    // （BOOTSTRAP WINDOW）から始まる順序で、ChronoGazer ではその apply が
    // `Unauthorized` になり到達できない。アカウントのセッションから始めても、
    // 先に完了した logout がそのセッションを消すので apply は `Unauthorized`
    // （正しい拒否）になり、同じ順序は作れない。

    /// S-67 / banto PR #264 review P1 (ii), updated by the owner review of banto #266
    /// P1: a logout reads the OLD `disabled = false` and is held;
    /// `auth_config_apply` then switches the mode on while A's session is
    /// still there - and re-binds it to the synthetic session right away
    /// (`seq` + 1). The logout resumes: its compare-and-set no longer holds,
    /// so it changes nothing. Disabled mode never ends with no session, nor
    /// with A's.
    #[tokio::test]
    async fn s67_a_logout_that_read_the_old_mode_is_overtaken_by_the_apply_rebind() {
        let mut state = app_state().await;
        state
            .services
            .users
            .create_user(
                "a",
                SLOT_PASSWORD,
                "A",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        let login = login_body(&state, "a".to_string(), SLOT_PASSWORD.to_string())
            .await
            .expect("login");
        assert!(login.success);
        // Call 1 = the logout's first mode read (held AFTER reading false).
        let mut hold = hold_auth_mode_call(&mut state, 1, true);

        let logout = logout_body(&state);
        tokio::pin!(logout);
        run_until_held!(logout, hold);

        let config = auth_config_apply_body(&state, true, "editor")
            .await
            .expect("apply");
        assert!(config.disabled);
        assert!(
            is_local(&read_slot(&state).0),
            "the apply re-bound A's session"
        );
        hold.release.send(()).unwrap();
        let result = logout.await.expect("logout");

        let (session, seq) = read_slot(&state);
        let Some(DesktopSession::AuthDisabledLocal(local)) = session else {
            panic!("expected the synthetic session: {session:?}")
        };
        assert_eq!(local.role, Role::Editor);
        assert_eq!(local.id, LOCAL_SESSION_ID);
        assert_eq!(
            seq,
            login.seq + 1,
            "the rebind only; the logout wrote nothing"
        );
        assert_eq!(result.seq, seq, "the logout reports the final seq");
        assert_eq!(
            audit_action_count(&state, "logout").await,
            1,
            "A's session end by the rebind (reason auth_disabled), none by the logout"
        );
        assert_eq!(
            audit_action_count(&state, "login").await,
            2,
            "A's login + one synthetic login"
        );
    }

    /// The audit rows for `action` (any order), as `(actor, detail)`.
    async fn audit_rows(state: &AppState, action: &str) -> Vec<(Option<String>, Option<String>)> {
        state
            .services
            .audit
            .list(ListParams::default())
            .await
            .expect("audit list")
            .rows
            .into_iter()
            .filter(|row| row.action == action)
            .map(|row| (row.actor_username, row.detail))
            .collect()
    }

    /// S-94 (owner review of banto #266 P1, design §5.3): an admin signed in with an
    /// account turns auth-disabled mode on from the settings screen. The
    /// apply re-binds the slot to the synthetic session with the new role in
    /// the same step as the save (`seq` + 1), and records the account's
    /// session end (`logout`, reason `auth_disabled`) and the synthetic
    /// `login`. `auth_resolve` then answers `kind: "local"` with that role -
    /// `auth.disabled == true` never goes with an account session.
    #[tokio::test]
    async fn s94_config_apply_true_rebinds_an_account_session_to_local() {
        let state = app_state().await;
        state
            .services
            .users
            .create_user(
                "testadmin",
                SLOT_PASSWORD,
                "Admin",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        let login = login_body(&state, "testadmin".to_string(), SLOT_PASSWORD.to_string())
            .await
            .expect("login");
        assert!(login.success);
        assert!(is_account(&read_slot(&state).0, "testadmin"));

        let config = auth_config_apply_body(&state, true, "viewer")
            .await
            .expect("apply");
        assert!(config.disabled);

        let (session, seq) = read_slot(&state);
        let Some(DesktopSession::AuthDisabledLocal(local)) = session else {
            panic!("expected the synthetic session: {session:?}")
        };
        assert_eq!(local.role, Role::Viewer);
        assert_eq!(seq, login.seq + 1, "Account -> Local advances seq once");

        let logouts = audit_rows(&state, "logout").await;
        assert_eq!(logouts.len(), 1);
        assert_eq!(logouts[0].0.as_deref(), Some("testadmin"));
        let detail: serde_json::Value =
            serde_json::from_str(logouts[0].1.as_deref().expect("detail")).unwrap();
        assert_eq!(detail, serde_json::json!({ "reason": "auth_disabled" }));
        let logins = audit_rows(&state, "login").await;
        assert_eq!(logins.len(), 2, "the admin's login + the synthetic login");
        assert!(
            logins
                .iter()
                // banto v8: ログインなしのセッションは組み込みの `admin` として記録する。
                .any(|(actor, detail)| actor.as_deref() == Some("admin")
                    && detail
                        .as_deref()
                        .is_some_and(|d| d.contains("auth_disabled"))),
            "{logins:?}"
        );
        assert_eq!(audit_action_count(&state, "settings_change").await, 1);

        let answer = resolve_body(&state).await.expect("resolve");
        assert_eq!(answer.kind, Some("local"));
        assert_eq!(answer.identity.expect("active").role, "viewer");
        assert_eq!((answer.checked, answer.current), (seq, seq));
    }

    /// S-94/S-96: applying `disabled = true` again while the synthetic
    /// session is already there: with the same role nothing is written and
    /// `seq` does not move; with another role the role is written and `seq`
    /// advances (an authorization-context change, re-review of banto #266 P1). No
    /// session audit either way (the apply's `settings_change` records it).
    #[tokio::test]
    async fn s96_config_apply_true_again_keeps_seq_for_the_same_role_and_advances_it_for_another() {
        let state = app_state().await;
        enable_local_from_an_admin_session(&state, "admin").await;
        let (session, seq) = read_slot(&state);
        assert!(is_local(&session));
        let logins = audit_action_count(&state, "login").await;
        let logouts = audit_action_count(&state, "logout").await;

        auth_config_apply_body(&state, true, "admin")
            .await
            .expect("same apply");
        assert_eq!(
            read_slot(&state),
            (session, seq),
            "same role: nothing written"
        );

        auth_config_apply_body(&state, true, "editor")
            .await
            .expect("role change");
        let (session, seq_after) = read_slot(&state);
        assert_eq!(seq_after, seq + 1, "another role: seq advances");
        let Some(DesktopSession::AuthDisabledLocal(local)) = session else {
            panic!("{session:?}")
        };
        assert_eq!(local.role, Role::Editor);
        assert_eq!(audit_action_count(&state, "login").await, logins);
        assert_eq!(audit_action_count(&state, "logout").await, logouts);
        assert_eq!(audit_action_count(&state, "settings_change").await, 3);
    }

    /// S-96 (re-review of banto #266 P1): an `auth_resolve` of Local(admin) reads
    /// the slot and the store (role admin) and is held; the role is changed
    /// to viewer meanwhile; the held resolve then settles. The role change
    /// advanced `seq`, so the settle is `Stale` and writes nothing - it does
    /// not put admin back over viewer - and the next resolve answers viewer.
    /// The steps are `resolve_body`'s own, run one by one (as in S-77).
    #[tokio::test]
    async fn s96_a_resolve_that_read_the_old_local_role_does_not_write_it_back() {
        let state = app_state().await;
        enable_local_from_an_admin_session(&state, "admin").await;

        // The old resolve: slot and store read (admin), then held.
        let (cached, seq_at_entry) = read_slot(&state);
        let cached = cached.expect("Local(admin)");
        let fresh = read_session_source(&state, &cached).await.unwrap().fresh;
        assert!(matches!(
            &fresh,
            Some(DesktopSession::AuthDisabledLocal(local)) if local.role == Role::Admin
        ));

        auth_config_apply_body(&state, true, "viewer")
            .await
            .expect("role change");
        assert_eq!(read_slot(&state).1, seq_at_entry + 1);

        assert!(matches!(
            settle_session(&state, &cached, fresh, seq_at_entry),
            Settled::Stale { .. }
        ));
        let Some(DesktopSession::AuthDisabledLocal(local)) = read_slot(&state).0 else {
            panic!("expected Local")
        };
        assert_eq!(local.role, Role::Viewer, "admin was not written back");

        let answer = resolve_body(&state).await.expect("resolve");
        assert!(!answer.stale);
        assert_eq!(answer.kind, Some("local"));
        assert_eq!(answer.identity.expect("active").role, "viewer");
    }

    /// S-103 (freshness audit of banto #266, P2-2): the generic `settings_set`
    /// refuses the `auth.` keys (only `auth_config_apply` / `autologin_*`
    /// write them, with the session re-bind); other keys still work.
    #[tokio::test]
    async fn s103_settings_set_refuses_auth_keys() {
        let state = app_state().await;
        state
            .services
            .users
            .create_user(
                "testadmin",
                SLOT_PASSWORD,
                "Admin",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        let admin = state
            .services
            .users
            .get_by_username("testadmin")
            .await
            .unwrap()
            .unwrap();
        state.set_session_for_test(Some(DesktopSession::Account(admin.clone())));
        let before = read_slot(&state);
        for key in [
            "auth.disabled",
            "auth.disabled_role",
            "auth.autologin.enabled",
        ] {
            let result =
                settings_set_body(&state, &admin, key.to_string(), "true".to_string()).await;
            assert!(
                matches!(result, Err(BantoError::BadRequest(_))),
                "{key}: {result:?}"
            );
        }
        assert!(
            !state
                .services
                .settings
                .auth_config()
                .await
                .unwrap()
                .disabled
        );
        assert_eq!(read_slot(&state), before);
        settings_set_body(
            &state,
            &admin,
            "audit.retention_days".to_string(),
            "30".to_string(),
        )
        .await
        .expect("a non-auth key");
    }

    /// I2a（banto #278）: Tauri のログインの失敗も、REST と同じく監査ログの
    /// 名前を 32 文字に切り詰めて記録する（admin-template v3.0.0 の
    /// `login_body` と同じ形）。以前は送られてきた名前をそのまま書いていた。
    #[tokio::test]
    async fn i2a_an_oversized_failed_login_username_is_bounded_in_the_audit_log() {
        let state = app_state().await;
        state
            .services
            .users
            .create_user(
                "testadmin",
                SLOT_PASSWORD,
                "Admin",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();

        let result = login_body(&state, "y".repeat(10_000), "wrong-password".to_string())
            .await
            .expect("login");
        assert!(!result.success);

        let rows = audit_rows(&state, "login_failed").await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        let recorded = rows[0].0.as_deref().expect("actor_username");
        assert_eq!(
            recorded.chars().count(),
            chronogazer_core::users::MAX_USERNAME_LEN
        );
        assert!(recorded.ends_with('…'), "{recorded}");
        // 上限以内の名前はそのまま（切り詰めは長すぎるときだけ）。
        login_body(
            &state,
            "testadmin".to_string(),
            "wrong-password".to_string(),
        )
        .await
        .expect("login");
        assert!(audit_rows(&state, "login_failed")
            .await
            .iter()
            .any(|(name, _)| name.as_deref() == Some("testadmin")));
    }

    /// I2b（PR #499 レビュー P2）: 汎用の `settings_set` は `server.*`
    /// （`enabled`・`bind`・`port`・`viewer_public`）を書けない。書けると `server_apply` の保存後の
    /// 失効と組み合わせ検証を通らず、OFF にしても発行済みの閲覧者のトークンが
    /// 生き残る。ON → 発行 → 汎用で OFF しようとすると拒否され、保存は ON の
    /// まま、トークンも有効なまま（状態が一致）。反証: `settings_set_body` の
    /// `is_server_key` の拒否を外すと、保存が変わって落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn settings_set_refuses_the_viewer_public_key() {
        let state = admin_app_state().await;
        let admin = state
            .services
            .users
            .get_by_username("testadmin")
            .await
            .unwrap()
            .unwrap();
        let port = free_port();
        apply(&state, true, port, true).await.expect("ON");
        let (status, body) = http_on(port, "POST", "/api/auth/grant/publicViewer", None)
            .await
            .expect("answers");
        assert_eq!(status, 200, "{body}");
        let body: serde_json::Value = serde_json::from_str(&body).unwrap();
        let viewer = body["token"].as_str().expect("token").to_string();

        let before = state.services.settings.server_config().await.unwrap();
        let attempts = [
            ("server.viewer_public", "false"),
            ("server.viewer_public", "true"),
            ("server.enabled", "false"),
            ("server.enabled", "true"),
            ("server.bind", "0.0.0.0"),
            ("server.port", "65000"),
        ];
        for (key, value) in attempts {
            let err = settings_set_body(&state, &admin, key.to_string(), value.to_string())
                .await
                .unwrap_err();
            assert!(matches!(err, BantoError::BadRequest(_)), "{key}: {err:?}");
        }

        let after = state.services.settings.server_config().await.unwrap();
        assert_eq!(after, before, "どのキーも保存されていない");
        assert!(after.viewer_public);
        assert!(
            state.services.rest_auth.verify(&viewer),
            "保存と同じくトークンも有効"
        );
        let (status, _) = http_on(port, "GET", "/api/tags", Some(&viewer))
            .await
            .unwrap();
        assert_eq!(status, 200);

        stop_running_server(&state).await;
    }

    /// I2a（banto #280）: Tauri のバックアップも DB ファイルごとの
    /// `<DB の親>/backups/<DB ファイル名>/` に作られ、「フォルダを開く」が
    /// 開く場所（`backups_dir_display`）もそこ。
    #[tokio::test]
    async fn i2a_backups_are_created_in_the_per_database_directory() {
        let (dir, state) = app_state_with_tempdir().await;
        let created = state.services.backup.create().await.expect("create");
        let scope = dir.path().join("backups").join("chronogazer.sqlite3");
        assert!(scope.join(&created.file_name).is_file());
        assert_eq!(
            state.services.backup.backups_dir_display(),
            scope.display().to_string()
        );
    }

    /// Replace `auth_config_apply`'s save with one that stores only
    /// `auth.disabled` and then fails (a save interrupted part-way).
    fn save_fails_after_the_mode(state: &mut AppState) {
        let settings = state.services.settings.clone();
        state.auth_io.save_auth_config = Arc::new(move |config| {
            let settings = settings.clone();
            Box::pin(async move {
                settings
                    .set(
                        "auth.disabled",
                        if config.disabled { "true" } else { "false" },
                    )
                    .await?;
                Err(BantoError::Storage("disk full (test)".to_string()))
            })
        });
    }

    /// S-104 (freshness audit of banto #266, P2-3): a save that stored the mode and
    /// then failed still leaves the session following what is stored -
    /// apply(true) over an account session re-binds it to Local; apply(false)
    /// over Local ends it - and the error is reported.
    #[tokio::test]
    async fn s104_a_save_failing_part_way_still_rebinds_the_session_to_what_is_stored() {
        let mut state = app_state().await;
        state
            .services
            .users
            .create_user(
                "testadmin",
                SLOT_PASSWORD,
                "Admin",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        state.set_session_for_test(Some(DesktopSession::Account(
            state
                .services
                .users
                .get_by_username("testadmin")
                .await
                .unwrap()
                .unwrap(),
        )));
        save_fails_after_the_mode(&mut state);
        let (_, seq) = read_slot(&state);

        let result = auth_config_apply_body(&state, true, "admin").await;
        assert!(matches!(result, Err(BantoError::Storage(_))), "{result:?}");
        assert!(
            state
                .services
                .settings
                .auth_config()
                .await
                .unwrap()
                .disabled
        );
        let (session, seq_on) = read_slot(&state);
        assert!(is_local(&session), "follows disabled = true: {session:?}");
        assert_eq!(seq_on, seq + 1);

        let result = auth_config_apply_body(&state, false, "admin").await;
        assert!(result.is_err());
        assert!(
            !state
                .services
                .settings
                .auth_config()
                .await
                .unwrap()
                .disabled
        );
        assert_eq!(
            read_slot(&state),
            (None, seq_on + 1),
            "follows disabled = false"
        );
    }

    /// S-102 (freshness audit of banto #266, P3-2): a check that read Local(admin)
    /// and is overtaken by apply(true, viewer) reports, for the ordinary
    /// commands, the slot's CURRENT session (viewer) - not its older read.
    #[tokio::test]
    async fn s102_a_stale_settle_reports_the_slot_value_not_the_older_read() {
        let state = app_state().await;
        enable_local_from_an_admin_session(&state, "admin").await;
        let (cached, seq_at_entry) = read_slot(&state);
        let cached = cached.expect("Local(admin)");
        let fresh = read_session_source(&state, &cached).await.unwrap().fresh;

        auth_config_apply_body(&state, true, "viewer")
            .await
            .expect("role change");

        let Settled::Stale {
            valid_now: Some(DesktopSession::AuthDisabledLocal(local)),
            ..
        } = settle_session(&state, &cached, fresh, seq_at_entry)
        else {
            panic!("expected Stale with the current Local session")
        };
        assert_eq!(local.role, Role::Viewer);
    }

    /// Hardening (freshness audit of banto #266, P2-2): `false -> true` advances
    /// `seq` even if the slot somehow already holds Local with that role.
    ///
    /// admin-template はこれを BOOTSTRAP WINDOW の `auth_config_apply` で
    /// 確かめるが、ChronoGazer ではモードがオフの間 `Local` のセッションは
    /// `require_role` の照合で消える（`Unauthorized`）ので、その apply には
    /// 到達できない。判定そのもの（apply が保存の直後に呼ぶ
    /// [`apply_mode_to_session`]）を直接確かめる。
    #[tokio::test]
    async fn s98_turning_the_mode_on_always_advances_seq() {
        let state = app_state().await;
        state.set_session_for_test(Some(DesktopSession::AuthDisabledLocal(local_identity(
            Role::Admin,
        ))));
        let (_, seq) = read_slot(&state);
        let previous = AuthSettings {
            disabled: false,
            disabled_role: Role::Admin,
            ..AuthSettings::default()
        };
        let saved = AuthSettings {
            disabled: true,
            ..previous.clone()
        };
        let (rebind, ended) = apply_mode_to_session(&state, &previous, &saved);
        assert_eq!(rebind, LocalRebind::RoleChanged);
        assert!(ended.is_none());
        assert_eq!(read_slot(&state).1, seq + 1);

        // Control: the same Local with nothing changed in the save keeps seq.
        let (rebind, _) = apply_mode_to_session(&state, &saved, &saved);
        assert_eq!(rebind, LocalRebind::Unchanged);
        assert_eq!(read_slot(&state).1, seq + 1);
    }

    /// S-98 (re-review of banto #266 P1): between `auth_config_apply`'s save and
    /// its rebind, another `auth_resolve` (B) reads the new role from the
    /// store and refreshes the slot to it - without advancing `seq` (a
    /// settle's refresh never does, I-23). The rebind then finds the new role
    /// already there, but the role DID change in this apply (decided from
    /// the settings before the save), so it still advances `seq`. An even
    /// older resolve (A) that had read the old role therefore settles
    /// `Stale` and does not write admin back.
    #[tokio::test]
    async fn s98_a_role_change_advances_seq_even_if_a_settle_refreshed_the_slot_first() {
        let mut state = app_state().await;
        // Local(admin): the mode on with role admin, and its synthetic session.
        let config = state.services.settings.auth_config().await.unwrap();
        state
            .services
            .settings
            .set_auth_config(&AuthSettings {
                disabled: true,
                disabled_role: Role::Admin,
                ..config
            })
            .await
            .unwrap();
        state.set_session_for_test(Some(DesktopSession::AuthDisabledLocal(local_identity(
            Role::Admin,
        ))));
        let mut hold = hold_after_save(&mut state);

        // Resolve A: slot and store read (admin), then held.
        let (cached_a, seq_n) = read_slot(&state);
        let cached_a = cached_a.expect("Local(admin)");
        let fresh_a = read_session_source(&state, &cached_a).await.unwrap().fresh;

        // apply(true, viewer): held after its save, before its rebind.
        let apply = auth_config_apply_body(&state, true, "viewer");
        tokio::pin!(apply);
        run_until_held!(apply, hold);

        // Resolve B runs whole: it reads viewer from the store and refreshes.
        let b = resolve_body(&state).await.expect("resolve B");
        assert_eq!(b.identity.expect("active").role, "viewer");
        assert_eq!((b.checked, b.current), (seq_n, seq_n), "a refresh: no seq");
        assert_eq!(read_slot(&state).1, seq_n);

        hold.release.send(()).unwrap();
        apply.await.expect("apply");
        assert_eq!(
            read_slot(&state).1,
            seq_n + 1,
            "the role change advanced seq anyway"
        );

        assert!(matches!(
            settle_session(&state, &cached_a, fresh_a, seq_n),
            Settled::Stale { .. }
        ));
        let Some(DesktopSession::AuthDisabledLocal(local)) = read_slot(&state).0 else {
            panic!("expected Local")
        };
        assert_eq!(local.role, Role::Viewer, "admin was not written back");
    }

    /// S-99 (re-review of banto #266 P1): an `auth_resolve` that read Local(admin)
    /// and `disabled = true` is held; `auth_config_apply(false)` then ends the
    /// synthetic session in the same step as its save (`None`, `seq` + 1) and
    /// records its end (`logout`, reason `auth_enabled`). The held resolve
    /// settles `Stale` (it does not confirm `local` under `disabled = false`),
    /// and the next resolve answers `none`.
    #[tokio::test]
    async fn s99_config_apply_false_ends_local_at_once_and_an_old_resolve_is_stale() {
        let state = app_state().await;
        enable_local_from_an_admin_session(&state, "admin").await;
        let (cached, seq_n) = read_slot(&state);
        let cached = cached.expect("Local(admin)");
        let fresh = read_session_source(&state, &cached).await.unwrap().fresh;
        assert!(fresh.is_some(), "read while the mode was on");

        auth_config_apply_body(&state, false, "admin")
            .await
            .expect("disable");
        assert_eq!(read_slot(&state), (None, seq_n + 1));
        // The admin's session end when the mode was turned on is the other
        // `logout` (reason `auth_disabled`, see
        // `enable_local_from_an_admin_session`); only Local's is asserted
        // (banto v8: recorded as the built-in `admin`).
        let logouts: Vec<_> = audit_rows(&state, "logout")
            .await
            .into_iter()
            .filter(|(actor, _)| actor.as_deref() == Some("admin"))
            .collect();
        assert_eq!(logouts.len(), 1);
        let detail: serde_json::Value =
            serde_json::from_str(logouts[0].1.as_deref().expect("detail")).unwrap();
        assert_eq!(detail, serde_json::json!({ "reason": "auth_enabled" }));

        assert!(matches!(
            settle_session(&state, &cached, fresh, seq_n),
            Settled::Stale { .. }
        ));
        assert_eq!(read_slot(&state), (None, seq_n + 1));
        let answer = resolve_body(&state).await.expect("resolve");
        assert!(answer.identity.is_none());
        assert!(!answer.stale);
        assert_eq!((answer.checked, answer.current), (seq_n + 1, seq_n + 1));
    }

    /// S-99: re-saving `disabled = false` (the mode already off) touches
    /// nothing: `seq` unchanged, no session audit.
    #[tokio::test]
    async fn s99_config_apply_false_again_is_a_no_op_for_the_session() {
        let state = app_state().await;
        state
            .services
            .users
            .create_user(
                "testadmin",
                SLOT_PASSWORD,
                "Admin",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        let login = login_body(&state, "testadmin".to_string(), SLOT_PASSWORD.to_string())
            .await
            .expect("login");
        assert!(login.success);
        let before = read_slot(&state);

        auth_config_apply_body(&state, false, "admin")
            .await
            .expect("re-save false");
        assert_eq!(read_slot(&state), before);
        assert!(is_account(&before.0, "testadmin"));
        assert_eq!(audit_action_count(&state, "logout").await, 0);
    }

    /// S-94/S-95: a login starts (reads `seq = N`) and is held in its
    /// password check; the mode is switched on meanwhile (the admin's account
    /// session re-bound to Local, `seq = N + 1`); the login then completes.
    /// Its install checks the mode under `auth_config_lock` and refuses - no
    /// account session in auth-disabled mode (and its compare-and-set would
    /// not hold either). The synthetic session stays; `seq` does not move.
    #[tokio::test]
    async fn s95_a_login_whose_check_was_overtaken_by_apply_true_is_refused() {
        let mut state = app_state().await;
        state
            .services
            .users
            .create_user(
                "testadmin",
                SLOT_PASSWORD,
                "Admin",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        state.set_session_for_test(Some(DesktopSession::Account(
            state
                .services
                .users
                .get_by_username("testadmin")
                .await
                .unwrap()
                .unwrap(),
        )));
        let (_, seq_before) = read_slot(&state);
        let mut hold = hold_verify(&mut state);

        let login = login_body(&state, "testadmin".to_string(), SLOT_PASSWORD.to_string());
        tokio::pin!(login);
        run_until_held!(login, hold);

        auth_config_apply_body(&state, true, "viewer")
            .await
            .expect("apply");
        assert_eq!(read_slot(&state).1, seq_before + 1);
        hold.release.send(()).unwrap();
        let result = login.await.expect("login");

        assert!(!result.success);
        assert!(!result.superseded, "refused by the mode, not a lost race");
        assert_eq!(result.error.as_deref(), Some(AUTH_DISABLED_LOGIN_MESSAGE));
        let (session, seq) = read_slot(&state);
        assert!(
            is_local(&session),
            "Local is not turned back into the account: {session:?}"
        );
        assert_eq!(seq, seq_before + 1);
        assert_eq!(result.seq, seq);
    }

    /// S-95: `auth_login` while auth-disabled mode is on is refused before the
    /// password check: the slot stays Local, `seq` does not move, and nothing
    /// is recorded (no credential was checked).
    #[tokio::test]
    async fn s95_login_in_auth_disabled_mode_is_refused_before_the_check() {
        let state = app_state().await;
        state
            .services
            .users
            .create_user(
                "testadmin",
                SLOT_PASSWORD,
                "Admin",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        state.set_session_for_test(Some(DesktopSession::Account(
            state
                .services
                .users
                .get_by_username("testadmin")
                .await
                .unwrap()
                .unwrap(),
        )));
        auth_config_apply_body(&state, true, "editor")
            .await
            .expect("apply");
        let before = read_slot(&state);
        let logins = audit_action_count(&state, "login").await;

        let result = login_body(&state, "testadmin".to_string(), SLOT_PASSWORD.to_string())
            .await
            .expect("login");

        assert!(!result.success);
        assert!(!result.superseded);
        assert_eq!(result.error.as_deref(), Some(AUTH_DISABLED_LOGIN_MESSAGE));
        assert_eq!(result.seq, before.1);
        assert_eq!(read_slot(&state), before);
        assert!(is_local(&before.0));
        assert_eq!(audit_action_count(&state, "login").await, logins);
        assert_eq!(audit_action_count(&state, "login_failed").await, 0);
    }

    // admin-template の `s95_a_setup_overtaken_by_apply_true_keeps_the_account_but_installs_nothing`
    // は移植しない: 割り込む `auth_config_apply(true)` が BOOTSTRAP WINDOW
    // （アカウント 0 件・セッションなし）頼み。banto v8 では初回セットアップ
    // （`auth_setup`）そのものが無いので、この順序は起きない。

    /// banto PR #264 review P1 / re-review P2: a logout whose first read saw
    /// `disabled = false` (and after which the mode was switched on) clears
    /// A and re-reads the mode under `auth_config_lock`; an
    /// `auth_config_apply(true)` started meanwhile waits for that lock. The
    /// logout installs the synthetic session, and the apply - seeing it -
    /// does not install again: one `seq` step, one synthetic `login`.
    #[tokio::test]
    async fn s67_config_apply_and_logout_install_local_only_once() {
        let mut state = app_state().await;
        state
            .services
            .users
            .create_user(
                "a",
                SLOT_PASSWORD,
                "A",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        let login = login_body(&state, "a".to_string(), SLOT_PASSWORD.to_string())
            .await
            .expect("login");
        let mut hold = mode_turned_on_after_first_read_and_reread_held(&mut state);

        let logout = logout_body(&state);
        tokio::pin!(logout);
        run_until_held!(logout, hold);
        assert_eq!(read_slot(&state), (None, login.seq + 1), "A is cleared");

        let apply = auth_config_apply_body(&state, true, "admin");
        tokio::pin!(apply);
        assert_stays_pending!(apply);
        hold.release.send(()).unwrap();
        let result = logout.await.expect("logout");
        assert!(is_local(&read_slot(&state).0), "the logout installed");
        assert_eq!(result.seq, login.seq + 2);
        apply.await.expect("apply");

        let (session, seq) = read_slot(&state);
        assert!(is_local(&session), "{session:?}");
        assert_eq!(seq, login.seq + 2, "installed once");
        assert_eq!(
            audit_action_count(&state, "login").await,
            2,
            "A's login + one synthetic login"
        );
    }

    /// banto PR #264 re-review P2 (a): `apply(true)` has saved and is still inside
    /// its decision (held after the save, `auth_config_lock` held) when an
    /// `apply(false)` starts. The second apply waits for the first to finish
    /// - it cannot save `false` between the first one's save and its install
    /// - so the install is based on the value still stored, and the final
    /// `disabled = false` is saved after it. Since S-99 that `apply(false)`
    /// ends the local session itself, in the same step as its save.
    #[tokio::test]
    async fn config_apply_true_then_false_are_serialized_by_the_auth_config_lock() {
        let mut state = app_state().await;
        // admin-template starts from no session (bootstrap window); here the
        // first apply is an admin's, so the slot starts at `Account`, seq 1.
        let admin = state
            .services
            .users
            .create_user(
                "testadmin",
                SLOT_PASSWORD,
                "Admin",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        state.set_session_for_test(Some(DesktopSession::Account(admin)));
        let mut hold = hold_after_save(&mut state);

        let apply_on = auth_config_apply_body(&state, true, "admin");
        tokio::pin!(apply_on);
        run_until_held!(apply_on, hold);

        let apply_off = auth_config_apply_body(&state, false, "admin");
        tokio::pin!(apply_off);
        assert_stays_pending!(apply_off);
        assert!(
            state
                .services
                .settings
                .auth_config()
                .await
                .unwrap()
                .disabled,
            "apply(false) is waiting: it has not saved"
        );
        let (session, seq) = read_slot(&state);
        assert!(
            is_account(&session, "testadmin"),
            "not re-bound yet: {session:?}"
        );
        assert_eq!(seq, 1);

        hold.release.send(()).unwrap();
        apply_on.await.expect("apply(true)");
        assert!(
            is_local(&read_slot(&state).0),
            "installed under disabled = true"
        );
        let config = apply_off.await.expect("apply(false)");

        assert!(!config.disabled);
        assert!(
            !state
                .services
                .settings
                .auth_config()
                .await
                .unwrap()
                .disabled
        );
        assert_eq!(read_slot(&state), (None, 3), "apply(false) ended it (S-99)");
        let answer = resolve_body(&state).await.expect("resolve");
        assert!(answer.identity.is_none());
        assert_eq!((answer.checked, answer.current), (3, 3));
        assert!(current_session(&state).await.unwrap().is_none());
    }

    /// banto PR #264 re-review P2 (b): a logout's post-clear re-read sees
    /// `disabled = true` and is held (under `auth_config_lock`); an
    /// `apply(false)` started then waits for the logout's install to finish
    /// before it saves. Final: `disabled = false`, and the local session the
    /// logout installed under `true` is ended by that `apply(false)` (S-99).
    #[tokio::test]
    async fn s67_a_logout_reread_and_a_later_apply_false_are_serialized() {
        let mut state = app_state().await;
        state
            .services
            .users
            .create_user(
                "a",
                SLOT_PASSWORD,
                "A",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        let login = login_body(&state, "a".to_string(), SLOT_PASSWORD.to_string())
            .await
            .expect("login");
        let mut hold = mode_turned_on_after_first_read_and_reread_held(&mut state);

        let logout = logout_body(&state);
        tokio::pin!(logout);
        run_until_held!(logout, hold);

        let apply_off = auth_config_apply_body(&state, false, "admin");
        tokio::pin!(apply_off);
        assert_stays_pending!(apply_off);
        assert!(
            state
                .services
                .settings
                .auth_config()
                .await
                .unwrap()
                .disabled,
            "apply(false) is waiting: it has not saved"
        );
        hold.release.send(()).unwrap();
        let result = logout.await.expect("logout");
        assert!(
            is_local(&read_slot(&state).0),
            "installed under disabled = true"
        );
        assert_eq!(result.seq, login.seq + 2);
        apply_off.await.expect("apply(false)");

        assert!(
            !state
                .services
                .settings
                .auth_config()
                .await
                .unwrap()
                .disabled
        );
        assert_eq!(
            read_slot(&state),
            (None, login.seq + 3),
            "apply(false) ended it (S-99)"
        );
        let answer = resolve_body(&state).await.expect("resolve");
        assert!(answer.identity.is_none());
        assert_eq!(answer.current, answer.checked);
    }

    /// banto PR #264 review P1: a logout whose re-read of the mode fails still
    /// succeeds (the clear has happened) and installs nothing.
    #[tokio::test]
    async fn s67_a_logout_whose_mode_reread_fails_still_succeeds() {
        let mut state = app_state().await;
        let a = state
            .services
            .users
            .create_user(
                "a",
                SLOT_PASSWORD,
                "A",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        state.set_session_for_test(Some(DesktopSession::Account(a)));
        let settings = state.services.settings.clone();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        state.auth_io.auth_mode = Arc::new(move || {
            let (settings, calls) = (settings.clone(), calls.clone());
            Box::pin(async move {
                if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    settings.auth_config().await
                } else {
                    Err(BantoError::Storage("injected".to_string()))
                }
            })
        });

        let result = logout_body(&state).await.expect("logout still succeeds");

        assert_eq!(result.seq, 2);
        assert_eq!(read_slot(&state), (None, 2));
        assert_eq!(audit_action_count(&state, "logout").await, 1);
    }

    /// Supplementary (design §8.3, not order-fixing): login and logout
    /// started together, both having read seq before either proceeds past
    /// its injected `.await`, end in exactly one of the two consistent
    /// states.
    #[tokio::test]
    async fn concurrent_login_and_logout_end_in_one_of_two_consistent_states() {
        for _ in 0..3 {
            let mut state = app_state().await;
            state
                .services
                .users
                .create_user(
                    "b",
                    SLOT_PASSWORD,
                    "B",
                    chronogazer_core::users::Role::Admin,
                )
                .await
                .unwrap();
            let barrier = Arc::new(tokio::sync::Barrier::new(2));
            let (verify_barrier, users) = (barrier.clone(), state.services.users.clone());
            state.auth_io.verify = Arc::new(move |username, password| {
                let (barrier, users) = (verify_barrier.clone(), users.clone());
                Box::pin(async move {
                    barrier.wait().await;
                    users.verify(&username, &password).await
                })
            });
            let (mode_barrier, settings) = (barrier.clone(), state.services.settings.clone());
            // Only the logout's FIRST mode read meets the login at the
            // barrier - a logout that cleared re-reads the mode (banto PR #264
            // review P1), and that second read has no partner.
            let first_read = Arc::new(std::sync::atomic::AtomicBool::new(true));
            state.auth_io.auth_mode = Arc::new(move || {
                let (barrier, settings, first_read) =
                    (mode_barrier.clone(), settings.clone(), first_read.clone());
                Box::pin(async move {
                    if first_read.swap(false, std::sync::atomic::Ordering::SeqCst) {
                        barrier.wait().await;
                    }
                    settings.auth_config().await
                })
            });

            let (login, logout) = tokio::join!(
                login_body(&state, "b".to_string(), SLOT_PASSWORD.to_string()),
                logout_body(&state)
            );
            let (login, logout) = (login.unwrap(), logout.unwrap());
            match read_slot(&state).0 {
                None => assert!(login.superseded, "logged out, so the login was superseded"),
                Some(_) => {
                    assert!(login.success);
                    assert_eq!(logout.seq, login.seq, "the logout was a no-op");
                }
            }
        }
    }

    /// S-55 (Rust half): a password change from a session that was revoked
    /// meanwhile clears the slot (advancing `seq`) and THEN fails with
    /// `Unauthorized` - the one error kind returned after a slot write, which
    /// the TS provider therefore treats as "the revision may have changed".
    #[tokio::test]
    async fn s55_change_password_on_a_revoked_session_advances_seq_then_fails_unauthorized() {
        let state = app_state().await;
        state
            .services
            .users
            .create_user(
                "owner",
                SLOT_PASSWORD,
                "オーナー",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        let a = state
            .services
            .users
            .create_user("a", SLOT_PASSWORD, "A", Role::Editor)
            .await
            .unwrap();
        let login = login_body(&state, "a".to_string(), SLOT_PASSWORD.to_string())
            .await
            .expect("login");
        state
            .services
            .users
            .update_user(a.id, "A", Role::Viewer)
            .await
            .unwrap();

        let result = change_own_password(&state, SLOT_PASSWORD, "newpassword1").await;

        assert!(
            matches!(result, Err(BantoError::Unauthorized)),
            "{result:?}"
        );
        assert_eq!(read_slot(&state), (None, login.seq + 1));
    }

    /// S-55 (Rust half): a wrong current password is a `Validation` error
    /// returned without touching the slot.
    #[tokio::test]
    async fn s55_change_password_with_a_wrong_current_password_leaves_seq() {
        let state = app_state().await;
        state
            .services
            .users
            .create_user(
                "a",
                SLOT_PASSWORD,
                "A",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        let login = login_body(&state, "a".to_string(), SLOT_PASSWORD.to_string())
            .await
            .expect("login");

        let result = change_own_password(&state, "wrong-password", "newpassword1").await;

        assert!(
            matches!(result, Err(BantoError::Validation { .. })),
            "{result:?}"
        );
        assert_eq!(read_slot(&state).1, login.seq);
        assert!(read_slot(&state).0.is_some());
    }

    // --- banto v2.0.0 移行（PR1a 監査の追補）---------------------------------

    /// オーナー決定（2026-10-02）: ログイン不要モードの `disabled_role` は残し、
    /// キオスク（`viewer`）から UI で admin に戻れること。ESCAPE HATCH
    /// （モードが今オンなら `auth_config_apply` は役割を問わず通る）を固定する:
    /// admin の Account → apply(true, viewer) で Local(viewer)・seq + 1 →
    /// **viewer のまま** apply(true, admin) が通って Local(admin)・seq + 1 →
    /// viewer に戻して apply(false) が通って Local → None・seq + 1。Local(viewer)
    /// は `auth_config_get` を読めて（画面表示に要る）、生の `settings_get` は
    /// `Forbidden`。
    #[tokio::test]
    async fn kiosk_viewer_can_raise_its_role_and_turn_the_mode_off() {
        let state = app_state().await;
        let admin = state
            .services
            .users
            .create_user(
                "testadmin",
                SLOT_PASSWORD,
                "Admin",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        state.set_session_for_test(Some(DesktopSession::Account(admin)));
        let (_, seq0) = read_slot(&state);

        let local_role = |state: &AppState| match read_slot(state).0 {
            Some(DesktopSession::AuthDisabledLocal(local)) => local.role,
            other => panic!("expected Local, got {other:?}"),
        };

        auth_config_apply_body(&state, true, "viewer")
            .await
            .expect("admin turns the kiosk mode on");
        assert_eq!(local_role(&state), Role::Viewer);
        assert_eq!(read_slot(&state).1, seq0 + 1);

        // The kiosk's viewer session can read the auth mode (the security
        // screen shows it) but not the raw settings table.
        let config = auth_config_get_body(&state)
            .await
            .expect("viewer reads auth_config");
        assert!(config.disabled);
        assert!(matches!(
            settings_get_body(&state, "auth.disabled").await,
            Err(BantoError::Forbidden)
        ));

        // Still viewer: the escape hatch lets it raise the role to admin.
        auth_config_apply_body(&state, true, "admin")
            .await
            .expect("viewer raises the role (escape hatch)");
        assert_eq!(local_role(&state), Role::Admin);
        assert_eq!(read_slot(&state).1, seq0 + 2);
        assert_eq!(
            settings_get_body(&state, "auth.disabled")
                .await
                .expect("admin reads settings")
                .as_deref(),
            Some("true")
        );

        // Back to viewer, then viewer turns the mode off.
        auth_config_apply_body(&state, true, "viewer")
            .await
            .expect("back to viewer");
        assert_eq!(local_role(&state), Role::Viewer);
        let (_, seq_viewer) = read_slot(&state);
        auth_config_apply_body(&state, false, "viewer")
            .await
            .expect("viewer turns the mode off (escape hatch)");
        assert!(
            !state
                .services
                .settings
                .auth_config()
                .await
                .unwrap()
                .disabled
        );
        assert_eq!(read_slot(&state), (None, seq_viewer + 1));

        // With the mode off and no session, the escape hatch is closed.
        assert!(matches!(
            auth_config_apply_body(&state, true, "admin").await,
            Err(BantoError::Unauthorized)
        ));
    }

    /// `apply_mode_to_session` from an empty slot (`false -> true`):
    /// `Installed`, seq + 1 (the shape of
    /// `s98_turning_the_mode_on_always_advances_seq`).
    #[tokio::test]
    async fn turning_the_mode_on_with_no_session_installs_local() {
        let state = app_state().await;
        let (_, seq) = read_slot(&state);
        let previous = AuthSettings {
            disabled: false,
            disabled_role: Role::Editor,
            ..AuthSettings::default()
        };
        let saved = AuthSettings {
            disabled: true,
            ..previous.clone()
        };
        let (rebind, ended) = apply_mode_to_session(&state, &previous, &saved);
        assert!(
            matches!(&rebind, LocalRebind::Installed(local) if local.role == Role::Editor),
            "{rebind:?}"
        );
        assert!(ended.is_none());
        let (session, seq_after) = read_slot(&state);
        assert!(is_local(&session));
        assert_eq!(seq_after, seq + 1);
    }

    /// admin-template の
    /// `a_desktop_session_rebound_while_its_check_was_in_flight_stays_valid`
    /// の移植（banto v1.7.0 #204 の review of #230 + banto #260）: 確認の
    /// 読み取りが飛行中に、このセッション自身のパスワード変更が rebind した
    /// 場合、その確認は `Stale { valid_now: Some(Account) }` で有効のまま。
    /// rebind されていない別ウィンドウの同じアカウントのセッションは、DB の
    /// 新しい epoch を代わりに採用されず終わる。
    #[tokio::test]
    async fn a_desktop_session_rebound_while_its_check_was_in_flight_stays_valid() {
        let pool = chronogazer_core::db::init_db_memory()
            .await
            .expect("init_db_memory");
        let changer = app_state_on(pool.clone()).await;
        let other = app_state_on(pool).await;
        changer
            .services
            .users
            .create_user(
                "target",
                SLOT_PASSWORD,
                "Target",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .unwrap();
        for state in [&changer, &other] {
            let login = login_body(state, "target".to_string(), SLOT_PASSWORD.to_string())
                .await
                .expect("login");
            assert!(login.success);
        }
        let snapshot = |state: &AppState| {
            let (session, seq) = read_slot(state);
            (session.expect("a session"), seq)
        };
        let (changer_before, changer_seq) = snapshot(&changer);
        let (other_before, other_seq) = snapshot(&other);

        change_own_password(&changer, SLOT_PASSWORD, "newpassword1")
            .await
            .expect("password change");

        let fresh = read_session_source(&changer, &changer_before)
            .await
            .unwrap()
            .fresh;
        match settle_session(&changer, &changer_before, fresh, changer_seq) {
            Settled::Stale {
                valid_now: Some(DesktopSession::Account(user)),
                ..
            } => assert_eq!(user.auth_epoch, 1),
            other => panic!("the re-bound session must stay valid, got {other:?}"),
        }
        assert!(require_role(&changer, Role::Admin, "users").await.is_ok());

        let fresh = read_session_source(&other, &other_before)
            .await
            .unwrap()
            .fresh;
        assert!(matches!(
            settle_session(&other, &other_before, fresh, other_seq),
            Settled::Settled { session: None, .. }
        ));
        assert!(other
            .auth
            .lock()
            .expect("auth mutex poisoned")
            .session
            .is_none());
    }

    // ----- `server_apply_body`（I2b: banto #287 / #288 / #294 review） -----
    //
    // admin-template v3.0.0 の同名のテスト群の写し（`free_port`・
    // `answers_http`・`port_is_free`・`drive_until!` も）に、ChronoGazer の
    // 組み込みサーバー（`chronogazer_core::rest::api_router`）を通した閲覧公開の
    // 往復を足したもの。すべて loopback 上で、ポートは OS に選ばせてから
    // 解放したものを使う。順序はポートの占有と `auth_config_lock` を握る
    // ことで決め、sleep には頼らない。

    /// Poll `$fut` until `$cond` holds (the future must not finish first).
    macro_rules! drive_until {
        ($fut:expr, $cond:expr) => {{
            let mut reached = false;
            for _ in 0..5_000 {
                if $cond {
                    reached = true;
                    break;
                }
                tokio::select! {
                    biased;
                    out = &mut $fut => panic!("finished early: {out:?}"),
                    _ = tokio::task::yield_now() => {}
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert!(reached, "the condition never held");
        }};
    }

    /// A currently free loopback port (picked by the OS, released again).
    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .expect("bind free port")
            .local_addr()
            .expect("local_addr")
            .port()
    }

    /// Whether `port` can be bound again, i.e. no listener holds it.
    fn port_is_free(port: u16) -> bool {
        std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
    }

    /// One HTTP/1.1 request to `127.0.0.1:port`; `None` when nothing
    /// answers, else (status, body).
    async fn http_on(
        port: u16,
        method: &str,
        path: &str,
        token: Option<&str>,
    ) -> Option<(u16, String)> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .ok()?;
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\
             X-Banto-Client: banto\r\nContent-Type: application/json\r\nContent-Length: 2\r\n"
        );
        if let Some(token) = token {
            request.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
        request.push_str("\r\n{}");
        stream.write_all(request.as_bytes()).await.ok()?;
        let mut response = Vec::new();
        let _ = stream.read_to_end(&mut response).await;
        let text = String::from_utf8_lossy(&response).into_owned();
        let status = text.split_whitespace().nth(1)?.parse().ok()?;
        let body = text
            .split_once("\r\n\r\n")
            .map(|(_, body)| body.to_string())
            .unwrap_or_default();
        Some((status, body))
    }

    /// Whether something answers HTTP on `127.0.0.1:port` (any status).
    async fn answers_http(port: u16) -> bool {
        http_on(port, "GET", "/api/auth/check", None)
            .await
            .is_some()
    }

    /// A state whose desktop session is the first (admin) account.
    async fn admin_app_state() -> AppState {
        let state = app_state().await;
        let admin = state
            .services
            .users
            .create_user(
                "testadmin",
                "password123",
                "管理者",
                chronogazer_core::users::Role::Admin,
            )
            .await
            .expect("setup_first_user");
        state.set_session_for_test(Some(DesktopSession::Account(admin)));
        state
    }

    /// Stop the server `server_apply_body` left running (if any).
    async fn stop_running_server(state: &AppState) {
        if let Some(running) = state.server.lock().await.live.take() {
            running.stop().await;
        }
    }

    async fn apply(
        state: &AppState,
        enabled: bool,
        port: u16,
        viewer_public: bool,
    ) -> Result<ServerStatusResult, BantoError> {
        server_apply_body(state, enabled, "127.0.0.1".to_string(), port, viewer_public).await
    }

    async fn settings_change_entries(state: &AppState) -> Vec<(String, serde_json::Value)> {
        state
            .services
            .audit
            .list(ListParams::default())
            .await
            .expect("audit list")
            .rows
            .into_iter()
            .filter(|r| r.action == "settings_change" && r.resource == "settings")
            .map(|r| {
                let detail = r
                    .detail
                    .map(|d| serde_json::from_str(&d).expect("detail json"))
                    .unwrap_or(serde_json::Value::Null);
                (r.result, detail)
            })
            .collect()
    }

    /// Normal apply: the server runs on the new port, the settings are saved
    /// (閲覧公開 included), the status reports it and the success is audited.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn server_apply_starts_saves_and_audits() {
        let state = admin_app_state().await;
        let port = free_port();

        let status = apply(&state, true, port, true).await.expect("apply");

        assert!(status.running);
        assert_eq!(status.port, port);
        assert!(status.viewer_public);
        let saved = state.services.settings.server_config().await.unwrap();
        assert_eq!(
            (
                saved.enabled,
                saved.bind.as_str(),
                saved.port,
                saved.viewer_public
            ),
            (true, "127.0.0.1", port, true)
        );
        assert!(state.server.lock().await.live.is_some());
        assert!(answers_http(port).await);
        let entries = settings_change_entries(&state).await;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, "ok");
        assert_eq!(entries[0].1["port"], port);
        assert_eq!(entries[0].1["viewerPublic"], true);

        stop_running_server(&state).await;
    }

    /// #287: the new port is taken by someone else. The apply fails, the
    /// saved settings stay on the old port, the old server is back and still
    /// answers (and `server_status` - what the screen re-reads after the
    /// error - says so), and the failure is audited as `saved: false` /
    /// `restoredPrevious: true`. 反証: 旧来の「保存 → 停止 → 起動」に戻すと、
    /// 保存値が新しいポートになり旧サーバーも止まったままになって落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn server_apply_port_in_use_restores_the_previous_server() {
        let state = admin_app_state().await;
        let port_a = free_port();
        apply(&state, true, port_a, false).await.expect("apply A");
        let occupied = std::net::TcpListener::bind("127.0.0.1:0").expect("occupy");
        let port_b = occupied.local_addr().unwrap().port();

        let result = apply(&state, true, port_b, true).await;

        assert!(result.is_err(), "{result:?}");
        let saved = state.services.settings.server_config().await.unwrap();
        assert_eq!(saved.port, port_a);
        assert!(!saved.viewer_public, "閲覧公開も保存されていない");
        assert!(state.server.lock().await.live.is_some());
        assert!(answers_http(port_a).await, "old server must be restored");
        let running = state
            .server
            .lock()
            .await
            .live
            .as_ref()
            .map(|server| server.local_addr());
        let shown = build_status(&saved, running);
        assert!(shown.running);
        assert_eq!(shown.port, port_a);
        let entries = settings_change_entries(&state).await;
        let failed: Vec<_> = entries.iter().filter(|(r, _)| r == "failed").collect();
        assert_eq!(failed.len(), 1, "{entries:?}");
        assert_eq!(failed[0].1["saved"], false);
        assert_eq!(failed[0].1["restoredPrevious"], true);
        assert_eq!(failed[0].1["port"], port_b);

        drop(occupied);
        stop_running_server(&state).await;
    }

    /// #287 with nothing running before: a port in use fails, nothing is
    /// saved, nothing runs, and `restoredPrevious` is `true` (there was
    /// nothing to restore).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn server_apply_port_in_use_from_stopped_saves_nothing() {
        let state = admin_app_state().await;
        let before = state.services.settings.server_config().await.unwrap();
        let occupied = std::net::TcpListener::bind("127.0.0.1:0").expect("occupy");
        let port = occupied.local_addr().unwrap().port();

        let result = apply(&state, true, port, false).await;

        assert!(result.is_err(), "{result:?}");
        assert_eq!(
            state.services.settings.server_config().await.unwrap(),
            before
        );
        assert!(state.server.lock().await.live.is_none());
        let entries = settings_change_entries(&state).await;
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert_eq!(entries[0].0, "failed");
        assert_eq!(entries[0].1["restoredPrevious"], true);
        drop(occupied);
    }

    /// #288: with `auth.disabled` stored, enabling the LAN server without
    /// 閲覧公開 is refused BEFORE anything is stopped; with 閲覧公開 it works
    /// (「ログイン不要モード + LAN」は閲覧公開 ON のときだけ).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn server_apply_refuses_lan_without_viewer_public_when_auth_disabled() {
        let state = admin_app_state().await;
        let port_a = free_port();
        // Running with 閲覧公開 ON makes disabling auth legal.
        apply(&state, true, port_a, true).await.expect("apply A");
        let mut auth = state.services.settings.auth_config().await.unwrap();
        auth.disabled = true;
        state
            .services
            .settings
            .set_auth_config(&auth)
            .await
            .expect("auth");
        let before = state.services.settings.server_config().await.unwrap();

        let result = apply(&state, true, free_port(), false).await;

        assert!(result.is_err(), "{result:?}");
        assert!(
            state.server.lock().await.live.is_some(),
            "nothing was stopped"
        );
        assert!(answers_http(port_a).await);
        assert_eq!(
            state.services.settings.server_config().await.unwrap(),
            before
        );

        let status = apply(&state, true, port_a, true).await.expect("viewer ON");
        assert!(status.running);
        assert!(answers_http(port_a).await);

        stop_running_server(&state).await;
    }

    /// The other half of #288 on the desktop: turning ログイン不要モード on
    /// while LAN access is enabled is refused without 閲覧公開 and allowed
    /// with it (`auth_config_apply` → banto `set_auth_config`).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn auth_disabled_with_lan_requires_viewer_public() {
        let state = admin_app_state().await;
        let port = free_port();
        apply(&state, true, port, false).await.expect("LAN on");

        let refused = auth_config_apply_body(&state, true, "viewer").await;
        assert!(refused.is_err(), "{refused:?}");
        assert!(
            !state
                .services
                .settings
                .auth_config()
                .await
                .unwrap()
                .disabled
        );

        apply(&state, true, port, true).await.expect("閲覧公開 ON");
        let applied = auth_config_apply_body(&state, true, "viewer")
            .await
            .expect("閲覧公開 ON なら許される");
        assert!(applied.disabled);

        stop_running_server(&state).await;
    }

    /// #294 review: an `auth.disabled = true` save that lands while the apply
    /// is waiting for `auth_config_lock` (after its bind) is seen by the
    /// apply's final validation. The apply fails, the stored `server.*` is
    /// unchanged and the new port is released again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn server_apply_is_serialized_with_auth_config_writes() {
        let state = admin_app_state().await;
        let before = state.services.settings.server_config().await.unwrap();
        let port = free_port();
        let guard = state.auth_config_lock.lock().await;

        let applying = apply(&state, true, port, false);
        tokio::pin!(applying);
        // The listener is bound => the apply is at its save, which needs the
        // lock we hold.
        drive_until!(applying, !port_is_free(port));
        assert_stays_pending!(applying);
        assert_eq!(
            state.services.settings.server_config().await.unwrap(),
            before
        );

        let mut auth = state.services.settings.auth_config().await.unwrap();
        auth.disabled = true;
        state
            .services
            .settings
            .set_auth_config(&auth)
            .await
            .expect("auth");
        drop(guard);
        let result = applying.await;

        assert!(result.is_err(), "{result:?}");
        assert_eq!(
            state.services.settings.server_config().await.unwrap(),
            before
        );
        assert!(state.server.lock().await.live.is_none());
        assert!(port_is_free(port), "the new listener must be released");
    }

    /// 閲覧公開の往復を ChronoGazer の組み込みサーバーで: ON で適用すると
    /// 未ログインのクライアントが `POST /api/auth/grant/publicViewer` で
    /// 閲覧者のトークンを得て読める（書けない）。OFF で適用し直すと、その
    /// トークンは新しいサーバーでも `401` になり（ADR-0017: 保存の後の
    /// `revoke_grant_tokens`）、発行も `403`。本物のログインのセッションは
    /// 残る。反証: `chronogazer_core::server_admin` の `save_server_config_locked` の失効を外すと、OFF 後も
    /// トークンが読めて落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn server_apply_viewer_public_round_trip_and_revocation() {
        let state = admin_app_state().await;
        let port = free_port();
        apply(&state, true, port, true).await.expect("ON");

        let (status, body) = http_on(port, "POST", "/api/auth/grant/publicViewer", None)
            .await
            .expect("answers");
        assert_eq!(status, 200, "{body}");
        let body: serde_json::Value = serde_json::from_str(&body).unwrap();
        let viewer = body["token"].as_str().expect("token").to_string();
        let (status, _) = http_on(port, "GET", "/api/tags", Some(&viewer))
            .await
            .unwrap();
        assert_eq!(status, 200);
        let (status, _) = http_on(port, "DELETE", "/api/tags/1", Some(&viewer))
            .await
            .unwrap();
        assert_eq!(status, 403);
        let account = rest_login(&state.services.rest_auth, "testadmin", false).await;

        apply(&state, true, port, false).await.expect("OFF");

        assert!(!state.services.rest_auth.verify(&viewer));
        let (status, _) = http_on(port, "GET", "/api/tags", Some(&viewer))
            .await
            .unwrap();
        assert_eq!(status, 401);
        let (status, _) = http_on(port, "POST", "/api/auth/grant/publicViewer", None)
            .await
            .unwrap();
        assert_eq!(status, 403);
        assert!(state.services.rest_auth.verify(&account), "ログインは残る");
        let (status, _) = http_on(port, "GET", "/api/tags", Some(&account))
            .await
            .unwrap();
        assert_eq!(status, 200);

        stop_running_server(&state).await;
    }

    /// 閲覧公開 OFF で適用すると、LAN を止める（`enabled = false`）ときも
    /// 発行済みの閲覧者のトークンは失効する（admin-template v3.0.0 の
    /// `server_apply_with_viewer_public_off_revokes_public_viewer_tokens`）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn server_apply_with_viewer_public_off_revokes_public_viewer_tokens() {
        let state = admin_app_state().await;
        let spec = banto_server::GrantSpec::public_viewer(state.services.settings.clone());
        let token = state
            .services
            .rest_auth
            .issue_grant_token(&spec, state.services.rest_auth.grant_generation(&spec.kind))
            .expect("issued");
        assert!(state.services.rest_auth.verify(&token));

        apply(&state, false, free_port(), false)
            .await
            .expect("apply");

        assert!(!state.services.rest_auth.verify(&token));
    }

    /// I2b（PR #499 レビュー P2）: ログイン不要モード + LAN + 閲覧公開が全部
    /// ON の状態から、閲覧公開を外し LAN も止めて適用する（画面で閲覧公開を
    /// 先に外した場合の操作順）。適用は通り、サーバーは止まり、発行済みの
    /// 閲覧者のトークンは失効する。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn server_apply_auth_disabled_stop_lan_and_viewer_public_revokes_tokens() {
        let state = admin_app_state().await;
        let port = free_port();
        apply(&state, true, port, true).await.expect("ON");
        let mut auth = state.services.settings.auth_config().await.unwrap();
        auth.disabled = true;
        state
            .services
            .settings
            .set_auth_config(&auth)
            .await
            .expect("auth");
        let (_, body) = http_on(port, "POST", "/api/auth/grant/publicViewer", None)
            .await
            .expect("answers");
        let body: serde_json::Value = serde_json::from_str(&body).unwrap();
        let viewer = body["token"].as_str().expect("token").to_string();
        assert!(state.services.rest_auth.verify(&viewer));

        let status = apply(&state, false, port, false).await.expect("stop");

        assert!(!status.running);
        assert!(state.server.lock().await.live.is_none());
        let saved = state.services.settings.server_config().await.unwrap();
        assert!(!saved.enabled && !saved.viewer_public);
        assert!(
            !state.services.rest_auth.verify(&viewer),
            "閲覧者のトークンは失効"
        );
        assert!(port_is_free(port));
    }

    /// `enabled = false` stops the running server (its port is released) and
    /// saves `enabled = false`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn server_apply_disabled_stops_the_running_server() {
        let state = admin_app_state().await;
        let port = free_port();
        apply(&state, true, port, false).await.expect("start");
        assert!(answers_http(port).await);

        let status = apply(&state, false, port, false).await.expect("stop");

        assert!(!status.running);
        assert!(state.server.lock().await.live.is_none());
        assert!(
            !state
                .services
                .settings
                .server_config()
                .await
                .unwrap()
                .enabled
        );
        assert!(port_is_free(port));
    }

    /// A non-admin is refused and nothing changes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn server_apply_is_admin_only() {
        let state = app_state().await;
        let viewer = state
            .services
            .users
            .create_user("viewer", "password123", "閲覧者", Role::Viewer)
            .await
            .expect("create_user");
        state.set_session_for_test(Some(DesktopSession::Account(viewer)));
        let before = state.services.settings.server_config().await.unwrap();
        let port = free_port();

        let err = apply(&state, true, port, false).await.unwrap_err();

        assert!(matches!(err, BantoError::Forbidden), "{err:?}");
        assert_eq!(
            state.services.settings.server_config().await.unwrap(),
            before
        );
        assert!(state.server.lock().await.live.is_none());
        assert!(port_is_free(port));
        assert!(settings_change_entries(&state).await.is_empty());
    }

    /// 起動時の自動開始の判定（[`lan_autostart_allowed`]）の総当たり: LAN が
    /// 有効で、「ログイン不要モード + LAN」なら閲覧公開 ON のときだけ。
    /// 反証: 旧来の `!(disabled && enabled)` に戻すと、閲覧公開 ON の行が
    /// 落ちる。
    #[test]
    fn lan_autostart_allowed_table() {
        let cases = [
            // (auth.disabled, server.enabled, viewer_public, expected)
            (false, false, false, false),
            (false, false, true, false),
            (false, true, false, true),
            (false, true, true, true),
            (true, false, false, false),
            (true, false, true, false),
            (true, true, false, false),
            (true, true, true, true),
        ];
        for (disabled, enabled, viewer_public, expected) in cases {
            let auth = AuthSettings {
                disabled,
                ..AuthSettings::default()
            };
            let server = ServerSettings {
                enabled,
                viewer_public,
                ..ServerSettings::default()
            };
            assert_eq!(
                lan_autostart_allowed(&auth, &server),
                expected,
                "disabled={disabled} enabled={enabled} viewer_public={viewer_public}"
            );
        }
    }

    // --- #532: 記録計の側のしきい値（Tauri 経路） -----------------------------

    /// **#532（Tauri 経路）**: REST と同じサービス・同じ検証・同じ監査の形。
    /// viewer は読むだけ（保存は `Forbidden` で `denied` を監査）、editor は保存
    /// でき、古い版は `expectedRevision` の検証エラー。`tags_delete` でタグを消すと
    /// しきい値の行も消える。タグの作成・更新は値付きのしきい値を断る。
    ///
    /// 反証（2026-10-08 実施）: `tags_update_body` の `input.reject_thresholds()?` を
    /// 消すと、`expect_err("タグにしきい値…")` が落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tag_threshold_commands_rbac_audit_conflict_and_cascade() {
        let state = app_state().await;
        let editor = state
            .services
            .users
            .create_user("editor", "password123", "編集者", Role::Editor)
            .await
            .expect("create editor");
        let viewer = state
            .services
            .users
            .create_user("viewer", "password123", "閲覧者", Role::Viewer)
            .await
            .expect("create viewer");
        let conn = state
            .services
            .plc_connections
            .create_settings(connection_payload("plc", "modbus-tcp").into_create_input())
            .await
            .expect("create connection");
        let group = state
            .services
            .collection_groups
            .create(
                CollectionGroupPayload {
                    name: "cg".to_string(),
                    plc_connection_id: conn.id,
                    period_ms: 1000,
                    enabled: true,
                }
                .into(),
            )
            .await
            .expect("create collection group");
        let tag = state
            .services
            .tags
            .create(tag_payload("t1", group.id, "40001").into())
            .await
            .expect("create tag");
        let body = |h: Option<f64>, expected: Option<i64>| TagThresholdsPayload {
            threshold_h: h,
            expected_revision: expected,
            ..TagThresholdsPayload::default()
        };

        // viewer: 読めるが保存できない。
        state.set_session_for_test(Some(DesktopSession::Account(viewer)));
        assert!(tag_thresholds_list_body(&state).await.unwrap().is_empty());
        let err = tag_thresholds_update_body(&state, tag.id, body(Some(80.0), Some(0)))
            .await
            .expect_err("viewer が保存できてしまった");
        assert!(matches!(err, BantoError::Forbidden), "{err:?}");

        // editor: 保存 → 古い版は拒否。
        state.set_session_for_test(Some(DesktopSession::Account(editor)));
        let saved = tag_thresholds_update_body(&state, tag.id, body(Some(80.0), Some(0)))
            .await
            .expect("save");
        assert_eq!(saved.threshold_h, Some(80.0));
        assert_eq!(saved.revision, 1);
        let err = tag_thresholds_update_body(&state, tag.id, body(Some(70.0), Some(0)))
            .await
            .expect_err("古い版");
        assert_eq!(only_field_error(err).field, "expectedRevision");
        assert_eq!(tag_thresholds_list_body(&state).await.unwrap(), vec![saved]);

        // タグの更新は値付きのしきい値を断る（`null` は通る）。
        let mut with_threshold = tag_payload("t1", group.id, "40001");
        with_threshold.threshold_h = Some(1.0);
        let err = tags_update_body(&state, tag.id, with_threshold)
            .await
            .expect_err("タグにしきい値を保存できてしまった");
        assert_eq!(only_field_error(err).field, "thresholdH");
        tags_update_body(&state, tag.id, tag_payload("t1改", group.id, "40001"))
            .await
            .expect("しきい値なしのタグの更新は通る");

        // タグを消すと、しきい値も消える。
        tags_delete_body(&state, tag.id).await.expect("delete tag");
        assert!(tag_thresholds_list_body(&state).await.unwrap().is_empty());

        let page = state
            .services
            .audit
            .list(ListParams::default())
            .await
            .expect("audit list");
        let mut rows: Vec<_> = page
            .rows
            .into_iter()
            .filter(|row| row.resource == "tag_thresholds")
            .collect();
        rows.sort_by_key(|row| row.id);
        let actions: Vec<(String, String, String)> = rows
            .into_iter()
            .map(|row| (row.action, row.result, row.origin))
            .collect();
        assert_eq!(
            actions,
            [("denied", "denied", "tauri"), ("update", "ok", "tauri")].map(|(a, r, o)| (
                a.to_string(),
                r.to_string(),
                o.to_string()
            ))
        );
    }

    // --- #393: 表示グループ（Tauri 経路） ---------------------------------------

    fn display_group_input(name: &str, kind: &str, tag_ids: &[i64]) -> DisplayGroupPayload {
        serde_json::from_value(serde_json::json!({
            "name": name,
            "bundle": null,
            "kind": kind,
            "pens": tag_ids.iter().map(|id| serde_json::json!({ "tagId": id })).collect::<Vec<_>>(),
        }))
        .expect("DisplayGroupPayload")
    }

    /// `display_groups` の監査の (action, result, origin)。
    async fn display_group_audit(state: &AppState) -> Vec<(String, String, String)> {
        let page = state
            .services
            .audit
            .list(ListParams::default())
            .await
            .expect("audit list");
        let mut rows: Vec<_> = page
            .rows
            .into_iter()
            .filter(|row| row.resource == "display_groups")
            .collect();
        rows.sort_by_key(|row| row.id);
        rows.into_iter()
            .map(|row| (row.action, row.result, row.origin))
            .collect()
    }

    /// **#393（Tauri 経路）**: REST と同じサービス・同じ検証・同じ監査の形。
    /// viewer は読むだけ（書き込みは `Forbidden` で `denied` を監査）、editor は
    /// 作成・更新・並べ替え・削除ができ、古い版の更新は `expectedRevision` の
    /// 検証エラー。ペンに割り当てたタグの `tags_delete` は参照元つきで拒否する。
    ///
    /// 反証（2026-10-08 実施）: `tags_delete_body` を `state.tags.delete(id)` に
    /// 戻すと、`expect_err("参照されているタグ…")` が落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn display_group_commands_crud_rbac_audit_and_tag_delete_refusal() {
        let state = app_state().await;
        let editor = state
            .services
            .users
            .create_user("editor", "password123", "編集者", Role::Editor)
            .await
            .expect("create editor");
        let viewer = state
            .services
            .users
            .create_user("viewer", "password123", "閲覧者", Role::Viewer)
            .await
            .expect("create viewer");

        let conn = state
            .services
            .plc_connections
            .create_settings(connection_payload("plc", "modbus-tcp").into_create_input())
            .await
            .expect("create connection");
        let group = state
            .services
            .collection_groups
            .create(
                CollectionGroupPayload {
                    name: "cg".to_string(),
                    plc_connection_id: conn.id,
                    period_ms: 1000,
                    enabled: true,
                }
                .into(),
            )
            .await
            .expect("create collection group");
        let mut tag_ids = Vec::new();
        for (name, address) in [("t1", "40001"), ("t2", "40002")] {
            let tag = state
                .services
                .tags
                .create(tag_payload(name, group.id, address).into())
                .await
                .expect("create tag");
            tag_ids.push(tag.id);
        }

        // viewer: 読めるが書けない。
        state.set_session_for_test(Some(DesktopSession::Account(viewer)));
        assert!(display_groups_list_body(&state).await.unwrap().is_empty());
        let err = display_groups_create_body(&state, display_group_input("L1", "trend", &tag_ids))
            .await
            .expect_err("viewer が作成できてしまった");
        assert!(matches!(err, BantoError::Forbidden), "{err:?}");

        // editor: 作成 → 更新 → 古い版 → 並べ替え → タグの削除の拒否 → 削除。
        state.set_session_for_test(Some(DesktopSession::Account(editor)));
        let created =
            display_groups_create_body(&state, display_group_input("L1", "trend", &tag_ids))
                .await
                .expect("create");
        let other = display_groups_create_body(&state, display_group_input("L2", "bar", &[]))
            .await
            .expect("create other");
        let err = display_groups_create_body(&state, display_group_input("L1", "gauge", &[]))
            .await
            .expect_err("同名");
        assert_eq!(only_field_error(err).field, "name");

        let mut edit = display_group_input("L1改", "digital", &tag_ids[..1]);
        edit.expected_revision = Some(created.revision);
        let updated = display_groups_update_body(&state, created.id, edit.clone())
            .await
            .expect("update");
        assert_eq!(updated.revision, created.revision + 1);
        let err = display_groups_update_body(&state, created.id, edit)
            .await
            .expect_err("古い版");
        assert_eq!(only_field_error(err).field, "expectedRevision");

        let reordered = display_groups_reorder_body(&state, vec![other.id, created.id])
            .await
            .expect("reorder");
        assert_eq!(reordered[0].id, other.id);

        let err = tags_delete_body(&state, tag_ids[0])
            .await
            .expect_err("参照されているタグが消せてしまった");
        let field = only_field_error(err);
        assert_eq!(field.field, "displayGroups");
        assert!(field.message.contains("「L1改」"), "{}", field.message);
        assert!(state.services.tags.get(tag_ids[0]).await.is_ok());
        tags_delete_body(&state, tag_ids[1])
            .await
            .expect("参照されていないタグは消せる");

        display_groups_delete_body(&state, created.id)
            .await
            .expect("delete");
        tags_delete_body(&state, tag_ids[0])
            .await
            .expect("グループを消せばタグも消せる");

        assert_eq!(
            display_group_audit(&state).await,
            [
                ("denied", "denied"),
                ("create", "ok"),
                ("create", "ok"),
                ("update", "ok"),
                ("reorder", "ok"),
                ("delete", "ok"),
            ]
            .map(|(action, result)| (
                action.to_string(),
                result.to_string(),
                "tauri".to_string()
            ))
        );
    }

    fn report_input(name: &str, items: serde_json::Value, revision: Option<i64>) -> ReportPayload {
        serde_json::from_value(serde_json::json!({
            "name": name,
            "kind": "daily",
            "pages": [{ "items": items }],
            "expectedRevision": revision,
        }))
        .expect("ReportPayload")
    }

    #[tokio::test]
    async fn reports_print_rejects_editor_and_auth_disabled_admin() {
        let state = app_state().await;
        let editor = state
            .services
            .users
            .create_user("writer", "password123", "編集者", Role::Editor)
            .await
            .unwrap();
        state.set_session_for_test(Some(DesktopSession::Account(editor)));
        assert!(matches!(
            reports_print_configure_body(&state, 999, None).await,
            Err(BantoError::Forbidden)
        ));
        let admin = state
            .services
            .users
            .create_user("printer", "password123", "管理者", Role::Admin)
            .await
            .unwrap();
        state.set_session_for_test(Some(DesktopSession::Account(admin)));
        assert!(matches!(
            reports_print_configure_body(&state, 999, None).await,
            Err(BantoError::NotFound { .. })
        ));
        let config = state.services.settings.auth_config().await.unwrap();
        state
            .services
            .settings
            .set_auth_config(&AuthSettings {
                disabled: true,
                disabled_role: Role::Admin,
                ..config
            })
            .await
            .unwrap();
        state.set_session_for_test(Some(DesktopSession::AuthDisabledLocal(local_identity(
            Role::Admin,
        ))));
        assert!(matches!(
            reports_print_configure_body(&state, 999, None).await,
            Err(BantoError::Forbidden)
        ));
    }

    #[tokio::test]
    async fn reports_complete_requires_a_real_editor_and_audits_denials() {
        let state = app_state().await;
        let request = || CompleteRequest {
            report_id: 999,
            kind: "daily".into(),
            period: "2026-12-01".into(),
            expected_revision: 0,
            expected_definition_revision: 1,
            reason: "確認済み".into(),
            accept_missing: false,
            confirmation_id: "test".into(),
        };
        state.set_session_for_test(None);
        assert!(matches!(
            reports_complete_body(&state, request()).await,
            Err(BantoError::Unauthorized)
        ));
        let viewer = state
            .services
            .users
            .create_user("reader", "password123", "閲覧者", Role::Viewer)
            .await
            .unwrap();
        state.set_session_for_test(Some(DesktopSession::Account(viewer)));
        assert!(matches!(
            reports_complete_body(&state, request()).await,
            Err(BantoError::Forbidden)
        ));
        let editor = state
            .services
            .users
            .create_user("writer", "password123", "編集者", Role::Editor)
            .await
            .unwrap();
        state.set_session_for_test(Some(DesktopSession::Account(editor)));
        assert!(matches!(
            reports_complete_body(&state, request()).await,
            Err(BantoError::NotFound { .. })
        ));
        let config = state.services.settings.auth_config().await.unwrap();
        state
            .services
            .settings
            .set_auth_config(&AuthSettings {
                disabled: true,
                disabled_role: Role::Admin,
                ..config
            })
            .await
            .unwrap();
        state.set_session_for_test(Some(DesktopSession::AuthDisabledLocal(local_identity(
            Role::Admin,
        ))));
        assert!(matches!(
            reports_complete_body(&state, request()).await,
            Err(BantoError::Forbidden)
        ));
        let page = state
            .services
            .audit
            .list(ListParams::default())
            .await
            .unwrap();
        assert_eq!(
            page.rows
                .iter()
                .filter(|row| row.resource == report_finals::RESOURCE
                    && row.origin == "tauri"
                    && row.result == "denied")
                .count(),
            2
        );
    }

    #[tokio::test]
    async fn report_day_starts_are_changed_only_by_a_logged_in_admin() {
        let state = app_state().await;
        let input = |revision| ReportDayStartPayload {
            apply_from: "2026-12-24".into(),
            time: "08:30".into(),
            expected_revision: Some(revision),
        };
        state.set_session_for_test(None);
        assert!(matches!(
            report_day_starts_list_body(&state).await,
            Err(BantoError::Unauthorized)
        ));
        assert!(matches!(
            report_day_starts_add_body(&state, input(0)).await,
            Err(BantoError::Unauthorized)
        ));
        let time = |revision| ReportDayStartTimePayload {
            time: "07:30".into(),
            expected_revision: Some(revision),
        };
        assert!(matches!(
            report_day_starts_update_body(&state, "2026-12-24", time(0)).await,
            Err(BantoError::Unauthorized)
        ));
        for (name, role) in [("reader", Role::Viewer), ("writer", Role::Editor)] {
            let user = state
                .services
                .users
                .create_user(name, "password123", name, role)
                .await
                .unwrap();
            state.set_session_for_test(Some(DesktopSession::Account(user)));
            assert_eq!(
                report_day_starts_list_body(&state).await.unwrap().revision,
                0
            );
            assert!(matches!(
                report_day_starts_add_body(&state, input(0)).await,
                Err(BantoError::Forbidden)
            ));
            assert!(matches!(
                report_day_starts_update_body(&state, "2026-12-24", time(0)).await,
                Err(BantoError::Forbidden)
            ));
            assert!(matches!(
                report_day_starts_remove_body(&state, "2026-12-24", Some(0)).await,
                Err(BantoError::Forbidden)
            ));
        }
        let admin = state
            .services
            .users
            .create_user("boss", "password123", "管理者", Role::Admin)
            .await
            .unwrap();
        state.set_session_for_test(Some(DesktopSession::Account(admin)));
        let added = report_day_starts_add_body(&state, input(0)).await.unwrap();
        assert_eq!(added.revision, 1);
        assert_eq!(added.starts[0].changed_by.as_deref(), Some("boss"));
        let err = report_day_starts_add_body(&state, input(0))
            .await
            .expect_err("古い版");
        assert_eq!(only_field_error(err).field, "expectedRevision");
        let err = report_day_starts_update_body(&state, "2026-12-24", time(0))
            .await
            .expect_err("古い版");
        assert_eq!(only_field_error(err).field, "expectedRevision");
        let changed = report_day_starts_update_body(&state, "2026-12-24", time(1))
            .await
            .unwrap();
        assert_eq!((changed.revision, changed.starts.len()), (2, 1));
        assert_eq!(changed.starts[0].time, "07:30");
        let removed = report_day_starts_remove_body(&state, "2026-12-24", Some(2))
            .await
            .unwrap();
        assert!(removed.starts.is_empty());

        let page = state
            .services
            .audit
            .list(ListParams::default())
            .await
            .unwrap();
        let count = |action: &str, result: &str| {
            page.rows
                .iter()
                .filter(|row| {
                    row.resource == report_day_starts::RESOURCE
                        && row.origin == "tauri"
                        && row.action == action
                        && row.result == result
                })
                .count()
        };
        assert_eq!(count("denied", "denied"), 6);
        for action in ["create", "update", "delete"] {
            assert_eq!(count(action, "ok"), 1, "{action}");
        }
    }

    /// 変えた人の名前は管理者のログインだけに返す。ログイン不要モードは、役割が admin でも除く。
    #[tokio::test]
    async fn report_day_starts_show_who_changed_them_only_to_a_logged_in_admin() {
        let state = app_state().await;
        let mut users = vec![];
        for (name, role) in [
            ("boss", Role::Admin),
            ("reader", Role::Viewer),
            ("writer", Role::Editor),
        ] {
            let user = state
                .services
                .users
                .create_user(name, "password123", name, role)
                .await
                .unwrap();
            users.push(DesktopSession::Account(user));
        }
        let boss = users.remove(0);
        state.set_session_for_test(Some(boss.clone()));
        let input = ReportDayStartPayload {
            apply_from: "2026-12-24".into(),
            time: "08:30".into(),
            expected_revision: Some(0),
        };
        let added = report_day_starts_add_body(&state, input).await.unwrap();
        let shown = report_day_starts_list_body(&state).await.unwrap();
        assert_eq!(shown, added);
        assert_eq!(shown.starts[0].changed_by.as_deref(), Some("boss"));
        let mut hidden = serde_json::to_value(&shown).unwrap();
        let row = hidden["starts"][0].as_object_mut().unwrap();
        row.remove("changedBy").unwrap();
        for user in users {
            state.set_session_for_test(Some(user));
            let read = report_day_starts_list_body(&state).await.unwrap();
            assert_eq!(serde_json::to_value(read).unwrap(), hidden);
        }
        state.set_session_for_test(Some(boss));
        auth_config_apply_body(&state, true, "admin").await.unwrap();
        assert!(matches!(
            read_slot(&state).0,
            Some(DesktopSession::AuthDisabledLocal(_))
        ));
        let read = report_day_starts_list_body(&state).await.unwrap();
        assert_eq!(serde_json::to_value(read).unwrap(), hidden);
    }

    /// **#1232 段 1a（Tauri 経路）**: REST と同じサービス・同じ検証・同じ監査の形。viewer は
    /// 読むだけ（`Forbidden`）、editor は作成・更新・写し・削除ができ、積算の設定が `none` の
    /// タグを積算に選ぶ保存・古い版の保存は `field_errors` で断られる。帳票が使うタグの
    /// `tags_delete` は参照元の帳票の名前を並べて拒否する。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn report_commands_crud_rbac_audit_validation_and_tag_delete_refusal() {
        let state = app_state().await;
        let editor = state
            .services
            .users
            .create_user("editor", "password123", "編集者", Role::Editor)
            .await
            .expect("create editor");
        let viewer = state
            .services
            .users
            .create_user("viewer", "password123", "閲覧者", Role::Viewer)
            .await
            .expect("create viewer");
        let conn = state
            .services
            .plc_connections
            .create_settings(connection_payload("plc", "modbus-tcp").into_create_input())
            .await
            .expect("create connection");
        let group = state
            .services
            .collection_groups
            .create(
                CollectionGroupPayload {
                    name: "cg".to_string(),
                    plc_connection_id: conn.id,
                    period_ms: 1000,
                    enabled: true,
                }
                .into(),
            )
            .await
            .expect("create collection group");
        let tag = state
            .services
            .tags
            .create(tag_payload("t1", group.id, "40001").into())
            .await
            .expect("create tag");
        let items = serde_json::json!([{ "tagId": tag.id, "aggregation": "average" }]);

        // viewer: 読めるが書けない。
        state.set_session_for_test(Some(DesktopSession::Account(viewer)));
        assert!(reports_list_body(&state).await.unwrap().is_empty());
        let err = reports_create_body(&state, report_input("R1", items.clone(), None))
            .await
            .expect_err("viewer が作成できてしまった");
        assert!(matches!(err, BantoError::Forbidden), "{err:?}");

        // editor: 作成 → 検証エラー → 更新 → 古い版 → 写し。
        state.set_session_for_test(Some(DesktopSession::Account(editor)));
        let created = reports_create_body(&state, report_input("R1", items.clone(), None))
            .await
            .expect("create");
        let err = reports_create_body(
            &state,
            report_input(
                "R2",
                serde_json::json!([{ "tagId": tag.id, "aggregation": "integral", "unit": "m3" }]),
                None,
            ),
        )
        .await
        .expect_err("積算の設定が無いタグを積算に選べてしまった");
        assert_eq!(only_field_error(err).field, "pages[0].items[0].aggregation");
        let updated = reports_update_body(
            &state,
            created.id,
            report_input("R1改", items.clone(), Some(created.revision)),
        )
        .await
        .expect("update");
        assert_eq!(updated.revision, created.revision + 1);
        let err = reports_update_body(
            &state,
            created.id,
            report_input("R1古", items.clone(), Some(created.revision)),
        )
        .await
        .expect_err("古い版");
        assert_eq!(only_field_error(err).field, "expectedRevision");
        // 版を付けない更新も断られ、帳票は変わらない。
        let err = reports_update_body(
            &state,
            created.id,
            report_input("R1版なし", items.clone(), None),
        )
        .await
        .expect_err("版なし");
        assert_eq!(only_field_error(err).field, "expectedRevision");
        assert_eq!(reports_get_body(&state, created.id).await.unwrap(), updated);
        let copy = reports_duplicate_body(
            &state,
            created.id,
            ReportDuplicatePayload {
                name: "R1の写し".to_string(),
            },
        )
        .await
        .expect("duplicate");
        assert_eq!(copy.pages, updated.pages);
        assert_eq!(reports_get_body(&state, copy.id).await.unwrap(), copy);
        assert_eq!(reports_list_body(&state).await.unwrap().len(), 2);

        // タグの削除の拒否 → 帳票を消せばタグも消せる。
        let err = tags_delete_body(&state, tag.id)
            .await
            .expect_err("帳票が使うタグが消せてしまった");
        let field = only_field_error(err);
        assert_eq!(field.field, "reports");
        assert!(
            field.message.contains("「R1の写し」「R1改」"),
            "{}",
            field.message
        );
        reports_delete_body(&state, created.id)
            .await
            .expect("delete");
        reports_delete_body(&state, copy.id).await.expect("delete");
        tags_delete_body(&state, tag.id)
            .await
            .expect("帳票を消せばタグも消せる");

        let page = state
            .services
            .audit
            .list(ListParams::default())
            .await
            .expect("audit list");
        let mut rows: Vec<_> = page
            .rows
            .into_iter()
            .filter(|row| row.resource == "reports")
            .collect();
        rows.sort_by_key(|row| row.id);
        let actual: Vec<(String, String, String)> = rows
            .into_iter()
            .map(|row| (row.action, row.result, row.origin))
            .collect();
        assert_eq!(
            actual,
            [
                ("denied", "denied"),
                ("create", "ok"),
                ("update", "ok"),
                ("create", "ok"),
                ("delete", "ok"),
                ("delete", "ok"),
            ]
            .map(|(action, result)| (
                action.to_string(),
                result.to_string(),
                "tauri".to_string()
            ))
        );
    }

    /// `free_trends` の監査の (action, result, origin, actor_username)。
    async fn free_trend_audit(state: &AppState) -> Vec<(String, String, String, String)> {
        let page = state
            .services
            .audit
            .list(ListParams::default())
            .await
            .expect("audit list");
        let mut rows: Vec<_> = page
            .rows
            .into_iter()
            .filter(|row| row.resource == "free_trends")
            .collect();
        rows.sort_by_key(|row| row.id);
        rows.into_iter()
            .map(|row| {
                (
                    row.action,
                    row.result,
                    row.origin,
                    row.actor_username.unwrap_or_default(),
                )
            })
            .collect()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn trend_notes_disabled_login_is_read_only_and_denials_are_audited() {
        let state = app_state().await;
        let mut config = state.services.settings.auth_config().await.unwrap();
        config.disabled = true;
        config.disabled_role = Role::Admin;
        state
            .services
            .settings
            .set_auth_config(&config)
            .await
            .unwrap();
        state.set_session_for_test(Some(DesktopSession::AuthDisabledLocal(UserIdentity {
            id: LOCAL_SESSION_ID,
            username: "local".into(),
            display_name: "ローカルユーザー".into(),
            role: Role::Admin,
            auth_epoch: 0,
            account_uid: None,
        })));
        let (identity, actor) = trend_session(&state, TREND_NOTES_RESOURCE).await.unwrap();
        assert!(matches!(actor, FreeTrendActor::ReadOnly));
        let input = NoteCreate {
            request_id: "a1bcde00-0000-4000-8000-000000000001".into(),
            tag_id: 1,
            time_ms: 1,
            end_ms: None,
            value: None,
            text: "試料採取".into(),
        };
        let result = trend_notes_service(&state).create(&actor, &input).await;
        assert!(matches!(
            audit_note_change(&state, &identity, "create", result).await,
            Err(BantoError::Forbidden)
        ));
        let audit = state
            .services
            .audit
            .list(ListParams::default())
            .await
            .unwrap();
        let row = audit
            .rows
            .iter()
            .find(|r| r.resource == "trend_notes")
            .unwrap();
        assert_eq!(row.origin, "tauri");
        assert_eq!(row.result, "denied");
        assert!(row.detail.is_none());
    }

    fn free_trend_input(name: &str, tag_ids: &[i64], revision: Option<i64>) -> FreeTrendPayload {
        serde_json::from_value(serde_json::json!({
            "name": name,
            "pens": tag_ids.iter().map(|id| serde_json::json!({ "tagId": id })).collect::<Vec<_>>(),
            "expectedRevision": revision,
        }))
        .expect("FreeTrendPayload")
    }

    /// オーナーの P2（2026-11-20）: 作った人はアカウントの ID で見分ける。viewer の alice が作る →
    /// alice を消す → 同じ名前の viewer を作り直す。新しい alice は変更・削除が `Forbidden` で
    /// `canEdit` は false、editor は変えられる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_recreated_account_with_the_same_name_cannot_change_the_old_free_trend() {
        let state = app_state().await;
        let users = &state.services.users;
        let old = users
            .create_user("alice", "password123", "alice", Role::Viewer)
            .await
            .expect("create alice");
        let editor = users
            .create_user("editor", "password123", "editor", Role::Editor)
            .await
            .expect("create editor");
        state.set_session_for_test(Some(DesktopSession::Account(old.clone())));
        let created = free_trends_create_body(&state, free_trend_input("A", &[], None))
            .await
            .expect("alice create");
        assert!(created.can_edit);

        users.delete_user(old.id, None).await.expect("delete alice");
        let new = users
            .create_user("alice", "password456", "alice", Role::Viewer)
            .await
            .expect("recreate alice");
        assert_ne!(new.id, old.id);
        state.set_session_for_test(Some(DesktopSession::Account(new)));
        assert!(
            !free_trends_get_body(&state, created.id)
                .await
                .unwrap()
                .can_edit
        );
        assert!(!free_trends_list_body(&state).await.unwrap()[0].can_edit);
        let err =
            free_trends_update_body(&state, created.id, free_trend_input("A改", &[], Some(1)))
                .await
                .expect_err("作り直した同じ名前のアカウントが前の人の物を変えられた");
        assert!(matches!(err, BantoError::Forbidden), "{err:?}");
        let err = free_trends_delete_body(&state, created.id)
            .await
            .expect_err("作り直した同じ名前のアカウントが前の人の物を消せた");
        assert!(matches!(err, BantoError::Forbidden), "{err:?}");

        state.set_session_for_test(Some(DesktopSession::Account(editor)));
        let updated =
            free_trends_update_body(&state, created.id, free_trend_input("A改", &[], Some(1)))
                .await
                .expect("editor update");
        assert_eq!(updated.created_by, "alice");
        free_trends_delete_body(&state, created.id)
            .await
            .expect("editor delete");
    }

    /// **#1207・#1231 PR 8a（Tauri 経路）**: 自由トレンドの権限（2026-11-20 オーナー決定）。
    /// viewer のアカウントは作れて自分の物を変えられる、他人（viewer）の物は `Forbidden` で
    /// `denied` を監査、editor は他人の物も変えられる、ログイン不要モードの合成のセッションは
    /// 役割（admin でも）に関わらず開くだけ。各件の `canEdit` は主体ごと。ペンに使っている
    /// タグの `tags_delete` は自由トレンドの名前つきで断る。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn free_trend_commands_follow_the_owner_decision() {
        let state = app_state().await;
        let mut accounts = Vec::new();
        for (name, role) in [
            ("viewer", Role::Viewer),
            ("viewer2", Role::Viewer),
            ("editor", Role::Editor),
        ] {
            accounts.push(
                state
                    .services
                    .users
                    .create_user(name, "password123", name, role)
                    .await
                    .expect("create user"),
            );
        }
        let [viewer, viewer2, editor] = <[UserIdentity; 3]>::try_from(accounts).unwrap();

        let conn = state
            .services
            .plc_connections
            .create_settings(connection_payload("plc", "modbus-tcp").into_create_input())
            .await
            .expect("create connection");
        let group = state
            .services
            .collection_groups
            .create(
                CollectionGroupPayload {
                    name: "cg".to_string(),
                    plc_connection_id: conn.id,
                    period_ms: 1000,
                    enabled: true,
                }
                .into(),
            )
            .await
            .expect("create collection group");
        let tag = state
            .services
            .tags
            .create(tag_payload("t1", group.id, "40001").into())
            .await
            .expect("create tag");

        // viewer: 作れて、自分の物は canEdit。
        state.set_session_for_test(Some(DesktopSession::Account(viewer.clone())));
        let created = free_trends_create_body(&state, free_trend_input("V", &[tag.id], None))
            .await
            .expect("viewer create");
        assert_eq!(created.created_by, "viewer");
        assert!(created.can_edit);

        // ペンに使っているタグは消せない（editor でも）。
        state.set_session_for_test(Some(DesktopSession::Account(editor.clone())));
        let err = tags_delete_body(&state, tag.id)
            .await
            .expect_err("参照されているタグが消えてしまった");
        assert_eq!(only_field_error(err).field, "freeTrends");

        // viewer2: 開けるが、他人の物は変えられない・消せない。
        state.set_session_for_test(Some(DesktopSession::Account(viewer2)));
        assert!(
            !free_trends_get_body(&state, created.id)
                .await
                .unwrap()
                .can_edit
        );
        let err =
            free_trends_update_body(&state, created.id, free_trend_input("V改", &[], Some(1)))
                .await
                .expect_err("viewer2 が他人の物を変えられた");
        assert!(matches!(err, BantoError::Forbidden), "{err:?}");
        let err = free_trends_delete_body(&state, created.id)
            .await
            .expect_err("viewer2 が他人の物を消せた");
        assert!(matches!(err, BantoError::Forbidden), "{err:?}");

        // editor: 他人の物を変えられる。
        state.set_session_for_test(Some(DesktopSession::Account(editor)));
        let updated =
            free_trends_update_body(&state, created.id, free_trend_input("V改", &[], Some(1)))
                .await
                .expect("editor update");
        assert_eq!(updated.updated_by, "editor");
        assert_eq!(updated.created_by, "viewer");

        // ログイン不要モード（admin の役割でも）: 開くだけ。
        let mut config = state.services.settings.auth_config().await.unwrap();
        config.disabled = true;
        config.disabled_role = Role::Admin;
        state
            .services
            .settings
            .set_auth_config(&config)
            .await
            .unwrap();
        state.set_session_for_test(Some(DesktopSession::AuthDisabledLocal(UserIdentity {
            id: LOCAL_SESSION_ID,
            username: "local".to_string(),
            display_name: "ローカルユーザー".to_string(),
            role: Role::Admin,
            auth_epoch: 0,
            account_uid: None,
        })));
        let list = free_trends_list_body(&state).await.expect("local list");
        assert_eq!(list.len(), 1);
        assert!(!list[0].can_edit);
        for err in [
            free_trends_create_body(&state, free_trend_input("L", &[], None))
                .await
                .expect_err("ログイン不要モードで作れた"),
            free_trends_update_body(&state, created.id, free_trend_input("L", &[], Some(2)))
                .await
                .expect_err("ログイン不要モードで変えられた"),
            free_trends_delete_body(&state, created.id)
                .await
                .expect_err("ログイン不要モードで消せた"),
        ] {
            assert!(matches!(err, BantoError::Forbidden), "{err:?}");
        }
        // banto v8（ADR-0034 §6）: ログイン必須へ戻すには管理者のアカウントが要る。
        state
            .services
            .users
            .create_user("keeper", "password123", "管理者", Role::Admin)
            .await
            .expect("create admin");
        config.disabled = false;
        state
            .services
            .settings
            .set_auth_config(&config)
            .await
            .unwrap();

        // 作った人（viewer）は自分の物を消せる。
        state.set_session_for_test(Some(DesktopSession::Account(viewer)));
        free_trends_delete_body(&state, created.id)
            .await
            .expect("viewer delete");

        let s = |a: &str, r: &str, u: &str| {
            (
                a.to_string(),
                r.to_string(),
                "tauri".to_string(),
                u.to_string(),
            )
        };
        assert_eq!(
            free_trend_audit(&state).await,
            vec![
                s("create", "ok", "viewer"),
                s("denied", "denied", "viewer2"),
                s("denied", "denied", "viewer2"),
                s("update", "ok", "editor"),
                // banto v8: ログインなしのセッションは組み込みの `admin` として記録する。
                s("denied", "denied", "admin"),
                s("denied", "denied", "admin"),
                s("denied", "denied", "admin"),
                s("delete", "ok", "viewer"),
            ]
        );
    }

    /// #600 のレビュー: 合成の identity と同じアカウント名（`local`・`localDesktop`・
    /// `public`、大文字小文字・前後の空白を問わず）は、デスクトップのアカウントの作成で
    /// 断り、アカウントを作らない。普通の名前は通る（banto v8 で初回セットアップは
    /// 無くなった）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reserved_usernames_are_refused_on_the_desktop_paths() {
        let state = admin_app_state().await;
        for name in ["local", " LocalDesktop ", "PUBLIC", "localdesktop"] {
            let result = users_create_body(
                &state,
                name.to_string(),
                "password123".to_string(),
                "名前".to_string(),
                Role::Viewer,
            )
            .await;
            assert!(
                matches!(result, Err(BantoError::Validation { .. })),
                "{name}: {result:?}"
            );
        }
        let created = users_create_body(
            &state,
            "operator".to_string(),
            "password123".to_string(),
            "運転員".to_string(),
            Role::Viewer,
        )
        .await;
        assert!(created.is_ok(), "{created:?}");
        let names: Vec<String> = state
            .services
            .users
            .list_users()
            .await
            .unwrap()
            .into_iter()
            .map(|user| user.username)
            .collect();
        // banto v8: 組み込みの `admin` の行も一覧に出る（admin・testadmin・operator）。
        assert_eq!(names.len(), 3, "{names:?}");
    }

    // --- 「先にパスワードを変える」印（`password_change_gate`）------------------

    /// LAN の管理者が `id` の印を付ける・外す（REST の口。製品の使い方と同じ）。
    async fn rest_set_mark(s: &Sessions, id: i64, required: bool) {
        let status = rest_status(
            &s.router,
            rest_request(
                "PUT",
                &format!("/api/users/{id}/must-change-password"),
                &s.admin_rest,
                Some(serde_json::json!({ "mustChangePassword": required })),
            ),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK);
    }

    async fn relogin(state: &AppState, username: &str) {
        let login = login_body(state, username.into(), SLOT_PASSWORD.into())
            .await
            .unwrap();
        assert!(login.success, "{login:?}");
    }

    /// 役割ごとの代表のコマンド。床は全部 `role` 以下なので、`Forbidden` は印によるもの。
    async fn representative_answers(
        state: &AppState,
        role: Role,
    ) -> Vec<(&'static str, Result<(), BantoError>)> {
        let mut answers = vec![
            ("current_session", current_session(state).await.map(drop)),
            (
                "auth_config_get",
                auth_config_get_body(state).await.map(drop),
            ),
            ("drivers_list", drivers_list_body(state).await.map(drop)),
            (
                "display_groups_list",
                display_groups_list_body(state).await.map(drop),
            ),
            (
                "free_trends_list",
                free_trends_list_body(state).await.map(drop),
            ),
            (
                "trend_session",
                trend_session(state, FREE_TRENDS_RESOURCE).await.map(drop),
            ),
            ("desktop_ui_owner", desktop_ui_owner(state).await.map(drop)),
            ("collect_status", collect_status_body(state).await.map(drop)),
            ("collect_values", collect_values_body(state).await.map(drop)),
            (
                "require_collect_reader",
                require_collect_reader(state).await.map(drop),
            ),
        ];
        if role.at_least(Role::Editor) {
            answers.extend([
                (
                    "require_collect_editor",
                    require_collect_editor(state).await.map(drop),
                ),
                (
                    "require_role(editor)",
                    require_role(state, Role::Editor, "tags").await.map(drop),
                ),
            ]);
        }
        if role.at_least(Role::Admin) {
            answers.extend([
                (
                    "audit_log_list",
                    audit_log_list_body(state, ListParams::default(), None)
                        .await
                        .map(drop),
                ),
                (
                    "require_role(admin)",
                    require_role(state, Role::Admin, "users").await.map(drop),
                ),
            ]);
        }
        answers
    }

    /// 印のある人は、役割に関わらず、古いパスワードで入っても普通のコマンドを使えない。
    /// 印が付く前からのセッションは終わり、印を外すか本人が変えると元どおり使える。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pending_password_change_refuses_the_desktop_commands_for_every_role() {
        let s = sessions().await;
        for role in [Role::Viewer, Role::Editor, Role::Admin] {
            let name = format!("marked-{}", role.as_str());
            let user = s
                .admin
                .services
                .users
                .create_user(&name, SLOT_PASSWORD, "対象", role)
                .await
                .unwrap();
            let desktop = app_state_on(s._pool.clone()).await;
            relogin(&desktop, &name).await;
            for (command, answer) in representative_answers(&desktop, role).await {
                assert!(answer.is_ok(), "{name} {command}: {answer:?}");
            }

            // 印が付くと、前からのセッションは次の操作で終わる。
            rest_set_mark(&s, user.id, true).await;
            assert!(matches!(
                desktop_allowed(&desktop).await,
                Err(BantoError::Unauthorized)
            ));
            assert!(read_slot(&desktop).0.is_none());

            // 古いパスワードで入れるが、使えない。
            relogin(&desktop, &name).await;
            for (command, answer) in representative_answers(&desktop, role).await {
                assert!(
                    matches!(answer, Err(BantoError::Forbidden)),
                    "{name} {command}: {answer:?}"
                );
            }
            if role == Role::Admin {
                let created = users_create_body(
                    &desktop,
                    "intruder".into(),
                    SLOT_PASSWORD.into(),
                    "侵入者".into(),
                    Role::Admin,
                )
                .await;
                assert!(matches!(created, Err(BantoError::Forbidden)), "{created:?}");
                // 自動ログインの登録も通さない。
                let autologin = autologin_enable_body(&desktop, &name, SLOT_PASSWORD).await;
                assert!(
                    matches!(autologin, Err(BantoError::Forbidden)),
                    "{autologin:?}"
                );
            }
            assert!(
                is_account(&read_slot(&desktop).0, &name),
                "セッションは残る"
            );

            // 管理者が外すと、同じセッションのまま使える。
            rest_set_mark(&s, user.id, false).await;
            for (command, answer) in representative_answers(&desktop, role).await {
                assert!(answer.is_ok(), "解除の後 {name} {command}: {answer:?}");
            }

            // 本人が変えても使える。
            rest_set_mark(&s, user.id, true).await;
            relogin(&desktop, &name).await;
            change_own_password(&desktop, SLOT_PASSWORD, "changed-password1")
                .await
                .unwrap();
            for (command, answer) in representative_answers(&desktop, role).await {
                assert!(answer.is_ok(), "変更の後 {name} {command}: {answer:?}");
            }
        }
        // REST と同じく `denied` は残さない。
        assert_eq!(audit_action_count(&s.admin, "denied").await, 0);
    }

    /// 通す口の答え: ログイン済みで、`passwordChangeRequired` が立ち、権限は空。同じ
    /// パスワードへの変更は断り、変更の後は欄が消える。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_named_commands_answer_a_pending_password_change() {
        async fn identity_json(state: &AppState) -> serde_json::Value {
            serde_json::to_value(auth_identity_body(state).await.unwrap()).unwrap()
        }
        let s = sessions().await;
        let plain = identity_json(&s.alice).await;
        assert!(plain.get("passwordChangeRequired").is_none(), "{plain}");

        rest_set_mark(&s, s.alice_id, true).await;
        relogin(&s.alice, "alice").await;
        assert!(auth_check_body(&s.alice).await.unwrap());
        let pending = identity_json(&s.alice).await;
        assert_eq!(pending["id"], "alice");
        assert_eq!(pending["passwordChangeRequired"], true);
        assert_eq!(pending["permissions"], serde_json::json!([]));
        let resolved = serde_json::to_value(resolve_body(&s.alice).await.unwrap()).unwrap();
        assert_eq!(resolved["kind"], "account");
        assert_eq!(resolved["stale"], false);
        assert_eq!(resolved["identity"], pending);

        let seq = read_slot(&s.alice).1;
        let same = change_own_password(&s.alice, SLOT_PASSWORD, SLOT_PASSWORD).await;
        assert!(
            matches!(same, Err(BantoError::Validation { .. })),
            "{same:?}"
        );
        assert_eq!(read_slot(&s.alice).1, seq);

        let changed = change_own_password(&s.alice, SLOT_PASSWORD, "changed-password1")
            .await
            .unwrap();
        assert_eq!(changed.seq, seq + 1);
        let after = identity_json(&s.alice).await;
        assert!(after.get("passwordChangeRequired").is_none(), "{after}");

        // ログアウトは印があってもできる。
        rest_set_mark(&s, s.alice_id, true).await;
        login_body(&s.alice, "alice".into(), "changed-password1".into())
            .await
            .unwrap();
        logout_body(&s.alice).await.unwrap();
        assert!(read_slot(&s.alice).0.is_none());
    }

    /// イベントは、使えるセッションがある間だけ画面へ渡る。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn events_reach_the_webview_only_for_a_usable_session() {
        async fn received(state: &AppState) -> usize {
            let (tx, rx) = broadcast::channel(8);
            tx.send(ServerEvent::ResourceChanged {
                resource: "users".to_string(),
            })
            .unwrap();
            drop(tx);
            let mut seen = 0;
            forward_events(state, rx, |_| seen += 1).await;
            seen
        }
        let mut s = sessions().await;
        assert_eq!(received(&s.alice).await, 1);
        // 既に受け取っている画面にも、印の後は流さない。
        rest_set_mark(&s, s.alice_id, true).await;
        assert_eq!(received(&s.alice).await, 0, "終わったセッション");
        relogin(&s.alice, "alice").await;
        assert_eq!(received(&s.alice).await, 0, "印のある人");
        change_own_password(&s.alice, SLOT_PASSWORD, "changed-password1")
            .await
            .unwrap();
        assert_eq!(received(&s.alice).await, 1, "変更の後");
        logout_body(&s.alice).await.unwrap();
        assert_eq!(received(&s.alice).await, 0, "ログイン画面");
        s.bob.auth_io.password_change_required = unreadable_mark();
        assert_eq!(received(&s.bob).await, 0, "DB が答えられない");
    }

    fn unreadable_mark() -> PasswordChangeSource {
        Arc::new(|_, _| Box::pin(async { Err(BantoError::Storage("読めない".to_string())) }))
    }

    /// 印が読めなければ、通す口も含めて失敗し、セッションは残る。認証なしのセッションは
    /// アカウントが無いので聞かない。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unreadable_password_change_mark_lets_nothing_through() {
        let mut state = admin_app_state().await;
        state.auth_io.password_change_required = unreadable_mark();
        let before = read_slot(&state);
        for (command, answer) in representative_answers(&state, Role::Admin).await {
            assert!(
                matches!(answer, Err(BantoError::Storage(_))),
                "{command}: {answer:?}"
            );
        }
        assert!(auth_check_body(&state).await.is_err());
        assert!(auth_identity_body(&state).await.is_err());
        assert!(resolve_body(&state).await.is_err());
        assert!(
            change_own_password(&state, "password123", "changed-password1")
                .await
                .is_err()
        );
        assert_eq!(read_slot(&state), before);

        let mut local = app_state().await;
        enable_local_from_an_admin_session(&local, "admin").await;
        local.auth_io.password_change_required =
            Arc::new(|_, _| panic!("認証なしのセッションに印を聞いた"));
        for (command, answer) in representative_answers(&local, Role::Viewer).await {
            assert!(answer.is_ok(), "{command}: {answer:?}");
        }
        let resolved = serde_json::to_value(resolve_body(&local).await.unwrap()).unwrap();
        assert_eq!(resolved["kind"], "local");
        assert!(resolved["identity"].get("passwordChangeRequired").is_none());
    }

    /// `state` の最初の印の読取りを、DB を読んだ**後**で止める（止めた確認は、その後に
    /// 起きたことを知らない古い答えを持つ）。
    fn hold_password_change_read(state: &mut AppState) -> Hold {
        let (slot, hold) = gate();
        state.auth_io.password_change_required = Arc::new(move |users, account_id| {
            let slot = slot.clone();
            Box::pin(async move {
                let read = users.password_change_required(account_id).await;
                pass_gate(&slot).await;
                read
            })
        });
        hold
    }

    /// 確認の途中（印を読んだ後・行を読む前）に印が付いたら、行の `auth_epoch` の違いで
    /// セッションが終わる（読む順を入れ替えると落ちる）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_mark_set_during_a_check_ends_the_session() {
        let mut s = sessions().await;
        let mut hold = hold_password_change_read(&mut s.alice);
        {
            let command = desktop_allowed(&s.alice);
            tokio::pin!(command);
            run_until_held!(command, hold);
            rest_set_mark(&s, s.alice_id, true).await;
            hold.release.send(()).unwrap();
            let answer = command.await;
            assert!(
                matches!(answer, Err(BantoError::Unauthorized)),
                "{answer:?}"
            );
        }
        assert!(read_slot(&s.alice).0.is_none());
    }

    /// 確認の途中でセッションが替わったら、前のセッションの「印なし」を新しいほうに使わない:
    /// 同じ人が印の付いた後に入り直した・別の印のある人が入った・ログアウトした。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_session_replaced_during_a_check_is_judged_on_its_own_mark() {
        for replaced_by in [Some("alice"), Some("bob"), None] {
            let mut s = sessions().await;
            let bob = s
                .admin
                .services
                .users
                .get_by_username("bob")
                .await
                .unwrap()
                .unwrap();
            let mut hold = hold_password_change_read(&mut s.alice);
            let command = desktop_allowed(&s.alice);
            tokio::pin!(command);
            run_until_held!(command, hold);
            match replaced_by {
                Some(name) => {
                    let id = if name == "bob" { bob.id } else { s.alice_id };
                    rest_set_mark(&s, id, true).await;
                    relogin(&s.alice, name).await;
                }
                None => {
                    logout_body(&s.alice).await.unwrap();
                }
            }
            hold.release.send(()).unwrap();
            let answer = command.await;
            match replaced_by {
                // 別の人の行はスロットの結び付きと合わないので「セッションなし」になる。
                Some("bob") | None => {
                    assert!(
                        matches!(answer, Err(BantoError::Unauthorized)),
                        "{answer:?}"
                    )
                }
                _ => assert!(matches!(answer, Err(BantoError::Forbidden)), "{answer:?}"),
            }
            assert_eq!(
                read_slot(&s.alice)
                    .0
                    .map(|now| now.identity().username.clone()),
                replaced_by.map(str::to_string),
                "替わった後のセッションには触らない"
            );
            if replaced_by.is_some() {
                assert!(matches!(
                    desktop_allowed(&s.alice).await,
                    Err(BantoError::Forbidden)
                ));
            }
        }
    }

    /// `lib.rs` の試験より前の、行の先頭から始まる関数（名前と、コメントを除いた本文）。
    fn production_fns() -> Vec<(String, String)> {
        let source = include_str!("lib.rs").replace("\r\n", "\n");
        let (source, _) = source.split_once("\nmod tests {\n").expect("mod tests");
        let mut fns: Vec<(String, String)> = Vec::new();
        let mut open = false;
        for line in source.lines() {
            if !open && !line.starts_with(' ') && !line.starts_with("//") {
                let signature = line.trim_start_matches("pub ").trim_start_matches("async ");
                if let Some(rest) = signature.strip_prefix("fn ") {
                    let end = rest.find(['(', '<']).expect("a parameter list");
                    fns.push((rest[..end].to_string(), String::new()));
                    open = true;
                    continue;
                }
            }
            if open {
                if line == "}" {
                    open = false;
                } else if !line.trim_start().starts_with("//") {
                    let text = &mut fns.last_mut().expect("open").1;
                    text.push_str(line);
                    text.push('\n');
                }
            }
        }
        fns
    }

    /// 印の確認を通らずにセッションを取り出す関数を固定する。呼び手を足すのは
    /// `password_change_gate` の決まりを変えることなので、この一覧も一緒に直す。
    #[test]
    fn only_the_named_functions_take_a_session_below_the_password_change_gate() {
        let fns = production_fns();
        for (token, expected) in [
            (
                ".allowing_password_change()",
                vec!["session_allowing_password_change", "resolve_body"],
            ),
            (
                "session_allowing_password_change(",
                vec![
                    "auth_check_body",
                    "auth_identity_body",
                    "change_own_password",
                ],
            ),
            (
                "gated_session(",
                vec!["current_session", "session_allowing_password_change"],
            ),
            (
                "read_session_source(",
                vec!["gated_session", "resolve_body"],
            ),
            (
                "read_slot(",
                vec![
                    "gated_session",
                    // 共通認証のイベントの確認と、`seq` の照合だけ。
                    "may_receive_events",
                    "auth_disabled_login_result",
                    "login_body",
                    "logout_body",
                    "resolve_body",
                ],
            ),
            (
                ".lock()\n            .expect(\"auth mutex poisoned\")",
                // 認証なしモード中の、監査の名前だけ。
                vec!["save_auth_config"],
            ),
            (
                "state.auth.lock()",
                vec![
                    "read_slot",
                    "cas_session",
                    "settle_session",
                    "change_own_password",
                    "rebind_local_session",
                    "end_local_session",
                ],
            ),
        ] {
            let holders: Vec<&str> = fns
                .iter()
                .filter(|(_, body)| body.contains(token))
                .map(|(name, _)| name.as_str())
                .collect();
            assert_eq!(holders, expected, "{token}");
        }
    }

    /// 登録した全部のコマンドが [`current_session`] を通る。例外は名指しのものだけ。
    #[test]
    fn every_command_but_the_named_ones_goes_through_the_password_change_gate() {
        const THROUGH_THE_NAMED_ENTRY: &[&str] = &[
            "auth_check",
            "auth_identity",
            "auth_resolve",
            "auth_change_password",
        ];
        const WITHOUT_A_SESSION: &[&str] = &["ping", "auth_status", "auth_login", "auth_logout"];

        let fns: std::collections::HashMap<_, _> = production_fns().into_iter().collect();
        let calls = |name: &str| -> Vec<&str> {
            let Some(body) = fns.get(name) else {
                return Vec::new();
            };
            fns.keys()
                .filter(|callee| {
                    body.match_indices(&format!("{callee}(")).any(|(at, _)| {
                        !body[..at].ends_with(|c: char| c.is_alphanumeric() || "_.".contains(c))
                    })
                })
                .map(String::as_str)
                .collect()
        };
        let source = include_str!("lib.rs");
        let commands: Vec<&str> = source
            .split_once("tauri::generate_handler![")
            .and_then(|(_, rest)| rest.split_once("])"))
            .expect("generate_handler!")
            .0
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .collect();
        assert!(commands.len() > 100, "{commands:?}");
        for command in &commands {
            let mut seen = std::collections::HashSet::new();
            let mut todo = vec![*command];
            while let Some(name) = todo.pop() {
                if seen.insert(name) && name != "current_session" {
                    todo.extend(calls(name));
                }
            }
            let gated = seen.contains("current_session");
            let named =
                seen.contains("session_allowing_password_change") || seen.contains("resolve_body");
            if THROUGH_THE_NAMED_ENTRY.contains(command) {
                assert!(named && !gated, "{command}");
            } else if WITHOUT_A_SESSION.contains(command) {
                assert!(!named && !gated, "{command}");
            } else {
                assert!(gated && !named, "{command}: 印の確認を通っていない");
            }
        }
    }
}
