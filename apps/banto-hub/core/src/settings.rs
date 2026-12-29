//! banto-hub 用アプリ設定 (docs/hub/tag-server-design.md §8): `settings` テーブル
//! （`migrations-sqlite/`、key/value）に対する型付きラッパ。
//!
//! ## 汎用の key/value は banto のもの（I3'、2026-10-04）
//!
//! [`SettingsService`]（`get`/`set`/`set_many`）と監査ログの保持
//! [`AuditSettings`]（`audit_config`/`set_audit_config`）は
//! `banto_admin_services::settings` をそのまま re-export している（以前は
//! chronogazer からのコピーを持っていた。独自実装は banto に寄せる、
//! 2026-10-01 オーナー方針。ChronoGazer の I2a #498 と同じ）。
//!
//! このモジュールに自前で残しているのは、hub 固有の設定キーの**型付き
//! ラッパ**だけ（[`HubSettingsExt`]。banto の汎用 `get`/`set_many` の上に
//! 乗る）:
//!
//! - [`ServerSettings`]（`server.bind`/`server.port`）-
//!   [`HubSettingsExt::hub_server_config`]。**banto の
//!   `SettingsService::server_config` とは別物**: ChronoGazer の
//!   `ServerSettings`（LAN 公開トグル・閲覧公開付き、既定オフ・既定ポート
//!   8721）とは違い、**hub は常時サーバーであって「LAN 公開する/しない」を
//!   切り替えるデスクトップアプリではない**ので `enabled` トグルを持たない —
//!   起動したら常にリッスンする（設計 §3.1「単一プロセスのヘッドレス axum
//!   サーバー」）。既定ポートも 8722。banto のメソッドと取り違えないよう、
//!   名前に `hub_` を付けてある（同名にすると、固有メソッドが拡張トレイトの
//!   メソッドより優先されて黙って banto 側が呼ばれる）
//! - [`StoreSettings`]（`data.dir`・`retention.days`）・[`MqttSettings`]
//!   （`mqtt.*`）・[`GrpcSettings`]（`grpc.*`）
//!
//! 拡張トレイトにしたのは、呼び出し側（`crate::rest`・`crate::runtime`・
//! `crate::mcp` とテスト、約 50 か所）の `settings.mqtt_config()` といった
//! 形をそのまま保つため（ChronoGazer は 2 か所なので自由関数にした）。
//!
//! 設定項目は4つ、既定値は全て設計 §8/§3.3 の決定どおり:
//! - `server.bind`（既定 `"127.0.0.1"`）/ `server.port`（既定 `8722`、
//!   設計 §8「banto-hub = 8722」）
//! - `data.dir`（既定 `"./data"`）: tstore ファイルの出力先
//! - `retention.days`（既定 `7`、設計 §3.3 (a) 決定）: tstore 保持期間
//!
//! T3（docs/hub/tag-server-design.md §5.3）で `mqtt.*`（9キー、[`MqttSettings`]）
//! を追加した。`mqtt.password` は**平文保存** — §5.6「v1 では平文 + 閉域
//! LAN 前提」と同じ線引きで、[`MqttSettings`] のフィールド doc comment に
//! 判断根拠を記す。
//!
//! T4（docs/hub/tag-server-design.md §5.4）で `grpc.*`（3キー、
//! [`GrpcSettings`]）を追加した。`grpc.enabled` の既定は `false`（設計
//! 「grpc.enabled(既定 false)」）- REST/WS と違い gRPC は既定で listen
//! しない、管理 UI で明示的に有効化する形（`WriteControl` の「起動時
//! disabled」ほど安全上の意味はないが、既定で新しいポートを勝手に開けない
//! という運用上の配慮）。
//!
//! H3（2026-08-08 オーナー決定、docs/improvement-plan.md H3）で
//! `grpc.bind` を追加した。gRPC は API キー認証必須だが TLS が無いため、
//! それまで `crate::grpc::GrpcServer::apply` が `"0.0.0.0:{port}"` を
//! リテラルで bind していたのは REST/WS の既定（`server.bind` =
//! `127.0.0.1`）と非対称かつ危険（有効化すると API キーが平文で全
//! インターフェースに流れる）だった。`grpc.bind` の既定を `127.0.0.1`
//! にし、LAN 公開は管理者が明示的に `0.0.0.0` 等へ変更する opt-in に
//! 揃える。既に gRPC を LAN 公開で運用していた環境は、アップグレード後に
//! `grpc.bind` の再設定が必要（意図した安全側の破壊的変更）。
//!
//! docs/hub/banto-hub-remaining-plan.md P3-a（2026-08-12）で `audit.*`
//! （2キー、[`AuditSettings`]）を追加した - `crate::audit::AuditLogService`
//! の監査ログ retention（保持日数・保持件数の上限）を設定する。I3' からは
//! banto の `AuditSettings` そのもの（設定形・既定値 90日/100,000件・
//! 「0以下は無制限」の規約は以前の写しと同じ）。banto の
//! `audit_log_router`（`GET/PUT /api/audit-log/config`）と
//! `crate::runtime::HubRuntime::start`（起動時1回 + 24h 周期タスク、
//! P3-a 追補・2026-08-12 - `crate::runtime::audit_prune_once`のdoc
//! comment参照）がこの設定を読む。

use std::collections::HashMap;
use std::future::Future;

use banto_core::BantoError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

pub use banto_admin_services::settings::{AuditSettings, SettingsService};

const KEY_SERVER_BIND: &str = "server.bind";
const KEY_SERVER_PORT: &str = "server.port";
const KEY_DATA_DIR: &str = "data.dir";
const KEY_RETENTION_DAYS: &str = "retention.days";
pub(crate) const KEY_WRITE_AUDIT_RETENTION_DAYS: &str = "write_audit.retention_days";
pub(crate) const KEY_WRITE_AUDIT_RETENTION_ROWS: &str = "write_audit.retention_rows";

/// 書込み監査の剪定が最後に正常と見た時刻（JSON、`crate::write_audit::retention`）。
/// 利用者の設定ではない。
pub(crate) const KEY_WRITE_AUDIT_PRUNE_CLOCK: &str = "write_audit.prune_clock";

const KEY_MQTT_ENABLED: &str = "mqtt.enabled";
const KEY_MQTT_HOST: &str = "mqtt.host";
const KEY_MQTT_PORT: &str = "mqtt.port";
const KEY_MQTT_CLIENT_ID: &str = "mqtt.client_id";
const KEY_MQTT_USERNAME: &str = "mqtt.username";
const KEY_MQTT_PASSWORD: &str = "mqtt.password";
const KEY_MQTT_PREFIX: &str = "mqtt.prefix";
const KEY_MQTT_QOS: &str = "mqtt.qos";
const KEY_MQTT_MIN_INTERVAL_MS: &str = "mqtt.min_interval_ms";

const KEY_GRPC_ENABLED: &str = "grpc.enabled";
const KEY_GRPC_BIND: &str = "grpc.bind";
const KEY_GRPC_PORT: &str = "grpc.port";
const KEY_OPCUA_ENABLED: &str = "opcua.enabled";
const KEY_OPCUA_BIND: &str = "opcua.bind";
const KEY_OPCUA_PORT: &str = "opcua.port";
const KEY_OPCUA_ENDPOINT_PATH: &str = "opcua.endpoint_path";
const KEY_OPCUA_NAMESPACE_URI: &str = "opcua.namespace_uri";
const KEY_OPCUA_ADVERTISED_HOST: &str = "opcua.advertised_host";
const KEY_OPCUA_SECURE_ENDPOINT: &str = "opcua.secure_endpoint";
const KEY_OPCUA_SIGN_ONLY_ENDPOINT: &str = "opcua.sign_only_endpoint";
const KEY_OPCUA_PLAIN_ENDPOINT: &str = "opcua.plain_endpoint";
const KEY_OPCUA_REQUIRE_API_KEY: &str = "opcua.require_api_key";

/// 保存されている保持期間（`retention.days`）の読み方。banto の
/// `AuditSettings` と同じ約束（banto 側の同名の関数は非公開なので、ここに
/// 写している。ChronoGazer の `settings.rs` と同じ）: 未設定は `default`、
/// 数値として読めない値も `default`、読めた値は `0` 以下を「無制限」
/// （`None`）に正規化する - とくに `"0"` は「利用者が無制限を選んだ」なので
/// `default` に戻してはいけない。
fn parse_retention(raw: Option<String>, default: Option<i64>) -> Option<i64> {
    match raw {
        Some(value) => value
            .parse::<i64>()
            .map(|days| if days > 0 { Some(days) } else { None })
            .unwrap_or(default),
        None => default,
    }
}

/// hub の既定ポート（docs/hub/tag-server-design.md §8: 「管理 UI + REST + WS =
/// 8722」）。
pub const DEFAULT_PORT: u16 = 8722;
/// tstore 保持期間の既定日数（§3.3 (a) 決定: 「保持期間は既定7日」）。
pub const DEFAULT_RETENTION_DAYS: i64 = 7;

/// 書込み監査（`hub_write_audit`）の保持の既定（#1546、2026-12-17 オーナー決定）:
/// 90 日・2,000,000 行。
pub const DEFAULT_WRITE_AUDIT_RETENTION_DAYS: i64 = 90;
pub const DEFAULT_WRITE_AUDIT_RETENTION_ROWS: i64 = 2_000_000;
/// 保持日数の上限（100 年）。SQLite の日付計算が範囲を超えて NULL を返し、剪定の条件が
/// 黙って無効になるのを避けるため、これを超える設定は REST で断る。
pub const MAX_WRITE_AUDIT_RETENTION_DAYS: i64 = 36_500;
/// 保持行数の上限（10 億）。
pub const MAX_WRITE_AUDIT_RETENTION_ROWS: i64 = 1_000_000_000;

/// MQTT ブローカーの既定ポート（設計 §5.3）。
pub const DEFAULT_MQTT_PORT: u16 = 1883;
/// MQTT クライアント ID の既定値（設計 §5.3）。
pub const DEFAULT_MQTT_CLIENT_ID: &str = "banto-hub";
/// トピック prefix の既定値（設計 §5.3「prefix 既定 `banto`」）。
pub const DEFAULT_MQTT_PREFIX: &str = "banto";
/// QoS の既定値（設計 §5.3「既定 1」）。
pub const DEFAULT_MQTT_QOS: u8 = 1;
/// 最短発行間隔スロットルの既定値（実装指示: 「既定 1000」）。
pub const DEFAULT_MQTT_MIN_INTERVAL_MS: i64 = 1000;

/// gRPC の既定ポート（設計 §5.4/§8「既定: REST 880x 系 / gRPC 50051」）。
pub const DEFAULT_GRPC_PORT: u16 = 50051;
/// gRPC の既定 bind アドレス（2026-08-08 オーナー決定、
/// docs/improvement-plan.md H3: 「設定キー `grpc.bind` を追加し既定を
/// `127.0.0.1` に変更。公開は管理者の明示 opt-in」）。`ServerSettings`
/// （REST/WS、`server.bind`）と同じ既定値に揃える。
pub const DEFAULT_GRPC_BIND: &str = "127.0.0.1";

/// hub サーバー本体の bind/port（設計 §8）。ChronoGazer の
/// `ServerSettings` と違い `enabled` は持たない - hub は常時サーバーで
/// あって切替スイッチの対象ではない（このモジュールの doc comment参照）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSettings {
    pub bind: String,
    pub port: u16,
}

impl Default for ServerSettings {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1".to_string(),
            port: DEFAULT_PORT,
        }
    }
}

/// tstore のデータディレクトリと保持期間（設計 §3.3）。
///
/// `retention_days`: T19 S2-d（UX-39、docs/hub/banto-hub-t19-design.md §5.1）で
/// `i64` から `Option<i64>` へ変更した。**以前は素の `i64`（既定7）で、
/// `crate::runtime::prune_once` はこれをそのまま `u32` へキャストして
/// `banto_tstore::prune_files` に渡していた（`0` は「当日のみ保持」という
/// 意味だった）。今回から非正の値・未設定はすべて `None`＝「無制限（剪定
/// しない）」を意味するように変わる** - 監査ログ側の
/// [`AuditSettings::retention_days`]・[`parse_retention`] と同じ規約に
/// 揃えた（UX-39 のオーナー決定「無制限を
/// 選べるようにする」）。実運用では store 保持を 0 に設定する UI がこれまで
/// 存在しなかったため（REST/UI は本 T19 S2-d が最初の追加）、この意味変更
/// による実挙動の退行は無い。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreSettings {
    pub data_dir: String,
    pub retention_days: Option<i64>,
}

impl Default for StoreSettings {
    fn default() -> Self {
        Self {
            data_dir: "./data".to_string(),
            retention_days: Some(DEFAULT_RETENTION_DAYS),
        }
    }
}

/// 書込み監査（`hub_write_audit`）の保持（#1546）。`audit_log`（[`AuditSettings`]）の保持とは
/// 別のキー（`write_audit.*`）で、規約は同じ: 独立した 2 軸で先に当たったほうで消し、
/// `None`・0 以下はその軸が無制限。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteAuditRetention {
    pub retention_days: Option<i64>,
    pub retention_rows: Option<i64>,
}

impl Default for WriteAuditRetention {
    fn default() -> Self {
        Self {
            retention_days: Some(DEFAULT_WRITE_AUDIT_RETENTION_DAYS),
            retention_rows: Some(DEFAULT_WRITE_AUDIT_RETENTION_ROWS),
        }
    }
}

/// [`WriteAuditRetention`] の保存値そのもの（未設定は `None`）。剪定は、これが今も同じことを
/// DELETE 文の中で確かめる（`crate::write_audit::retention`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredWriteAuditRetention {
    pub days: Option<String>,
    pub rows: Option<String>,
}

impl StoredWriteAuditRetention {
    /// 2 つの値を 1 つの SELECT で読む（保存の前後の値が混ざらない）。[`SettingsService`] には
    /// 複数のキーを一度に読む口も pool を取り出す口も無いので、pool から直に読む。
    pub async fn read(pool: &SqlitePool) -> Result<Self, BantoError> {
        let (days, rows) = sqlx::query_as(
            "SELECT (SELECT value FROM settings WHERE key = ?1), \
                    (SELECT value FROM settings WHERE key = ?2)",
        )
        .bind(KEY_WRITE_AUDIT_RETENTION_DAYS)
        .bind(KEY_WRITE_AUDIT_RETENTION_ROWS)
        .fetch_one(pool)
        .await
        .map_err(banto_storage::storage_error)?;
        Ok(Self { days, rows })
    }

    /// 未設定は [`WriteAuditRetention::default`]（90 日・2,000,000 行）、`0` 以下は無制限
    /// （[`parse_retention`]）。
    pub fn config(&self) -> WriteAuditRetention {
        let defaults = WriteAuditRetention::default();
        WriteAuditRetention {
            retention_days: parse_retention(self.days.clone(), defaults.retention_days),
            retention_rows: parse_retention(self.rows.clone(), defaults.retention_rows),
        }
    }
}

/// T3（docs/hub/tag-server-design.md §5.3）: MQTT publish の接続/発行設定。
///
/// `password` は settings テーブルに**平文で保存**する（実装指示「settings
/// テーブルに平文保存 — 閉域 LAN 前提 §5.6 の範囲。doc に明記」）。判断
/// 根拠: ブローカー自体が同一閉域 LAN 内にある前提（§5.6「v1 では平文 +
/// 閉域 LAN 前提」）で、TLS 終端も導入するならリバースプロキシに委譲する
/// 設計（同節）と同じ線引き — ハッシュ化してもクライアントへ渡す瞬間に
/// 平文へ復元する必要があるため保護にならない（api_keys.rs のキーとは
/// 性質が違う: あちらは照合用のワンウェイハッシュで足りるが、こちらは
/// ブローカーへの認証情報そのものを送信する必要がある）。
///
/// `GET /api/mqtt-settings` は `password` を一切返さない
/// （`crate::rest::MqttSettingsResponse` にフィールド自体が無い）。
/// `PUT` の `password` は空文字を「変更なし」として扱う
/// （`crate::rest::mqtt_settings_put` 参照）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MqttSettings {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub client_id: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub prefix: String,
    pub qos: u8,
    pub min_interval_ms: i64,
}

impl Default for MqttSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            host: String::new(),
            port: DEFAULT_MQTT_PORT,
            client_id: DEFAULT_MQTT_CLIENT_ID.to_string(),
            username: None,
            password: None,
            prefix: DEFAULT_MQTT_PREFIX.to_string(),
            qos: DEFAULT_MQTT_QOS,
            min_interval_ms: DEFAULT_MQTT_MIN_INTERVAL_MS,
        }
    }
}

/// T4（docs/hub/tag-server-design.md §5.4）: gRPC サーバーの設定。REST とは
/// 別ポートで listen する（設計「ポートは REST と分離」）。
///
/// `bind`（2026-08-08 オーナー決定、docs/improvement-plan.md H3、既定
/// [`DEFAULT_GRPC_BIND`] = `"127.0.0.1"`）: `crate::grpc::GrpcServer::apply`
/// がこの値を `std::net::IpAddr` としてパースして bind する
/// （`ServerSettings::bind` と同じ「文字列のまま保持し、使う側が検証・
/// 変換する」層構造 — このモジュールでは形式検証しない。不正な文字列が
/// DB に直接書き込まれた場合の扱いは `GrpcServer::apply` のdoc comment
/// 参照）。`String` フィールドを持つため `Copy` は付けない
/// （`MqttSettings`/`ServerSettings` と同じ判断）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrpcSettings {
    pub enabled: bool,
    pub bind: String,
    pub port: u16,
}

impl Default for GrpcSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: DEFAULT_GRPC_BIND.to_string(),
            port: DEFAULT_GRPC_PORT,
        }
    }
}

/// OPC UA は明示的に有効化するまで待受しない。開くエンドポイントは 3 つの `*_endpoint` で
/// 選ぶ（#1017、docs/hub/opcua-security-design.md §3.1）。既定は新しく有効にするときの値で、
/// 暗号化したものだけを開く。`PUT` の本文では、`require_api_key` も含めてどれも必須
/// （既定で埋めない）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpcUaSettings {
    pub enabled: bool,
    pub bind: String,
    pub port: u16,
    pub endpoint_path: String,
    pub namespace_uri: String,
    pub advertised_host: Option<String>,
    /// 署名と暗号化（SignAndEncrypt）のエンドポイントを開く。
    pub secure_endpoint: bool,
    /// 署名だけ（Sign）のエンドポイントも開く。値は暗号化されない。`secure_endpoint` の
    /// ときだけ選べる。
    pub sign_only_endpoint: bool,
    /// 平文・匿名（SecurityPolicy None）のエンドポイントを開く。
    pub plain_endpoint: bool,
    /// 暗号化した接続と署名だけの接続に API キーを求める（匿名を断る）。`secure_endpoint` の
    /// ときだけ選べて、`plain_endpoint` とは一緒に選べない。
    pub require_api_key: bool,
}

impl OpcUaSettings {
    /// 設定の版（#1017）。全項目の中身だけから決まる不透明な文字列で、管理 API の
    /// `If-Match` で古い画面の保存を断るのに使う。JSON にするので項目の境目は曖昧に
    /// ならない。中身が同じなら同じ版（A→B→A に戻ったときは巻き戻しが起きない）。
    pub fn revision(&self) -> String {
        let bytes = serde_json::to_vec(self).expect("OpcUaSettings は常に JSON にできる");
        hex::encode(Sha256::digest(bytes))
    }
}

impl Default for OpcUaSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: "127.0.0.1".to_owned(),
            port: 4840,
            endpoint_path: "/".to_owned(),
            namespace_uri: "urn:banto:opcua:tags".to_owned(),
            advertised_host: None,
            secure_endpoint: true,
            sign_only_endpoint: false,
            plain_endpoint: false,
            require_api_key: false,
        }
    }
}

/// hub 固有の設定キーの型付きラッパ（I3'、このモジュールの doc comment）。
/// banto の [`SettingsService`] の汎用 `get`/`set_many` の上に乗る。
///
/// 書き込み（`set_*`）は 1 つの設定の全キーを [`SettingsService::set_many`]
/// の 1 トランザクションで保存する（以前の写しはキーごとの `set` だった。
/// 途中で失敗したときに半分だけ保存された設定が残らない）。
///
/// 各メソッドは `impl Future + Send` を返す形で宣言している（公開トレイトの
/// `async fn` は `Send` を約束できず、`axum` のハンドラから呼べなくなるため）。
/// 実装側は `async fn` で書いている。
pub trait HubSettingsExt {
    /// hub サーバー本体の bind/port。未設定のキーは
    /// [`ServerSettings::default`]（`127.0.0.1:8722`）にフォールバックする。
    /// banto の `SettingsService::server_config`（ChronoGazer 用、既定
    /// 8721・`enabled` 付き）とは別物 - このモジュールの doc comment。
    fn hub_server_config(&self) -> impl Future<Output = Result<ServerSettings, BantoError>> + Send;

    fn set_hub_server_config(
        &self,
        config: &ServerSettings,
    ) -> impl Future<Output = Result<(), BantoError>> + Send;

    /// Read the tstore data dir / retention settings, falling back to
    /// [`StoreSettings::default`] for any unset key. `retention_days` uses
    /// the same [`parse_retention`] as the audit log settings - a
    /// non-positive or unparsable stored value normalizes to `None`
    /// (unlimited), see [`StoreSettings::retention_days`]'s doc comment for
    /// why this crosses from a plain `i64` to `Option<i64>`.
    fn store_config(&self) -> impl Future<Output = Result<StoreSettings, BantoError>> + Send;

    /// Save the tstore data dir / retention settings. `retention_days` of
    /// `None` is written as `"0"` - the same "no separate sentinel needed"
    /// convention as banto's `SettingsService::set_audit_config`, since
    /// [`parse_retention`] already treats a stored `"0"` as unlimited on the
    /// read side.
    fn set_store_config(
        &self,
        config: &StoreSettings,
    ) -> impl Future<Output = Result<(), BantoError>> + Send;

    /// T3（設計 §5.3）: MQTT publish 設定、未設定キーは
    /// [`MqttSettings::default`] にフォールバック。`username`/`password` は
    /// 空文字を「未設定」（`None`）に丸める — `set_mqtt_config` が空文字を
    /// そのまま書く経路（`crate::rest::mqtt_settings_put` の「host 必須で
    /// なければ空でも保存してよい」入力）と対称にするため。
    fn mqtt_config(&self) -> impl Future<Output = Result<MqttSettings, BantoError>> + Send;

    /// #1546: 書込み監査の保持を保存する。`None` は `"0"` として保存する
    /// （`set_store_config` と同じ）。読むほうは [`StoredWriteAuditRetention::read`]。
    fn set_write_audit_retention(
        &self,
        config: &WriteAuditRetention,
    ) -> impl Future<Output = Result<(), BantoError>> + Send;

    fn set_mqtt_config(
        &self,
        config: &MqttSettings,
    ) -> impl Future<Output = Result<(), BantoError>> + Send;

    /// T4（設計 §5.4）: gRPC 設定、未設定キーは [`GrpcSettings::default`]
    /// にフォールバック（既定 `enabled: false`、`bind: "127.0.0.1"`。
    /// 2026-08-08 オーナー決定、docs/improvement-plan.md H3）。`bind` は
    /// `hub_server_config`の`bind`と同じく、ここでは文字列のまま読むだけで
    /// 形式検証はしない（[`GrpcSettings`]のdoc comment参照）。
    fn grpc_config(&self) -> impl Future<Output = Result<GrpcSettings, BantoError>> + Send;

    fn set_grpc_config(
        &self,
        config: &GrpcSettings,
    ) -> impl Future<Output = Result<(), BantoError>> + Send;

    /// エンドポイントの選択のうち DB に無いキーだけを、`config`（[`read_opcua_config`] で
    /// 読んだ値）で 1 トランザクションで保存し、書いたキーと値を返す。全部あれば何も
    /// 書かずに空を返す。Hub の起動で、管理 API を開く前に呼ぶ。
    fn fix_opcua_endpoints(
        &self,
        config: &OpcUaSettings,
    ) -> impl Future<Output = Result<Vec<(&'static str, &'static str)>, BantoError>> + Send;
    fn set_opcua_config(
        &self,
        config: &OpcUaSettings,
    ) -> impl Future<Output = Result<(), BantoError>> + Send;
}

impl HubSettingsExt for SettingsService {
    async fn hub_server_config(&self) -> Result<ServerSettings, BantoError> {
        let defaults = ServerSettings::default();
        let bind = self.get(KEY_SERVER_BIND).await?.unwrap_or(defaults.bind);
        let port = self
            .get(KEY_SERVER_PORT)
            .await?
            .and_then(|value| value.parse::<u16>().ok())
            .unwrap_or(defaults.port);
        Ok(ServerSettings { bind, port })
    }

    async fn set_hub_server_config(&self, config: &ServerSettings) -> Result<(), BantoError> {
        let port = config.port.to_string();
        self.set_many(&[
            (KEY_SERVER_BIND, config.bind.as_str()),
            (KEY_SERVER_PORT, port.as_str()),
        ])
        .await
    }

    async fn store_config(&self) -> Result<StoreSettings, BantoError> {
        let defaults = StoreSettings::default();
        let data_dir = self.get(KEY_DATA_DIR).await?.unwrap_or(defaults.data_dir);
        let retention_days =
            parse_retention(self.get(KEY_RETENTION_DAYS).await?, defaults.retention_days);
        Ok(StoreSettings {
            data_dir,
            retention_days,
        })
    }

    async fn set_store_config(&self, config: &StoreSettings) -> Result<(), BantoError> {
        let retention_days = config.retention_days.unwrap_or(0).to_string();
        self.set_many(&[
            (KEY_DATA_DIR, config.data_dir.as_str()),
            (KEY_RETENTION_DAYS, retention_days.as_str()),
        ])
        .await
    }

    async fn set_write_audit_retention(
        &self,
        config: &WriteAuditRetention,
    ) -> Result<(), BantoError> {
        let days = config.retention_days.unwrap_or(0).to_string();
        let rows = config.retention_rows.unwrap_or(0).to_string();
        self.set_many(&[
            (KEY_WRITE_AUDIT_RETENTION_DAYS, days.as_str()),
            (KEY_WRITE_AUDIT_RETENTION_ROWS, rows.as_str()),
        ])
        .await
    }

    async fn mqtt_config(&self) -> Result<MqttSettings, BantoError> {
        let defaults = MqttSettings::default();
        let enabled = self
            .get(KEY_MQTT_ENABLED)
            .await?
            .map(|value| value == "true")
            .unwrap_or(defaults.enabled);
        let host = self.get(KEY_MQTT_HOST).await?.unwrap_or(defaults.host);
        let port = self
            .get(KEY_MQTT_PORT)
            .await?
            .and_then(|value| value.parse::<u16>().ok())
            .unwrap_or(defaults.port);
        let client_id = self
            .get(KEY_MQTT_CLIENT_ID)
            .await?
            .unwrap_or(defaults.client_id);
        let username = self
            .get(KEY_MQTT_USERNAME)
            .await?
            .filter(|value| !value.is_empty());
        let password = self
            .get(KEY_MQTT_PASSWORD)
            .await?
            .filter(|value| !value.is_empty());
        let prefix = self.get(KEY_MQTT_PREFIX).await?.unwrap_or(defaults.prefix);
        let qos = self
            .get(KEY_MQTT_QOS)
            .await?
            .and_then(|value| value.parse::<u8>().ok())
            .unwrap_or(defaults.qos);
        let min_interval_ms = self
            .get(KEY_MQTT_MIN_INTERVAL_MS)
            .await?
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or(defaults.min_interval_ms);
        Ok(MqttSettings {
            enabled,
            host,
            port,
            client_id,
            username,
            password,
            prefix,
            qos,
            min_interval_ms,
        })
    }

    async fn set_mqtt_config(&self, config: &MqttSettings) -> Result<(), BantoError> {
        let port = config.port.to_string();
        let qos = config.qos.to_string();
        let min_interval_ms = config.min_interval_ms.to_string();
        self.set_many(&[
            (
                KEY_MQTT_ENABLED,
                if config.enabled { "true" } else { "false" },
            ),
            (KEY_MQTT_HOST, config.host.as_str()),
            (KEY_MQTT_PORT, port.as_str()),
            (KEY_MQTT_CLIENT_ID, config.client_id.as_str()),
            (KEY_MQTT_USERNAME, config.username.as_deref().unwrap_or("")),
            (KEY_MQTT_PASSWORD, config.password.as_deref().unwrap_or("")),
            (KEY_MQTT_PREFIX, config.prefix.as_str()),
            (KEY_MQTT_QOS, qos.as_str()),
            (KEY_MQTT_MIN_INTERVAL_MS, min_interval_ms.as_str()),
        ])
        .await
    }

    async fn grpc_config(&self) -> Result<GrpcSettings, BantoError> {
        let defaults = GrpcSettings::default();
        let enabled = self
            .get(KEY_GRPC_ENABLED)
            .await?
            .map(|value| value == "true")
            .unwrap_or(defaults.enabled);
        let bind = self.get(KEY_GRPC_BIND).await?.unwrap_or(defaults.bind);
        let port = self
            .get(KEY_GRPC_PORT)
            .await?
            .and_then(|value| value.parse::<u16>().ok())
            .unwrap_or(defaults.port);
        Ok(GrpcSettings {
            enabled,
            bind,
            port,
        })
    }

    async fn set_grpc_config(&self, config: &GrpcSettings) -> Result<(), BantoError> {
        let port = config.port.to_string();
        self.set_many(&[
            (
                KEY_GRPC_ENABLED,
                if config.enabled { "true" } else { "false" },
            ),
            (KEY_GRPC_BIND, config.bind.as_str()),
            (KEY_GRPC_PORT, port.as_str()),
        ])
        .await
    }

    async fn fix_opcua_endpoints(
        &self,
        config: &OpcUaSettings,
    ) -> Result<Vec<(&'static str, &'static str)>, BantoError> {
        let mut missing = Vec::new();
        for (key, value) in opcua_endpoint_pairs(config) {
            if self.get(key).await?.is_none() {
                missing.push((key, value));
            }
        }
        if !missing.is_empty() {
            self.set_many(&missing).await?;
        }
        Ok(missing)
    }

    async fn set_opcua_config(&self, config: &OpcUaSettings) -> Result<(), BantoError> {
        let port = config.port.to_string();
        let [secure, sign_only, plain] = opcua_endpoint_pairs(config);
        self.set_many(&[
            (
                KEY_OPCUA_ENABLED,
                if config.enabled { "true" } else { "false" },
            ),
            (KEY_OPCUA_BIND, &config.bind),
            (KEY_OPCUA_PORT, &port),
            (KEY_OPCUA_ENDPOINT_PATH, &config.endpoint_path),
            (KEY_OPCUA_NAMESPACE_URI, &config.namespace_uri),
            (
                KEY_OPCUA_ADVERTISED_HOST,
                config.advertised_host.as_deref().unwrap_or(""),
            ),
            secure,
            sign_only,
            plain,
            (
                KEY_OPCUA_REQUIRE_API_KEY,
                if config.require_api_key {
                    "true"
                } else {
                    "false"
                },
            ),
        ])
        .await
    }
}

/// OPC UA の設定を、1 回の `SELECT` で読む。キーごとに読むと、並行する保存（1
/// トランザクション）の前後が混ざった、存在しない組（と版）を返しうる（#1017）。
///
/// エンドポイントの選択（`opcua.*_endpoint`）の 3 キーが全部無い DB（この選択を足す前の
/// 版のもの）は、`opcua.enabled` が真なら「更新の前から」の平文だけで読む（#1017）。
/// それ以外の無いキーは、`enabled` を見ずに [`OpcUaSettings::default`] の値で補う
/// （一部だけ欠けた DB で平文を黙って開かない。何も開かない組み合わせになっても平文は
/// 足さない）。読み方が後の有効化で変わらないよう、Hub の起動で
/// [`HubSettingsExt::fix_opcua_endpoints`] が保存する。
///
/// `opcua.require_api_key` は無ければ「求めない」で読む（更新で今の接続を切らない）。後の有効化で
/// 読み方が変わらないので、起動では保存しない。値があって `false` でなければ「求める」で読む
/// （壊れた値で黙って匿名を通さない。知らせるのは起動の 1 回、[`opcua_require_api_key_is_invalid`]）。
pub async fn read_opcua_config(pool: &SqlitePool) -> Result<OpcUaSettings, BantoError> {
    read_opcua_config_with(pool).await
}

/// [`read_opcua_config`] の本体。トランザクションの中でも読めるように executor を受ける。
async fn read_opcua_config_with<'e>(
    executor: impl sqlx::SqliteExecutor<'e>,
) -> Result<OpcUaSettings, BantoError> {
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT key, value FROM settings WHERE key LIKE 'opcua.%'")
            .fetch_all(executor)
            .await
            .map_err(banto_storage::storage_error)?;
    let mut stored: HashMap<String, String> = rows.into_iter().collect();
    let mut take = |key: &str| stored.remove(key);
    let defaults = OpcUaSettings::default();
    let enabled = take(KEY_OPCUA_ENABLED).is_some_and(|v| v == "true");
    let secure = take(KEY_OPCUA_SECURE_ENDPOINT);
    let sign_only = take(KEY_OPCUA_SIGN_ONLY_ENDPOINT);
    let plain = take(KEY_OPCUA_PLAIN_ENDPOINT);
    // 3 キーが全部無く有効なら、更新の前からの接続を切らないよう平文だけ。
    let before_update = enabled && secure.is_none() && sign_only.is_none() && plain.is_none();
    let endpoint = |stored: Option<String>, default: bool| stored.map_or(default, |v| v == "true");
    Ok(OpcUaSettings {
        enabled,
        bind: take(KEY_OPCUA_BIND).unwrap_or(defaults.bind),
        port: take(KEY_OPCUA_PORT)
            .and_then(|v| v.parse().ok())
            .unwrap_or(defaults.port),
        endpoint_path: take(KEY_OPCUA_ENDPOINT_PATH).unwrap_or(defaults.endpoint_path),
        namespace_uri: take(KEY_OPCUA_NAMESPACE_URI).unwrap_or(defaults.namespace_uri),
        advertised_host: take(KEY_OPCUA_ADVERTISED_HOST).filter(|v| !v.is_empty()),
        secure_endpoint: endpoint(secure, !before_update && defaults.secure_endpoint),
        sign_only_endpoint: endpoint(sign_only, !before_update && defaults.sign_only_endpoint),
        plain_endpoint: endpoint(plain, before_update || defaults.plain_endpoint),
        require_api_key: take(KEY_OPCUA_REQUIRE_API_KEY)
            .map_or(defaults.require_api_key, |v| v != "false"),
    })
}

/// 保存された `opcua.require_api_key` が `true`・`false` のどちらでもないか（Hub の起動の警告用）。
pub(crate) async fn opcua_require_api_key_is_invalid(
    pool: &SqlitePool,
) -> Result<bool, BantoError> {
    let stored: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
        .bind(KEY_OPCUA_REQUIRE_API_KEY)
        .fetch_optional(pool)
        .await
        .map_err(banto_storage::storage_error)?;
    Ok(stored.is_some_and(|v| v != "true" && v != "false"))
}

/// 呼ぶ側のトランザクションで OPC UA を無効にし、無効にする前の設定を返す
/// （[`crate::opcua_disable`]）。
///
/// `enabled` だけを偽にすると、選択の 3 キーが無い DB は次に「暗号化だけ」と読まれて変わる
/// （[`read_opcua_config`]）。無い選択キーは、無効にする前の読み方で一緒に保存する
/// （あるキーは書き換えない）。
pub(crate) async fn disable_opcua_on(
    conn: &mut sqlx::SqliteConnection,
) -> Result<OpcUaSettings, BantoError> {
    let previous = read_opcua_config_with(&mut *conn).await?;
    for (key, value) in opcua_endpoint_pairs(&previous) {
        sqlx::query("INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT(key) DO NOTHING")
            .bind(key)
            .bind(value)
            .execute(&mut *conn)
            .await
            .map_err(banto_storage::storage_error)?;
    }
    sqlx::query(
        "INSERT INTO settings (key, value) VALUES (?, 'false') \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )
    .bind(KEY_OPCUA_ENABLED)
    .execute(&mut *conn)
    .await
    .map_err(banto_storage::storage_error)?;
    Ok(previous)
}

/// OPC UA のエンドポイントの選択の、保存するキーと値。
fn opcua_endpoint_pairs(config: &OpcUaSettings) -> [(&'static str, &'static str); 3] {
    let text = |on: bool| if on { "true" } else { "false" };
    [
        (KEY_OPCUA_SECURE_ENDPOINT, text(config.secure_endpoint)),
        (
            KEY_OPCUA_SIGN_ONLY_ENDPOINT,
            text(config.sign_only_endpoint),
        ),
        (KEY_OPCUA_PLAIN_ENDPOINT, text(config.plain_endpoint)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{migrate_memory, Db};

    async fn service() -> SettingsService {
        service_with_pool().await.0
    }

    async fn service_with_pool() -> (SettingsService, SqlitePool) {
        let pool = migrate_memory().await.expect("migrate_memory");
        (SettingsService::new(Db::Sqlite(pool.clone())), pool)
    }

    #[tokio::test]
    async fn get_missing_key_is_none() {
        let svc = service().await;
        assert_eq!(svc.get("nope").await.unwrap(), None);
    }

    #[tokio::test]
    async fn opcua_settings_round_trip_is_atomic_and_defaults_disabled() {
        let (svc, pool) = service_with_pool().await;
        assert_eq!(
            read_opcua_config(&pool).await.expect("default"),
            OpcUaSettings::default()
        );
        let config = OpcUaSettings {
            enabled: true,
            bind: "0.0.0.0".to_owned(),
            port: 4841,
            endpoint_path: "/line".to_owned(),
            namespace_uri: "urn:site:tags".to_owned(),
            advertised_host: Some("opcua.example.local".to_owned()),
            secure_endpoint: true,
            sign_only_endpoint: true,
            plain_endpoint: true,
            require_api_key: true,
        };
        svc.set_opcua_config(&config).await.expect("save");
        assert_eq!(read_opcua_config(&pool).await.expect("load"), config);
    }

    /// #1017: 版は全項目のどれを変えても変わり、同じ中身なら同じ。
    #[test]
    fn opcua_revision_follows_every_field() {
        let base = OpcUaSettings::default();
        assert_eq!(base.revision(), base.clone().revision());
        assert_eq!(base.revision().len(), 64);
        let body = serde_json::to_value(&base).unwrap();
        for (key, value) in body.as_object().unwrap() {
            let other = match value {
                serde_json::Value::Bool(on) => serde_json::json!(!on),
                serde_json::Value::Number(n) => serde_json::json!(n.as_u64().unwrap() + 1),
                serde_json::Value::String(text) => serde_json::json!(format!("{text}x")),
                serde_json::Value::Null => serde_json::json!("hub.example.local"),
                other => panic!("{key}: {other}"),
            };
            let mut changed = body.clone();
            changed[key] = other;
            let changed: OpcUaSettings = serde_json::from_value(changed).unwrap();
            assert_ne!(changed.revision(), base.revision(), "{key}");
        }
    }

    /// `(secure, sign_only, plain)`。
    fn endpoints(config: &OpcUaSettings) -> (bool, bool, bool) {
        (
            config.secure_endpoint,
            config.sign_only_endpoint,
            config.plain_endpoint,
        )
    }

    /// #1017: 更新の前から有効だった DB は平文だけ、無効・キー無しの DB は暗号化だけで読む。
    #[tokio::test]
    async fn opcua_endpoints_without_keys_follow_the_enabled_flag() {
        for (enabled, expected) in [
            (Some("true"), (false, false, true)),
            (Some("false"), (true, false, false)),
            (None, (true, false, false)),
        ] {
            let (svc, pool) = service_with_pool().await;
            if let Some(enabled) = enabled {
                svc.set(KEY_OPCUA_ENABLED, enabled).await.unwrap();
            }
            let config = read_opcua_config(&pool).await.unwrap();
            assert_eq!(endpoints(&config), expected, "{enabled:?}");
            assert!(!config.require_api_key, "更新の前からの Hub は求めない");
            assert_eq!(svc.fix_opcua_endpoints(&config).await.unwrap().len(), 3);
            assert_eq!(
                read_opcua_config(&pool).await.unwrap(),
                config,
                "{enabled:?}"
            );
            assert!(
                svc.fix_opcua_endpoints(&config).await.unwrap().is_empty(),
                "2 回目は書かない"
            );
        }
    }

    /// #1017: 求めないのは、キーが無いときと `false` のときだけ。壊れた値では求める。
    #[tokio::test]
    async fn opcua_require_api_key_is_off_only_when_absent_or_false() {
        for (stored, required, invalid) in [
            (None, false, false),
            (Some("false"), false, false),
            (Some("true"), true, false),
            (Some("tru"), true, true),
            (Some("False"), true, true),
            (Some(""), true, true),
        ] {
            let (svc, pool) = service_with_pool().await;
            if let Some(value) = stored {
                svc.set(KEY_OPCUA_REQUIRE_API_KEY, value).await.unwrap();
            }
            let config = read_opcua_config(&pool).await.unwrap();
            assert_eq!(config.require_api_key, required, "{stored:?}");
            assert_eq!(
                opcua_require_api_key_is_invalid(&pool).await.unwrap(),
                invalid,
                "{stored:?}"
            );
        }
    }

    /// #1017: 無効のまま更新 → 起動で保存 → 有効にしても「更新の前から」とは読まない。
    #[tokio::test]
    async fn opcua_endpoints_fixed_while_disabled_survive_enabling() {
        let (svc, pool) = service_with_pool().await;
        svc.set(KEY_OPCUA_ENABLED, "false").await.unwrap();
        let config = read_opcua_config(&pool).await.unwrap();
        assert_eq!(svc.fix_opcua_endpoints(&config).await.unwrap().len(), 3);
        svc.set(KEY_OPCUA_ENABLED, "true").await.unwrap();
        let enabled = read_opcua_config(&pool).await.unwrap();
        assert!(enabled.enabled);
        assert_eq!(endpoints(&enabled), (true, false, false));
    }

    /// #1017: 一部のキーだけ無いときは、`enabled` を見ずに無いものを既定値で補う（有効でも
    /// 平文は開かない）。あるキーは使い、書き換えない。
    #[tokio::test]
    async fn opcua_endpoints_partial_keys_are_filled_with_defaults() {
        for (key, value, expected) in [
            (KEY_OPCUA_SECURE_ENDPOINT, "true", (true, false, false)),
            // 何も開かない組み合わせでも、平文は足さない。
            (KEY_OPCUA_SECURE_ENDPOINT, "false", (false, false, false)),
            (KEY_OPCUA_SIGN_ONLY_ENDPOINT, "true", (true, true, false)),
            (KEY_OPCUA_PLAIN_ENDPOINT, "false", (true, false, false)),
            (KEY_OPCUA_PLAIN_ENDPOINT, "true", (true, false, true)),
        ] {
            let (svc, pool) = service_with_pool().await;
            svc.set(KEY_OPCUA_ENABLED, "true").await.unwrap();
            svc.set(key, value).await.unwrap();
            let config = read_opcua_config(&pool).await.unwrap();
            assert_eq!(endpoints(&config), expected, "{key}={value}");
            // あるキーと食い違う値を渡しても、書くのは無いキーだけ。
            let stale = OpcUaSettings {
                secure_endpoint: !config.secure_endpoint,
                sign_only_endpoint: !config.sign_only_endpoint,
                plain_endpoint: !config.plain_endpoint,
                ..config.clone()
            };
            let filled = svc.fix_opcua_endpoints(&stale).await.unwrap();
            assert_eq!(filled.len(), 2, "{key}={value}");
            assert!(filled.iter().all(|(filled_key, _)| *filled_key != key));
            assert_eq!(svc.get(key).await.unwrap().as_deref(), Some(value));
        }
    }

    /// #1017: 保存に失敗しても読んだ値は変わらず、次にまた試せる。
    #[tokio::test]
    async fn opcua_endpoints_save_failure_can_be_retried() {
        let pool = migrate_memory().await.expect("migrate_memory");
        let svc = SettingsService::new(Db::Sqlite(pool.clone()));
        svc.set(KEY_OPCUA_ENABLED, "true").await.unwrap();
        let config = read_opcua_config(&pool).await.unwrap();
        sqlx::query(
            "CREATE TRIGGER refuse_settings BEFORE INSERT ON settings \
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(svc.fix_opcua_endpoints(&config).await.is_err());
        assert_eq!(read_opcua_config(&pool).await.unwrap(), config);
        sqlx::query("DROP TRIGGER refuse_settings")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(svc.fix_opcua_endpoints(&config).await.unwrap().len(), 3);
        assert_eq!(read_opcua_config(&pool).await.unwrap(), config);
    }

    /// #1017: 保存の本文に選択のどれかが無ければ断る（既定で埋めない）。
    #[test]
    fn opcua_endpoints_are_required_in_the_body() {
        let body = serde_json::to_value(OpcUaSettings::default()).unwrap();
        assert!(serde_json::from_value::<OpcUaSettings>(body.clone()).is_ok());
        for key in [
            "secureEndpoint",
            "signOnlyEndpoint",
            "plainEndpoint",
            "requireApiKey",
        ] {
            let mut lacking = body.clone();
            assert!(lacking.as_object_mut().unwrap().remove(key).is_some());
            assert!(
                serde_json::from_value::<OpcUaSettings>(lacking).is_err(),
                "{key}"
            );
        }
    }

    #[tokio::test]
    async fn set_then_get_round_trips() {
        let svc = service().await;
        svc.set("k", "v").await.unwrap();
        assert_eq!(svc.get("k").await.unwrap(), Some("v".to_string()));
    }

    #[tokio::test]
    async fn server_config_defaults_when_unset() {
        let svc = service().await;
        let config = svc.hub_server_config().await.unwrap();
        assert_eq!(config, ServerSettings::default());
        assert_eq!(config.bind, "127.0.0.1");
        assert_eq!(config.port, 8722);
    }

    #[tokio::test]
    async fn server_config_round_trips_through_set() {
        let svc = service().await;
        let config = ServerSettings {
            bind: "0.0.0.0".to_string(),
            port: 9000,
        };
        svc.set_hub_server_config(&config).await.unwrap();
        assert_eq!(svc.hub_server_config().await.unwrap(), config);
    }

    #[tokio::test]
    async fn store_config_defaults_when_unset() {
        let svc = service().await;
        let config = svc.store_config().await.unwrap();
        assert_eq!(config, StoreSettings::default());
        assert_eq!(config.data_dir, "./data");
        assert_eq!(config.retention_days, Some(7));
    }

    #[tokio::test]
    async fn store_config_round_trips_through_set() {
        let svc = service().await;
        let config = StoreSettings {
            data_dir: "/var/banto-hub/data".to_string(),
            retention_days: Some(14),
        };
        svc.set_store_config(&config).await.unwrap();
        assert_eq!(svc.store_config().await.unwrap(), config);
    }

    /// UX-39（無制限の選択肢）: `None` は保存側で `"0"` として書かれ、
    /// 読み取り側は [`parse_retention`] で `None` に丸め戻る - 監査ログの
    /// `audit_config_none_round_trips_as_unlimited` と同じ規約。
    #[tokio::test]
    async fn store_config_none_round_trips_as_unlimited() {
        let svc = service().await;
        svc.set_store_config(&StoreSettings {
            data_dir: "./data".to_string(),
            retention_days: None,
        })
        .await
        .unwrap();

        let config = svc.store_config().await.unwrap();
        assert_eq!(config.retention_days, None);
    }

    /// 防御的な扱い: 保存経路を通らず直接キーへ非正の値が書き込まれた
    /// 場合でも「無制限」に丸める（監査ログの
    /// `audit_config_non_positive_value_normalizes_to_unlimited` と同じ）。
    #[tokio::test]
    async fn store_config_non_positive_value_normalizes_to_unlimited() {
        let svc = service().await;
        svc.set(KEY_RETENTION_DAYS, "-3").await.unwrap();

        let config = svc.store_config().await.unwrap();
        assert_eq!(config.retention_days, None);
    }

    #[tokio::test]
    async fn mqtt_config_defaults_when_unset() {
        let svc = service().await;
        let config = svc.mqtt_config().await.unwrap();
        assert_eq!(config, MqttSettings::default());
        assert!(!config.enabled);
        assert_eq!(config.port, 1883);
        assert_eq!(config.client_id, "banto-hub");
        assert_eq!(config.prefix, "banto");
        assert_eq!(config.qos, 1);
        assert_eq!(config.min_interval_ms, 1000);
        assert_eq!(config.username, None);
        assert_eq!(config.password, None);
    }

    #[tokio::test]
    async fn mqtt_config_round_trips_through_set() {
        let svc = service().await;
        let config = MqttSettings {
            enabled: true,
            host: "broker.local".to_string(),
            port: 8883,
            client_id: "hub-1".to_string(),
            username: Some("user1".to_string()),
            password: Some("s3cret".to_string()),
            prefix: "factory1".to_string(),
            qos: 0,
            min_interval_ms: 500,
        };
        svc.set_mqtt_config(&config).await.unwrap();
        assert_eq!(svc.mqtt_config().await.unwrap(), config);
    }

    /// `username`/`password` は空文字で保存すると「未設定」（`None`）として
    /// 読み戻る（このモジュールの doc comment「`mqtt_config`」参照）。
    #[tokio::test]
    async fn mqtt_config_empty_username_and_password_read_back_as_none() {
        let svc = service().await;
        let config = MqttSettings {
            username: Some(String::new()),
            password: Some(String::new()),
            ..MqttSettings::default()
        };
        svc.set_mqtt_config(&config).await.unwrap();
        let read_back = svc.mqtt_config().await.unwrap();
        assert_eq!(read_back.username, None);
        assert_eq!(read_back.password, None);
    }

    #[tokio::test]
    async fn grpc_config_defaults_when_unset() {
        let svc = service().await;
        let config = svc.grpc_config().await.unwrap();
        assert_eq!(config, GrpcSettings::default());
        assert!(!config.enabled);
        assert_eq!(config.bind, "127.0.0.1");
        assert_eq!(config.port, 50051);
    }

    #[tokio::test]
    async fn grpc_config_round_trips_through_set() {
        let svc = service().await;
        let config = GrpcSettings {
            enabled: true,
            bind: "0.0.0.0".to_string(),
            port: 51000,
        };
        svc.set_grpc_config(&config).await.unwrap();
        assert_eq!(svc.grpc_config().await.unwrap(), config);
    }

    /// アップグレード互換性（2026-08-08 オーナー決定、
    /// docs/improvement-plan.md H3）: `grpc.bind` を導入する前から
    /// `grpc.enabled`/`grpc.port` だけが保存されている DB（＝この機能が
    /// 無かった頃の既存環境）でも、`grpc.bind` キーが無ければ
    /// [`DEFAULT_GRPC_BIND`]（`"127.0.0.1"`）にフォールバックする
    /// （`grpc.bind` 抜きで直接キーを書き込み、他の2キーだけが設定された
    /// 状態を再現する）。
    #[tokio::test]
    async fn grpc_config_bind_defaults_to_loopback_when_only_bind_key_is_missing() {
        let svc = service().await;
        svc.set(KEY_GRPC_ENABLED, "true").await.unwrap();
        svc.set(KEY_GRPC_PORT, "51000").await.unwrap();

        let config = svc.grpc_config().await.unwrap();
        assert!(config.enabled);
        assert_eq!(config.port, 51000);
        assert_eq!(config.bind, "127.0.0.1");
    }

    // --- 監査ログ retention 設定（docs/hub/banto-hub-remaining-plan.md P3-a）---

    #[tokio::test]
    async fn audit_config_defaults_when_unset() {
        let svc = service().await;
        let config = svc.audit_config().await.unwrap();
        assert_eq!(config, AuditSettings::default());
        assert_eq!(config.retention_days, Some(90));
        assert_eq!(config.retention_rows, Some(100_000));
    }

    #[tokio::test]
    async fn audit_config_round_trips_through_set() {
        let svc = service().await;
        let config = AuditSettings {
            retention_days: Some(30),
            retention_rows: Some(5_000),
        };
        svc.set_audit_config(&config).await.unwrap();
        assert_eq!(svc.audit_config().await.unwrap(), config);
    }

    /// `None` は「そのフィールドは無制限」として保存・読み戻る
    /// （`parse_retention` の規約）。
    #[tokio::test]
    async fn audit_config_none_round_trips_as_unlimited() {
        let svc = service().await;
        svc.set_audit_config(&AuditSettings {
            retention_days: None,
            retention_rows: None,
        })
        .await
        .unwrap();

        let config = svc.audit_config().await.unwrap();
        assert_eq!(config.retention_days, None);
        assert_eq!(config.retention_rows, None);
    }

    /// 片方のキーだけ明示的に無制限へ変更しても、もう片方は未変更の
    /// キーとして残り、次回読み取りでも [`AuditSettings::default`]
    /// にはフォールバックしない（`set` 済みキーは常にそのまま読める -
    /// [`parse_retention`]が「設定済みだが値0」を無制限と区別して扱う
    /// ことの確認）。
    #[tokio::test]
    async fn audit_config_days_only_change_leaves_rows_untouched() {
        let svc = service().await;
        svc.set("audit.retention_days", "0").await.unwrap();

        let config = svc.audit_config().await.unwrap();
        assert_eq!(config.retention_days, None);
        assert_eq!(config.retention_rows, Some(100_000)); // 未設定キーは既定値のまま
    }

    /// 非正の値は保存経路を通らず直接キーに書き込まれた場合でも
    /// 「無制限」に丸める（`parse_retention` の防御的な扱い）。
    #[tokio::test]
    async fn audit_config_non_positive_value_normalizes_to_unlimited() {
        let svc = service().await;
        svc.set("audit.retention_days", "-5").await.unwrap();

        let config = svc.audit_config().await.unwrap();
        assert_eq!(config.retention_days, None);
    }

    // --- 書込み監査の保持（#1546）---

    async fn service_and_pool() -> (SettingsService, SqlitePool) {
        let pool = migrate_memory().await.expect("migrate_memory");
        (SettingsService::new(Db::Sqlite(pool.clone())), pool)
    }

    async fn read_write_audit(pool: &SqlitePool) -> WriteAuditRetention {
        StoredWriteAuditRetention::read(pool)
            .await
            .unwrap()
            .config()
    }

    #[tokio::test]
    async fn write_audit_retention_defaults_to_90_days_and_2_million_rows() {
        let (_svc, pool) = service_and_pool().await;
        let config = read_write_audit(&pool).await;
        assert_eq!(config, WriteAuditRetention::default());
        assert_eq!(config.retention_days, Some(90));
        assert_eq!(config.retention_rows, Some(2_000_000));
    }

    #[tokio::test]
    async fn write_audit_retention_round_trips_including_unlimited() {
        let (svc, pool) = service_and_pool().await;
        let config = WriteAuditRetention {
            retention_days: Some(30),
            retention_rows: None,
        };
        svc.set_write_audit_retention(&config).await.unwrap();
        assert_eq!(read_write_audit(&pool).await, config);

        let both_none = WriteAuditRetention {
            retention_days: None,
            retention_rows: None,
        };
        svc.set_write_audit_retention(&both_none).await.unwrap();
        assert_eq!(read_write_audit(&pool).await, both_none);
    }

    /// 直に書かれた `0`・負の値は、その軸が無制限（既定には戻らない）。
    #[tokio::test]
    async fn write_audit_retention_non_positive_stored_value_is_unlimited() {
        let (svc, pool) = service_and_pool().await;
        svc.set(KEY_WRITE_AUDIT_RETENTION_DAYS, "0").await.unwrap();
        svc.set(KEY_WRITE_AUDIT_RETENTION_ROWS, "-3").await.unwrap();
        let config = read_write_audit(&pool).await;
        assert_eq!(config.retention_days, None);
        assert_eq!(config.retention_rows, None);
    }

    /// `audit_log` の保持・tstore の `retention.days` とは別のキーで、書いても読んでも
    /// 混ざらない。
    #[tokio::test]
    async fn write_audit_retention_is_independent_of_other_retention_settings() {
        let (svc, pool) = service_and_pool().await;
        svc.set_audit_config(&AuditSettings {
            retention_days: Some(11),
            retention_rows: Some(22),
        })
        .await
        .unwrap();
        svc.set_store_config(&StoreSettings {
            data_dir: "./d".to_owned(),
            retention_days: Some(33),
        })
        .await
        .unwrap();
        svc.set_write_audit_retention(&WriteAuditRetention {
            retention_days: Some(44),
            retention_rows: Some(55),
        })
        .await
        .unwrap();

        let audit = svc.audit_config().await.unwrap();
        assert_eq!(
            (audit.retention_days, audit.retention_rows),
            (Some(11), Some(22))
        );
        assert_eq!(svc.store_config().await.unwrap().retention_days, Some(33));
        let wa = read_write_audit(&pool).await;
        assert_eq!((wa.retention_days, wa.retention_rows), (Some(44), Some(55)));
    }
}
