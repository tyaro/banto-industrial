//! LAN の公開設定と認証の設定（#392 段階 B の B2-1、2026-10-14。設計は
//! docs/chronogazer/chronogazer-service-design.md §3.2「REST の差分を埋める」・§5 の決定 8・9）。
//!
//! これまで LAN の公開設定（`server_status`/`server_apply`）と認証モード
//! （`auth_config_get/apply`）はデスクトップの Tauri のコマンドにしか無かった。サービス
//! （B3）では画面とエンジンが別のプロセスになるので、REST に足す。**LAN の listener の
//! 入れ替えの本体（順序・巻き戻し・監査）は [`apply_server_settings`] 1 か所**で、
//! デスクトップの `server_apply`（Tauri のコマンドのまま）とこのモジュールの
//! `PUT /api/settings/server` の両方がこれを呼ぶ。
//!
//! # ルート
//!
//! | Method | Path | Body | Response |
//! |--------|------|------|----------|
//! | GET | `/api/settings/server` | - | [`ServerStatusView`]（admin） |
//! | PUT | `/api/settings/server` | `{enabled,bind,port,viewerPublic}` | [`ServerStatusView`]（admin、**この PC からの要求だけ**、`chronogazer-server` だけ） |
//! | GET | `/api/settings/auth` | - | [`AuthConfigView`]（admin） |
//! | PUT | `/api/settings/auth` | `{localGrant}` | [`AuthConfigView`]（admin、**この PC からの要求だけ**） |
//!
//! 監査は Tauri のコマンドと同じ `settings_change`（`resource: settings`）で、
//! `origin: rest`。権限の拒否は `RoleGuard` が `denied` を残す。
//!
//! # LAN の入れ替え（決定 9）
//!
//! - **入れ替えるのは LAN の listener（[`LanControl::slot`]）だけ**。`chronogazer-server` の
//!   常時の listener（`127.0.0.1:<port>`、`0.0.0.0` のときはそれにまとめた 1 本）は起動時に
//!   決まり、その場では入れ替えない（決定 9「loopback の listener は常時」）。保存した設定で
//!   常時の listener の形が変わる（**ポートを変える**、`0.0.0.0` にする・やめる）ときは、
//!   保存だけして `restartRequired: true` を返す（次の起動で反映。新しいポートは保存の前に
//!   一度 bind できるかを確かめる - 塞がったポートを保存して次の起動が止まるのを防ぐ）。
//!   常時の listener の上で来た要求が、自分の通っている listener を止める（graceful な
//!   停止が自分の要求の終わりを待ち合う）ことが無いようにするため。
//! - **`PUT` はこの PC からの要求（peer と Host の両方が loopback）だけ**: LAN の listener
//!   から来た要求でその listener を入れ替えると、同じ待ち合いが起きる（banto の停止は
//!   5 秒で要求を打ち切る）。LAN の公開を LAN の向こうから変えられないのは安全の面でも
//!   よい（公開をやめた瞬間に自分が締め出される）。
//! - **LAN の listener を通った要求の `PUT` も断る**（`403`、#1401・2026-12-04 オーナー
//!   決定）: IPv6 の bind（`::`・`::1`）では `[::1]` からの要求が LAN の listener に届き、
//!   peer と Host の検査を通ってしまう。LAN の slot に載せるルーターには、起動時・適用で
//!   新しく起こす・巻き戻しで戻すのどれも [`lan_listener_router`] で印
//!   （[`ViaLanListener`]）を付け、`PUT` はその印で断る。IPv6 の bind 自体は今までどおり
//!   受ける。
//! - **止めた listener に書き込みが残ったら、求めの構成の listener を起こさない**（#1401、
//!   banto の ADR-0035 §5）: 古い listener の停止は受け付けた書き込みを打ち切らず、上限
//!   （10 秒）まで待って残りを返す。残りは LAN の slot が追い続け（[`ServerSlotState`] の
//!   `leftover_writes`）、次の適用も同じ上限の中で待つ。残っている間の扱いは向き
//!   （`restoring_previous_stays_within`）で分ける: 広げる・同等は失敗にして前を戻し、
//!   狭める（LAN は要る）は保存して閉じたまま、もう一度の適用を求める。求めに LAN の
//!   listener が無い（無効化・loopback にする）ことは無効化として扱い、保存して成功で返す。
//!   どれも監査の `detail.remainingWrites`（`{count, operations}`）に残りを載せる。
//!   slot のすべての世代は同じ書き込みの枠（`WriteBudget`、ADR-0035 §7）で serve する。
//! - **デスクトップ・`banto-serve` の REST では `PUT` を断る**（`403`）。デスクトップの LAN の
//!   listener は画面（Tauri の `server_apply`）が入れ替えるもので、REST から入れ替えると
//!   その listener 自身の上の要求になりうる。`GET` はどの host でも答える。
//! - **lock を待つ間に失効したトークンでは変えない**（#392 B2-2 のレビュー・#941）: 要求の
//!   トークンを、古い listener を止める前（LAN の slot の下）と保存の直前
//!   （`auth_config_lock` の下）に確かめ直す。保存の直前に見つけたときは古い listener が
//!   もう止まっていることがあるので、保存や bind の失敗と同じ経路で開き直し、状態を公開し、
//!   `failed` を監査に残してから `401` を返す（[`ApplyContext::recheck_token`]）。
//!
//! # 認証の設定と、ログイン不要モード（`auth.disabled`）の扱い
//!
//! `PUT /api/settings/auth` で変えられるのは **`localGrant`（設定 `auth.local_grant`）だけ**。
//! ログイン不要モード（`auth.disabled`・`auth.disabled_role`）は `GET` で読めるが、
//! **REST からは変えない**（`disabled`・`disabledRole` を送ると `400`）: このモードは
//! デスクトップの画面（Tauri）の合成のセッションを作り直す仕組み（`auth_config_apply` が
//! `auth_config_lock` の下で画面のセッションを入れ替える）で、REST のセッションには
//! 何の効果も無い。サービスでは代わりに `localGrant` を使う（設計書 §6「サービス host では
//! ログイン不要モード自体を `local_grant` に置き換える」）。自動ログインは OS キーリング
//! （利用者ごと）にパスワードを持つデスクトップだけの機能なので REST に出さない。
//!
//! banto v8: 新しい DB はログイン不要モード（`auth.disabled = true`）で始まり、その間は
//! `localGrant` を保存しても発行の条件には効かない（`crate::local_grant` の
//! `LocalGrantStart::NoLogin`。起動時のロールで開いたまま）。サービスをログイン必須に
//! するのは `chronogazer-server create-admin`（[`crate::first_admin`]）で、効くのはその後。
//! 画面は応答の `disabled` を見てその旨を出す（`SecuritySection.svelte`）。
//!
//! `localGrant` を変えたら、保存の後に発行済みの `localDesktop` のトークンを失効させる
//! （ADR-0017 の順序）。新しい値で発行するのは次の起動から（[`crate::local_grant`] の
//! 「ロールの変更は再起動で反映」）。

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{FromRequest, Request, State};
use axum::http::StatusCode;
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use banto_core::{BantoError, ErrorBody};
use banto_server::routes::{bearer_token, require_role_at_least, AuditActor, RoleGuard};
use banto_server::{
    bind as bind_listener, lan_urls_for_bind, request_is_loopback_local, require_auth,
    restoring_previous_stays_within, ApiError, AuthState, BoundServer, GrantKind, RunningServer,
    ServerConfig, ServerExposure,
};
use qrcode::render::svg;
use qrcode::QrCode;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;

use crate::audit::{AuditEntry, AuditLogService};
use crate::engine::{ServerSlot, ServerSlotState};
use crate::local_grant::{
    local_desktop_grant_kind, read_setting, write_setting, LocalGrantSetting, LocalGrantStart,
};
use crate::server_host::listen_plan_from_settings;
use crate::settings::{AuthSettings, ServerSettings, SettingsService};
use crate::users::{Role, UsersService};

// --- 状態の表示 -------------------------------------------------------------------

/// LAN のアクセス URL 1 つと、その QR コード（インラインの SVG、spec §11.4）。
#[derive(Debug, Clone, Serialize)]
pub struct QrSvgEntry {
    pub url: String,
    pub svg: String,
}

/// `GET`/`PUT /api/settings/server` とデスクトップの `server_status`/`server_apply` の
/// 応答。`src/lib/banto/serverAdmin.ts::ServerStatus` とフィールドを揃える
/// （`restartRequired` は B2-1 で足した）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerStatusView {
    pub enabled: bool,
    /// LAN から届く listener がいま開いているか。
    pub running: bool,
    pub bind: String,
    pub port: u16,
    /// 閲覧公開（ADR-0012）。
    pub viewer_public: bool,
    pub urls: Vec<String>,
    pub qr_svgs: Vec<QrSvgEntry>,
    /// 保存した設定が常時の listener の形を変えるので、反映に再起動が要る
    /// （`chronogazer-server` だけ。デスクトップは常に `false`）。
    pub restart_required: bool,
}

/// `data`（LAN のアクセス URL）の QR コードをインラインの SVG にする。失敗しても
/// panic せず空にする（短い `http://host:port` で起きない。画面の表示にだけ使う）。
fn qr_svg_for(data: &str) -> String {
    QrCode::new(data)
        .map(|code| code.render::<svg::Color>().min_dimensions(160, 160).build())
        .unwrap_or_default()
}

/// 状態の表示を組む。`running` は LAN から届く listener の実際のアドレス（あれば
/// URL はそこから。`crate::listening_urls`）。無ければ保存した `bind`/`port` から。
pub fn build_status(
    config: &ServerSettings,
    running: Option<SocketAddr>,
    restart_required: bool,
) -> ServerStatusView {
    let urls = match running {
        Some(addr) => crate::listening_urls(addr),
        None => lan_urls_for_bind(&config.bind, config.port),
    };
    let qr_svgs = urls
        .iter()
        .map(|url| QrSvgEntry {
            url: url.clone(),
            svg: qr_svg_for(url),
        })
        .collect();
    ServerStatusView {
        enabled: config.enabled,
        running: running.is_some(),
        bind: config.bind.clone(),
        port: config.port,
        viewer_public: config.viewer_public,
        urls,
        qr_svgs,
        restart_required,
    }
}

// --- LAN の listener の入れ物 ----------------------------------------------------

/// LAN 用のルーターを組む関数（入れ替えで新しい listener に載せる）。
pub type LanRouterFactory = Arc<dyn Fn() -> Router + Send + Sync>;

/// 「LAN の slot の listener を通った」印（#1401。要求の Extension）。
/// [`lan_listener_router`] が LAN の slot に載せるすべてのルーター（起動時・適用で新しく
/// 起こす・巻き戻しで戻す）に付ける。`PUT /api/settings/server` はこの印があれば断る
/// （モジュール doc「LAN の入れ替え」）。
#[derive(Debug, Clone, Copy)]
pub struct ViaLanListener;

/// LAN の slot の listener に載せるルーターに [`ViaLanListener`] の印を付ける。
pub fn lan_listener_router(router: Router) -> Router {
    router.layer(Extension(ViaLanListener))
}

/// 古い listener の停止で、受け付けた書き込みの終わりを待つ上限（ADR-0035 §4）。前の
/// 適用が残した書き込みも、同じ待ちの残りで待つ。試験は書き込みを握ったまま（または
/// 手放してから）適用するので、待ちを短くしても結果は時間に左右されない。
#[cfg(not(test))]
const WRITES_STOP_WAIT: std::time::Duration = banto_server::DETACHED_WRITES_STOP_TIMEOUT;
#[cfg(test)]
const WRITES_STOP_WAIT: std::time::Duration = std::time::Duration::from_millis(300);

/// 古い listener の書き込みが残っていて、求めの構成が LAN の listener を要るときの扱い
/// （#1401、ADR-0035 §5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WritesBlock {
    /// 広げる・同等: 失敗にし、保存せず、前の listener を戻す。
    RefuseAndRestore,
    /// 狭める: 保存し、LAN の listener は閉じたまま（前は戻さない）。
    SaveAndStayClosed,
}

/// `chronogazer-server` の常時の listener（起動時に決まり、入れ替えない）。
#[derive(Clone)]
pub struct AlwaysOnListener {
    /// 起動時の計画の形（`127.0.0.1:<port>`、まとめたときは `0.0.0.0:<port>`。
    /// 代わりの `127.0.0.1` に落ちていても計画の形のまま - 保存した設定と比べるため）。
    pub config: ServerConfig,
    pub slot: Arc<ServerSlot>,
}

/// LAN の listener の入れ物と、入れ替えに要るもの。
#[derive(Clone)]
pub struct LanControl {
    /// 入れ替えられる LAN の listener（デスクトップの `AppState::server` と同じもの）。
    pub slot: Arc<ServerSlot>,
    /// 常時の listener（`chronogazer-server` だけ）。
    pub always_on: Option<AlwaysOnListener>,
    /// 新しい LAN の listener に載せるルーター（REST の `PUT` が使う。デスクトップは
    /// Tauri のコマンドが自分で渡す）。
    pub router: Option<LanRouterFactory>,
    /// 最後に一貫して読めた状態（[`LanStatusCache`]）。
    pub published: LanStatusCache,
}

/// 最後に一貫して読めた LAN の状態（`GET /api/settings/server` が適用の途中に返すもの。
/// #600 のレビュー）。適用（[`apply_server_settings`]）が終わるたび、と、slot を待たずに
/// 取れた `GET` のたびに書き換える。エンジンに 1 つ（`EngineServices::lan_status`）。
pub type LanStatusCache = Arc<std::sync::Mutex<Option<ServerStatusView>>>;

fn publish(cache: &LanStatusCache, view: &ServerStatusView) {
    *cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(view.clone());
}

impl LanControl {
    /// エンジンに繋がっていない入れ物（テストの単体のルーター用）。`PUT` は断る。
    pub fn detached() -> Self {
        Self {
            slot: Arc::new(ServerSlot::default()),
            always_on: None,
            router: None,
            published: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    /// REST の `PUT /api/settings/server` で入れ替えられる host か（`chronogazer-server`）。
    pub fn rest_apply_supported(&self) -> bool {
        self.always_on.is_some() && self.router.is_some()
    }

    /// LAN から届く listener のいまのアドレス: LAN の listener、無ければ LAN に出ている
    /// 常時の listener（`0.0.0.0` にまとめたとき）。
    pub async fn running_lan_addr(&self) -> Option<SocketAddr> {
        if let Some(addr) = self.slot.local_addr().await {
            return Some(addr);
        }
        self.always_on_lan_addr().await
    }

    /// LAN に出ている常時の listener（`0.0.0.0` にまとめたとき）のアドレス。
    pub async fn always_on_lan_addr(&self) -> Option<SocketAddr> {
        match &self.always_on {
            Some(always_on) => always_on
                .slot
                .local_addr()
                .await
                .filter(|addr| !addr.ip().is_loopback()),
            None => None,
        }
    }

    /// `config` を反映するのに再起動が要るか（常時の listener の形が変わる）。
    fn restart_required(&self, auth: &AuthSettings, config: &ServerSettings) -> bool {
        self.always_on.as_ref().is_some_and(|always_on| {
            listen_plan_from_settings(auth, config).loopback != always_on.config
        })
    }

    /// `config` のときに LAN の listener として開くもの。デスクトップは保存した
    /// bind/port そのもの、`chronogazer-server` は待ち受けの計画の LAN の分。
    fn desired_lan(&self, auth: &AuthSettings, config: &ServerSettings) -> Option<ServerConfig> {
        if self.always_on.is_some() {
            listen_plan_from_settings(auth, config).lan
        } else if config.enabled {
            Some(ServerConfig {
                bind: config.bind.clone(),
                port: config.port,
            })
        } else {
            None
        }
    }
}

/// 保存済みの設定といまの listener から状態を組む。
pub async fn current_status(
    settings: &SettingsService,
    lan: &LanControl,
) -> Result<Option<ServerStatusView>, BantoError> {
    // 保存値と実行中のアドレスを混ぜずに読む（#600 のレビュー）が、**slot を待たない**
    // （#600 の再レビュー）: 適用（[`apply_server_settings`]）は slot を持ったまま古い
    // LAN の listener を graceful に止めるので、その listener 経由の `GET` が slot を
    // 待つと、停止はその要求の終わりを待ち、banto の 5 秒の打ち切りまで適用が止まる。
    // slot が空いていれば持ったまま読み（この間に来た適用は待つだけで、`GET` は
    // 必ず終わる）、適用の途中なら最後に公開された状態（適用の前の一貫した状態）を
    // 返す。どちらも無いとき（起動の後に一度も読めていないうちの適用の途中）は `None`。
    let Ok(slot) = lan.slot.try_lock() else {
        return Ok(lan
            .published
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone());
    };
    let config = settings.server_config().await?;
    let restart_required = if lan.always_on.is_some() {
        let auth = settings.auth_config().await?;
        lan.restart_required(&auth, &config)
    } else {
        false
    };
    let running = match slot.live.as_ref().map(RunningServer::local_addr) {
        Some(addr) => Some(addr),
        // 常時の listener は入れ替えないので、slot を持たずに読んでよい。
        None => lan.always_on_lan_addr().await,
    };
    let view = build_status(&config, running, restart_required);
    publish(&lan.published, &view);
    drop(slot);
    Ok(Some(view))
}

// --- 適用（デスクトップと REST で共有） ------------------------------------------

/// 監査に残す操作者（banto v8、ADR-0034 §3 の `AuditActor`。無ければ主体の欄は空）。
pub type ApplyActor<'a> = Option<&'a AuditActor>;

/// [`apply_server_settings`] に要るもの。
pub struct ApplyContext<'a> {
    pub joined: bool,
    pub settings: &'a SettingsService,
    pub audit: &'a AuditLogService,
    /// 閲覧公開を OFF にしたときの失効に使う（listener を入れ替えても続く 1 つの状態）。
    pub rest_auth: &'a AuthState,
    pub lan: &'a LanControl,
    /// 新しい LAN の listener に載せるルーター。
    pub router: &'a (dyn Fn() -> Router + Send + Sync),
    /// 検証・保存・失効を `auth.*` の他の書き手と直列にする lock（デスクトップは
    /// `AppState::auth_config_lock`）。lock の順序は「LAN の slot → この lock」。
    pub auth_config_lock: &'a AsyncMutex<()>,
    /// 監査の `origin`（`tauri` / `rest`）。
    pub origin: &'a str,
    /// ログの接頭辞（`banto` / `chronogazer-server`）。
    pub log_label: &'a str,
    /// REST の要求のトークン（#392 B2-2 のレビュー、#941）。`Some` なら lock を取った
    /// **後**にもう一度 `authenticate` し、無効（失効済み・期限切れ）なら `401`。認可は
    /// lock の手前で済んでいるので、lock を待つ間に失効したトークン（setup の後の失効
    /// など）で変更を通さないため。確かめるのは 2 か所: LAN の slot の下で古い listener を
    /// 止める前（何もせずに `401`）と、`auth_config_lock` の下で保存の直前（保存せず、
    /// 保存の失敗と同じ経路で巻き戻して `failed` を監査に残す）。常時の listener の形が
    /// 変わる（保存だけの）経路は止めるものが無いので、保存の直前の 1 か所だけ。
    /// デスクトップの Tauri のコマンドはトークンを持たないので `None`。
    pub recheck_token: Option<&'a str>,
}

/// lock を取った後の認可の再確認（[`ApplyContext::recheck_token`]）。`Ok(None)`（失効済み・
/// 期限切れ）は `Unauthorized`、読めない（DB の失敗）はその誤り。この関数は監査を残さない
/// （何も変える前に断る呼び手は、認証の層の `401` と同じく残さない。LAN の入れ替えの
/// 途中で断る `save_server_config_locked` は、呼び手の失敗の経路が `failed` を残す）。
pub(crate) async fn recheck_token(auth: &AuthState, token: Option<&str>) -> Result<(), BantoError> {
    let Some(token) = token else {
        return Ok(());
    };
    match auth.authenticate(token).await? {
        Some(_) => Ok(()),
        None => Err(BantoError::Unauthorized),
    }
}

/// LAN の設定を適用する（spec §11.4 の「保存して適用」。admin-template v3.0.0 の
/// `server_apply`、banto v2.1.0 #287 / #288 / #294 の順序・巻き戻し・監査。B2-1 で
/// デスクトップの `src-tauri` から移し、REST と共有した）。
///
/// 順序と失敗の約束: 検証 → 古い LAN の listener を止める → 新しい listener を `bind`
/// （塞がったポートはここで失敗し、まだ何も保存していない）→ 保存（1 トランザクション）→
/// serve。新しい listener は保存が済むまで要求に答えないので、新しい listener と古い
/// 保存値を同時に見られることはない（閲覧公開の発行は保存値を読む）。bind か保存が
/// 失敗したら、新しい listener を捨て、何も保存せず、動いていた listener を（そのときの
/// アドレスで）開き直してエラーを返す。`enabled = false` は新しい listener が無い。
/// 試みは `settings_change` / `result: "failed"`（`detail.saved: false`）で、成功は `ok`
/// で残す。
///
/// **常時の listener の形が変わる設定**（`chronogazer-server` のポートの変更・`0.0.0.0`
/// への出し入れ）は listener に触れず、検証して保存だけ行い `restartRequired: true` を
/// 返す（モジュール doc「LAN の入れ替え」）。ポートを変えるときは、保存の前に新しい
/// `127.0.0.1:<port>` を一度 bind できるか確かめる。
///
/// **止めた listener に書き込みが残ったとき**（#1401、banto の ADR-0035 §5）: 古い
/// listener は `stop_waiting_writes_for` で止め、残りを LAN の slot に足す。前の適用の
/// 残りも同じ待ちの残りで待つ。まだ残っていれば、求めの構成の listener は起こさず、向き
/// （前の露出 = 動いていた listener の bind と保存済みの閲覧公開、求め = LAN の listener の
/// bind と求めの閲覧公開、LAN の listener が要らなければ閉じた形）で分ける:
/// 広げる・同等は保存せず失敗で前を戻す（監査 `failed`、`restoredPrevious`）。狭める
/// （LAN は要る）は前を戻さず、保存し、閉じたままエラーを返す（監査 `ok`、
/// `listening: false`）。LAN の listener が要らない変更は無効化として保存し成功で返す。
/// 書き込みが残っている間の狭める変更は、保存が失敗しても前を戻さない（監査 `failed`、
/// `saved: false`・`restoredPrevious: false`・`listening: false`）。どれも監査に
/// `remainingWrites`（`{count, operations}`）を載せる。
///
/// lock の順序: LAN の slot（適用の間ずっと。並行する適用の直列化と、状態の表示が
/// 止めて開き直す間の隙間を見ないため）→ `auth_config_lock`（トークンの再確認・検証・
/// 保存・失効の間だけ。古い listener の停止と bind の間は持たない）。`auth_config_lock` を
/// 待つ間に要求のトークンが失効したら、保存せず、保存の失敗と同じ経路（上の巻き戻しと
/// `failed` の監査）で `401` を返す（#941、[`ApplyContext::recheck_token`]）。
pub async fn apply_server_settings(
    ctx: &ApplyContext<'_>,
    config: ServerSettings,
    actor: ApplyActor<'_>,
) -> Result<ServerStatusView, BantoError> {
    if ctx.joined && config.enabled {
        crate::server_host::validate_joiner_bind(&config.bind)?;
    }
    let mut slot = ctx.lan.slot.lock().await;

    // 許されない認証と LAN の組み合わせは、何かを止める前に断る。
    ctx.settings.validate_server_config(&config).await?;
    let auth = if ctx.lan.always_on.is_some() {
        Some(ctx.settings.auth_config().await?)
    } else {
        None
    };
    // 失敗したときに公開する状態（何も保存しないので、いまの保存値のまま）。
    let previous = ctx.settings.server_config().await?;
    let restart_required_for = |config: &ServerSettings| {
        auth.as_ref()
            .is_some_and(|auth| ctx.lan.restart_required(auth, config))
    };

    if let Some(auth) = &auth {
        if ctx.lan.restart_required(auth, &config) {
            let outcome = async {
                let always_on = ctx.lan.always_on.as_ref().expect("always_on");
                if config.port != always_on.config.port {
                    // 塞がったポートを保存すると次の起動が止まる。一度 bind して確かめる
                    // （確かめた後に別のプロセスが取ることは防げない - 次の起動の失敗で
                    // 分かる）。
                    drop(
                        bind_listener(ServerConfig {
                            bind: "127.0.0.1".to_string(),
                            port: config.port,
                        })
                        .await?,
                    );
                }
                save_server_config_locked(ctx, &config).await
            }
            .await;
            let running = match slot.live.as_ref().map(RunningServer::local_addr) {
                Some(addr) => Some(addr),
                None => ctx.lan.always_on_lan_addr().await,
            };
            // slot を手放す前に、適用の結果の状態を公開する（`GET` は slot を待たない）。
            let view = match &outcome {
                Ok(()) => build_status(&config, running, true),
                Err(_) => build_status(&previous, running, restart_required_for(&previous)),
            };
            publish(&ctx.lan.published, &view);
            drop(slot);
            return match outcome {
                Ok(()) => {
                    record(
                        ctx,
                        actor,
                        "ok",
                        serde_json::json!({
                            "serverEnabled": config.enabled,
                            "bind": config.bind,
                            "port": config.port,
                            "viewerPublic": config.viewer_public,
                            "restartRequired": true,
                        }),
                    )
                    .await;
                    Ok(view)
                }
                Err(err) => {
                    record(
                        ctx,
                        actor,
                        "failed",
                        serde_json::json!({
                            "serverEnabled": config.enabled,
                            "bind": config.bind,
                            "port": config.port,
                            "viewerPublic": config.viewer_public,
                            "restartRequired": true,
                            "saved": false,
                            "restoredPrevious": true,
                            "error": err.to_string(),
                        }),
                    )
                    .await;
                    Err(err)
                }
            };
        }
    }

    let desired = match &auth {
        Some(auth) => ctx.lan.desired_lan(auth, &config),
        None => ctx.lan.desired_lan(&AuthSettings::default(), &config),
    };

    // 認可は lock の手前で済んでいる。slot を待つ間に失効したトークンでは、古い listener を
    // 止める前に断る（まだ何も変えていないので監査は残さない）。`auth_config_lock` を待つ
    // 間の失効は、保存の直前に確かめ直す（`save_server_config_locked`、#941）。
    recheck_token(ctx.rest_auth, ctx.recheck_token).await?;

    // 巻き戻しは「動いていたもの」を、そのときのアドレスで開き直す。
    //
    // #1401（ADR-0035 §4・§5）: 停止は新しい書き込みを断り、受け付けた書き込みの終わりを
    // 上限まで待ち、残っていればそう言う。打ち切れないので `leftover_writes` で追う。
    let stop_started = std::time::Instant::now();
    let was_running = slot.live.take();
    let previous_addr = was_running.as_ref().map(RunningServer::local_addr);
    if let Some(running) = was_running {
        if let Some(remaining) = running
            .stop_waiting_writes_for(WRITES_STOP_WAIT)
            .await
            .remaining()
        {
            slot.leftover_writes.add(remaining);
        }
    }
    // 前の適用が残した書き込みは、同じ待ちの残りで待つ（いま止めるものが無ければ全部）。
    let writes_done = slot
        .leftover_writes
        .wait(WRITES_STOP_WAIT.saturating_sub(stop_started.elapsed()))
        .await;
    let remaining_writes = (!writes_done).then(|| slot.leftover_writes.audit_detail());
    // 書き込みが残っている間は、求めの構成の LAN の listener を起こさない（古い世代の
    // 書き込みが新しい構成の後に状態を書き換えうる）。抜け方は向きで決める:
    // - 求めに LAN の listener が無い（無効化・loopback にする・`0.0.0.0` にまとめた
    //   ままなど）: もともと何も起こさないので続ける（保存し、閉じたまま、監査に残りを
    //   載せる）。ChronoGazer ではこれを ADR §5 の「無効化」として扱う;
    // - 広げる・同等: 切り替えを失敗にし、保存せず、前の listener を戻す（下の巻き戻し）;
    // - 狭める: 前の listener を戻さない（閉じたはずの口が開いたまま残る）。保存し、
    //   閉じたまま、もう一度の適用を求める。
    //
    // `may_restore` は断るときだけでなく、下のすべての失敗に効く: 書き込みが残っている
    // 間の狭める変更（無効化を含む）は、保存が失敗しても前を戻さない（ADR §5、banto
    // PR #829 のレビュー）。残っていなければ今までどおり戻す。
    let may_restore = writes_done || {
        let previous_exposure = match previous_addr {
            Some(addr) => ServerExposure {
                listening: true,
                bind: addr.ip().to_string(),
                viewer_public: previous.viewer_public,
            },
            None => ServerExposure::closed(),
        };
        let requested_exposure = match &desired {
            Some(lan) => ServerExposure {
                listening: true,
                bind: lan.bind.clone(),
                viewer_public: config.viewer_public,
            },
            None => ServerExposure::closed(),
        };
        restoring_previous_stays_within(&previous_exposure, &requested_exposure)
    };
    let writes_block = if writes_done || desired.is_none() {
        None
    } else if may_restore {
        Some(WritesBlock::RefuseAndRestore)
    } else {
        Some(WritesBlock::SaveAndStayClosed)
    };

    // この slot の listener（新しいもの、戻す前のもの）はみな同じ書き込みの枠で数え
    // （ADR-0035 §7）、「LAN の listener を通った」印を付ける（#1401）。
    let launch = |state: &ServerSlotState, bound: BoundServer| {
        state.serve(bound, lan_listener_router((ctx.router)()))
    };

    // banto #287 / #294 review: bind -> save -> serve。
    let outcome: Result<Option<BoundServer>, BantoError> = async {
        match writes_block {
            None => {}
            Some(WritesBlock::RefuseAndRestore) => {
                return Err(BantoError::Other(
                    "処理中の書き込みが残っているため、LAN の設定を切り替えられませんでした。\
                     設定は変更していません。少し待ってから、もう一度適用してください。"
                        .to_string(),
                ));
            }
            Some(WritesBlock::SaveAndStayClosed) => {
                save_server_config_locked(ctx, &config).await?;
                return Ok(None);
            }
        }
        let bound = match &desired {
            Some(config) => Some(bind_listener(config.clone()).await?),
            None => None,
        };
        // 失敗したら `bound` はここで捨てられ、ポートを返す。
        save_server_config_locked(ctx, &config).await?;
        Ok(bound)
    }
    .await;

    match outcome {
        Ok(bound) => {
            let started = bound.map(|bound| launch(&slot, bound));
            // 保存したが、LAN の listener が要るのに無い: 書き込みが残った狭める変更（上）。
            let left_closed = desired.is_some() && started.is_none();
            let started_addr = started.as_ref().map(RunningServer::local_addr);
            slot.live = started;
            let running = match started_addr {
                Some(addr) => Some(addr),
                None => ctx.lan.always_on_lan_addr().await,
            };
            let view = build_status(&config, running, false);
            publish(&ctx.lan.published, &view);
            drop(slot);
            let mut detail = serde_json::json!({
                "serverEnabled": config.enabled,
                "bind": config.bind,
                "port": config.port,
                "viewerPublic": config.viewer_public,
            });
            // #1401: 保存したときに走っていた、止めた listener の書き込み（数と、分かる
            // 範囲でどれ）。
            if let Some(remaining) = &remaining_writes {
                detail["remainingWrites"] = remaining.clone();
            }
            if left_closed {
                detail["listening"] = serde_json::json!(false);
            }
            record(ctx, actor, "ok", detail).await;
            if left_closed {
                return Err(BantoError::Other(
                    "設定を保存し、LAN の待ち受けを停止しました。処理中の書き込みが残っているため、\
                     新しい設定ではまだ待ち受けていません。少し待ってから、もう一度適用してください。"
                        .to_string(),
                ));
            }
            Ok(view)
        }
        Err(err) => {
            // 何も保存していない。動いていた listener を開き直し、いまの状態を（変わって
            // いない）保存値に揃える。ただし書き込みが残っている間の狭める変更
            // （`may_restore` が偽）は戻さず、閉じたまま（「閉じたまま・保存していない」）。
            let left_closed = previous_addr.is_some() && !may_restore;
            let mut restored = previous_addr.is_none();
            if let Some(addr) = previous_addr.filter(|_| may_restore) {
                match bind_listener(ServerConfig {
                    bind: addr.ip().to_string(),
                    port: addr.port(),
                })
                .await
                {
                    Ok(bound) => {
                        let server = launch(&slot, bound);
                        slot.live = Some(server);
                        restored = true;
                    }
                    Err(restore_err) => eprintln!(
                        "{}: LAN設定の適用に失敗し、旧設定でのサーバー再起動にも失敗しました: {restore_err}",
                        ctx.log_label
                    ),
                }
            }
            let running = match slot.live.as_ref().map(RunningServer::local_addr) {
                Some(addr) => Some(addr),
                None => ctx.lan.always_on_lan_addr().await,
            };
            publish(
                &ctx.lan.published,
                &build_status(&previous, running, restart_required_for(&previous)),
            );
            drop(slot);
            // 利用者に見せる文: 設定は狭めたものになっておらず、LAN は待ち受けていない。
            // 失効したトークン（`401`、#941）はそのままの種類で返す。
            let err = if left_closed && !matches!(err, BantoError::Unauthorized) {
                BantoError::Other(format!(
                    "設定を保存できませんでした（{err}）。処理中の書き込みが残っているため、\
                     前の設定の LAN の待ち受けは開き直していません（停止したままです）。\
                     少し待ってから、もう一度適用してください。"
                ))
            } else {
                err
            };
            let mut detail = serde_json::json!({
                "serverEnabled": config.enabled,
                "bind": config.bind,
                "port": config.port,
                "viewerPublic": config.viewer_public,
                "saved": false,
                "restoredPrevious": restored,
                "error": err.to_string(),
            });
            if let Some(remaining) = &remaining_writes {
                detail["remainingWrites"] = remaining.clone();
            }
            if left_closed {
                detail["listening"] = serde_json::json!(false);
            }
            record(ctx, actor, "failed", detail).await;
            Err(err)
        }
    }
}

/// 要求のトークンを確かめ直し、検証し直して（`set_server_config` が `auth.disabled` を
/// 読み直す）保存し、閲覧公開が OFF なら閲覧者のトークンを失効させる。すべて
/// `auth_config_lock` の下（検証と保存の間に `auth.*` の書き込みが割り込まない。#294
/// review）。
///
/// トークンの再確認（#941）: lock を待つ間に失効したトークン（setup の後の失効など）では
/// 保存しない。`Unauthorized` は保存や bind の失敗と同じ誤りとして呼び手へ返り、呼び手の
/// 既存の失敗の経路（古い listener の開き直し・状態の公開・`failed` の監査）がそのまま
/// 片付ける（失効を見つけた時点で古い listener はもう止まっていることがある）。
async fn save_server_config_locked(
    ctx: &ApplyContext<'_>,
    config: &ServerSettings,
) -> Result<(), BantoError> {
    let _auth_config = ctx.auth_config_lock.lock().await;
    recheck_token(ctx.rest_auth, ctx.recheck_token).await?;
    ctx.settings.set_server_config(config).await?;
    if !config.viewer_public {
        // ADR-0017 §2: 閉じた条件を保存してから失効。
        ctx.rest_auth
            .revoke_grant_tokens(&GrantKind::public_viewer());
    }
    Ok(())
}

async fn record(
    ctx: &ApplyContext<'_>,
    actor: ApplyActor<'_>,
    result: &str,
    detail: serde_json::Value,
) {
    ctx.audit
        .record(AuditEntry::by(
            actor,
            ctx.origin,
            "settings_change",
            "settings",
            None,
            Some(detail),
            result,
        ))
        .await;
}

// --- 認証の設定 --------------------------------------------------------------------

/// `GET`/`PUT /api/settings/auth` の応答。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthConfigView {
    /// ログイン不要モード（デスクトップの画面だけに効く。REST では読むだけ）。
    pub disabled: bool,
    pub disabled_role: Role,
    /// 保存されている `auth.local_grant`（`off`/`viewer`/`editor`/`admin`）。`PUT` の
    /// 応答では**その要求が保存した値**（並行する別の `PUT` の値ではない。#601）。
    pub local_grant: &'static str,
    /// この host が `localDesktop` を発行するか（`chronogazer-server` だけ `true`）。
    pub local_grant_supported: bool,
    /// `local_grant` の値で発行するのに再起動が要るか（`PUT` の応答では、その要求が
    /// 保存した値に対応するもの）。
    pub local_grant_restart_required: bool,
}

/// `PUT /api/settings/auth` の本文。ログイン不要モードの欄は受け取るが、送られたら断る。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AuthConfigPayload {
    local_grant: String,
}

/// ログイン不要モードの欄（値が `null` でも、欄があれば断る - #600 のレビュー。
/// `Option<Value>` では明示の `null` が「無い」と区別できず、更新が通ってしまった）。
const AUTH_DISABLED_FIELDS: [&str; 2] = ["disabled", "disabledRole"];

// --- REST ----------------------------------------------------------------------------

/// `/api/settings/*` のルーターの状態。
#[derive(Clone)]
pub struct SettingsAdminState {
    pub joined: bool,
    pub settings: SettingsService,
    pub users: UsersService,
    pub audit: AuditLogService,
    pub auth: AuthState,
    pub lan: LanControl,
    pub local_grant: LocalGrantStart,
    /// REST の設定の書き込みを直列にする lock（`chronogazer-server` の
    /// [`ApplyContext::auth_config_lock`]）。
    pub auth_config_lock: Arc<AsyncMutex<()>>,
    pub log_label: &'static str,
}

/// `/api/settings/server`・`/api/settings/auth`（admin。モジュール doc の表）。
pub fn settings_admin_router(state: SettingsAdminState) -> Router {
    let guard = RoleGuard {
        auth: state.auth.clone(),
        min: Role::Admin,
        resource: "settings",
        audit: state.audit.clone(),
    };
    let auth = state.auth.clone();
    Router::new()
        .route(
            "/api/settings/server",
            get(server_settings_get).put(server_settings_put),
        )
        .route(
            "/api/settings/auth",
            get(auth_settings_get).put(auth_settings_put),
        )
        .with_state(state)
        .layer(middleware::from_fn_with_state(guard, require_role_at_least))
        .layer(middleware::from_fn_with_state(auth, require_auth))
}

fn forbidden_with(message: &str) -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(ErrorBody::Other {
            message: message.to_string(),
        }),
    )
        .into_response()
}

async fn server_settings_get(State(state): State<SettingsAdminState>) -> Response {
    match current_status(&state.settings, &state.lan).await {
        Ok(Some(view)) => Json(view).into_response(),
        Ok(None) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ErrorBody::Other {
                message: "LAN の設定を適用している途中です。少し待ってから読み直してください"
                    .to_string(),
            }),
        )
            .into_response(),
        Err(err) => ApiError(err).into_response(),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServerSettingsPayload {
    enabled: bool,
    bind: String,
    port: u16,
    viewer_public: bool,
}

async fn server_settings_put(State(state): State<SettingsAdminState>, req: Request) -> Response {
    if !state.lan.rest_apply_supported() {
        return forbidden_with(
            "この host では LAN の公開設定を REST から変更できません（デスクトップは画面の設定から変更してください）",
        );
    }
    if !request_is_loopback_local(&req) {
        return forbidden_with(
            "LAN の公開設定は、この PC からの接続（127.0.0.1）でだけ変更できます",
        );
    }
    // #1401（2026-12-04 オーナー決定）: LAN の slot の listener を通った要求は、peer と Host が
    // loopback でも断る（IPv6 の bind `::`・`::1` では `[::1]` からの要求が LAN の listener に
    // 届く）。その listener の上で適用すると、止める listener の停止が自分の要求の終わりを
    // 待ち合う。
    if req.extensions().get::<ViaLanListener>().is_some() {
        return forbidden_with(
            "LAN の公開設定は、常時の口（127.0.0.1）からだけ変更できます（LAN の待ち受けを通った接続からは変更できません）",
        );
    }
    // 操作者は、ゲート（`require_auth`・`require_role_at_least`）が認可の時点で要求に載せた
    // 写し（banto v8、ADR-0034 §3）。トークンから引き直さない（#600 の Copilot レビュー:
    // 本文が届くのを待つ間に、別の `PUT /api/settings/auth` が `localDesktop` の grant を
    // 失効させると、後から引いた操作者は空になるのに、認可済みの変更は適用されて操作者
    // なしで監査に残る）。
    let actor = req.extensions().get::<AuditActor>().cloned();
    // lock を取った後の再確認に使う。
    let token = bearer_token(req.headers()).map(str::to_owned);
    let Json(payload) = match Json::<ServerSettingsPayload>::from_request(req, &()).await {
        Ok(payload) => payload,
        Err(rejection) => return rejection.into_response(),
    };
    let config = ServerSettings {
        enabled: payload.enabled,
        bind: payload.bind,
        port: payload.port,
        viewer_public: payload.viewer_public,
    };
    // 適用（古い listener の停止・bind・保存・巻き戻し・監査）は応答の future から
    // 切り離されて最後まで走る（#600 の監査 F2・F4）: handler の future が捨てられると、
    // 要求を送った側が接続を切ったときに slot が空のまま（保存値は「公開」なのに LAN は
    // 止まったまま）・監査の行が無いまま終わる。切り離しは banto v11.1.0 の
    // `BoundServer::serve` の一番外の層（`detach_writes`、ADR-0035）が PUT ごと受け持つ
    // （tyaro/banto#793）ので、ここは直接 `.await` する。
    let factory = state.lan.router.clone().expect("rest_apply_supported");
    let router = move || factory();
    let ctx = ApplyContext {
        joined: state.joined,
        settings: &state.settings,
        audit: &state.audit,
        rest_auth: &state.auth,
        lan: &state.lan,
        router: &router,
        auth_config_lock: &state.auth_config_lock,
        origin: "rest",
        log_label: state.log_label,
        recheck_token: token.as_deref(),
    };
    match apply_server_settings(&ctx, config, actor.as_ref()).await {
        Ok(status) => Json(status).into_response(),
        Err(err) => ApiError(err).into_response(),
    }
}

async fn auth_view(state: &SettingsAdminState) -> Result<AuthConfigView, BantoError> {
    let saved = read_setting(&state.settings).await?;
    auth_view_for(state, saved).await
}

/// `saved` を `auth.local_grant` の値とした応答（`PUT` は自分が保存した値で、lock の
/// 下で組む。#601）。
async fn auth_view_for(
    state: &SettingsAdminState,
    saved: LocalGrantSetting,
) -> Result<AuthConfigView, BantoError> {
    let auth = state.settings.auth_config().await?;
    Ok(AuthConfigView {
        disabled: auth.disabled,
        disabled_role: auth.disabled_role,
        local_grant: saved.as_str(),
        local_grant_supported: state.local_grant != LocalGrantStart::Unsupported,
        local_grant_restart_required: state.local_grant.restart_required(saved, !auth.disabled),
    })
}

async fn auth_settings_get(
    State(state): State<SettingsAdminState>,
) -> Result<Json<AuthConfigView>, ApiError> {
    Ok(Json(auth_view(&state).await?))
}

async fn auth_settings_put(State(state): State<SettingsAdminState>, req: Request) -> Response {
    // `localGrant` は「この PC から誰に何を渡すか」なので、変更もこの PC からの要求だけ
    // （`PUT /api/settings/server` と同じ扱い。LAN からは admin でも `403`。2026-10-14
    // オーナー決定）。
    if !request_is_loopback_local(&req) {
        return forbidden_with(
            "この PC からの接続の設定は、この PC からの接続（127.0.0.1）でだけ変更できます",
        );
    }
    // 操作者は、ゲートが認可の時点で要求に載せた写し（banto v8、ADR-0034 §3。#600 の
    // レビューと Copilot レビュー）: `localDesktop` の admin のトークンで値を変えると、下の
    // 失効がこの要求自身のトークンも消し、後から引くと操作者が空のまま特権の変更が監査に残る
    // （banto-hub の lock-down と同じ扱い）。本文を待つ間に別の要求が失効させた場合も
    // 同じ（`server_settings_put` と同じ扱い）。
    let actor = req.extensions().get::<AuditActor>().cloned();
    let token = bearer_token(req.headers()).map(str::to_owned);
    let Json(body) =
        match Json::<serde_json::Map<String, serde_json::Value>>::from_request(req, &()).await {
            Ok(body) => body,
            Err(rejection) => return rejection.into_response(),
        };
    if AUTH_DISABLED_FIELDS
        .iter()
        .any(|field| body.contains_key(*field))
    {
        let message = if state.joined {
            "共通認証に参加中のログイン不要モードは REST からは変更できません"
        } else {
            "ログイン不要モードは REST からは変更できません（デスクトップの画面の設定から変更してください。サービスではこの PC からの接続（localGrant）を使います。サービスをログイン必須にするには、サービスを止めて chronogazer-server create-admin で最初の管理者を作ります）"
        };
        return ApiError(BantoError::BadRequest(message.to_string())).into_response();
    }
    let payload = match serde_json::from_value::<AuthConfigPayload>(serde_json::Value::Object(body))
    {
        Ok(payload) => payload,
        Err(err) => {
            return ApiError(BantoError::BadRequest(format!(
                "本文を読めません（{{\"localGrant\": \"off\"}} の形）: {err}"
            )))
            .into_response()
        }
    };
    let value = match LocalGrantSetting::parse(&payload.local_grant) {
        Ok(value) => value,
        Err(err) => return ApiError(err).into_response(),
    };
    // 保存・失効・監査は応答の future から切り離されて最後まで走る（#600 の監査 F4。
    // 保存と失効の間に await は無いが、その後の監査の行が接続の切断で落ちうる）。切り離しは
    // banto の `serve` の層（`detach_writes`、ADR-0035）が受け持つ。
    match auth_settings_apply(&state, actor, value, token).await {
        Ok(view) => Json(view).into_response(),
        Err(err) => err.into_response(),
    }
}

async fn auth_settings_apply(
    state: &SettingsAdminState,
    actor: Option<AuditActor>,
    value: LocalGrantSetting,
    token: Option<String>,
) -> Result<AuthConfigView, ApiError> {
    // 応答は lock の下で、この要求が保存した値から組む（#601: lock を外してから
    // 読み直していたので、並行する別の `PUT` が後から保存した `localGrant` と
    // `localGrantRestartRequired` が先の要求の応答に載ることがあった）。
    let (revoked, view) = {
        let _guard = state.auth_config_lock.lock().await;
        // #392 B2-2 のレビュー: lock を待つ間に失効したトークン（setup の後の失効など）で、
        // setup が保存した `off` を書き戻させない。認可は lock の手前で済んでいるので、
        // lock の下でもう一度確かめる。
        recheck_token(&state.auth, token.as_deref()).await?;
        let previous = read_setting(&state.settings).await?;
        write_setting(&state.settings, value).await?;
        // ADR-0017: 閉じた条件を保存してから失効。値が変わったときだけ（同じ値の保存で
        // 動いているセッションを切らない）。
        let revoked = if previous != value {
            state.auth.revoke_grant_tokens(&local_desktop_grant_kind())
        } else {
            0
        };
        // 保存・失効は済んでいるので、応答を組めなくても（DB を読めない）保存は
        // 取り消さない。監査は下で残し、誤りは応答で返す。
        (revoked, auth_view_for(state, value).await)
    };
    state
        .audit
        .record(AuditEntry::by(
            actor.as_ref(),
            "rest",
            "settings_change",
            "settings",
            None,
            Some(serde_json::json!({
                "localGrant": value.as_str(),
                "revokedGrants": revoked,
            })),
            "ok",
        ))
        .await;
    Ok(view?)
}
