//! ローカル管理モードとロックダウン (docs/hub/tag-server-design.md §5.6「ローカル管理モードと
//! ロックダウン」・2026-08-30 オーナー決定)。
//!
//! ## 状態は2つだけ
//!
//! - **ローカル管理モード（初期状態）**: 管理 UI / 管理 REST は、**資格情報なしで発行
//!   される合成 admin の grant セッション**（banto v3.0.0 ADR-0017、kind
//!   [`LOCAL_ADMIN_GRANT_KIND`] = `local_admin`、`POST
//!   /api/auth/grant/localAdmin`）で操作できる。発行できるのは loopback の
//!   peer だけ（[`local_admin_grant_spec`]）。発行後は通常の bearer セッション
//!   として `crate::rest::require_session`・`SessionRoleGuard`・監査・ストリームの
//!   再検証にそのまま乗る - **認証を迂回する分岐は無い**（2026-10-04 までは
//!   `require_auth_or_local_admin` 等 34 か所が未ロックダウン中の要求を
//!   無認証で通していた。banto-industrial の v3.0.0 追従で廃止、オーナー決定
//!   2026-10-02〜04）。
//! - **ロックダウン済み**: 従来どおり bearer セッションのログインが必要。
//!   grant の条件（未ロックダウン）が閉じるので、以後 `local_admin` の
//!   発行は 403 になり、発行済みのトークンは[`LocalAdminService::lock_down`]
//!   が**フラグの保存の直後に同じ関数内で**失効させる（ADR-0017 §2・§5。
//!   「保存 → `revoke_grant_tokens`」の順。並行する発行との競合は `AuthState`
//!   の世代が閉じる）。
//!
//! 永続先は既存の `settings` テーブル（`crate::settings::SettingsService`と
//! 同じ key/value ストア、`migrations-sqlite/0002_settings.sql`で作成済み）に相乗りする。
//! このためだけの新規テーブルは作らない（実装指示: 「既存の設定テーブルが
//! あればそこへ」）。値は `"true"`/`"false"` の文字列。
//!
//! ## ロックダウン状態は保存されたフラグのみで決まる（2026-08-30 オーナー決定）
//!
//! [`resolve_locked_down`]はフラグが未設定なら（新規 DB・既存 DB を
//! 問わず）常に**ローカル管理モード**を返す - **ユーザーアカウントの有無は判定に
//! 一切関与しない**。これは意図した決定であり、「保護が抜けている」わけ
//! ではない（旧案では「状態未設定 + 既存ユーザーあり → ロックダウン済み」
//! という既存環境保護を必須としていたが、オーナー判断でこの判定ロジック
//! そのものを撤回した - 単純に「フラグが立っていなければローカル管理モード」で
//! よい、という単純化）。
//!
//! 単純化後も安全性が保たれる理由: 代わりに[`enforce_loopback_when_local_admin`]
//! （制約1「非 loopback バインドでは未ロックダウンの起動を拒否」）が
//! 効く。既存の LAN バインド環境がこの機能を含むバージョンへアップデート
//! して再起動した場合、ユーザーの有無によらずフラグは未設定＝ローカル管理
//! モードだが、非 loopback バインドのままなら**起動そのものが明確な
//! エラーで拒否される** - 「黙って無防備になる」のではなく「起動時に
//! 気づく」形の安全網になる。loopback バインド（開発機・現場での立ち上げ）
//! のみ、フラグ未設定＝ローカル管理モードのまま起動できる。
//!
//! ## 遷移
//!
//! 「ロックダウン」操作（[`LocalAdminService::lock_down`]、
//! `POST /api/local-admin/lock-down`・要 admin）でのみローカル管理モード →
//! ロックダウン済みへ移る。逆方向（[`revert_to_local_admin`]）は
//! `banto-hub-elev.exe` 経由のみで、REST には一切公開しない - 2026-08-31
//! に`crate::service_elevated`の`revert-to-local-admin`アクション
//! （`revert_to_local_admin_with_audit`）から配線済み。
//! 共通の認証の参加アプリが 1 つでも登録されている間は、DB のトリガ（0117）が
//! この復帰を断る（D9）。資格が失効したアプリも、登録が残っていれば数える。
//!
//! ## loopback 制約
//!
//! [`is_loopback_bind`]/[`enforce_loopback_when_local_admin`]参照
//! （`crate::runtime::HubRuntime::start`が起動時に一度だけ呼ぶ）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use banto_core::{BantoError, FieldError};
use banto_server::{AuthState, GrantCondition, GrantKind, GrantSpec, Identity};

use crate::db::Db;
use crate::settings::SettingsService;
use crate::users::{ReservedUsernames, Role, UsersService};

/// `settings` テーブルのキー。値は `"true"`/`"false"`、未設定は常に
/// ローカル管理モード扱い（[`resolve_locked_down`]参照 - 2026-08-30 オーナー決定
/// でユーザー数によるフォールバック判定は撤回した）。
///
/// **値の文字列 `commissioning.locked_down` は旧い呼び名（試運転モード）のまま残す**
/// （2026-12-03 のローカル管理モードへの改名でも変えない）。変えると、更新前に
/// ロックダウン済みだった Hub がフラグ未設定＝ローカル管理モードへ戻る（安全が開く
/// 方向）ので、保存済みの DB の鍵を読み替える移行なしには改名できない。
pub(crate) const KEY_LOCKED_DOWN: &str = "commissioning.locked_down";

/// banto の認証モードの設定のキー（`banto_admin_services::settings` の `auth.disabled`。
/// 上流の定数は公開されていない）。[`LocalAdminService::lock_down`] が `false` を書く。
const KEY_AUTH_DISABLED: &str = "auth.disabled";

/// ローカル管理モードの grant セッション（[`local_admin_grant_spec`]）の固定
/// identity の `id`。実在ユーザーの `username`（`users.username`は
/// 空文字を許さない・`MIN_USERNAME_LEN = 1`）とは絶対に衝突しない固定値と
/// して、実運用のユーザー名と紛れないよう `_` を含む形にしてある。
///
/// #1280（2026-12-02 オーナー決定 Q1）から、監査ログ（`audit_log.actor_username`）には
/// この値ではなく組み込みの `admin` が残る（[`local_admin_grant_spec`] の
/// `audit_as_builtin_admin`）。「ローカル管理モード中に行われた操作」は
/// `actor_kind = 'grant:localAdmin'` で判別する（以前の設計 §5.6「監査ログには
/// 合成 identity がそのまま記録される」を置き換えた）。
pub const SYNTHETIC_ACTOR_ID: &str = "localAdmin";

/// ローカル管理モードの grant セッションが持つ固定の identity。role は常に
/// `Role::Admin` 相当（設計 §5.6）。banto v3.0.0 の grant は発行口で
/// identity/role を一切受け取らず（ADR-0017「帰結」）、この値が
/// `GrantSpec.identity` としてトークンに結び付く。監査の `actor_username` は
/// 組み込みの `admin`、`actor_kind` は `grant:localAdmin`（#1280、
/// [`local_admin_grant_spec`]）。
pub fn synthetic_identity() -> Identity {
    Identity {
        id: SYNTHETIC_ACTOR_ID.to_string(),
        name: "ローカル管理モード".to_string(),
        role: Role::Admin.as_str().to_string(),
        // grant の固定 identity はアカウントではない（banto v8 C3）。
        account_id: None,
    }
}

/// banto v8（ADR-0034 §4）: 組み込みの `admin` に加えて、この Hub が登録する grant の
/// 固定 id（[`SYNTHETIC_ACTOR_ID`]）をアカウント名として予約する。REST の
/// `UsersService`・起動時の検査（`UsersService::check_startup`）・CLI の `create-admin`
/// が同じ一覧を使う。
pub fn reserved_usernames() -> ReservedUsernames {
    ReservedUsernames::new([SYNTHETIC_ACTOR_ID])
}

/// ローカル管理モードの grant の kind（ADR-0017 §2「kind の識別子」: URL
/// `POST /api/auth/grant/localAdmin`・`GET /api/auth/status` の
/// `grants.localAdmin`・`GET /api/auth/identity` の `kind`・画面の
/// `SessionKind` で**同じ文字列**を使う）。
pub const LOCAL_ADMIN_GRANT_KIND: &str = "localAdmin";

/// ローカル管理 grant の種別ごとの FIFO 上限（ADR-0017 §5「`max_sessions` は閲覧公開の
/// 256 より小さくしてよい。admin 相当のトークンの数は少ないほどよい」）。管理 UI
/// のタブと bootstrap の自己発行（`crates/banto-hub-bootstrap`、発行後すぐ
/// logout する）が同時に使う数として十分に大きく、上限を超えた最古は失効する。
pub const LOCAL_ADMIN_GRANT_MAX_SESSIONS: usize = 16;

/// [`LOCAL_ADMIN_GRANT_KIND`] を `GrantKind` として返す。
pub fn local_admin_grant_kind() -> GrantKind {
    GrantKind::new(LOCAL_ADMIN_GRANT_KIND).expect("`localAdmin` は grant kind の文法に合う")
}

/// ローカル管理モードの grant（ADR-0017 の 2 種類目）の仕様。レビューはまずここを見る:
///
/// - identity: [`synthetic_identity`]（固定・admin）。
/// - 条件: **未ロックダウン**（[`LocalAdminState::is_locked_down`] の否定。
///   要求ごとにプロセス内のフラグを読むだけで DB は読まない。失敗しない）。
/// - `require_loopback_peer: true`: 発行は loopback の peer だけ。peer 不明
///   （`ConnectInfo` の無い起動経路・`tower::oneshot` のテスト）も 403
///   （fail closed）。ローカル管理モードは loopback バインドでしか起動できない
///   （[`enforce_loopback_when_local_admin`]）が、ロックダウン後に LAN へ
///   出してから elev でローカル管理へ戻した構成でも、LAN の第三者が admin 相当の
///   トークンを得られないようにする（ADR-0017「注意点 2」）。同一ホストの
///   リバースプロキシ配下では peer が常にプロキシなので守れない - 運用条件
///   （ADR-0017 §6、運用ガイド §6・§19）。
/// - `max_sessions`: [`LOCAL_ADMIN_GRANT_MAX_SESSIONS`]。
/// - 寿命: 既定（8h / idle 1h、remembered にしない）。
/// - `audit_as_builtin_admin: true`（#1280、2026-12-02 オーナー決定 Q1。
///   docs/hub/hub-manual-write-design.md §5.1）: banto の `AuditActor::attribute` が、grant の
///   操作を組み込みの `admin`（`actor_id` は組み込みの行の ID）として残す。認証の方式は
///   `actor_kind = 'grant:localAdmin'` のまま残るので、ログインした `admin`（`account`）と
///   区別できる。banto の `audit_log` に残る grant の操作全部（タグの編集など）の
///   `actor_username` が `local_admin` から `admin` に変わる。
pub fn local_admin_grant_spec(state: LocalAdminState) -> GrantSpec {
    let enabled: GrantCondition = Arc::new(move || {
        let state = state.clone();
        Box::pin(async move { Ok(!state.is_locked_down()) })
    });
    let mut spec = GrantSpec::new(local_admin_grant_kind(), synthetic_identity(), enabled);
    spec.max_sessions = LOCAL_ADMIN_GRANT_MAX_SESSIONS;
    spec.require_loopback_peer = true;
    spec.audit_as_builtin_admin = true;
    spec
}

/// ロックダウン済みかどうかの軽量な共有ハンドル（`Arc<AtomicBool>`・
/// `Clone`は安価）。ローカル管理 grant の条件（[`local_admin_grant_spec`]）と、
/// `crate::rest` の「ローカル管理中は構成変更を即時反映する」判断
/// （`registry_change_should_queue`、#341）・`crate::mcp` の write 系ツールの
/// アドバイザリ化が、DB を叩かずに毎回チェックできるようにする -
/// 状態が変わるのは [`LocalAdminService::lock_down`]（プロセス内、
/// 明示的なロックダウン操作）のときだけなので、`Arc<AtomicBool>`で
/// 十分（`revert_to_local_admin`は elev 用で別プロセス実行前提 - 実行中の
/// Hub プロセスがそれを見て自分の状態を書き換える経路は無く、次回起動時に
/// `resolve_locked_down`が DB から読み直す想定）。
#[derive(Clone)]
pub struct LocalAdminState {
    locked_down: Arc<AtomicBool>,
}

impl LocalAdminState {
    fn new(locked_down: bool) -> Self {
        Self {
            locked_down: Arc::new(AtomicBool::new(locked_down)),
        }
    }

    /// 現在ロックダウン済みか。`Ordering::SeqCst`は頻度（HTTP リクエスト
    /// ごと）に対してオーバーヘッドが無視できる一方、素直に「最新の値が
    /// 見える」ことだけを保証したいので緩い順序を選ぶ理由がない。
    pub fn is_locked_down(&self) -> bool {
        self.locked_down.load(Ordering::SeqCst)
    }

    fn set_locked_down(&self, value: bool) {
        self.locked_down.store(value, Ordering::SeqCst);
    }
}

/// 起動時（`crate::runtime::HubRuntime::start`）・テストで、DB の永続状態
/// から「ロックダウン済みか」を判定する。
///
/// 2026-08-30 オーナー決定: **保存されたフラグのみで決まる** -
/// `commissioning.locked_down` が未設定なら、新規 DB・既存 DB を問わず
/// 常にローカル管理モード（`false`）を返す。**ユーザーアカウントの有無は判定に
/// 一切関与しない** - 当初案にあった「状態未設定 + 既存ユーザーあり →
/// ロックダウン済み」という既存環境保護ロジックは撤回済み（意図的な単純化
/// であり、実装漏れではない - このモジュールの doc comment 参照）。
pub async fn resolve_locked_down(settings: &SettingsService) -> Result<bool, BantoError> {
    Ok(settings
        .get(KEY_LOCKED_DOWN)
        .await?
        .map(|value| value == "true")
        .unwrap_or(false))
}

/// `bind`文字列（`crate::settings::ServerSettings::bind`/`BANTO_BIND`）が
/// loopback（同一ホストからしか到達できないアドレス）かどうか。
///
/// 判定は保守的（安全側）: `IpAddr`としてパースできて`is_loopback()`が
/// `true`のとき、または大文字小文字を無視して文字列が`"localhost"`と
/// 一致するときだけ loopback とみなす。それ以外（`"0.0.0.0"`・`"::"`・
/// 任意の LAN IP・パース不能な文字列）は非 loopback 扱いにする - 実装指示
/// 「迷ったら安全側（認証を要求する側）に倒すこと」のとおり、未知の
/// 入力を loopback だと誤認してローカル管理モードの起動を許してしまう方向の
/// 間違いは絶対に避ける。
pub fn is_loopback_bind(bind: &str) -> bool {
    if bind.eq_ignore_ascii_case("localhost") {
        return true;
    }
    bind.parse::<std::net::IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

/// 設計 §5.6 制約1「ローカル管理モードは loopback バインド時のみ許可する」の
/// 起動時ガード。`crate::runtime::HubRuntime::start`が bind アドレスと
/// ロックダウン状態の両方を解決した直後に一度だけ呼ぶ - コンソール
/// （`bin/banto-hub.rs`）・Windows サービス（`bin/banto_hub/win_service.rs`）
/// ・デスクトップシェル（`apps/banto-hub/src-tauri`）は全て
/// `HubRuntime::start`のこの1箇所を経由するので（`runtime.rs`のモジュール
/// doc「起動シーケンス」参照）、ここに置くだけで3ホストすべて、特に
/// 実装指示が名指しした`bin/banto-hub.rs`の起動経路にも確実に効く -
/// ホストごとの env 読み取り（`build_hub_config_from_env`等）側にこの
/// チェックを置くと、ホストを追加/変更するたびに個別にガードし直す必要が
/// 生まれ、抜け道になり得る。
///
/// 認証なしの状態（ローカル管理モード）がネットワークへ露出する経路を原理的に
/// 塞ぐのが目的 - ローカル管理はハブが動いている機械の前で行う前提（設計
/// §5.6）なので、LAN/外部に公開した状態でローカル管理モードのまま起動する
/// ことを起動時エラーで拒否する。2026-08-30 の単純化（ロックダウン状態が
/// フラグのみで決まるようになった変更）により、この制約の重要度は
/// むしろ上がっている - 既存の LAN バインド環境がアップデートしただけで
/// 黙って無防備になるのではなく、ここで確実に起動を止める安全網になる。
pub fn enforce_loopback_when_local_admin(bind: &str, locked_down: bool) -> Result<(), String> {
    if locked_down || is_loopback_bind(bind) {
        return Ok(());
    }
    Err(format!(
        "banto-hub: ローカル管理モード（未ロックダウン）のまま非 loopback バインド（{bind}）で\
         起動することはできません。対処: (a) Hub・サービスを止めて \
         `banto-hub create-admin --username <名前>`（パスワードは標準入力）で最初の管理者を\
         作る（同時にロックダウンします）か、loopback で起動して管理 UI からロックダウンを\
         実行してから起動し直すか、(b) server.bind / BANTO_BIND を 127.0.0.1 等の loopback \
         アドレスに変更してください。（docs/hub/tag-server-design.md §5.6「ローカル管理モードとロックダウン」\
         制約1: 認証なしの状態をネットワークへ露出させないための安全装置です）"
    ))
}

/// ロックダウン実行時に「管理者アカウントが1件も無い」場合のエラー。
fn no_admin_account_error() -> BantoError {
    BantoError::Validation {
        field_errors: vec![FieldError {
            field: "lockDown".to_string(),
            message: "管理者（admin ロール）アカウントが1件も存在しないため、ロックダウン\
                      できません。ロックダウンするとログインが必須になるため、先に管理者\
                      アカウントを作成してください。"
                .to_string(),
        }],
    }
}

/// `GET /api/local-admin/status`（未認証で取得可）が返す形。
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct LocalAdminStatus {
    pub locked_down: bool,
}

/// ローカル管理モード/ロックダウンの読み書きを一箇所にまとめたサービス層
/// （`crate::settings::SettingsService`・`crate::users::UsersService`と
/// 同じ「service 層は axum を知らない」規約）。`crate::rest`の
/// `local_admin_router`から使う。
#[derive(Clone)]
pub struct LocalAdminService {
    settings: SettingsService,
    users: UsersService,
    state: LocalAdminState,
    /// ローカル管理 grant のトークンを持つ `AuthState`（REST の本番の `AuthState` と
    /// **同じもの**）。[`Self::lock_down`] がフラグの保存の直後に
    /// `revoke_grant_tokens` を呼ぶために持つ（ADR-0017 §5「同じ関数内で」）。
    auth: AuthState,
}

impl LocalAdminService {
    /// 起動時に一度だけ呼ぶ: DB から現在の状態を解決し（[`resolve_locked_down`]）、
    /// 以後リクエストごとに参照する[`LocalAdminState`]を構築する。`auth` は
    /// REST に渡すものと同じ `AuthState`（ローカル管理 grant のトークンの置き場。別の
    /// `AuthState` を渡すとロックダウンが本物のトークンを失効できない）。
    pub async fn load(
        settings: SettingsService,
        users: UsersService,
        auth: AuthState,
    ) -> Result<Self, BantoError> {
        let locked_down = resolve_locked_down(&settings).await?;
        Ok(Self {
            settings,
            users,
            state: LocalAdminState::new(locked_down),
            auth,
        })
    }

    /// リクエスト処理側（ミドルウェア・ハンドラ）に配るための軽量ハンドル。
    pub fn state(&self) -> LocalAdminState {
        self.state.clone()
    }

    /// `GrantRegistry` に登録するローカル管理 grant の仕様（[`local_admin_grant_spec`]）。
    pub fn grant_spec(&self) -> GrantSpec {
        local_admin_grant_spec(self.state.clone())
    }

    pub fn is_locked_down(&self) -> bool {
        self.state.is_locked_down()
    }

    /// ローカル管理モード → ロックダウン済みへ遷移する（設計 §5.6「遷移」・唯一の
    /// 正方向の経路）。既にロックダウン済みなら何もせず成功を返す
    /// （冪等 - 二重にロックダウンを叩いても壊れない）。
    ///
    /// 管理者（admin ロール）アカウントが1件も無ければ失敗する - 誰も
    /// ログインできない状態のまま施錠して詰むことを防ぐガード
    /// （実装指示「実行時に管理者アカウントが1件以上存在することを必須と
    /// する」）。
    ///
    /// 順序は **「フラグの保存（DB → プロセス内）→ 直後に同じ関数内で
    /// `revoke_grant_tokens(local_admin)`」**（ADR-0017 §2「発行と失効の
    /// 直列化」・§5。2026-10-04 オーナー決定）。逆にしない: 先に失効すると、
    /// 保存までの間に `enabled()` がまだ true を返し、その発行は失効の後の世代で
    /// 挿入されて残る。保存が先なら、保存後の判定は false、保存前に true を取った
    /// 発行は `AuthState` の世代の前進で弾かれ、どちらも残らない。戻り値は失効
    /// させたローカル管理 grant のトークン数（呼び出し側が監査の detail に
    /// `revokedGrants: n` として残す）。既にロックダウン済みなら保存はせず
    /// 失効だけ行う（通常 0。冪等）。
    pub async fn lock_down(&self) -> Result<usize, BantoError> {
        if !self.is_locked_down() {
            if !self.users.has_admin().await? {
                return Err(no_admin_account_error());
            }
            // banto v8: 新しい DB は `0015_auth_mode_defaults.sql` が `auth.disabled = true` を
            // 入れる。Hub の認証は banto の既定のログイン必須（`AuthState` の
            // `switch_auth_mode` を呼ばない）で `auth.disabled` を読まないが、CLI の
            // `create-admin`（`crate::first_admin`）と同じく、ロックダウンの前に banto の
            // 設定もログイン必須に揃える（食い違った DB を残さない）。
            self.settings.set(KEY_AUTH_DISABLED, "false").await?;
            self.settings.set(KEY_LOCKED_DOWN, "true").await?;
            self.state.set_locked_down(true);
        }
        Ok(self.auth.revoke_grant_tokens(&local_admin_grant_kind()))
    }

    /// ロックダウン済み → ローカル管理モードへ戻す**内部関数**。
    ///
    /// **REST では絶対に公開しないこと**（設計 §5.6「逆方向は
    /// `banto-hub-elev.exe` 経由でのみ可能とし、UI・REST からは解除
    /// できない」）- `crate::rest`にこれを呼ぶハンドラ/ルートを追加しては
    /// いけない。`banto-hub-elev.exe`は稼働中の Hub プロセスとは別プロセス
    /// なので、この「実行中の`LocalAdminService`を持つ」メソッド版を
    /// 直接呼ぶことはできない - elev 側は代わりに自由関数版
    /// [`revert_to_local_admin`]（DB プールだけを渡せる）を使う
    /// （2026-08-31、`crate::service_elevated`から配線済み）。このメソッド版
    /// はテストからのみ呼ばれる（本体は同じ処理を`LocalAdminState`経由で
    /// 行うだけなので、テストで実行中プロセスの状態遷移として検証する用途で
    /// 残してある）。
    ///
    /// 呼び出し元は、戻した直後に「非 loopback バインドのままだと次回
    /// 起動が拒否される」（[`enforce_loopback_when_local_admin`]、設計
    /// §5.6「復帰させた場合は制約1が再び効く」・意図した副作用）ことを
    /// 利用者に案内する責務を持つ。既存のアカウントのトークンは失効させない
    /// （2026-10-04 オーナー決定。従来どおり）。
    #[allow(dead_code)]
    pub async fn revert_to_local_admin(&self) -> Result<(), BantoError> {
        clear_lockdown(&self.settings).await?;
        self.state.set_locked_down(false);
        Ok(())
    }
}

/// [`LocalAdminService::revert_to_local_admin`]と同じ処理を、実行中の
/// `LocalAdminService`（＝実行中の Hub プロセス）を持たない呼び出し元
/// （`banto-hub-elev.exe`は Hub プロセスとは別プロセスで、UAC 昇格のために
/// 起動されるヘルパーであり、稼働中の Hub の内部状態を直接触れない -
/// `service_elevated.rs`のモジュール doc 参照）から、DB プールだけを渡して
/// 直接呼べるようにした自由関数版。
///
/// **REST では絶対に公開しないこと**（[`LocalAdminService::revert_to_local_admin`]
/// のdoc comment参照）。2026-08-31 に
/// `crate::service_elevated::revert_to_local_admin_with_audit`
/// （`ElevatedAction::RevertToLocalAdmin`＝`revert-to-local-admin`
/// アクションの中核処理）から配線された - 対象 profile の DB を直接開いて
/// この関数を呼び、直後に監査ログへ1行記録する（§5.6 制約4）。
pub async fn revert_to_local_admin(pool: &sqlx::SqlitePool) -> Result<(), BantoError> {
    let settings = SettingsService::new(Db::Sqlite(pool.clone()));
    clear_lockdown(&settings).await
}

// 参加アプリの有無は書き込みと同じ時点で判定する。ここでは 0117 の拒否だけを
// 利用者向けの理由に直し、ほかの DB エラーはそのまま伝える。
async fn clear_lockdown(settings: &SettingsService) -> Result<(), BantoError> {
    match settings.set(KEY_LOCKED_DOWN, "false").await {
        Err(BantoError::Storage(reason)) if reason.ends_with("identity_apps_require_lockdown") => {
            Err(BantoError::Conflict {
                message: "共通認証に参加するアプリの登録が残っているため、ロックダウンを解除できません。管理者のパスワードを再設定するには banto-hub-elev.exe reset-password を使ってください。".into(),
                current: None,
            })
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn services() -> (SettingsService, UsersService) {
        let (settings, users, _pool) = services_with_pool().await;
        (settings, users)
    }

    /// テスト用の `AuthState`（ログインは常に失敗、照合なし）。ローカル管理 grant の
    /// トークンの置き場としてだけ使う。
    fn auth() -> AuthState {
        AuthState::new(
            |_u: String, _p: String| Box::pin(async { None }),
            banto_server::SessionValidation::DisabledNoRevocation,
        )
    }

    /// [`services`]と同じだが、生の`SqlitePool`も返す - `lock_down_fails_
    /// without_any_admin_account`が`UsersService::update_user`（最後の
    /// admin の降格を拒否するガード付き）を迂回して直接 SQL でロールを
    /// 書き換えるために必要。
    async fn services_with_pool() -> (SettingsService, UsersService, sqlx::SqlitePool) {
        let pool = crate::db::migrate_memory().await.expect("migrate_memory");
        (
            SettingsService::new(Db::Sqlite(pool.clone())),
            UsersService::new(Db::Sqlite(pool.clone())),
            pool,
        )
    }

    /// 2026-08-30 オーナー決定: フラグ未設定なら、既存ユーザーの有無に
    /// かかわらず常にローカル管理モード。ここで「ユーザーがいてもローカル管理モード
    /// になる」ことを明示的に固定する - 当初案の既存環境保護
    /// （ユーザーがいればロックダウン済み扱い）は撤回済みで、この挙動は
    /// 意図した仕様であることの回帰テスト。
    #[tokio::test]
    async fn unset_state_resolves_to_local_admin_mode_regardless_of_users() {
        let (settings, users) = services().await;
        users
            .create_user(
                "owner",
                "password123",
                "オーナー",
                crate::users::Role::Admin,
            )
            .await
            .expect("setup_first_user");

        let locked_down = resolve_locked_down(&settings)
            .await
            .expect("resolve_locked_down");
        assert!(
            !locked_down,
            "フラグ未設定は既存ユーザーの有無によらずローカル管理モードであるべき"
        );
    }

    /// フラグ未設定 + ユーザー0件でも同じくローカル管理モード（新規環境の既定
    /// 挙動）。
    #[tokio::test]
    async fn unset_state_with_no_users_is_also_local_admin_mode() {
        let (settings, _users) = services().await;

        let locked_down = resolve_locked_down(&settings)
            .await
            .expect("resolve_locked_down");
        assert!(!locked_down);
    }

    /// 明示的に設定された値はそのまま使われる - ロックダウン後に全ユーザーを
    /// 削除してもローカル管理モードへは戻らない。
    #[tokio::test]
    async fn explicit_true_is_respected() {
        let (settings, _users) = services().await;
        settings
            .set(KEY_LOCKED_DOWN, "true")
            .await
            .expect("set locked_down=true");

        let locked_down = resolve_locked_down(&settings)
            .await
            .expect("resolve_locked_down");
        assert!(locked_down);
    }

    #[tokio::test]
    async fn local_admin_service_load_matches_resolve_locked_down() {
        let (settings, users) = services().await;
        settings
            .set(KEY_LOCKED_DOWN, "true")
            .await
            .expect("set locked_down=true");

        let service = LocalAdminService::load(settings, users, auth())
            .await
            .expect("load");
        assert!(service.is_locked_down());
    }

    #[tokio::test]
    async fn lock_down_fails_without_any_admin_account() {
        let (settings, users, pool) = services_with_pool().await;
        // admin 以外のロールしか無い状態を作る: 最初のユーザーは常に admin
        // で作成される（`UsersService::setup_first_user`）ため、
        // `UsersService::update_user`（最後の admin の降格を拒否するガード
        // 付き）を迂回して直接 SQL でロールを書き換え、「admin が1人も
        // いない」状況を再現する。
        users
            .create_user(
                "owner",
                "password123",
                "オーナー",
                crate::users::Role::Admin,
            )
            .await
            .expect("setup_first_user");
        sqlx::query("UPDATE users SET role = 'editor' WHERE username = 'owner'")
            .execute(&pool)
            .await
            .expect("downgrade to editor via raw SQL");

        let service = LocalAdminService::load(settings, users, auth())
            .await
            .expect("load");
        assert!(!service.is_locked_down());

        let err = service
            .lock_down()
            .await
            .expect_err("lock_down should fail without any admin account");
        assert!(matches!(err, BantoError::Validation { .. }));
        assert!(
            !service.is_locked_down(),
            "failed lock_down must not flip the in-memory state"
        );
    }

    #[tokio::test]
    async fn lock_down_succeeds_with_an_admin_account_and_persists() {
        let (settings, users) = services().await;
        users
            .create_user(
                "owner",
                "password123",
                "オーナー",
                crate::users::Role::Admin,
            )
            .await
            .expect("setup_first_user");

        let service = LocalAdminService::load(settings.clone(), users, auth())
            .await
            .expect("load");
        assert!(!service.is_locked_down());

        service.lock_down().await.expect("lock_down should succeed");
        assert!(service.is_locked_down());

        let persisted = settings
            .get(KEY_LOCKED_DOWN)
            .await
            .expect("get")
            .expect("value should be persisted");
        assert_eq!(persisted, "true");
    }

    #[tokio::test]
    async fn lock_down_is_idempotent_when_already_locked_down() {
        let (settings, users) = services().await;
        users
            .create_user(
                "owner",
                "password123",
                "オーナー",
                crate::users::Role::Admin,
            )
            .await
            .expect("setup_first_user");
        let service = LocalAdminService::load(settings, users, auth())
            .await
            .expect("load");
        service.lock_down().await.expect("first lock_down");
        service
            .lock_down()
            .await
            .expect("second lock_down should be a harmless no-op");
        assert!(service.is_locked_down());
    }

    #[tokio::test]
    async fn revert_to_local_admin_flips_state_back() {
        let (settings, users) = services().await;
        users
            .create_user(
                "owner",
                "password123",
                "オーナー",
                crate::users::Role::Admin,
            )
            .await
            .expect("setup_first_user");
        let service = LocalAdminService::load(settings, users, auth())
            .await
            .expect("load");
        service.lock_down().await.expect("lock_down");
        assert!(service.is_locked_down());

        service
            .revert_to_local_admin()
            .await
            .expect("revert_to_local_admin");
        assert!(!service.is_locked_down());
    }

    #[tokio::test]
    async fn identity_registration_and_local_admin_mode_are_mutually_exclusive() {
        let (settings, users, pool) = services_with_pool().await;
        // 資格のない登録（secret_hash は NULL）も D9 の対象。
        const REGISTER: &str = "INSERT INTO identity_apps \
            (aud, kind, label, created_at, credential_at, credential_igen) \
            VALUES ('app', 'test', 'test', 1, 1, 1)";
        for value in [None, Some("false"), Some("TRUE")] {
            if let Some(value) = value {
                settings.set(KEY_LOCKED_DOWN, value).await.unwrap();
            }
            let err = sqlx::query(REGISTER).execute(&pool).await.unwrap_err();
            assert!(err.to_string().contains("identity_apps_require_lockdown"));
        }
        settings.set(KEY_LOCKED_DOWN, "true").await.unwrap();
        let service = LocalAdminService::load(settings.clone(), users, auth())
            .await
            .unwrap();
        sqlx::query(REGISTER).execute(&pool).await.unwrap();
        for err in [
            service.revert_to_local_admin().await.unwrap_err(),
            revert_to_local_admin(&pool).await.unwrap_err(),
        ] {
            assert!(matches!(err, BantoError::Conflict { .. }));
            assert!(err.to_string().contains("参加するアプリ"));
            assert!(err.to_string().contains("reset-password"));
        }
        assert!(service.is_locked_down());
        settings.set("unrelated", "ok").await.unwrap();
        settings.set(KEY_LOCKED_DOWN, "true").await.unwrap();
        for sql in [
            "DELETE FROM settings WHERE key = 'commissioning.locked_down'",
            "UPDATE settings SET key = 'other' WHERE key = 'commissioning.locked_down'",
            "INSERT OR REPLACE INTO settings VALUES ('commissioning.locked_down', 'false')",
            "INSERT OR REPLACE INTO settings (rowid, key, value) \
             SELECT rowid, 'other', 'false' FROM settings WHERE key = 'commissioning.locked_down'",
            "UPDATE OR REPLACE settings SET key = 'commissioning.locked_down' WHERE key = 'unrelated'",
        ] {
            let err = sqlx::query(sql).execute(&pool).await.unwrap_err();
            assert!(err.to_string().contains("identity_apps_require_lockdown"));
            assert!(resolve_locked_down(&settings).await.unwrap());
        }
        sqlx::query("DELETE FROM identity_apps")
            .execute(&pool)
            .await
            .unwrap();
        revert_to_local_admin(&pool).await.unwrap();
        assert!(!resolve_locked_down(&settings).await.unwrap());
    }

    /// ADR-0017 §2・§5: ロックダウンは「保存 → 失効」。発行済みのローカル管理 grant の
    /// トークンは同じ関数の中で消え、件数が戻り、以後の発行は世代の不一致でも
    /// 条件でも通らない。
    #[tokio::test]
    async fn lock_down_revokes_the_local_admin_grant_tokens_after_persisting_the_flag() {
        let (settings, users) = services().await;
        users
            .create_user(
                "owner",
                "password123",
                "オーナー",
                crate::users::Role::Admin,
            )
            .await
            .expect("setup_first_user");
        let auth = auth();
        let service = LocalAdminService::load(settings.clone(), users, auth.clone())
            .await
            .expect("load");
        let spec = service.grant_spec();
        assert!(spec.require_loopback_peer);
        assert_eq!(spec.max_sessions, LOCAL_ADMIN_GRANT_MAX_SESSIONS);
        assert_eq!(spec.identity.id, SYNTHETIC_ACTOR_ID);
        assert_eq!(spec.identity.role, Role::Admin.as_str());
        assert!((spec.enabled)().await.expect("condition never fails"));

        let observed = auth.grant_generation(&spec.kind);
        let token_a = auth
            .issue_grant_token(&spec, observed)
            .expect("issued while local_admin");
        let token_b = auth
            .issue_grant_token(&spec, observed)
            .expect("issued while local_admin");
        assert_eq!(
            auth.identity_for(&token_a).map(|i| i.id),
            Some(SYNTHETIC_ACTOR_ID.to_string())
        );

        // 判定（true）だけ済ませて保留した発行があったとする（世代は保存前のもの）。
        let parked = auth.grant_generation(&spec.kind);

        let revoked = service.lock_down().await.expect("lock_down");
        assert_eq!(revoked, 2);
        assert!(service.is_locked_down());
        assert_eq!(
            settings.get(KEY_LOCKED_DOWN).await.expect("get").as_deref(),
            Some("true")
        );
        assert!(auth.identity_for(&token_a).is_none());
        assert!(auth.identity_for(&token_b).is_none());
        // 保留していた発行を再開しても、世代が進んでいるので挿入されない。
        assert!(auth.issue_grant_token(&spec, parked).is_none());
        // 条件も閉じている。
        assert!(!(spec.enabled)().await.expect("condition never fails"));
        // 2 回目は保存せず失効だけ（0 件）。
        assert_eq!(service.lock_down().await.expect("idempotent"), 0);
    }

    /// #1280（Q1、docs/hub/hub-manual-write-design.md §5.1）: ローカル管理の grant の操作は
    /// 監査で組み込みの `admin`（`actor_id` は組み込みの行の ID）に結びつき、認証の方式は
    /// `grant:localAdmin` のまま残る。role は grant の固定 identity の `admin`。
    #[tokio::test]
    async fn the_local_admin_grant_is_audited_as_the_builtin_admin() {
        const BUILTIN_ADMIN_ID: i64 = 42;
        let spec = local_admin_grant_spec(LocalAdminState::new(false));
        assert!(spec.audit_as_builtin_admin);
        let auth = auth().with_builtin_admin_id(BUILTIN_ADMIN_ID);
        let token = auth
            .issue_grant_token(&spec, auth.grant_generation(&spec.kind))
            .expect("grant token");
        let session = auth
            .authenticate(&token)
            .await
            .expect("authenticate")
            .expect("a live grant session");
        assert_eq!(
            auth.audit_actor(&session),
            crate::audit::AuditActor {
                username: "admin".to_string(),
                id: Some(BUILTIN_ADMIN_ID),
                uid: None,
                role: "admin".to_string(),
                kind: "grant:localAdmin".to_string(),
            }
        );
    }

    #[test]
    fn is_loopback_bind_accepts_loopback_forms() {
        assert!(is_loopback_bind("127.0.0.1"));
        assert!(is_loopback_bind("::1"));
        assert!(is_loopback_bind("localhost"));
        assert!(is_loopback_bind("LOCALHOST"));
    }

    #[test]
    fn is_loopback_bind_rejects_non_loopback_forms() {
        assert!(!is_loopback_bind("0.0.0.0"));
        assert!(!is_loopback_bind("192.168.1.10"));
        assert!(!is_loopback_bind("::"));
        assert!(!is_loopback_bind(""));
        assert!(!is_loopback_bind("not-an-ip"));
    }

    #[test]
    fn enforce_loopback_when_local_admin_allows_loopback_while_unlocked() {
        assert!(enforce_loopback_when_local_admin("127.0.0.1", false).is_ok());
    }

    #[test]
    fn enforce_loopback_when_local_admin_allows_any_bind_once_locked_down() {
        assert!(enforce_loopback_when_local_admin("0.0.0.0", true).is_ok());
    }

    #[test]
    fn enforce_loopback_when_local_admin_rejects_non_loopback_while_unlocked() {
        let err = enforce_loopback_when_local_admin("0.0.0.0", false)
            .expect_err("non-loopback + unlocked must be rejected");
        assert!(err.contains("loopback"));
    }
}
