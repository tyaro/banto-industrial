//! 書き込みの共有実装 (docs/hub/tag-server-design.md §6「書き込み経路の安全設計」・
//! T4 実装指示「WriteValue: REST の POST /api/v1/values/{tag} と同一のゲート・
//! 監査・レート制限を通す...二重実装は絶対に不可」)。
//!
//! ## 抽出の経緯
//!
//! T2-4 は `crate::rest::v1_write_value` 1本にゲート1〜8（catalog 解決 →
//! writable → 実効 enabled → プロトコル対応 → 受付トグル → レート制限 →
//! 値変換 → log-before-write）を直接実装していた。T4（gRPC の
//! `WriteValue`）はこの安全ゲート列を**REST と一言一句同じ意味論**で通す
//! 必要があり（§6 全体は「受付経路は REST と gRPC の2つのみ」という前提の
//! 上に成り立つ安全設計 - 認証・監査・レート制限が2系統に割れることは
//! 許容されない）、この関数 [`execute_write`] へ切り出して両方が呼ぶ形に
//! リファクタリングした。`crate::rest::v1_write_value`/`crate::grpc`
//! の `write_value` ハンドラは、**この関数に来る前の transport 固有の前段**
//! （REST: セッション token 拒否・body の JSON パース。gRPC: メタデータの
//! bearer 認証）だけを自分で行い、以降は完全にここへ委譲する。
//!
//! ## この関数が扱わないもの(呼び出し元の責務)
//!
//! - **認証そのもの**(有効な API キーであることの確認)は呼び出し元が
//!   事前に済ませ、[`crate::api_keys::ApiKeyContext`] を渡す。
//! - **`write:{tag}` スコープの完全一致検査**も呼び出し元の責務
//!   (REST・gRPC いずれも「外部名 `tag` が分かった時点で検査する」規律が
//!   ここより外側にあるほうが自然 - `crate::api_keys::ApiKeyContext::has_write_scope`
//!   を各ハンドラの冒頭で呼ぶ)。
//! - **body/request のワイヤ形式からの値抽出**(REST の JSON
//!   `{"v": <number|bool|string>}` パース(T20 ①a で文字列を追加)、gRPC の
//!   `oneof num|bool` 分解(gRPC は本スライスの対象外 - 文字列書き込みは
//!   REST/MCP のみ))は呼び出し元が済ませ、型情報を保った [`RequestedValue`] に正規化した
//!   `Option<RequestedValue>`(`None` = 型として受理できない値 - REST の
//!   422 `unsupported_value_type` に相当)を渡す。
//!
//! ## ゲート順(§6 実装指示 §5、relay-wright `engine/writer.rs` のゲート順を踏襲)
//!
//! 1. catalog 解決(未定義 → [`WriteRejection::NotFound`])
//! 2. `writable == false` → [`WriteRejection::NotWritable`]
//! 3. 実効 enabled == false → [`WriteRejection::TagDisabled`]
//!
//!    1〜3 の拒否と、各入口のスコープ外(`missing_write_scope`)の拒否は、
//!    #711(2026-10-29 オーナー決定)で書込み監査に `rejected` として残す
//!    ようにした(以前は「監査不要 - 定義上の拒否」)。同じ(キー, タグ,
//!    理由)は 60 秒に 1 行にまとめる([`crate::write_audit`] 参照)。
//! 4. 接続のプロトコルに broker ドライバが登録されていない →
//!    [`WriteRejection::UnsupportedProtocol`](`HubSessions::is_broker_managed`
//!    = レジストリにセッション型のドライバがあること（R2b-3a-2、それまでは
//!    `banto_broker::DriverTable`）が唯一の正 - #131（2026-09-01）以降、slmp と
//!    modbus-tcp の両方がこのゲートを通過する。Modbus は Numeric（数値/
//!    ビット、FC5/6/15/16）のみ対応、String・ビット指定はドライバが per-item の
//!    `ItemError::Unsupported` にする）
//! 5. write_enabled(受付)off → [`WriteRejection::WritesDisabled`] +
//!    write_audit に `suppressed_disabled`
//! 6. レート制限 would_exceed → [`WriteRejection::RateLimited`] + キー
//!    trip + `rate_limit_tripped` 記録
//! 7. 値変換: まず [`RequestedValue`] の種別と data_type の対称性を検査する
//!    (bit タグには bool のみ、数値タグには数値のみ、string タグには文字列
//!    のみ - 暗黙の型変換はしない。2026-08-06 追加、§4.2 の「タグ種別を
//!    跨いだ暗黙変換をしない」設計思想を書き込み経路にも適用した。T20 ①a で
//!    string タグの対称性検査を追加)。一致しなければ
//!    [`WriteRejection::UnsupportedValueType`]。数値/bit タグが一致すれば
//!    工学値 → `banto_tags::unscale`(スケーリング設定があれば) →
//!    data_type に応じた値(数値は範囲チェックで
//!    [`WriteRejection::ValueOutOfRange`])。string タグはスケーリングを
//!    経由せず(登録時に禁止されている)、`banto_tags::Tag::string_encoding`
//!    に応じた文字列の `WriteItem` を組み立てる(T20 ①a、
//!    このモジュールの「T20 ①a」節参照)
//! 8. **log-before-write** → `CollectorManager::write_broker_handle_peek`
//!    (T15-4、既存セッションの覗き見のみ・新規ダイヤルしない)経由の
//!    `BrokerHandle::write`(1タグ=1リクエスト)→ set_result →
//!    [`WriteOk`] または [`WriteRejection::WriteFailed`]
//!
//! ### 撤去: 旧ゲート4「シミュレーション中は拒否」(#363、2026-09-15 オーナー決定)
//!
//! 2026-09-15 のオーナー決定(#363)まで、gate 3 と現 gate 4 の間に
//! 「PLC タグが `simulation = true` の接続配下、または production
//! controller が `RunMode::AllSimulation` で走っている場合は
//! `WriteRejection::SimulationWriteRejected` で fail-closed する」という
//! ゲートがあった。この決定でそのゲートだけを撤去し、**シミュレーション中の
//! 書き込みは PC 上のシミュレータへ反映する**(実機が無い状態で SCADA 等の
//! クライアントが書き込み経路まで試験できるようにするため。#335 で
//! 「外部出力＝読み取り出力であって PLC 書き込みではない」と整理したことに
//! 伴う追加決定)。
//!
//! - **ワイヤ変更**: REST の 503 `simulation_write_rejected` / gRPC の
//!   `UNAVAILABLE`(同メッセージ)はもう返らない。シミュレーション接続への
//!   書き込みは他の接続とまったく同じ応答形になる。
//! - **実機向けの護りは一切変わらない**: per-tag `writable`(gate 2)、
//!   API キーの `write` スコープ(呼び出し元)、実効 enabled(gate 3)、
//!   プロトコル(gate 4)、`write_enabled`(gate 5)、レート制限とトリップ
//!   (gate 6)、値変換・レンジ検査(gate 7)、log-before-write(gate 8)は
//!   シミュレーション書き込みにもそのまま適用される。変わったのは
//!   「シミュレーション中は拒否」の1段だけ。
//! - **実際に書ける理由**: シミュレーション接続の broker セッションは
//!   `banto_collect::BrokerSimRegistry` が値の層のシミュレート済みデバイス
//!   (`banto_driver_engine::sim` の `SimDevice`)へ張ってあるので、gate 8 の
//!   `write_broker_handle_peek` → `BrokerHandle::write` がそのまま `SimSession`
//!   に届く。`SimDevice` は書かれた番地を held として生成値に戻さないので、
//!   次のポーリング/`read-now` で書いた値がそのまま読み戻せる(R2b-5)。
//! - **監査**: log-before-write の `detail` に `{"target":"simulator"}` /
//!   `{"target":"plc"}` を記録する([`write_target_detail`])。判定は旧
//!   ゲート4と同じ条件(`entry.simulation || collection_mode ==
//!   AllSimulation`、PLC タグのみ)。列は追加しない。
//!
//! ### T15-4: gate 8 は broker セッションを新規に張らない(no-spawn peek)
//!
//! gate 8 に達するまでの区間(レジストリからのタグ/接続行の再読み込み、
//! 監査行 insert、レート制限の record など)はすべて `.await` を含み、
//! `CollectionController::stop()` の `stop_and_join`(収集停止時に broker
//! セッションを止めて join する)と時間的に競合しうる。外側の gate
//! (`CollectionNotRunning`)は `execute_write` 呼び出し**前**の一点で
//! `CollectionState` を見るだけなので、このレースを塞げない - 呼び出し後に
//! 収集が止まっても `execute_write` は最後まで走り切ってしまう。
//!
//! 従来は `CollectorManager::write_broker_handle`
//! (`banto_broker::SessionDirectory::ensure_connection`)を使っていたが、
//! これは「セッションが無ければ新規に接続する」実装のため、上記のレースで
//! セッションが `stop_and_join` 済みだった場合に**実機へ新しい TCP
//! セッションをダイヤルしてしまう** - 収集を止めたつもりの PLC へ、意図せず
//! 書き込み用の接続が張られる。これを閉じるため、書き込み経路は
//! `CollectorManager::write_broker_handle_peek`
//! (`banto_broker::SessionDirectory::handle`、新規スポーンしない覗き見)
//! だけを使う: セッションが既に無ければ新規に張らず、そのまま
//! [`WriteRejection::WriteFailed`] で fail closed する
//! (`crate::broker_glue::HubSessions::write_handle_for`の doc comment参照)。
//!
//! gate 6 の「would_exceed」判定(peek)と、gate 8 直前の実際の
//! `record`(消費)は別々のロック区間 - 「ゲート通過後・物理書き込み前」の
//! 意味論を守るため、gate 7(値変換・拒否になりうる)の**後**、gate 8 の
//! broker 呼び出しの**前**に record する(`crate::write_rate` のモジュール
//! doc comment参照)。
//!
//! ## T20 ①a: 文字列タグへの書き込み(docs/hub/banto-hub-t20-design.md §3.1、案A)
//!
//! [`RequestedValue::Str`] を追加し、gate 7([`convert_value`])が
//! `data_type == "string"` タグに対して文字列を受け入れる([`ConvertedValue::Str`])。
//! 書き込みは `banto_plc_write` の write_path 経由(`StringWriteRequest`)のみで、
//! **記録計の read パス(current_values/tstore/収集タスクの string スキップ)
//! には一切触れない**(案A の境界。文字列 read は①bの対象)。文字コードは
//! `banto_tags::Tag::string_encoding`(既定 UTF-8、タグ単位で Shift-JIS も
//! 選択可)から決まる - `banto-plc-write`の`StringEncoding`参照。
//!
//! **監査の文字列 value 表現(T20 宿題#1、解消済み)**:
//! `hub_write_audit.value_requested` は `REAL` 列で文字列を持てないため、
//! [`RequestedValue::as_audit_value`]/[`ConvertedValue::as_audit_value`] は
//! 文字列書き込みに対して常に `None`(NULL)を返す(`detail` 列は
//! `insert_pending` → `set_result` の2段階で `set_result` の引数に必ず
//! 上書きされる仕組みのため、仮置きしても成功時に消える - `write_audit.rs`
//! のモジュール doc comment参照)。当初はこの制約により文字列書き込みの
//! テキストが監査に一切残らなかったが、専用列 `hub_write_audit.value_requested_text`
//! (当初は後追いの `ALTER TABLE ADD COLUMN`、2026-10-02 のスキーマ整理以降は
//! `migrations-sqlite/0103_hub_write_audit.sql` の列)を追加し、
//! [`RequestedValue::as_audit_text`]/[`ConvertedValue::as_audit_text`] が
//! そのテキストを `WriteAuditRow::with_value_requested_text` 経由で
//! `insert_pending`/`insert_row` 時点に書き込むことで解消した(`set_result`
//! は `value_requested_text` に触れないので、後段の更新で消えない)。
//!
//! ## 監査の `result` の分類(#898、2026-10-28 オーナー決定)
//!
//! gate 8 の結果は、監査行を `failed`(確かに効いていない)と `uncertain`
//! (送ったあとで結果が分からない)に分けて確定する(値の意味は
//! `crate::write_audit` のモジュール doc)。判定は [`broker_error_audit_result`]
//! と [`item_error_audit_result`] の 2 か所だけに置く:
//!
//! | 結果の出所 | `result` | 理由 |
//! | --- | --- | --- |
//! | 送る前の拒否(範囲外・アドレス不正・`build_*` の Err) | `failed` | broker に渡していない |
//! | broker セッションが無い(T15-4 の peek が `None`) | `failed` | 何も送っていない |
//! | `BrokerError::Disconnected` | `failed` | 未接続で即時に断られた(fail-fast) |
//! | `BrokerError::UnsupportedProtocol`/`InvalidSettings` | `failed` | セッションを作る前に断られた |
//! | `BrokerError::ConnectionFailed` | `uncertain` | 生きたセッションで送っている最中の致命的な失敗(送信後のタイムアウト・切断・応答の不一致) |
//! | `BrokerError::TaskGone` | `uncertain` | 「投入できなかった」と「投入後に応答前にタスクが死んだ」が同じ値で区別できないので、安全側に倒す |
//! | `Ok(results)` で項目の結果が欠けた | `uncertain` | broker に渡したあとで結果が無い |
//! | `ItemError::Device` | `failed` | PLC が完全な応答でエラーを返した |
//! | `ItemError::Unsupported` | `failed` | 送る前の組み合わせの拒否 |
//! | `ItemError::Rejected` | `failed` | ドライバの送る前の拒否(同じビットに true と false など) |
//! | `ItemError::VerificationFailed` | `uncertain` | 送ったあとの RMW の確認読みの不一致(#902)。機器には効いているかもしれない。WASM ゲストの `verification-failed` もこれに写る(今のゲストは返さない) |
//! | 将来の `ItemError` の値 | `uncertain` | 意味が分からない値は「効いていない」と言い切らない |
//!
//! HTTP/gRPC の応答([`WriteRejection`])も同じ分類で分ける(#1201、
//! docs/hub/tag-server-design.md §6.6 の 4): `failed` は `WriteFailed`
//! (REST: 502 `write_failed`, gRPC: UNAVAILABLE)、`uncertain` は
//! `WriteUncertain`(REST: 502 `write_uncertain`, gRPC: UNKNOWN)。
//! 監査の結果と拒否がずれないよう、組は [`PlcWriteFailure::new`] で作る。
//! `uncertain` でも自動では再送しない。
//!
//! ## 管理 UI の書き込み: 確認した書き込み先と送る先を一致させる(#1280)
//!
//! docs/hub/hub-manual-write-design.md §4.3。[`WritePrincipal::AdminUi`] の経路だけ、
//! gate 1〜4([`resolve_write_target`])の直後に、送るのに使う一組(DB から読んだタグの行・
//! そのグループと接続の行・送り先の種類)を**一度だけ**読み、
//! `crate::write_target::target_identifier` で識別子を作って `expected_target` と照合する。
//! 違えば `rejected` の行(理由 `write_target_changed`)を残して
//! [`WriteRejection::WriteTargetChanged`](409)。合えば、その後の関門(値変換の型)・組み立て
//! (番地・スケーリング・文字列の長さと符号化)・送信は、この同じ一組だけを使い、読み直さない
//! (catalog の番地・型も照合したタグの行の値に置き換える)。
//!
//! 送る先の機器は、送る瞬間に broker が確かめる: 照合した接続の行の指紋を
//! `BrokerHandle::write_expecting_target` で載せ、broker のタスクが自分のセッションの指紋と
//! 比べる(`banto_broker` の `write_target` モジュール)。違えば何も送らず
//! `ItemError::TargetChanged` になり、監査の行を `failed` に確定して `WriteTargetChanged`
//! (409)を返す。
//!
//! **catalog と DB の設定が揃うときだけ許す**(PR #1381 のオーナーのレビュー P2)。タグの
//! 更新は DB の commit と catalog への反映が別なので、その間は catalog(関門 1〜4 が見る
//! 接続 ID・書込可否・有効)と DB の行がずれ得る。broker の指紋の比べはタグの書込可否までは
//! 守らない。そこで管理 UI の経路(GET の [`admin_write_target`] と POST の照合)は:
//! - 一組([`read_write_set`])のタグの行・グループ・接続の行を、DB から **1 つの読み取りの
//!   transaction** で読む(`banto_tags::TagService::get_with_owners`)。接続は catalog の
//!   接続 ID ではなく、この読みのグループから決める。
//! - その一組が catalog の項目と、接続・グループ・タグの ID、書込可否、実効の有効、番地、型、
//!   タグの種類、接続の模擬で揃っているかを見る(catalog に設定の世代は無いので欄ごとに比べる)。
//!   揃わなければ、GET は書けない(理由 `settings_not_applied`、識別子は空)、POST は送らずに
//!   `rejected` の行(理由 `write_target_changed`)を残して 409 `write_target_changed`。
//! - 揃っていれば、DB の一組で実効の関門(プロトコルを含む)を見る。
//!
//! 位置は関門 1〜4 の後・受付(関門 5)の前で、識別子の照合より先。
//!
//! 外部の口([`WritePrincipal::ApiKey`])は照合しない。関門の順・行・エラーコード・
//! 送り方(`BrokerHandle::write`)は今までと同じ。

use std::collections::HashMap;
use std::time::Instant;

use banto_collect::Quality;
use banto_core::BantoError;
use banto_driver_api::{ItemError, TagKind, TagSpec, Value, WriteItem};
use banto_plc::DataType;
use banto_plc_write::StringEncoding;
use banto_server::ServerEvent;
use banto_tags::{unscale, Scaling, PLC_TAG_KIND, STRING_DATA_TYPE};
use serde_json::json;
use tokio::sync::broadcast;
use tokio::sync::Mutex as AsyncMutex;

use crate::api_keys::{ApiKeyContext, ApiKeysService};
use crate::audit::AuditActor;
use crate::computed::upsert_retained_value;
use crate::controller::{CollectionController, CollectionState, RunMode};
use crate::hub::{CollectorManager, TagMap};
use crate::write_audit::{
    AuditClaim, AuditPrincipal, RejectingKey, WriteAuditAction, WriteAuditResult, WriteAuditRow,
    WriteAuditService, WriteRejectionReason,
};
use crate::write_control::WriteControl;
use crate::write_rate::WriteRateLimiter;
use crate::write_target::{AdminWriteConnection, AdminWriteScaling, AdminWriteTarget};
use banto_broker::WriteTargetFingerprint;

pub use crate::write_audit::ExternalChannel;

/// #1280(docs/hub/hub-manual-write-design.md §4.2): 書き込みの呼び手。
///
/// 関門 1〜3・5・6(このモジュールの doc の gate 1〜5・7・8)は呼び手で変わらない。
/// 違うのは 2 つだけ:
///
/// - **レート制限**(§6): どちらも同じ `WriteRateLimiter` に数える。超えたとき、
///   `ApiKey` はキーを止め(`api_keys.trip`)、`rate_limit_tripped` の行を残す(今までと
///   同じ)。`AdminUi` は止めるキーが無いので `trip` を呼ばず、`action = 'write'`・
///   `result = 'suppressed_rate_limited'` の行だけを残す。どちらも `RateLimited` を返す。
/// - **監査の列**(§5): `ApiKey` は `channel` と `api_key_*`、`AdminUi` は
///   `channel = 'admin_ui'` と `actor_*`(要求の `AuditActor` をそのまま写す)。
///   定義上の拒否(`rejected`)も、`ApiKey` は拒否の表でまとめ、`AdminUi` は 1 件ごとに
///   行を入れる(人の操作で、`require_editor` を通った後なので数が限られる)。
///
/// `write:{tag}` のスコープの確かめは今のまま口の側(REST・gRPC・MCP)に置き、
/// `AdminUi` には無い(権限は口の `require_editor` で見る)。
#[derive(Clone, Copy)]
pub enum WritePrincipal<'a> {
    /// 外部の口(REST・gRPC・MCP)。今までの `ApiKeyContext`。
    ApiKey {
        ctx: &'a ApiKeyContext,
        channel: ExternalChannel,
    },
    /// 管理 UI(#1280、`POST /api/tags/{id}/write`)。認証されたセッションの `AuditActor` と、
    /// 確認のモーダルで見せた書き込み先の識別子(`GET /api/tags/{id}/write-target` の
    /// `target`)。送る前に照合する(このモジュールの doc「管理 UI の書き込み」)。
    AdminUi {
        actor: &'a AuditActor,
        expected_target: &'a str,
    },
}

/// #1280: 管理 UI の書き込みがレート制限を超えたときの `suppressed_rate_limited` の行の
/// `detail`(API キーを止めないことを残す)。
const ADMIN_UI_RATE_LIMITED_DETAIL: &str =
    "レート制限を超過したため書き込みませんでした(管理画面の書き込みは API キーを止めません)";

impl WritePrincipal<'_> {
    /// 監査の行の主体。
    fn audit(&self) -> AuditPrincipal {
        match self {
            WritePrincipal::ApiKey { ctx, channel } => {
                AuditPrincipal::api_key(*channel, ctx.id, ctx.name.clone(), ctx.prefix.clone())
            }
            WritePrincipal::AdminUi { actor, .. } => AuditPrincipal::AdminUi {
                username: actor.username.clone(),
                id: actor.id,
                uid: actor.uid.clone(),
                kind: actor.kind.clone(),
            },
        }
    }
}

/// transport から正規化された、書き込みリクエストの値 - `f64` 1本に
/// 潰す前の型情報を持たせる(2026-08-06 追加)。REST の JSON `{"v":
/// <number|bool>}` パース・gRPC の `oneof num|bool` 分解は、それぞれ
/// [`RequestedValue::Num`]/[`RequestedValue::Bool`] を素直に組み立てるだけ。
/// どちらの型が来たかを潰さずに [`execute_write`] まで運び、gate 7 で
/// data_type との対称性(bit タグには bool のみ、数値タグには数値のみ)を
/// 検査するために存在する。
#[derive(Debug, Clone, PartialEq)]
pub enum RequestedValue {
    /// 数値タグ向け。
    Num(f64),
    /// bit タグ向け(ビットデバイス・T8 のビット付きアドレスとも共通)。
    Bool(bool),
    /// T20 ①a(docs/hub/banto-hub-t20-design.md §3.1、案A): string タグ向け。
    /// gate 7([`convert_value`])で `data_type == "string"` との対称性を
    /// 検査する(string タグには文字列のみ、他のタグ種別に文字列は 422)。
    Str(String),
}

impl RequestedValue {
    /// gate 7 の対称性検査を通過した後、以降の工学値パイプライン
    /// (`unscale`・範囲チェック・監査行の `value_requested` 列)が
    /// 引き続き `f64` 1本で扱えるようにする変換。`Bool` は
    /// `true` → `1.0` / `false` → `0.0`(相互変換の唯一の場所 - gate 7 通過後
    /// はこの1回だけ `f64` へ潰す)。`Str` は数値として意味を持たないので
    /// `0.0` を返す - **この戻り値は「文字列だった」ことを表せない**。gate
    /// 5/6(gate 7 より前)の監査行が値を記録する際は、この関数ではなく
    /// [`Self::as_audit_value`] を使うこと。
    fn as_f64(&self) -> f64 {
        match self {
            RequestedValue::Num(v) => *v,
            RequestedValue::Bool(b) => {
                if *b {
                    1.0
                } else {
                    0.0
                }
            }
            RequestedValue::Str(_) => 0.0,
        }
    }

    /// gate 5/6(gate 7 の値変換より前)の監査行 `value_requested` 列向け。
    /// `hub_write_audit.value_requested` は `REAL`(f64)専用の列で文字列を
    /// 持てない - [`Self::Str`] は `None`(NULL)を返し、`0.0` のような
    /// 数値と紛れさせない。**この段階では string タグへの書き込みかどうか
    /// さえ未確定**(gate 7 未実行)なので、文字列の中身を`detail`列などへ
    /// 転記することもしない(このモジュールの doc comment 「気づいた設計上
    /// の問題」参照 - T20 ①a の既知の限界として報告済み)。
    fn as_audit_value(&self) -> Option<f64> {
        match self {
            RequestedValue::Str(_) => None,
            other => Some(other.as_f64()),
        }
    }

    /// T20 宿題#1: [`Self::as_audit_value`] が `None` を返す文字列書き込み
    /// について、監査行の `value_requested_text` 列へ残すテキストを返す
    /// (`Num`/`Bool` は数値列に記録済みなので `None`)。
    fn as_audit_text(&self) -> Option<String> {
        match self {
            RequestedValue::Str(s) => Some(s.clone()),
            _ => None,
        }
    }
}

/// gate 7([`convert_value`])の出力: エンジニアリング値の型。数値/bit タグは
/// 従来どおり `(DataType, f64)`(スケーリング済みではない、raw への unscale
/// は [`build_plc_write_item`] が行う)。string タグは
/// `banto_tags::STRING_DATA_TYPE` 以外の `data_type` を持ち得ないため
/// `DataType` を伴わない(`banto_plc::DataType` に string 相当の variant は
/// 無い - `banto-tags`の`ALLOWED_DATA_TYPES`のdoc comment参照)。
///
/// **string は常に PLC タグ**: `banto_tags::tag::validate_tag_input` が
/// `computed`/`internal` タグへの `data_type = "string"` を登録時に拒否して
/// いるため、`Str`はここへ到達した時点で必ず`resolved.conn.is_some()`
/// (T20 ①a、案A)。
#[derive(Debug, Clone, PartialEq)]
enum ConvertedValue {
    Numeric(DataType, f64),
    Str(String),
}

impl ConvertedValue {
    /// 監査行 `value_requested` 列向け(gate 7 通過後 - [`RequestedValue::as_audit_value`]
    /// の gate 7 後版)。`Str` は同じ理由で `None`。
    fn as_audit_value(&self) -> Option<f64> {
        match self {
            ConvertedValue::Numeric(_, v) => Some(*v),
            ConvertedValue::Str(_) => None,
        }
    }

    /// [`RequestedValue::as_audit_text`] の gate 7 後版。`Numeric` は数値列に
    /// 記録済みなので `None`。
    fn as_audit_text(&self) -> Option<String> {
        match self {
            ConvertedValue::Numeric(_, _) => None,
            ConvertedValue::Str(s) => Some(s.clone()),
        }
    }
}

/// #1201: 単票の書込みの要求に付けられる自己申告の 2 つ。入口(REST・gRPC・MCP)が
/// [`WriteMeta::parse`] で検証してから [`execute_write`] へ渡す。
///
/// - `correlation_id`: 呼び出し側が自分の記録と突き合わせるための ID。1〜64 文字、
///   `[A-Za-z0-9._:-]` のみ。
/// - `on_behalf_of`: 呼び出し側が名乗る操作者。1〜128 文字(char 数)、制御文字不可、
///   前後の空白はそのまま(trim しない)。**自己申告で、認証された事実ではない**
///   (認証された主体は API キー)。
///
/// 空文字列は「無し」ではなく不正(欄が無い・`null` のときだけ無し)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WriteMeta {
    correlation_id: Option<String>,
    on_behalf_of: Option<String>,
}

/// `correlation_id` の最大文字数。
pub const MAX_CORRELATION_ID_CHARS: usize = 64;
/// `on_behalf_of` の最大文字数(char 数)。
pub const MAX_ON_BEHALF_OF_CHARS: usize = 128;

impl WriteMeta {
    /// 形を検証して作る。合わなければ [`WriteRejection::InvalidCorrelationId`] /
    /// [`WriteRejection::InvalidOnBehalfOf`](どちらも不正なら `correlation_id` を先に断る)。
    /// 断った要求は監査に残さず、PLC へも送らない(呼び出し側がここで止める)。
    pub fn parse(
        correlation_id: Option<String>,
        on_behalf_of: Option<String>,
    ) -> Result<Self, WriteRejection> {
        if let Some(id) = &correlation_id {
            let len = id.chars().count();
            let allowed = id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'));
            if len == 0 || len > MAX_CORRELATION_ID_CHARS || !allowed {
                return Err(WriteRejection::InvalidCorrelationId);
            }
        }
        if let Some(who) = &on_behalf_of {
            let len = who.chars().count();
            if len == 0 || len > MAX_ON_BEHALF_OF_CHARS || who.chars().any(char::is_control) {
                return Err(WriteRejection::InvalidOnBehalfOf);
            }
        }
        Ok(Self {
            correlation_id,
            on_behalf_of,
        })
    }

    pub fn correlation_id(&self) -> Option<&str> {
        self.correlation_id.as_deref()
    }

    pub fn on_behalf_of(&self) -> Option<&str> {
        self.on_behalf_of.as_deref()
    }

    /// 監査の行へ運ぶ形(`on_behalf_of` は列 `operator_claim` に入る)。
    pub fn claim(&self) -> AuditClaim {
        AuditClaim {
            correlation_id: self.correlation_id.clone(),
            operator_claim: self.on_behalf_of.clone(),
        }
    }
}

/// #1201: [`execute_write`] の結果。`audit_id` は監査の行(log-before-write の
/// `insert_pending`)を作ったときだけ `Some` — つまり成功と、PLC へ送った後の失敗
/// (`write_failed` など)。送る前の拒否(ゲート 1〜7・検証)と集約される `rejected` は `None`。
/// #1502 段 1b: 生存信号の書込みは書く前の行を作らず、書いた後に節目か失敗の行を足したときだけ
/// その行の id が入る(2 回目以降の成功は `None`)。
#[derive(Debug, Clone, PartialEq)]
pub struct WriteOutcome {
    pub audit_id: Option<i64>,
    pub result: Result<WriteOk, WriteRejection>,
}

/// 書き込み成功時の結果 - `tag` は呼び出し元がそのままエコーバックできる
/// よう外部名を持つ(REST の `WriteValueResponse`/gRPC の
/// `WriteValueResponse` いずれも `{ tag, result: "ok" }` 形)。
#[derive(Debug, Clone, PartialEq)]
pub struct WriteOk {
    pub tag: String,
    /// #1280: 書き込みが届いた先の種類(`plc` / `simulator`。internal タグは `None`)。
    /// 管理 UI の口の応答の `target`。
    pub target: Option<&'static str>,
}

/// [`execute_write`] の拒否理由。各 transport がここから自分のワイヤ表現
/// (REST: HTTP ステータス + JSON、gRPC: `tonic::Status`)へ変換する -
/// `crate::rest::write_rejection_response`/`crate::grpc::write_rejection_status`
/// 参照。ここに独自のワイヤ知識(HTTP ステータスコード等)は一切持たせない -
/// それこそが「ゲートの実装を2つに割らない」ことの核心。
#[derive(Debug, Clone, PartialEq)]
pub enum WriteRejection {
    /// T14-4: the collection is not in a writable running state. This gate is
    /// only installed by production composition; the legacy compatibility
    /// router intentionally leaves it unset for existing embedders/tests.
    CollectionNotRunning(CollectionState),
    /// gate 1: catalog に存在しない外部名(REST: 404, gRPC: NOT_FOUND)。
    NotFound,
    /// gate 2: `writable == false`(REST: 403, gRPC: PERMISSION_DENIED)。
    NotWritable,
    /// gate 3: 実効 enabled が false(REST: 409, gRPC: FAILED_PRECONDITION)。
    TagDisabled,
    /// gate 4: Modbus 接続配下(REST: 501, gRPC: UNIMPLEMENTED)。
    UnsupportedProtocol,
    /// gate 5: 書き込み受付 off(REST: 503, gRPC: FAILED_PRECONDITION)。
    WritesDisabled,
    /// gate 6: レート制限超過(REST: 429, gRPC: RESOURCE_EXHAUSTED)。
    RateLimited,
    /// body/request の値が型として受理できない、または文字列タグ
    /// (REST: 422, gRPC: INVALID_ARGUMENT)。
    UnsupportedValueType(Option<String>),
    /// #1201: `correlation_id` の形が不正([`WriteMeta::parse`]。REST: 422,
    /// gRPC: INVALID_ARGUMENT)。監査に残さず、PLC へも送らない。
    InvalidCorrelationId,
    /// #1201: `on_behalf_of` の形が不正([`WriteMeta::parse`]。REST: 422,
    /// gRPC: INVALID_ARGUMENT)。監査に残さず、PLC へも送らない。
    InvalidOnBehalfOf,
    /// gate 7: 数値範囲外(REST: 422, gRPC: INVALID_ARGUMENT)。
    ValueOutOfRange(String),
    /// gate 7: catalog のアドレスが SLMP としてパースできない(防御的分岐 -
    /// 登録時検証済みのはずで実運用では到達しない、REST: 422, gRPC:
    /// INVALID_ARGUMENT)。
    InvalidAddress(String),
    /// gate 8: broker への書き込み要求自体、または物理書き込みが失敗
    /// (REST: 502, gRPC: UNAVAILABLE)。
    WriteFailed(String),
    /// #1201: gate 8 で、送ったあとで結果が分からない(監査の `result` が
    /// `uncertain`。REST: 502 `write_uncertain`, gRPC: UNKNOWN)。PLC には
    /// 効いているかもしれないので、呼び出し側は自動で再送しない。確定した
    /// 失敗は [`WriteRejection::WriteFailed`]。
    WriteUncertain(String),
    /// log-before-write の DB 書き込みに失敗(REST: 500, gRPC: INTERNAL) -
    /// 防御的分岐。
    AuditWriteFailed,
    /// レジストリからの接続/タグ行の再読み込みに失敗(防御的分岐 - catalog
    /// に載っている時点で存在するはずだが、レース(削除)を排除しない -
    /// REST: 元の `BantoError` をそのまま伝播、gRPC: INTERNAL)。
    Internal(String),
    /// T20-3a(レシピ一括書き込み、docs/hub/banto-hub-t20-design.md §3.3):
    /// このエントリ自身はゲート(1〜4・値型・gate 7)を通過したが、**同じ
    /// バッチ内の他のエントリがゲート NG だった**ため、事前ゲート
    /// all-or-nothing の原則([`execute_write_batch`]のモジュール doc
    /// comment参照)により物理書き込みを一切試みずバッチ全体を中止した。
    /// `execute_write`(単票)からは絶対に返らない - [`execute_write_batch`]
    /// 専用の結果(REST/gRPC の `write_rejection_response`/
    /// `write_rejection_status` がこの分岐に `unreachable!` を置いている
    /// 理由)。このエントリの監査行は残らない(§3.3「1件も書かない」。NG だった
    /// エントリ自身の定義上の拒否は `rejected` で残る - #711)。ただし、タグが
    /// 重複したバッチ([`WriteRejection::DuplicateTagInBatch`])は定義上の拒否を残さない
    /// (#711 の 4 つの理由の外。#945 の総点検 P3-6)。
    BatchAborted,
    /// T20-3a(2026-09-05 監査対応): バッチ内に同じ外部名が2回以上現れた
    /// (=同じタグに2つの値を書けと言われた・どちらが最終値か曖昧なユーザー
    /// 誤り)。DB にもレート制限にも一切触れない、最も安価な事前ゲートで
    /// 全エントリを拒否する([`execute_write_batch`]のモジュール doc
    /// comment「契約」の0番参照)。値は重複していた外部名そのもの。
    /// `execute_write`(単票)からは絶対に返らない([`BatchAborted`]と同じ
    /// 理由でREST/gRPCの変換に `unreachable!` を置く)。
    DuplicateTagInBatch(String),
    /// #954: バッチのエントリ数が [`MAX_BATCH_WRITE_ENTRIES`] を超えた。
    /// DB・監査・レート制限のどれにも触れずに全エントリを拒否する
    /// ([`execute_write_batch`] の最初のゲート。transport 側の入口検査(スコープ検査より前、
    /// `execute_write`(単票)からは絶対に返らない。
    BatchTooLarge,
    /// #1280(docs/hub/hub-manual-write-design.md §4.3): 管理 UI の書き込みで、確認した
    /// 書き込み先と送る先が違う(REST: 409 `write_target_changed`)。照合で違えば監査の
    /// 行(`insert_pending`)の前(`rejected` の行)、送る瞬間の broker の指紋の比べで違えば
    /// 後(行は `failed`、何も送っていない)。外部の口(API キー)からは返らない。
    WriteTargetChanged(String),
}

/// #954: 1 回のバッチ書き込み(REST `POST /api/v1/values/batch`・MCP `write_recipe`)に
/// 含められるエントリ数の上限。1 リクエストの仕事量(スコープ検査・重複検出・
/// 解決と `convert_value`・応答封筒)が件数に比例し、2 MB の本文だけで数万件になりうる。
/// 拒否の監査は件数に比例しない(#945: 拒否の表へはキーごとに
/// `REJECTION_ROWS_PER_KEY` 組とまとめの組だけが入るので、この上限とは独立に有界)。
/// REST と MCP で同じ値を共有し、スコープ検査より前に断る(監査は残さない)。
pub const MAX_BATCH_WRITE_ENTRIES: usize = 1_000;

/// [`execute_write`] が必要とする共有状態一式への借用。REST/gRPC いずれの
/// ハンドラも自分の `State`/サービス構造体からこれを組み立てて渡す -
/// 所有権を持たない(呼び出し元の `Arc`/サービスを borrow するだけ)ので、
/// 呼び出しの都度使い捨てで作ってよい。
pub struct WriteDeps<'a> {
    pub manager: &'a CollectorManager,
    /// Optional lifecycle gate. `None` preserves the legacy `api_router` /
    /// `GrpcService::new` behavior; production wiring supplies the controller
    /// so stopped writes fail closed before any broker ensure/spawn path.
    pub collection_controller: Option<&'a CollectionController>,
    pub api_keys: &'a ApiKeysService,
    pub write_audit: &'a WriteAuditService,
    pub write_control: &'a WriteControl,
    /// タグ毎+全体の2段レート制限(設計 §6-4)。複数リクエストが並行して
    /// 飛んでくるため`tokio::sync::Mutex`で包んで共有する - `crate::rest`の
    /// `WriteState`のモジュール doc comment参照。
    pub rate_limiter: &'a AsyncMutex<WriteRateLimiter>,
    pub events: &'a broadcast::Sender<ServerEvent>,
}

/// 値変換ゲート(§6 実装指示 §5の7番「範囲チェックで422」)の数値範囲検査。
/// `banto_plc_write::encode`(`encode_word_value`)と同じ境界値を意図的に
/// ここで独立に再現している - その関数は `pub(crate)` でこの crate から
/// 呼べないため。物理書き込み自体は broker 内部でもう一度
/// `banto_plc_write::encode` を通るので二重チェックになるが、ここでの
/// チェックには「範囲外の値を write_audit に一切残さず(gate 8 の
/// log-before-write に到達する前に)弾ける」という利点がある。
/// `DataType::Bit` はこの関数の呼び出し元([`execute_write`])で既に
/// 分岐済みなので扱わない。
///
/// `I64`/`U64`(64bit 整数型、オーナー決定 2026-09-08)は `integral_in_range`
/// クロージャに乗せていない: そのクロージャの `hi` は `f64` として厳密に
/// 表現できる値である前提だが(`i16`/`u16`/`i32`/`u32` の `MIN`/`MAX` は全て
/// 厳密表現可能)、`i64::MAX as f64` は `2^63` に、`u64::MAX as f64` は
/// `2^64` に切り上げられ、どちらも本来の範囲より 1 大きい値になる。これを
/// そのまま `hi` に使うと本来範囲外の値(`2^63`/`2^64` そのもの)を誤って
/// 受理してしまう(`banto_plc_write::encode::require_u64_in_range`/
/// `require_i64_in_range` の doc comment参照 - 同じ落とし穴の詳細な説明が
/// ある)。代わりに `2^63`/`2^64` 自体との厳密な `<` 比較で上限を判定する
/// (下限側は `i64::MIN`=`-2^63` が厳密表現可能なのでそのまま使える)。
fn validate_numeric_range(data_type: DataType, x: f64) -> Result<(), String> {
    if !x.is_finite() {
        return Err("値が有限ではありません".to_string());
    }
    let integral_in_range = |lo: f64, hi: f64| -> Result<(), String> {
        if x.fract() != 0.0 {
            return Err("整数ではありません".to_string());
        }
        if x < lo || x > hi {
            return Err(format!("範囲 [{lo}, {hi}] の外です"));
        }
        Ok(())
    };
    match data_type {
        DataType::U16 => integral_in_range(0.0, u16::MAX as f64),
        DataType::I16 => integral_in_range(i16::MIN as f64, i16::MAX as f64),
        DataType::U32 => integral_in_range(0.0, u32::MAX as f64),
        DataType::I32 => integral_in_range(i32::MIN as f64, i32::MAX as f64),
        DataType::F32 => {
            if (x as f32).is_finite() {
                Ok(())
            } else {
                Err("f32 で表現するには大きすぎます".to_string())
            }
        }
        DataType::U64 => {
            // 2^64, f64 で厳密に表現できる値(doc comment参照)。
            const TWO_POW_64: f64 = 18_446_744_073_709_551_616.0;
            if x.fract() != 0.0 {
                return Err("整数ではありません".to_string());
            }
            if x < 0.0 || x >= TWO_POW_64 {
                return Err(format!("範囲 [0, {}] の外です", u64::MAX));
            }
            Ok(())
        }
        DataType::I64 => {
            // 2^63, f64 で厳密に表現できる値(doc comment参照)。
            const TWO_POW_63: f64 = 9_223_372_036_854_775_808.0;
            if x.fract() != 0.0 {
                return Err("整数ではありません".to_string());
            }
            if x < i64::MIN as f64 || x >= TWO_POW_63 {
                return Err(format!("範囲 [{}, {}] の外です", i64::MIN, i64::MAX));
            }
            Ok(())
        }
        DataType::F64 => Ok(()), // 有限性は関数冒頭で既に確認済み。
        DataType::Bit => Ok(()),
    }
}

#[cfg(test)]
mod validate_numeric_range_tests {
    use super::validate_numeric_range;
    use banto_plc::DataType;

    #[test]
    fn accepts_u64_and_i64_within_range() {
        assert!(validate_numeric_range(DataType::U64, 0.0).is_ok());
        assert!(validate_numeric_range(DataType::U64, u64::MAX as f64 - 2048.0).is_ok());
        assert!(validate_numeric_range(DataType::I64, i64::MIN as f64).is_ok());
        assert!(validate_numeric_range(DataType::I64, -1.0).is_ok());
    }

    #[test]
    fn rejects_u64_negative_non_integral_and_at_or_above_two_pow_64() {
        assert!(validate_numeric_range(DataType::U64, -1.0).is_err());
        assert!(validate_numeric_range(DataType::U64, 1.5).is_err());
        // u64::MAX as f64 rounds up to 2^64 - out of range, same pitfall as
        // encode.rs's require_u64_in_range.
        assert!(validate_numeric_range(DataType::U64, u64::MAX as f64).is_err());
    }

    #[test]
    fn rejects_i64_out_of_range_including_i64_max_as_f64() {
        assert!(validate_numeric_range(DataType::I64, i64::MIN as f64 - 1.0e10).is_err());
        // i64::MAX as f64 rounds up to 2^63 - out of range, same pitfall as
        // encode.rs's require_i64_in_range.
        assert!(validate_numeric_range(DataType::I64, i64::MAX as f64).is_err());
    }

    #[test]
    fn f64_accepts_non_integral_and_rejects_non_finite() {
        assert!(validate_numeric_range(DataType::F64, 1.5).is_ok());
        assert!(validate_numeric_range(DataType::F64, 1234.5678).is_ok());
        assert!(validate_numeric_range(DataType::F64, f64::NAN).is_err());
        assert!(validate_numeric_range(DataType::F64, f64::INFINITY).is_err());
    }
}

fn map_registry_error(err: BantoError) -> WriteRejection {
    WriteRejection::Internal(err.to_string())
}

/// [`resolve_write_target`] の出力: 副作用の無い決定的ゲート(1〜4・値型
/// present)を通過した1エントリぶんの「対象が確定した」状態(T20-3a、
/// docs/hub/banto-hub-t20-design.md §3.3)。
///
/// **gate 7(値変換)はまだ通していない**: `requested` は正規化前の
/// [`RequestedValue`] のまま持ち回る(2026-09-05 監査対応: 単票
/// [`execute_write`] は gate 7 を gate 5/6 の**後**で行う元の順序を厳密に
/// 保つ必要があり、gate 7 の実行タイミングを呼び出し元に委ねるため)。
///
/// 単票・バッチの両方がこれを組み立ててから先へ進む - ここまでの区間は
/// **DB からの読み取りのみ**で、監査 insert・レート制限の trip/record・
/// broker への書き込みはまだ一切発生していない。
struct ResolvedWrite {
    /// PLC タグなら対象接続、internal タグなら `None`。
    conn: Option<banto_tags::PlcConnection>,
    entry: crate::hub::TagEntry,
    tag_id: i64,
    /// 呼び出し元が渡した外部名のオウンドコピー - 監査行・
    /// [`BatchEntryOutcome`]・[`WriteOk`]がそのままエコーバックできるよう
    /// 保持する。
    tag_name: String,
    /// gate 7 未適用の正規化済みリクエスト値([`convert_value`]へ渡す)。
    requested: RequestedValue,
    /// #363: 監査 `detail` に載せる書き込み先の種別
    /// ([`write_target_detail`])。PLC タグ以外は `None`。
    target: Option<WriteTarget>,
}

/// #363(2026-09-15 オーナー決定): この書き込みが実際に届く先。旧ゲート4
/// (シミュレーション中は拒否)が見ていた条件そのものを、拒否ではなく
/// **監査への記録**として使う - 「その書き込みは実機に出たのか、PC 上の
/// シミュレータに留まったのか」は運用者が後から知る必要がある唯一の情報
/// なので、ゲートを外しても監査からは落とさない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteTarget {
    /// 実機 PLC(`simulation = false` かつ全シミュレーション運転中でない)。
    Plc,
    /// PC 上の in-process シミュレータ(接続単位の `simulation = true`、
    /// または production controller の `RunMode::AllSimulation` 実行中)。
    Simulator,
}

impl WriteTarget {
    fn as_str(self) -> &'static str {
        match self {
            WriteTarget::Plc => "plc",
            WriteTarget::Simulator => "simulator",
        }
    }
}

/// 旧ゲート4と同じ条件で書き込み先を判定する(#363)。`internal`/`mem` タグ
/// は PLC 接続を持たないので対象外(`None`)。
fn resolve_write_target_kind(
    entry: &crate::hub::TagEntry,
    collection_mode: Option<RunMode>,
) -> Option<WriteTarget> {
    if entry.tag_kind != PLC_TAG_KIND {
        return None;
    }
    if entry.simulation || collection_mode == Some(RunMode::AllSimulation) {
        Some(WriteTarget::Simulator)
    } else {
        Some(WriteTarget::Plc)
    }
}

/// log-before-write の監査 `detail` 文字列(#363)。成功時は
/// `{"target":"simulator"}`、失敗時は失敗理由を同じ JSON に併記する
/// (`{"target":"plc","detail":"..."}`)- `write_audit.set_result` は
/// `detail` 列を必ず上書きするので、target を残すにはここで合成するしか
/// ない(専用列は追加しない、という #363 の指示)。PLC タグでない書き込み
/// (internal/mem)は従来どおり失敗理由だけを、無ければ `None` を返す。
fn write_target_detail(target: Option<WriteTarget>, failure: Option<&str>) -> Option<String> {
    match (target, failure) {
        (None, failure) => failure.map(str::to_string),
        (Some(target), None) => Some(json!({ "target": target.as_str() }).to_string()),
        (Some(target), Some(failure)) => {
            Some(json!({ "target": target.as_str(), "detail": failure }).to_string())
        }
    }
}

/// #1502 段 1b(docs/hub/hub-heartbeat-write-design.md §4.1): 生存信号の節目の行の `detail`。
/// 通常の成功の行の `detail`([`write_target_detail`]、PLC タグなら `{"target":...}`)に
/// `reason` を足した JSON。書き手の変化のときは前のキーを `previous_api_key_id`・
/// `previous_api_key_name`・`previous_api_key_prefix` に残す。書込み先が変わって前の状態を
/// 捨てた後の最初の成功(PR #1524 のレビュー P2)は `reason=first` に `target_changed: true`。
fn heartbeat_milestone_detail(
    target: Option<WriteTarget>,
    milestone: &crate::heartbeat::HeartbeatMilestone,
) -> String {
    let mut detail = serde_json::Map::new();
    if let Some(target) = target {
        detail.insert("target".to_string(), json!(target.as_str()));
    }
    detail.insert("reason".to_string(), json!(milestone.reason()));
    if let crate::heartbeat::HeartbeatMilestone::First {
        target_changed: true,
    } = milestone
    {
        detail.insert("target_changed".to_string(), json!(true));
    }
    if let crate::heartbeat::HeartbeatMilestone::Changed {
        previous_writer: Some(previous),
        ..
    } = milestone
    {
        detail.insert(
            "previous_api_key_id".to_string(),
            json!(previous.api_key_id),
        );
        detail.insert("previous_api_key_name".to_string(), json!(previous.name));
        detail.insert(
            "previous_api_key_prefix".to_string(),
            json!(previous.prefix),
        );
    }
    serde_json::Value::Object(detail).to_string()
}

/// [`record_heartbeat_outcome`] に渡す書込み先(`ResolvedWrite` は値変換で一部を手放した後)。
struct HeartbeatTarget<'a> {
    tag_id: i64,
    tag_name: &'a str,
    target: Option<WriteTarget>,
    /// 状態をひも付ける書込み先([`heartbeat_target_id`])。
    identity: crate::heartbeat::HeartbeatTargetId,
}

/// #1502 段 1b(PR #1524 のレビュー P2、docs/hub/hub-heartbeat-write-design.md §6.1): 生存信号の
/// 状態をひも付ける書込み先。#1280 の管理 UI と同じ書込み先の識別子
/// (`crate::write_target::target_identifier`: 接続の行の全部・タグの行の中身・送り先の種類・
/// 全部シミュレーションの運転)と、送り先の種類。接続の設定・模擬の切り替え・番地・型などが
/// 変わると変わる。`generation` は書込み先の世代(`CollectorManager::write_target_epoch`、
/// 切り替えのたびに進むので A → B → A と戻しても前の A と区別する)。書込みの経路
/// ([`execute_write`]、始めたときの世代)と `GET /api/heartbeats`
/// ([`heartbeat_current_target`]、今の世代)が同じこの関数で作る。
fn heartbeat_target_id(
    conn: Option<&banto_tags::PlcConnection>,
    tag_row: &banto_tags::Tag,
    target: Option<WriteTarget>,
    all_simulation: bool,
    generation: u64,
) -> crate::heartbeat::HeartbeatTargetId {
    let kind = target.map(WriteTarget::as_str);
    crate::heartbeat::HeartbeatTargetId {
        kind,
        key: crate::write_target::target_identifier(conn, tag_row, kind, all_simulation),
        generation,
    }
}

/// #1502 段 1b(PR #1524 のレビュー P2): `GET /api/heartbeats` が読むときの、タグの今の
/// 書込み先。管理 UI の `GET /api/tags/{id}/write-target` と同じ一組([`read_write_set`])を
/// DB から読んで作る(書込みの経路も送るのに使う一組を DB から読み、catalog・生きている
/// セッションと揃っているときだけ送るので、成功の状態の書込み先と同じ作り方になる。
/// DB と catalog がずれている間は、その書込み先の失敗だけが入る)。読めなければ `None`(状態は空として返す)。世代は DB を読む前に読み、
/// 読んだ後にもう一度読む(運転のモードは DB と一緒に試行ごとに読む)。DB と運転のモードを読んでいる間に世代が進んでいたら(A → B → A と戻っても)、
/// 読んだ設定と世代の組は確かでないので読み直す。[`HEARTBEAT_TARGET_READ_ATTEMPTS`] 回とも
/// 進んだら `None`(状態を見せない)。
pub async fn heartbeat_current_target(
    manager: &CollectorManager,
    collection_controller: Option<&CollectionController>,
    tag_id: i64,
) -> Option<crate::heartbeat::HeartbeatTargetId> {
    heartbeat_current_target_with(manager, collection_controller, tag_id, || {}).await
}

/// [`heartbeat_current_target`] の読み直しの回数の上限。
const HEARTBEAT_TARGET_READ_ATTEMPTS: usize = 3;

/// [`heartbeat_current_target`] の本体。`after_read` は DB を読んだ後・世代を読み直す前に
/// 呼ぶ(本番は何もしない。試験が「読んでいる間の切り替え」をここで起こす)。
async fn heartbeat_current_target_with(
    manager: &CollectorManager,
    collection_controller: Option<&CollectionController>,
    tag_id: i64,
    mut after_read: impl FnMut(),
) -> Option<crate::heartbeat::HeartbeatTargetId> {
    for _ in 0..HEARTBEAT_TARGET_READ_ATTEMPTS {
        let generation = manager.write_target_epoch();
        // 運転のモードも DB と同じく試行の中で読む(読んでいる間にモードが切り替わると世代も進む
        // ので、古いモードのまま新しい世代で返さない)。
        let collection_mode = collection_controller.map(|controller| controller.status().mode);
        let set = read_write_set(manager, tag_id, collection_mode)
            .await
            .ok()?;
        after_read();
        if manager.write_target_epoch() != generation {
            continue;
        }
        return Some(heartbeat_target_id(
            set.conn.as_ref(),
            &set.tag_row,
            set.target,
            set.all_simulation,
            generation,
        ));
    }
    None
}

/// #1502 段 1b(§4.1・§6.1): 生存信号の書込みの結果を状態に入れ、節目(最初の成功・回復・
/// 書き手の変化)か失敗・不確かのときだけ `action = 'heartbeat'` の行を 1 行足す。行の列は
/// 通常の行と同じ(`detail` は成功なら [`heartbeat_milestone_detail`]、失敗なら通常の行と
/// 同じ [`write_target_detail`])。どの行を残すかは状態の更新と同じロックの中で決まる
/// (`crate::heartbeat`)。足した行の id を返す(呼び手の応答の `audit_id`)。監査の書込みに
/// 失敗しても書込みの結果は変えず、ログに残す(§4.2、`set_result` の失敗の扱いと同じ)。
/// 書込み先の世代が進んだ後に終わった書込み(`resolved.identity.generation` が古い)は状態を
/// 変えず、成功なら行も残さない。失敗・不確かは実際に起きたことなので行は残す。
#[allow(clippy::too_many_arguments)]
async fn record_heartbeat_outcome(
    deps: &WriteDeps<'_>,
    principal: WritePrincipal<'_>,
    ctx: &ApiKeyContext,
    resolved: HeartbeatTarget<'_>,
    converted: &ConvertedValue,
    claim: &AuditClaim,
    result: WriteAuditResult,
    failure_detail: Option<&str>,
) -> Option<i64> {
    let heartbeats = deps.write_audit.heartbeats();
    // 結果を入れる時点の今の世代(書込みの途中で切り替わっていれば、この書込みは古い世代)。
    let current_generation = deps.manager.write_target_epoch();
    let detail = if result == WriteAuditResult::Ok {
        let milestone = heartbeats.record_success(
            resolved.tag_id,
            &resolved.identity,
            current_generation,
            crate::heartbeat::HeartbeatWriter {
                api_key_id: ctx.id,
                name: ctx.name.clone(),
                prefix: ctx.prefix.clone(),
            },
            converted.as_audit_value(),
        )?;
        Some(heartbeat_milestone_detail(resolved.target, &milestone))
    } else {
        heartbeats.record_failure(
            resolved.tag_id,
            &resolved.identity,
            current_generation,
            result.as_str(),
            failure_detail.map(str::to_string),
        );
        write_target_detail(resolved.target, failure_detail)
    };
    let mut row = WriteAuditRow::new(
        principal.audit(),
        resolved.tag_id,
        resolved.tag_name,
        WriteAuditAction::Heartbeat,
        result,
    )
    .with_value_requested_opt(converted.as_audit_value())
    .with_value_requested_text(converted.as_audit_text())
    .with_claim(claim);
    if let Some(detail) = detail {
        row = row.with_detail(detail);
    }
    match deps.write_audit.insert_row(&row).await {
        Ok(id) => Some(id),
        Err(err) => {
            eprintln!("banto-hub: 書き込み監査(生存信号)の記録に失敗しました: {err}");
            None
        }
    }
}

/// #1280: 照合で違ったとき([`WriteRejection::WriteTargetChanged`])の文。
const WRITE_TARGET_CHANGED_DETAIL: &str =
    "確認した後で書き込み先が変わりました。書き込み先を読み直して、確認からやり直してください";

/// #1280(このモジュールの doc「管理 UI の書き込み」): 管理 UI の書き込みが送るのに使う一組。
/// 一度だけ読み、識別子の照合とその後の組み立て・送信の両方に使う(読み直さない)。
/// タグの行・そのグループ・接続の行は 1 つの読み取りの transaction で読む
/// (`TagService::get_with_owners`)ので、同じ設定の世代の組になる。
struct WriteSet {
    /// PLC タグの接続の行(DB から読んだもの。PLC タグでなければ `None`)。
    conn: Option<banto_tags::PlcConnection>,
    /// タグの持ち主の接続の行(タグの種類によらない。実効の有効・模擬・ID を見るため)。
    owner: banto_tags::PlcConnection,
    /// タグのグループの行。
    group: banto_tags::CollectionGroup,
    /// DB から読んだタグの行。
    tag_row: banto_tags::Tag,
    /// 送り先の種類(接続の行の `simulation` と収集の形から)。
    target: Option<WriteTarget>,
    /// 収集の形が全部シミュレーションか。
    all_simulation: bool,
}

/// #1280(PR #1381 のレビュー P2): catalog と DB の一組が揃っていないときの理由の語
/// (GET の `reason`)。DB の commit と catalog への反映の間に当たったとき。
pub(crate) const SETTINGS_NOT_APPLIED: &str = "settings_not_applied";

/// #1280(PR #1381 のレビュー P2): POST で catalog と DB の一組が揃っていないときの文。
const SETTINGS_NOT_APPLIED_DETAIL: &str =
    "設定の反映を待っています。少し待ってから書き込み先を読み直して、確認からやり直してください";

impl WriteSet {
    /// 書き込み先の識別子(`crate::write_target::target_identifier`)。
    fn identifier(&self) -> String {
        crate::write_target::target_identifier(
            self.conn.as_ref(),
            &self.tag_row,
            self.target.map(WriteTarget::as_str),
            self.all_simulation,
        )
    }

    /// broker に載せる接続の指紋(PLC タグだけ)。
    fn connection_fingerprint(&self) -> Option<WriteTargetFingerprint> {
        self.conn.as_ref().map(|conn| {
            crate::write_target::connection_fingerprint(conn, self.target.map(WriteTarget::as_str))
        })
    }

    /// 実効の有効(接続・グループ・タグのどれかが無効なら false。catalog の `enabled` と
    /// 同じ作り方、`crate::hub` の `catalog_entries`)。
    fn enabled(&self) -> bool {
        self.owner.enabled && self.group.enabled && self.tag_row.enabled
    }

    /// catalog の項目と、書き込みに効く点で揃っているか(PR #1381 のレビュー P2)。
    /// catalog に設定の世代(タグの `revision`)は無いので、関門 1〜4 と送り先が catalog から
    /// 読む欄を一つずつ比べる: 接続・グループ・タグの ID、書込可否、実効の有効、番地、型、
    /// タグの種類、接続の模擬、タグの名前(PR #1381 のレビュー P3: 改名の反映待ちに旧名で
    /// 表示・新名で照合にならないように)。どれかが違えば、DB の commit の後で catalog への
    /// 反映を待っている間(またはその逆)なので、確認も送信も止める。
    fn matches_catalog(&self, entry: &crate::hub::TagEntry) -> bool {
        entry.ids == (self.owner.id, self.group.id, self.tag_row.id)
            && entry.writable == self.tag_row.writable
            && entry.enabled == self.enabled()
            && entry.address == self.tag_row.address
            && entry.data_type == self.tag_row.data_type
            && entry.tag_kind == self.tag_row.tag_kind
            && entry.simulation == self.owner.simulation
            && entry.name == self.tag_row.name
    }

    /// #1502 段 1b(PR #1524 のレビュー P2): 生存信号として送るときの照合。[`Self::matches_catalog`]
    /// に加えて、生存信号として扱うか(catalog の `heartbeat`)も DB のタグの行の `write_kind` と
    /// 揃っていること。
    fn matches_heartbeat_catalog(&self, entry: &crate::hub::TagEntry) -> bool {
        self.matches_catalog(entry)
            && entry.heartbeat == (self.tag_row.write_kind == banto_tags::WRITE_KIND_HEARTBEAT)
    }

    /// DB の一組で見た関門(タグそのもの → プロトコル)。書けなければ理由の語(§7.1、GET の
    /// `reason` と同じ語)。`protocol_supported` は接続のプロトコルに broker のドライバが
    /// あるか(PLC タグでなければ true)。
    fn gate_reason(&self, protocol_supported: bool) -> Option<&'static str> {
        if self.tag_row.tag_kind == banto_tags::COMPUTED_TAG_KIND {
            Some("computed_tag")
        } else if self.tag_row.tag_kind == banto_tags::DB_TAG_KIND {
            Some("db_tag")
        } else if !self.tag_row.writable {
            Some(WriteRejection::NotWritable.rest_error_code())
        } else if !self.enabled() {
            Some(WriteRejection::TagDisabled.rest_error_code())
        } else if !protocol_supported {
            Some(WriteRejection::UnsupportedProtocol.rest_error_code())
        } else {
            None
        }
    }
}

/// [`WriteSet`] を読む。タグの行・グループ・接続の行は DB から 1 つの読み取りの
/// transaction でまとめて読む(`TagService::get_with_owners`)。接続は catalog の
/// 接続 ID ではなく、この読みのグループから決める。送り先の種類は
/// [`resolve_write_target_kind`] と同じ条件を、catalog ではなく接続の行の `simulation` で見る。
async fn read_write_set(
    manager: &CollectorManager,
    tag_id: i64,
    collection_mode: Option<RunMode>,
) -> Result<WriteSet, WriteRejection> {
    let (tag_row, group, owner) = manager
        .tags()
        .get_with_owners(tag_id)
        .await
        .map_err(map_registry_error)?;
    let all_simulation = collection_mode == Some(RunMode::AllSimulation);
    let conn = (tag_row.tag_kind == PLC_TAG_KIND).then(|| owner.clone());
    let target = conn.as_ref().map(|conn| {
        if conn.simulation || all_simulation {
            WriteTarget::Simulator
        } else {
            WriteTarget::Plc
        }
    });
    Ok(WriteSet {
        conn,
        owner,
        group,
        tag_row,
        target,
        all_simulation,
    })
}

/// #1280: 内部のタグ ID から catalog の項目を引く(管理 UI の口はパスの ID でタグを選ぶ)。
pub fn catalog_entry_by_id(
    manager: &CollectorManager,
    tag_id: i64,
) -> Option<crate::hub::TagEntry> {
    manager
        .tag_map()
        .iter()
        .find(|entry| entry.ids.2 == tag_id)
        .cloned()
}

/// #1280(docs/hub/hub-manual-write-design.md §4.3): `GET /api/tags/{id}/write-target` の
/// 本体。送るときと同じ一組([`read_write_set`])を読み、書き込み先・識別子・書けるか
/// (書けなければ理由、§7.1)を返す。何も書かない。catalog に無い ID は
/// [`WriteRejection::NotFound`]。catalog と DB の一組が揃っていなければ
/// (PR #1381 のレビュー P2)書けない(`settings_not_applied`)とし、識別子は空にする。
pub async fn admin_write_target(
    deps: &WriteDeps<'_>,
    tag_id: i64,
) -> Result<AdminWriteTarget, WriteRejection> {
    let entry = catalog_entry_by_id(deps.manager, tag_id).ok_or(WriteRejection::NotFound)?;
    let status = deps
        .collection_controller
        .map(|controller| controller.status());
    let collection_mode = status.as_ref().map(|status| status.mode);
    let set = read_write_set(deps.manager, tag_id, collection_mode).await?;
    let protocol_supported = set
        .conn
        .as_ref()
        .is_none_or(|conn| deps.manager.sessions().is_broker_managed(&conn.protocol));

    // §7.1 の順(タグそのもの → プロトコル → 受付 → 収集)。POST と同じく、まず catalog の
    // 項目で関門 1〜3 を見て、次に catalog と DB の一組が揃っているかを見て(揃わなければ
    // `settings_not_applied`、PR #1381 のレビュー P2)、揃っていれば DB の一組で実効の関門
    // (プロトコルを含む)を見る。
    let catalog_reason = if entry.tag_kind == banto_tags::COMPUTED_TAG_KIND {
        Some("computed_tag")
    } else if entry.tag_kind == banto_tags::DB_TAG_KIND {
        Some("db_tag")
    } else if !entry.writable {
        Some(WriteRejection::NotWritable.rest_error_code())
    } else if !entry.enabled {
        Some(WriteRejection::TagDisabled.rest_error_code())
    } else {
        None
    };
    let reason = if catalog_reason.is_some() {
        catalog_reason
    } else if !set.matches_catalog(&entry) {
        Some(SETTINGS_NOT_APPLIED)
    } else if let Some(reason) = set.gate_reason(protocol_supported) {
        Some(reason)
    } else if !deps.write_control.is_enabled() {
        Some(WriteRejection::WritesDisabled.rest_error_code())
    } else if status
        .as_ref()
        .is_some_and(|status| status.state != CollectionState::Running)
    {
        Some("collection_not_running")
    } else {
        None
    };

    Ok(AdminWriteTarget {
        tag_id,
        tag: entry.external_name.clone(),
        writable: reason.is_none(),
        reason,
        // 揃っていない一組の識別子は返さない(空の識別子はどの一組とも合わないので、
        // 送り返されても POST の照合で 409 になる)。
        target: if reason == Some(SETTINGS_NOT_APPLIED) {
            String::new()
        } else {
            set.identifier()
        },
        destination: set.target.map(WriteTarget::as_str),
        connection: set.conn.as_ref().map(AdminWriteConnection::of),
        address: set.tag_row.address.clone(),
        data_type: set.tag_row.data_type.clone(),
        tag_kind: set.tag_row.tag_kind.clone(),
        scaling: AdminWriteScaling::of(&set.tag_row),
        string_length: set.tag_row.string_length,
        string_encoding: set.tag_row.string_encoding.clone(),
        unit: set.tag_row.unit.clone(),
    })
}

/// #1280 の試験だけの差し込み口: 管理 UI の書き込みが照合を通り、監査の行を入れた後・
/// broker へ渡す前に止まる。試験は [`test_hooks::pause_after_verify`] で止める場所を
/// `correlation_id` ごとに用意し(試験どうしで取り合わないよう、試験ごとに違う値にする)、
/// 止まったのを受けて設定を変え、続けさせる。製品のビルドには無い。
#[cfg(test)]
pub(crate) mod test_hooks {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use tokio::sync::oneshot;

    type Pause = (oneshot::Sender<()>, oneshot::Receiver<()>);

    static PAUSES: Mutex<Option<HashMap<String, Pause>>> = Mutex::new(None);

    /// 次に `correlation_id` の管理 UI の書き込みが来たら止める。返り値は(止まったことの
    /// 知らせ、続けさせる送り口)。
    pub(crate) fn pause_after_verify(
        correlation_id: &str,
    ) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (reached_tx, reached_rx) = oneshot::channel();
        let (resume_tx, resume_rx) = oneshot::channel();
        PAUSES
            .lock()
            .unwrap()
            .get_or_insert_with(HashMap::new)
            .insert(correlation_id.to_string(), (reached_tx, resume_rx));
        (reached_rx, resume_tx)
    }

    pub(super) async fn after_verify(correlation_id: &str) {
        let pause = PAUSES
            .lock()
            .unwrap()
            .as_mut()
            .and_then(|pauses| pauses.remove(correlation_id));
        if let Some((reached, resume)) = pause {
            let _ = reached.send(());
            let _ = resume.await;
        }
    }
}

/// 書き込みゲート1〜4・値型 present の本体(このモジュールの doc comment
/// 参照)。**副作用は一切無い**(監査行 insert・レート制限の trip/record・
/// broker への書き込みのいずれも行わない - DB からの読み取り
/// [`PlcConnectionService::get`]のみ)。T20-3a(docs/hub/banto-hub-t20-design.md
/// §3.3)でバッチの事前ゲート all-or-nothing を実現するために
/// [`execute_write`] から抽出した - 単票・バッチの両方がこの関数を呼ぶこと
/// で「ゲートを再実装しない」(設計 §3.7)を保つ。
///
/// **gate 7(値変換・[`convert_value`])はここに含まない**(2026-09-05
/// 監査対応)。理由: 単票 [`execute_write`] の元実装は gate 7 を gate 5
/// (受付トグル)・gate 6(レート制限)の**後**で行っており、「write_control
/// off ＋ 型不一致の値」は 422(型エラー)ではなく 503(writes_disabled)を
/// 返す。gate 7 を副作用の無いゲートとして早出しした最初の実装
/// (T20-3a 初版)はこの順序を壊し、単票の外部挙動を変えてしまっていた
/// (指摘を受けて修正)。gate 7 自体は副作用が無いので事前検証には使える
/// が、**呼び出し元がいつ呼ぶかを選べる**よう、この関数からは独立した
/// [`convert_value`] として切り出してある: 単票は gate 5/6 の後に呼び、
/// バッチは事前ゲート all-or-nothing の一部として resolve と合わせて先に
/// 呼ぶ(§3.3 は各エントリの事前検証を一括で行うことを要求しており、単票
/// のような「gate 5/6 が先」という制約はバッチには無い)。
///
/// `collection_mode`: 呼び出し元([`execute_write`]/[`execute_write_batch`])
/// が collection-running チェックの際に読んだ `RunMode`(コントローラが
/// 無ければ `None`)。バッチでは全エントリで同じ1回の読み取り結果を使い
/// 回す - このゲート自体はここへは含めない(バッチはエントリ毎ではなく
/// バッチ全体で1回だけ判定する、§3.3)。
///
/// `requested`: 呼び出し元が transport 固有の表現から正規化した
/// [`RequestedValue`]。`None` は「型として受理できない値」を意味し、
/// gate 4 の**後**(REST の元実装と同じ位置)で
/// [`WriteRejection::UnsupportedValueType`] として拒否する。
async fn resolve_write_target(
    deps: &WriteDeps<'_>,
    collection_mode: Option<RunMode>,
    tag: &str,
    requested: Option<RequestedValue>,
) -> Result<ResolvedWrite, WriteRejection> {
    // gate 1: catalog 解決
    let map = deps.manager.tag_map();
    let Some(entry) = map.get(tag).cloned() else {
        return Err(WriteRejection::NotFound);
    };

    // gate 2: writable opt-in
    if !entry.writable {
        return Err(WriteRejection::NotWritable);
    }

    // gate 3: 実効 enabled(接続・グループ・タグいずれかが無効なら false)
    if !entry.enabled {
        return Err(WriteRejection::TagDisabled);
    }

    // 外部 DB 連携 S2（docs/hub/banto-hub-external-db-design.md §6-10「v1 は
    // 読み取り専用」）: `db` タグへの書き込みは常に拒否する。実際には
    // banto-tags 側が `db` タグの `writable` を常に false へ正規化するので
    // gate 2 が既に 403 を返しており、この分岐は**到達しない**はずの二重の
    // 防御 - `internal` タグと同じ「PLC 接続を持たない」形をしているため、
    // 万一 writable な `db` 行が生まれると gate 8 が internal タグ扱いで
    // `ServerTagStore` へ書き込んでしまい、次のポーリングで上書きされる
    // 「書けたように見えて消える」挙動になる。ここで先に止めておく。
    // 拒否理由は gate 2 と同じ `NotWritable`（403）- 呼び出し側から見た
    // 意味は「このタグは書けない」で変わらないため、応答の形を分岐させない。
    if entry.tag_kind == banto_tags::DB_TAG_KIND {
        return Err(WriteRejection::NotWritable);
    }

    let (connection_id, _group_id, tag_id) = entry.ids;

    // #363 (2026-09-15 オーナー決定): ここにあった「シミュレーション中の
    // PLC タグは fail-closed で拒否する」ゲート(旧 gate 4)は撤去した -
    // シミュレーションデバイスへの書き込みは PC 上のシミュレータへ反映する。
    // 詳細はこのモジュールの doc comment「撤去: 旧ゲート4」節。実効
    // シミュレーション中かどうかは拒否判断ではなくなったが、監査
    // (log-before-write の `detail`)には残すので、同じ条件を
    // [`write_target_detail`] が使う。

    // gate 4: 接続のプロトコルに broker ドライバが登録されていなければ
    // 非対応(#131、2026-09-01: `HubSessions::is_broker_managed`(R2b-3a-2 から
    // レジストリのセッション型のドライバ)が唯一の正 - 現状 slmp と modbus-tcp の両方が
    // 登録済みなので、このゲートを実際に通過できないのは未登録プロトコル
    // だけになった。banto-tags の `ALLOWED_PROTOCOLS` は `"virtual"` も
    // 許可しているが、`"virtual"` 接続配下には PLC 種別タグを作成できない
    // ため - `banto_tags::tag::validate_tag_kind_placement` 参照 - 通常の
    // registry 経由ではこのゲートに`"virtual"`行が到達することはなく、この
    // 分岐は将来 broker に未登録のプロトコルが増えた場合や、想定外のデータ
    // に対する防御でもある)。
    //
    // T6-2 決定(docs/hub/tag-server-design.md §4.2「internal タグ...PLC へ送ら
    // ない」): `internal` タグは PLC 接続を一切経由しないため、このプロト
    // コルゲート自体を丸ごとスキップする(接続行を読みにいく必要すらない)。
    // `computed` タグはそもそもここへ到達しない - gate 2 の
    // `writable == false` が、banto_tags 側で computed タグには常に
    // `writable = false` を強制する登録時検証と噛み合って、§4.2 表の
    // 「書き込み: 不可(値は式が決まる)」を特別扱いなしに成立させている。
    // writable opt-in・write スコープ・レート制限・write_enabled・監査は
    // `internal` タグにもそのまま一様に適用する - タグ種別で緩めない保守的
    // な一様ルール(プロトコルゲートだけがタグ種別で分岐する唯一の例外)。
    let conn = if entry.tag_kind == PLC_TAG_KIND {
        let conn = deps
            .manager
            .plc_connections()
            .get(connection_id)
            .await
            .map_err(map_registry_error)?;
        if !deps.manager.sessions().is_broker_managed(&conn.protocol) {
            return Err(WriteRejection::UnsupportedProtocol);
        }
        Some(conn)
    } else {
        None
    };

    // body/request の値の型検査(このモジュールの doc comment 参照 - gate
    // 5 の前段、独自の番号は持たない)。
    let Some(requested) = requested else {
        return Err(WriteRejection::UnsupportedValueType(None));
    };

    let target = resolve_write_target_kind(&entry, collection_mode);

    Ok(ResolvedWrite {
        conn,
        entry,
        tag_id,
        tag_name: tag.to_string(),
        requested,
        target,
    })
}

/// gate 7 の本体(このモジュールの doc comment 参照): 値変換 - data_type と
/// [`RequestedValue`] の種別の対称性を検査し(暗黙の型変換はしない - §4.2
/// の設計思想を書き込み経路にも適用)、通れば工学値を得る。**副作用は一切
/// 無い純関数** - [`resolve_write_target`] から独立させてある理由は、その
/// doc comment(2026-09-05 監査対応)参照。
///
/// T20 ①a(docs/hub/banto-hub-t20-design.md §3.1、案A): string タグには
/// [`RequestedValue::Str`] のみを受け入れる(拒否ではなく [`ConvertedValue::Str`]
/// を素通しする)。他の全タグ種別には従来どおり数値/bool の対称性検査のみ -
/// [`RequestedValue::Str`] が来たら 422(数値/bit タグに文字列は書けない、
/// 型対称性の一般化)。
fn convert_value(
    entry: &crate::hub::TagEntry,
    requested: RequestedValue,
) -> Result<ConvertedValue, WriteRejection> {
    if entry.data_type == STRING_DATA_TYPE {
        return match requested {
            RequestedValue::Str(s) => Ok(ConvertedValue::Str(s)),
            _ => Err(WriteRejection::UnsupportedValueType(Some(
                "string タグには文字列を指定してください".to_string(),
            ))),
        };
    }
    if matches!(requested, RequestedValue::Str(_)) {
        return Err(WriteRejection::UnsupportedValueType(Some(
            "数値/真偽値タグに文字列は指定できません".to_string(),
        )));
    }
    let Some(data_type) = DataType::parse(&entry.data_type) else {
        // catalog に載っている時点で banto-tags の CHECK 制約を通過済みの
        // はずなので実運用では到達しない防御的分岐。
        return Err(WriteRejection::UnsupportedValueType(None));
    };

    // data_type と RequestedValue の種別の対称性を検査する(2026-08-06
    // 追加)。bit タグへの数値書き込み(旧実装は `raw != 0.0` で暗黙に
    // bool 化していた)、および数値タグへの bool 書き込みは、どちらも
    // 422 として拒否する。
    let value = match (data_type, requested) {
        (DataType::Bit, RequestedValue::Num(_)) => {
            return Err(WriteRejection::UnsupportedValueType(Some(
                "bit タグには true/false を指定してください".to_string(),
            )));
        }
        (dt, RequestedValue::Bool(_)) if dt != DataType::Bit => {
            return Err(WriteRejection::UnsupportedValueType(Some(
                "数値タグに真偽値は指定できません。数値を指定してください".to_string(),
            )));
        }
        // `Str` は上のガードで既に処理済み(到達しないが、`RequestedValue`
        // の網羅性のため明示的にunreachableとする)。
        (_, RequestedValue::Str(_)) => {
            unreachable!("文字列は関数冒頭で string タグ/非 string タグの両方を既に処理済み")
        }
        (_, value) => value.as_f64(),
    };

    Ok(ConvertedValue::Numeric(data_type, value))
}

/// [`execute_write_batch`] の事前ゲート all-or-nothing フェーズ1件分:
/// [`resolve_write_target`](gate 1〜4・値型 present)→ [`convert_value`]
/// (gate 7・型対称性)→ 数値レンジ検査(gate 7・[`validate_numeric_range`])
/// の順に通す。バッチは単票と違い gate 5/6 より**前**にこの3つを済ませて
/// よい(§3.3、[`resolve_write_target`]のdoc comment参照)。**副作用は一切
/// 無い**(`tag_row` はここでは読まない - gate 8 commit の直前で読む、単票
/// と同じ位置)。
///
/// 2026-09-05 実機検証で発覚した不具合の是正: 当初は `convert_value`(型
/// 対称性のみ・レンジは見ない)しかここに含めておらず、レンジ外の値が
/// この事前ゲートをすり抜けて commit フェーズ([`build_plc_write_item`]
/// 側のレンジ検査)まで届いていた。commit は entry 毎に順次実行するため、
/// レンジ外の1件だけがそこで拒否され、他の有効なエントリは書き込み済み
/// という**部分適用**が実機で確認された(i16 タグ3本中1本に範囲外値
/// 99999 を混ぜた例で applied=2)。§3.3 が要求する「1件でも NG なら無書込」
/// を満たすには、レンジ検査までこの事前ゲートで完結させる必要がある
/// ([`ConvertedValue::Str`] はレンジ検査の対象外なのでスキップする)。
struct PreparedWrite {
    conn: Option<banto_tags::PlcConnection>,
    entry: crate::hub::TagEntry,
    tag_id: i64,
    /// T20 ①a: 数値/bit タグは `Numeric`、string タグは `Str`
    /// ([`ConvertedValue`]のdoc comment参照)。
    value: ConvertedValue,
    tag_name: String,
    /// #363: 監査 `detail` に載せる書き込み先の種別
    /// ([`ResolvedWrite::target`] からそのまま持ち越す)。
    target: Option<WriteTarget>,
}

async fn prepare_batch_entry(
    deps: &WriteDeps<'_>,
    collection_mode: Option<RunMode>,
    tag: &str,
    requested: Option<RequestedValue>,
) -> Result<PreparedWrite, WriteRejection> {
    let resolved = resolve_write_target(deps, collection_mode, tag, requested).await?;
    let value = convert_value(&resolved.entry, resolved.requested)?;
    // T20 バッチ事前ゲートで gate 7 のレンジ検査まで完了させる(上の doc
    // comment参照)。単票 execute_write はこれまでどおり
    // build_plc_write_item 側でレンジ検査する位置を保つ - ③a で確定した
    // 「write_control off の 503 が型/範囲の 422 より優先」という単票の
    // ゲート順を壊さないため、ここには足さない。
    if let ConvertedValue::Numeric(data_type, x) = &value {
        validate_numeric_range(*data_type, *x).map_err(WriteRejection::ValueOutOfRange)?;
    }
    Ok(PreparedWrite {
        conn: resolved.conn,
        entry: resolved.entry,
        tag_id: resolved.tag_id,
        value,
        tag_name: resolved.tag_name,
        target: resolved.target,
    })
}

/// #711(2026-10-29 オーナー決定): 定義上の拒否(catalog に無い・書込み不可・
/// タグ無効)を書込み監査へ `rejected` として残す。以前は「監査不要」として
/// 残していなかった。同じ(キー, タグ, 理由)は窓の中で 1 行にまとまる
/// ([`WriteAuditService::record_rejection`])。監査の書込みに失敗しても
/// 応答は変えない(ログのみ)。ほかの拒否理由(値の型・範囲・受付 off など)
/// は対象外。
fn gate_rejection_reason(rejection: &WriteRejection) -> Option<WriteRejectionReason> {
    match rejection {
        WriteRejection::NotFound => Some(WriteRejectionReason::NotFound),
        WriteRejection::NotWritable => Some(WriteRejectionReason::NotWritable),
        WriteRejection::TagDisabled => Some(WriteRejectionReason::TagDisabled),
        _ => None,
    }
}

async fn record_gate_rejection(
    deps: &WriteDeps<'_>,
    principal: WritePrincipal<'_>,
    tag: &str,
    rejection: &WriteRejection,
    meta: &WriteMeta,
) {
    if let Some(reason) = gate_rejection_reason(rejection) {
        let tag_id = rejection_tag_id(&deps.manager.tag_map(), tag);
        match principal {
            WritePrincipal::ApiKey { ctx, channel } => deps.write_audit.record_rejection_claimed(
                rejecting_key(ctx, channel),
                tag_id,
                tag,
                reason,
                &meta.claim(),
            ),
            WritePrincipal::AdminUi { .. } => {
                insert_admin_ui_rejection(deps, principal, tag_id, tag, reason, &meta.claim()).await
            }
        }
    }
}

/// #1280: 管理 UI の定義上の拒否を 1 件の `rejected` 行として残す(拒否の表は API キーで
/// まとめるので通さない。[`WritePrincipal`] の doc)。`detail` は拒否の表の 1 件の行と
/// 同じく理由のコードだけ。監査の書込みに失敗しても応答は変えない(ログのみ)。
async fn insert_admin_ui_rejection(
    deps: &WriteDeps<'_>,
    principal: WritePrincipal<'_>,
    tag_id: i64,
    tag: &str,
    reason: WriteRejectionReason,
    claim: &AuditClaim,
) {
    let row = WriteAuditRow::new(
        principal.audit(),
        tag_id,
        tag,
        WriteAuditAction::Write,
        WriteAuditResult::Rejected,
    )
    .with_claim(claim)
    .with_detail(reason.as_str());
    if let Err(err) = deps.write_audit.insert_row(&row).await {
        eprintln!("banto-hub: 書き込み監査(rejected、管理画面)の記録に失敗しました: {err}");
    }
}

/// スコープ外(`missing_write_scope`)の拒否を残す。判定は各入口(REST・gRPC・
/// MCP)にあるので、入口がここを呼ぶ。`write:{タグ}` を持たないキーの要求
/// なので、タグは catalog に無いかもしれない(その場合 `tag_id` は 0)。
/// async ではなく、DB にも触れない(拒否の表に足すだけ。`crate::write_audit`)。
pub fn record_missing_write_scope(
    manager: &CollectorManager,
    write_audit: &WriteAuditService,
    ctx: &ApiKeyContext,
    channel: ExternalChannel,
    tag: &str,
    meta: &WriteMeta,
) {
    let map = manager.tag_map();
    write_audit.record_rejection_claimed(
        rejecting_key(ctx, channel),
        rejection_tag_id(&map, tag),
        tag,
        WriteRejectionReason::MissingWriteScope,
        &meta.claim(),
    );
}

/// [`record_missing_write_scope`] のバッチ版。`tag_map()` は 1 回だけ取り、拒否の表は
/// 1 回だけ lock して全件を足す(#945 の総点検)。
pub fn record_missing_write_scopes<S: AsRef<str>>(
    manager: &CollectorManager,
    write_audit: &WriteAuditService,
    ctx: &ApiKeyContext,
    channel: ExternalChannel,
    tags: &[S],
) {
    let map = manager.tag_map();
    write_audit.record_rejections(
        rejecting_key(ctx, channel),
        tags.iter().map(|tag| {
            let tag = tag.as_ref();
            (
                rejection_tag_id(&map, tag),
                tag,
                WriteRejectionReason::MissingWriteScope,
            )
        }),
    );
}

fn rejecting_key(ctx: &ApiKeyContext, channel: ExternalChannel) -> RejectingKey<'_> {
    RejectingKey {
        id: ctx.id,
        name: &ctx.name,
        prefix: &ctx.prefix,
        channel,
    }
}

/// 拒否の監査の `tag_id`(catalog に無ければ 0)。
fn rejection_tag_id(map: &TagMap, tag: &str) -> i64 {
    map.get(tag).map(|entry| entry.ids.2).unwrap_or(0)
}

/// 書き込みゲート1〜8の本体(このモジュールの doc comment 参照)。
///
/// T20-3a(docs/hub/banto-hub-t20-design.md §3.3)でゲート1〜4・値型 present を
/// [`resolve_write_target`] へ、gate 7 を [`convert_value`] へ抽出した -
/// この関数自身は「collection-running チェック → [`resolve_write_target`]
/// → gate 5 → gate 6 → [`convert_value`](元の gate 7 の位置)→ `tag_row`
/// 読み込み(元の位置)→ gate 8」という**リファクタ前と一言一句同じ順序**
/// を骨組みとして持つ。**外部から見える挙動(ゲート順・監査行・レート
/// 制限・エラーコード・422/503 の優先順位)はリファクタ前と完全に一致
/// する**(2026-09-05 監査対応 - 初版は gate 7 を gate 5/6 より前に出して
/// しまい、「write_control off ＋ 型不一致の値」が 503 でなく 422 に変わる
/// 回帰があったため、この関数だけは元の直列実装と同じ呼び出し順に戻した。
/// [`resolve_write_target`]のdoc comment参照)。
///
/// `requested`: 呼び出し元が transport 固有の表現(REST の JSON `v`、gRPC の
/// `oneof num|bool`)から正規化した [`RequestedValue`]。詳細は
/// [`resolve_write_target`]のdoc comment参照。
pub async fn execute_write(
    deps: &WriteDeps<'_>,
    principal: WritePrincipal<'_>,
    tag: &str,
    requested: Option<RequestedValue>,
    meta: &WriteMeta,
) -> WriteOutcome {
    let mut audit_id = None;
    let result = execute_write_gated(deps, principal, tag, requested, meta, &mut audit_id).await;
    WriteOutcome { audit_id, result }
}

/// [`execute_write`] の本体。監査の行(`insert_pending`)を作ったら `audit_id` に入れる
/// (失敗で返るときも、呼び出し側が応答へ載せられるように)。
async fn execute_write_gated(
    deps: &WriteDeps<'_>,
    principal: WritePrincipal<'_>,
    tag: &str,
    requested: Option<RequestedValue>,
    meta: &WriteMeta,
    audit_id_out: &mut Option<i64>,
) -> Result<WriteOk, WriteRejection> {
    let claim = meta.claim();
    // #1502 段 1b(PR #1524 のレビュー P2): 生存信号の状態は、この書込みを**始めたとき**の
    // 書込み先の世代にひも付ける。運転の状態・catalog を読むより前に読むので、途中で
    // 切り替わったら古い世代の結果になり、切り替えの後の状態を書き換えない(安全側)。
    let heartbeat_generation = deps.manager.write_target_epoch();
    let collection_mode = if let Some(controller) = deps.collection_controller {
        let status = controller.status();
        let state = status.state;
        if state != CollectionState::Running {
            return Err(WriteRejection::CollectionNotRunning(state));
        }
        Some(status.mode)
    } else {
        None
    };

    let mut resolved = match resolve_write_target(deps, collection_mode, tag, requested).await {
        Ok(resolved) => resolved,
        Err(rejection) => {
            record_gate_rejection(deps, principal, tag, &rejection, meta).await;
            return Err(rejection);
        }
    };

    // #1280: 管理 UI の経路だけ、送るのに使う一組を一度だけ読んで照合する(このモジュールの
    // doc「管理 UI の書き込み」)。外部の口は `None` のまま、以下は今までと同じ。
    let verified = match principal {
        WritePrincipal::ApiKey { .. } => None,
        WritePrincipal::AdminUi {
            expected_target, ..
        } => {
            let set = read_write_set(deps.manager, resolved.tag_id, collection_mode).await?;
            // PR #1381 のレビュー P2: 関門 1〜4 は catalog の項目で見た。DB の一組がそれと
            // 揃っていなければ(DB の commit の後で catalog への反映を待っている間など)、
            // 実効の可否も接続も catalog とずれ得るので送らない。
            if !set.matches_catalog(&resolved.entry) {
                insert_admin_ui_rejection(
                    deps,
                    principal,
                    resolved.tag_id,
                    &resolved.tag_name,
                    WriteRejectionReason::WriteTargetChanged,
                    &claim,
                )
                .await;
                return Err(WriteRejection::WriteTargetChanged(
                    SETTINGS_NOT_APPLIED_DETAIL.to_string(),
                ));
            }
            // 揃っていれば、DB の一組で見た関門 1〜3 は catalog で見たものと同じ。プロトコル
            // (関門 4)だけは、送るのに使うこの接続の行で見直す。
            if set
                .conn
                .as_ref()
                .is_some_and(|conn| !deps.manager.sessions().is_broker_managed(&conn.protocol))
            {
                return Err(WriteRejection::UnsupportedProtocol);
            }
            if set.identifier() != expected_target {
                insert_admin_ui_rejection(
                    deps,
                    principal,
                    resolved.tag_id,
                    &resolved.tag_name,
                    WriteRejectionReason::WriteTargetChanged,
                    &claim,
                )
                .await;
                return Err(WriteRejection::WriteTargetChanged(
                    WRITE_TARGET_CHANGED_DETAIL.to_string(),
                ));
            }
            // 照合した一組を、この後の値変換・組み立てに使う(catalog の値は使わない)。
            resolved.entry.address = set.tag_row.address.clone();
            resolved.entry.data_type = set.tag_row.data_type.clone();
            resolved.target = set.target;
            resolved.conn = set.conn.clone();
            Some(set)
        }
    };

    // gate 5: 書き込み受付(WriteControl)が off。gate 7(値変換)より**前**
    // - 元実装と同じ順序(このモジュールの上のdoc comment参照)。監査の
    // `value_requested` は gate 7 未適用の生値(`RequestedValue::as_audit_value`
    // - 文字列は NULL、このモジュールの doc comment 「気づいた設計上の
    // 問題」参照)。
    if !deps.write_control.is_enabled() {
        let row = WriteAuditRow::new(
            principal.audit(),
            resolved.tag_id,
            resolved.tag_name.clone(),
            WriteAuditAction::Write,
            WriteAuditResult::SuppressedDisabled,
        )
        .with_value_requested_opt(resolved.requested.as_audit_value())
        .with_value_requested_text(resolved.requested.as_audit_text())
        .with_claim(&claim);
        if let Err(err) = deps.write_audit.insert_row(&row).await {
            eprintln!("banto-hub: 書き込み監査(suppressed_disabled)の記録に失敗しました: {err}");
        }
        return Err(WriteRejection::WritesDisabled);
    }

    // #1502 段 1b(docs/hub/hub-heartbeat-write-design.md §3.2・§4): 生存信号のタグへの
    // API キーの単発の書込みだけを生存信号として扱う。管理 UI の書込み(と、ここを通らない
    // まとめ書き)は生存信号のタグでも通常の書込み。`Some` は書き手の API キー。
    let heartbeat_writer = match principal {
        WritePrincipal::ApiKey { ctx, .. } if resolved.entry.heartbeat => Some(ctx),
        _ => None,
    };

    // gate 6: レート制限(peek のみ - 実際の消費は gate 7 通過後)。
    // gate 7 より**前** - 元実装と同じ順序。
    //
    // #1502 段 1b(§5): 生存信号は通常の窓に数えず(peek も record もしない)、専用の上限
    // (タグごとに 1 秒で 2 回)で、確かめと枠の確保を 1 つのロックの中で行う。取った枠は
    // この後の関門で断っても返さない。超えたときの扱い(429・`trip`・`rate_limit_tripped`)は
    // 通常と同じ下の分岐。
    let now = Instant::now();
    let would_exceed = if heartbeat_writer.is_some() {
        !deps.write_audit.heartbeats().try_reserve(resolved.tag_id)
    } else {
        let mut limiter = deps.rate_limiter.lock().await;
        limiter.would_exceed(resolved.tag_id, now)
    };
    if would_exceed {
        // #1280(§6): 管理 UI の書き込みは止める API キーが無い。`trip` を呼ばず、
        // `rate_limit_tripped` の行も残さない(`suppressed_rate_limited` の行だけ)。
        let WritePrincipal::ApiKey { ctx, .. } = principal else {
            let row = WriteAuditRow::new(
                principal.audit(),
                resolved.tag_id,
                resolved.tag_name.clone(),
                WriteAuditAction::Write,
                WriteAuditResult::SuppressedRateLimited,
            )
            .with_value_requested_opt(resolved.requested.as_audit_value())
            .with_value_requested_text(resolved.requested.as_audit_text())
            .with_claim(&claim)
            .with_detail(ADMIN_UI_RATE_LIMITED_DETAIL);
            if let Err(err) = deps.write_audit.insert_row(&row).await {
                eprintln!(
                    "banto-hub: 書き込み監査(suppressed_rate_limited、管理画面)の記録に失敗しました: {err}"
                );
            }
            return Err(WriteRejection::RateLimited);
        };
        let trip_result = deps.api_keys.trip(ctx.id).await;
        let detail = match trip_result {
            Ok(_) => "レート制限を超過したため API キーをトリップしました".to_string(),
            Err(err) => {
                format!("レート制限を超過しましたが、API キーのトリップに失敗しました: {err}")
            }
        };
        let row = WriteAuditRow::new(
            principal.audit(),
            resolved.tag_id,
            resolved.tag_name.clone(),
            WriteAuditAction::RateLimitTripped,
            WriteAuditResult::SuppressedRateLimited,
        )
        .with_value_requested_opt(resolved.requested.as_audit_value())
        .with_value_requested_text(resolved.requested.as_audit_text())
        .with_claim(&claim)
        .with_detail(detail);
        if let Err(err) = deps.write_audit.insert_row(&row).await {
            eprintln!("banto-hub: 書き込み監査(rate_limit_tripped)の記録に失敗しました: {err}");
        }
        // collect_events には書かない(T2-4 の設計判断、`crate::rest`の
        // 元コメント参照) - 管理 UI 向けの SSE のみで通知する。
        let _ = deps.events.send(ServerEvent::Notice {
            level: "warning".to_string(),
            message: format!(
                "書き込みレート制限を超過したため API キー '{}' をトリップしました(タグ: {tag})",
                ctx.name
            ),
        });
        let _ = deps.events.send(ServerEvent::ResourceChanged {
            resource: "api_keys".to_string(),
        });
        return Err(WriteRejection::RateLimited);
    }

    // gate 7: 値変換(元の位置 - gate 5/6 の後)。
    let converted = convert_value(&resolved.entry, resolved.requested)?;

    // tag_row の読み込みも元の位置(gate 7 の後・gate 8 の前)に戻す。#1280: 管理 UI は
    // 照合したタグの行をそのまま使い、読み直さない。
    //
    // #1502 段 1b(PR #1524 のレビュー P2、docs/hub/hub-heartbeat-write-design.md §6.1):
    // 生存信号も管理 UI と同じ規則で送る。送るのに使う一組([`read_write_set`]、DB の 1 つの
    // 読み取り)を一度だけ読み、(1) catalog の項目(関門と番地・型・模擬を catalog から読んだ)が
    // その一組と揃っていること([`WriteSet::matches_heartbeat_catalog`])、(2) 生きている broker の
    // セッションがその接続の行の指紋で始まったこと(broker が送る前に比べる)を求め、揃って
    // いれば送るのに使う残り(接続の行・スケーリング・文字列の長さと符号化)もその一組から取る。
    // 状態をひも付ける書込み先([`heartbeat_target_id`])も同じ一組から作るので、「成功」は
    // いつも実際に送った先のもの。揃っていなければ送らず、その書込み先の失敗
    // (`write_target_changed`)として数える(設定の反映に失敗して前の catalog・セッションに
    // 戻ったときなど)。通常の API キーの書込みは今までどおり照合しない。
    let mut heartbeat_not_applied = false;
    let (tag_row, expected_target, heartbeat_identity) = match verified {
        Some(set) => {
            let expected = set.connection_fingerprint();
            (set.tag_row, expected, None)
        }
        None if heartbeat_writer.is_some() => {
            let set = read_write_set(deps.manager, resolved.tag_id, collection_mode).await?;
            heartbeat_not_applied = !set.matches_heartbeat_catalog(&resolved.entry);
            let identity = heartbeat_target_id(
                set.conn.as_ref(),
                &set.tag_row,
                set.target,
                set.all_simulation,
                heartbeat_generation,
            );
            let expected = set.connection_fingerprint();
            resolved.target = set.target;
            resolved.conn = set.conn;
            (set.tag_row, expected, Some(identity))
        }
        None => {
            let tag_row = deps
                .manager
                .tags()
                .get(resolved.tag_id)
                .await
                .map_err(map_registry_error)?;
            (tag_row, None, None)
        }
    };

    // gate 8: log-before-write(PLC/internal 共通 - 実行前に必ず監査行を
    // 先に作る、§6-3)。T20 ①a: 文字列書き込みは `value_requested` を NULL
    // にする(`ConvertedValue::as_audit_value`のdoc comment参照 - このモジュール
    // の doc comment 「気づいた設計上の問題」にも既知の限界として記載)。
    //
    // #1502 段 1b(§4.2): 生存信号は書く前の行を作らない(成功の行を残さないので)。
    // 書いた後に、節目か失敗のときだけ 1 行を足す(下の `record_heartbeat_outcome`)。
    // 通常の窓の record もしない(§5)。
    let audit_id = if heartbeat_writer.is_some() {
        None
    } else {
        let pending_row = WriteAuditRow::new(
            principal.audit(),
            resolved.tag_id,
            resolved.tag_name.clone(),
            WriteAuditAction::Write,
            WriteAuditResult::Ok,
        )
        .with_value_requested_opt(converted.as_audit_value())
        .with_value_requested_text(converted.as_audit_text())
        .with_claim(&claim);
        let audit_id = match deps.write_audit.insert_pending(&pending_row).await {
            Ok(id) => id,
            Err(err) => {
                eprintln!("banto-hub: 書き込み監査(log-before-write)の記録に失敗しました: {err}");
                return Err(WriteRejection::AuditWriteFailed);
            }
        };
        *audit_id_out = Some(audit_id);

        // record はゲート通過後・物理書き込み前(§6 実装指示、
        // `crate::write_rate` のモジュール doc comment 参照)。
        {
            let mut limiter = deps.rate_limiter.lock().await;
            limiter.record(resolved.tag_id, now);
        }
        Some(audit_id)
    };

    // #1280 の試験だけの差し込み口(照合の後・送る前に変更を挟む)。製品のビルドには無い。
    #[cfg(test)]
    if matches!(principal, WritePrincipal::AdminUi { .. }) {
        if let Some(key) = meta.correlation_id() {
            test_hooks::after_verify(key).await;
        }
    }

    // T20 ①a(案A): string は常に PLC タグ([`ConvertedValue`]のdoc comment
    // 参照)なので internal 分岐には絶対に来ない - 到達したら防御的に
    // `Internal` を返す(banto-tags の登録時検証が緩んだ場合の保険)。
    //
    // #898: internal タグと防御的な拒否は broker を通らないので `failed`
    // (`From<WriteRejection>`)。PLC タグだけが `uncertain` になりうる。
    let outcome: Result<(), PlcWriteFailure> = match &converted {
        // #1502 段 1b: catalog と DB の一組が揃っていない生存信号は送らない(上の照合)。
        _ if heartbeat_not_applied => Err(PlcWriteFailure {
            rejection: WriteRejection::WriteTargetChanged(SETTINGS_NOT_APPLIED_DETAIL.to_string()),
            audit: WriteAuditResult::Failed,
        }),
        ConvertedValue::Numeric(data_type, value) => {
            if let Some(conn) = &resolved.conn {
                write_plc_tag(
                    deps,
                    conn,
                    &resolved.entry,
                    *data_type,
                    &tag_row,
                    *value,
                    expected_target.as_ref(),
                )
                .await
            } else {
                write_internal_tag(
                    deps,
                    &resolved.entry,
                    resolved.tag_id,
                    *data_type,
                    tag_row.retain,
                    *value,
                )
                .await
                .map_err(PlcWriteFailure::from)
            }
        }
        ConvertedValue::Str(text) => match &resolved.conn {
            Some(conn) => {
                write_plc_string_tag(
                    deps,
                    conn,
                    &resolved.entry,
                    &tag_row,
                    text,
                    expected_target.as_ref(),
                )
                .await
            }
            None => Err(WriteRejection::Internal(
                "internal タグへの文字列書き込みが解決されました(想定外)".to_string(),
            )
            .into()),
        },
    };

    let final_result = match &outcome {
        Ok(()) => WriteAuditResult::Ok,
        Err(failure) => failure.audit,
    };
    let outcome = outcome.map_err(|failure| failure.rejection);
    // T8-2 (docs/hub/tag-server-design.md §6.1, 2026-08-06): carry the
    // rejection's detail (e.g. `PlcWriteError::BitWriteVerificationFailed`'s,
    // i.e. `ItemError::VerificationFailed` - audited as `uncertain`, #902:
    // 「書き戻し競合の可能性があります」for a T8 RMW confirmation-read
    // mismatch) into the confirmed audit row, reusing exactly the same
    // `WriteRejection::detail()` the REST/gRPC response bodies already show
    // the caller - so the write_audit record and the failed response always
    // agree on why. `Ok(())` has no detail (`None`), matching every other
    // successful write's audit row before this change.
    //
    // #363: the detail also carries `target` (simulator/plc) for a PLC tag -
    // see `write_target_detail`. A successful simulated write therefore
    // leaves `{"target":"simulator"}` behind rather than a NULL detail.
    let failure_detail = outcome.as_ref().err().and_then(WriteRejection::detail);
    match (audit_id, heartbeat_writer.zip(heartbeat_identity)) {
        (Some(audit_id), _) => {
            let detail = write_target_detail(resolved.target, failure_detail.as_deref());
            if let Err(err) = deps
                .write_audit
                .set_result(audit_id, final_result, detail.as_deref())
                .await
            {
                eprintln!("banto-hub: 書き込み監査の確定に失敗しました: {err}");
            }
        }
        (None, Some((ctx, identity))) => {
            *audit_id_out = record_heartbeat_outcome(
                deps,
                principal,
                ctx,
                HeartbeatTarget {
                    tag_id: resolved.tag_id,
                    tag_name: &resolved.tag_name,
                    target: resolved.target,
                    identity,
                },
                &converted,
                &claim,
                final_result,
                failure_detail.as_deref(),
            )
            .await;
        }
        // 書く前の行を作らないのは生存信号だけ(通常の書込みは必ず `Some`)。
        (None, None) => {}
    }

    outcome.map(|()| WriteOk {
        tag: resolved.tag_name,
        target: resolved.target.map(WriteTarget::as_str),
    })
}

/// 1エントリぶんのバッチ書き込み結果([`execute_write_batch`]の要素)。
/// `tag` は呼び出し元がそのままエコーバックできるよう外部名を持つ
/// ([`WriteOk`]と同じ理由)。
#[derive(Debug, Clone, PartialEq)]
pub struct BatchEntryOutcome {
    pub tag: String,
    pub result: Result<(), WriteRejection>,
}

/// レシピ一括書き込み(T20-3a、docs/hub/banto-hub-t20-design.md §3.3、
/// 2026-09-04 オーナー承認)の本体。**単票 [`execute_write`] とゲート実装を
/// 共有する**([`resolve_write_target`]・[`convert_value`])- ゲートを
/// 迂回しない(設計 §3.7)。
///
/// ## 契約(オーナー承認、勝手に変えない)
///
/// 0. **重複タグは全体拒否**(2026-09-05 監査対応): 同じバッチ内に同じ
///    外部名が2回以上現れたら、DB へは一切触れずに全エントリを拒否する
///    ([`WriteRejection::DuplicateTagInBatch`])。レシピで同一タグに2つの
///    値を書くのは曖昧(どちらが最終値か不定)なユーザー誤りであり、かつ
///    これを禁止すると「1バッチ内で同じタグの `record` が複数回起きる」
///    ケースが構造的に無くなるため、gate 6(レート制限)peek の粒度問題
///    (後述)も解消される。
/// 1. **collection-running チェックは1回**(バッチ全体で)。停止中なら
///    全エントリを [`WriteRejection::CollectionNotRunning`] にして返す -
///    1件も書かない。
/// 2. **事前ゲートは all-or-nothing**: 全エントリに
///    [`resolve_write_target`](gate 1〜4・値型 present)→ [`convert_value`]
///    (gate 7)を通す(バッチは単票と違い、この2つを gate 5/6 より前に
///    行ってよい - [`resolve_write_target`]のdoc comment参照)。**1件でも
///    Err なら、実書き込みを一切せず**(監査 insert も broker 呼び出しも
///    発生しない)、Err だったエントリはその [`WriteRejection`]、そうで
///    なかったエントリは [`WriteRejection::BatchAborted`] として返す -
///    「事前検証は all-or-nothing」の結果を呼び出し元(REST/MCP)が
///    「全体 NG・無書込」と表現できるようにするための専用バリアント。
/// 3. **gate 5(write_control off)は全エントリで1回だけ判定**: off なら
///    全エントリを拒否する。各エントリに単票と同じ流儀で
///    `suppressed_disabled` 監査行を残す(1件も PLC へ書かない)。
/// 4. **gate 6(レート制限)は全エントリを先に peek**(peek だけ、この時点
///    では `record` しない): 1件でも would_exceed なら API キーを1回だけ
///    trip し、**全エントリを拒否**する(would_exceed だった当該エントリ
///    にのみ `rate_limit_tripped` 監査行を残す - 単票が「その1件が
///    トリップの原因になった」ときだけ監査するのと同じ意味論をバッチへ
///    一般化した)。項目0の重複禁止によりバッチ内で同じ tag_id が複数回
///    peek されることは無いので、この peek は単票の逐次呼び出しと同じ
///    精度を保つ。
/// 5. **gate 8(commit)は同一接続=1ジョブ、`record` は per-entry**:
///    `tag_row` の読み込みは単票と同じ位置(gate 7 の後・commit 直前)で
///    エントリ毎に行う。**`record` も単票と同じタイミング** - 各エントリの
///    `insert_pending` 監査が成功した**直後**(物理書き込みを試みる**前**)
///    に、そのエントリの分だけ `record` する(2026-09-05 監査対応: 以前は
///    commit フェーズに入る前に全エントリをまとめて record していたが、
///    `insert_pending` 失敗や(PLC タグの場合)`tag_row` 読み込み失敗・
///    [`build_plc_write_item`] の拒否で実際には書き込みを試みない
///    エントリまで消費してしまう false rate limiting だった -
///    `crate::write_rate` の「record は実際に試みた書き込みのみ消費する」
///    契約に反していたため是正した)。internal タグは単票と同じ
///    `write_internal_tag` を1件ずつ、PLC タグは接続 id ごとにグルーピング
///    し、グループ内で `insert_pending` 成功のたびに record したエントリ
///    だけを集めて [`build_plc_write_item`] で組み立てた
///    `Vec<WriteItem>` を `BrokerHandle::write` へ**1回**渡す →
///    返ってきた `Vec<Result<(), ItemError>>`(入力順)を各エントリへ割り当てて
///    `set_result` で確定する。broker セッションが無い接続は、そのグループ
///    の全エントリを単票と同じ fail-closed(`WriteFailed`)にする(この
///    エントリ達はすでに record 済み - 単票が broker 呼び出し失敗時も
///    record 済みのまま戻すのと同じ)。
/// 6. **per-entry 結果を入力順で返す**。
///
/// 管理 UI の書き込みは単票([`execute_write`])だけ。一括は書き込み先の照合をしないので、
/// API キーだけを受ける(#1280)。
pub async fn execute_write_batch(
    deps: &WriteDeps<'_>,
    ctx: &ApiKeyContext,
    channel: ExternalChannel,
    entries: Vec<(String, Option<RequestedValue>)>,
) -> Vec<BatchEntryOutcome> {
    // -1. 件数上限(#954、多層防御)。transport の入口検査(REST/MCP)を通った後は
    // 到達しないはずだが、他の呼び出し元が増えても DB・監査・レート制限に
    // 一切触れずに全件を断る。
    if entries.len() > MAX_BATCH_WRITE_ENTRIES {
        return entries
            .into_iter()
            .map(|(tag, _)| BatchEntryOutcome {
                tag,
                result: Err(WriteRejection::BatchTooLarge),
            })
            .collect();
    }

    // 0. 重複タグ検出(2026-09-05 監査対応、このモジュール doc comment
    // 「契約」の0番参照)。DB にもレート制限にも一切触れない、最も安価な
    // 事前ゲート - 同じ外部名が2回以上現れたら全エントリを拒否する。
    // 重複していたタグには理由を特定できる
    // [`WriteRejection::DuplicateTagInBatch`]、それ以外は
    // [`WriteRejection::BatchAborted`](項目2の all-or-nothing と同じ表現)。
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    // Owned (not borrowed) so it does not keep `entries` borrowed once we
    // need to move it in the `return` below.
    let mut duplicated: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (tag, _) in &entries {
        if !seen.insert(tag.as_str()) {
            duplicated.insert(tag.clone());
        }
    }
    if !duplicated.is_empty() {
        return entries
            .into_iter()
            .map(|(tag, _)| {
                let result = if duplicated.contains(&tag) {
                    Err(WriteRejection::DuplicateTagInBatch(tag.clone()))
                } else {
                    Err(WriteRejection::BatchAborted)
                };
                BatchEntryOutcome { tag, result }
            })
            .collect();
    }

    // 1. collection-running チェック(バッチ全体で1回)。
    let collection_mode = if let Some(controller) = deps.collection_controller {
        let status = controller.status();
        let state = status.state;
        if state != CollectionState::Running {
            return entries
                .into_iter()
                .map(|(tag, _)| BatchEntryOutcome {
                    tag,
                    result: Err(WriteRejection::CollectionNotRunning(state)),
                })
                .collect();
        }
        Some(status.mode)
    } else {
        None
    };

    // 2. 事前ゲート all-or-nothing: 全エントリを prepare_batch_entry
    // (resolve_write_target → convert_value)へ通す。
    let mut prepare_results = Vec::with_capacity(entries.len());
    let mut rejected = Vec::new();
    for (tag, requested) in &entries {
        let prepared = prepare_batch_entry(deps, collection_mode, tag, requested.clone()).await;
        if let Err(rejection) = &prepared {
            if let Some(reason) = gate_rejection_reason(rejection) {
                rejected.push((tag.as_str(), reason));
            }
        }
        prepare_results.push(prepared);
    }
    // 拒否の監査は、`tag_map()` を 1 回だけ取り、表を 1 回だけ lock して全件を足す
    // (DB を待たない。#945 の総点検)。
    if !rejected.is_empty() {
        let map = deps.manager.tag_map();
        deps.write_audit.record_rejections(
            rejecting_key(ctx, channel),
            rejected
                .iter()
                .map(|&(tag, reason)| (rejection_tag_id(&map, tag), tag, reason)),
        );
    }

    if prepare_results.iter().any(Result::is_err) {
        // 1件でも NG なら実書き込みを一切しない - 書込みの監査行も broker 呼び出し
        // もまだ発生していない(prepare_batch_entry は副作用が無い)ので、
        // ここで返すだけで「1件も書かない」が成立する。
        return entries
            .into_iter()
            .zip(prepare_results)
            .map(|((tag, _), prepared)| {
                let result = match prepared {
                    Err(rejection) => Err(rejection),
                    Ok(_) => Err(WriteRejection::BatchAborted),
                };
                BatchEntryOutcome { tag, result }
            })
            .collect();
    }
    let prepared: Vec<PreparedWrite> = prepare_results
        .into_iter()
        .map(|r| r.expect("checked above: no Err remains"))
        .collect();

    // 3. gate 5: write_control off なら全エントリ拒否(単票と同じ監査行)。
    if !deps.write_control.is_enabled() {
        for p in &prepared {
            let row = WriteAuditRow::new(
                AuditPrincipal::api_key(channel, ctx.id, ctx.name.clone(), ctx.prefix.clone()),
                p.tag_id,
                p.tag_name.clone(),
                WriteAuditAction::Write,
                WriteAuditResult::SuppressedDisabled,
            )
            .with_value_requested_opt(p.value.as_audit_value())
            .with_value_requested_text(p.value.as_audit_text());
            if let Err(err) = deps.write_audit.insert_row(&row).await {
                eprintln!(
                    "banto-hub: 書き込み監査(suppressed_disabled、バッチ)の記録に失敗しました: {err}"
                );
            }
        }
        return prepared
            .into_iter()
            .map(|p| BatchEntryOutcome {
                tag: p.tag_name,
                result: Err(WriteRejection::WritesDisabled),
            })
            .collect();
    }

    // 4. gate 6: 全エントリの tag を先に peek する(record はまだしない)。
    let now = Instant::now();
    let exceeded: Vec<bool> = {
        let mut limiter = deps.rate_limiter.lock().await;
        prepared
            .iter()
            .map(|p| limiter.would_exceed(p.tag_id, now))
            .collect()
    };
    if exceeded.iter().any(|&x| x) {
        let trip_result = deps.api_keys.trip(ctx.id).await;
        let detail = match trip_result {
            Ok(_) => "レート制限を超過したため API キーをトリップしました".to_string(),
            Err(err) => {
                format!("レート制限を超過しましたが、API キーのトリップに失敗しました: {err}")
            }
        };
        for (p, &was_exceeded) in prepared.iter().zip(&exceeded) {
            if !was_exceeded {
                continue;
            }
            let row = WriteAuditRow::new(
                AuditPrincipal::api_key(channel, ctx.id, ctx.name.clone(), ctx.prefix.clone()),
                p.tag_id,
                p.tag_name.clone(),
                WriteAuditAction::RateLimitTripped,
                WriteAuditResult::SuppressedRateLimited,
            )
            .with_value_requested_opt(p.value.as_audit_value())
            .with_value_requested_text(p.value.as_audit_text())
            .with_detail(detail.clone());
            if let Err(err) = deps.write_audit.insert_row(&row).await {
                eprintln!(
                    "banto-hub: 書き込み監査(rate_limit_tripped、バッチ)の記録に失敗しました: {err}"
                );
            }
        }
        let _ = deps.events.send(ServerEvent::Notice {
            level: "warning".to_string(),
            message: format!(
                "書き込みレート制限を超過したため API キー '{}' をトリップしました(バッチ書き込み)",
                ctx.name
            ),
        });
        let _ = deps.events.send(ServerEvent::ResourceChanged {
            resource: "api_keys".to_string(),
        });
        return prepared
            .into_iter()
            .map(|p| BatchEntryOutcome {
                tag: p.tag_name,
                result: Err(WriteRejection::RateLimited),
            })
            .collect();
    }
    // 全件 peek OK。**record はここではまだ行わない**(2026-09-05 監査
    // 対応) - 以前はここで全エントリをまとめて record していたが、commit
    // フェーズで実際には書き込みを試みずに終わるエントリ(`tag_row` 読み
    // 込み失敗・`insert_pending` 失敗・[`build_plc_write_item`] の拒否)
    // まで消費してしまう false rate limiting だった。record は単票と同じ
    // タイミング(各エントリの `insert_pending` 成功直後・物理書き込みの
    // 直前)で、commit ループ内から per-entry に呼ぶ(このモジュール doc
    // comment「契約」の5番参照)。

    // 5. gate 8 commit: internal は1件ずつ、PLC は接続 id ごとにグルーピング。
    let mut outcomes: Vec<Option<BatchEntryOutcome>> = vec![None; prepared.len()];
    let mut plc_groups: HashMap<i64, Vec<usize>> = HashMap::new();
    let mut internal_indices: Vec<usize> = Vec::new();
    for (i, p) in prepared.iter().enumerate() {
        match &p.conn {
            Some(conn) => plc_groups.entry(conn.id).or_default().push(i),
            None => internal_indices.push(i),
        }
    }

    for i in internal_indices {
        let p = &prepared[i];
        // tag_row の読み込みは単票と同じ位置(gate 7 の後・insert_pending の
        // 前)- ここで読む。読み込みに失敗した場合は単票と同じく監査行を
        // 一切残さず、このエントリだけ Internal を返す(他のエントリの
        // commit は続行する)。
        let tag_row = match deps.manager.tags().get(p.tag_id).await {
            Ok(row) => row,
            Err(err) => {
                outcomes[i] = Some(BatchEntryOutcome {
                    tag: p.tag_name.clone(),
                    result: Err(map_registry_error(err)),
                });
                continue;
            }
        };
        // T20 ①a(案A): internal タグに string は絶対に来ない
        // (`ConvertedValue`のdoc comment参照 - banto-tags の登録時検証が
        // `data_type = "string"` を internal/computed タグへ拒否している)。
        // 到達したら防御的に Internal を返す。
        let (data_type, value) = match p.value {
            ConvertedValue::Numeric(data_type, value) => (data_type, value),
            ConvertedValue::Str(_) => {
                outcomes[i] = Some(BatchEntryOutcome {
                    tag: p.tag_name.clone(),
                    result: Err(WriteRejection::Internal(
                        "internal タグへの文字列書き込みが解決されました(想定外)".to_string(),
                    )),
                });
                continue;
            }
        };
        let pending_row = WriteAuditRow::new(
            AuditPrincipal::api_key(channel, ctx.id, ctx.name.clone(), ctx.prefix.clone()),
            p.tag_id,
            p.tag_name.clone(),
            WriteAuditAction::Write,
            WriteAuditResult::Ok,
        )
        .with_value_requested(value);
        let audit_id = match deps.write_audit.insert_pending(&pending_row).await {
            Ok(id) => id,
            Err(err) => {
                eprintln!(
                    "banto-hub: 書き込み監査(log-before-write、バッチ internal)の記録に失敗しました: {err}"
                );
                outcomes[i] = Some(BatchEntryOutcome {
                    tag: p.tag_name.clone(),
                    result: Err(WriteRejection::AuditWriteFailed),
                });
                continue;
            }
        };
        // record は単票と同じタイミング: insert_pending 成功直後・
        // 物理書き込みの直前(このモジュール doc comment「契約」の5番参照)。
        {
            let mut limiter = deps.rate_limiter.lock().await;
            limiter.record(p.tag_id, now);
        }
        let outcome =
            write_internal_tag(deps, &p.entry, p.tag_id, data_type, tag_row.retain, value).await;
        let final_result = match &outcome {
            Ok(()) => WriteAuditResult::Ok,
            Err(_) => WriteAuditResult::Failed,
        };
        let failure_detail = outcome.as_ref().err().and_then(WriteRejection::detail);
        // #363: internal タグの `target` は `None` なので、この合成は
        // 従来どおり失敗理由だけを残す(`write_target_detail`参照)。
        let detail = write_target_detail(p.target, failure_detail.as_deref());
        if let Err(err) = deps
            .write_audit
            .set_result(audit_id, final_result, detail.as_deref())
            .await
        {
            eprintln!("banto-hub: 書き込み監査の確定(バッチ internal)に失敗しました: {err}");
        }
        outcomes[i] = Some(BatchEntryOutcome {
            tag: p.tag_name.clone(),
            result: outcome,
        });
    }

    for (connection_id, group_indices) in plc_groups {
        // tag_row の読み込み(単票と同じ位置)→ log-before-write: グループの
        // 全エントリに先に pending 監査行を作る(単票と同じ順序 - broker を
        // 呼ぶ前に必ず先に作る、§6-3)。tag_row の読み込みに失敗した
        // エントリは監査行を残さず Internal(このエントリだけ、グループの
        // 他のエントリは続行)。
        let mut committed: Vec<(usize, banto_tags::Tag, i64)> =
            Vec::with_capacity(group_indices.len());
        for &i in &group_indices {
            let p = &prepared[i];
            let tag_row = match deps.manager.tags().get(p.tag_id).await {
                Ok(row) => row,
                Err(err) => {
                    outcomes[i] = Some(BatchEntryOutcome {
                        tag: p.tag_name.clone(),
                        result: Err(map_registry_error(err)),
                    });
                    continue;
                }
            };
            let pending_row = WriteAuditRow::new(
                AuditPrincipal::api_key(channel, ctx.id, ctx.name.clone(), ctx.prefix.clone()),
                p.tag_id,
                p.tag_name.clone(),
                WriteAuditAction::Write,
                WriteAuditResult::Ok,
            )
            .with_value_requested_opt(p.value.as_audit_value())
            .with_value_requested_text(p.value.as_audit_text());
            match deps.write_audit.insert_pending(&pending_row).await {
                Ok(audit_id) => {
                    // record は単票と同じタイミング: insert_pending 成功
                    // 直後・物理書き込みの直前(このモジュール doc comment
                    // 「契約」の5番参照) - グループ全体の handle.write では
                    // なく、このエントリの insert_pending が成功した時点で
                    // 個別に record する。
                    {
                        let mut limiter = deps.rate_limiter.lock().await;
                        limiter.record(p.tag_id, now);
                    }
                    committed.push((i, tag_row, audit_id));
                }
                Err(err) => {
                    eprintln!(
                        "banto-hub: 書き込み監査(log-before-write、バッチ PLC)の記録に失敗しました: {err}"
                    );
                    outcomes[i] = Some(BatchEntryOutcome {
                        tag: p.tag_name.clone(),
                        result: Err(WriteRejection::AuditWriteFailed),
                    });
                }
            }
        }

        // グループの WriteItem を組み立てる(単票と共有する
        // build_plc_write_item)。リクエスト自体が組み立てられない
        // (範囲外・アドレス不正)エントリは broker には送らず、ここで
        // 結果を確定する。
        let mut requests = Vec::with_capacity(committed.len());
        let mut sent_indices = Vec::with_capacity(committed.len());
        for (i, tag_row, audit_id) in committed {
            let p = &prepared[i];
            let conn = p.conn.as_ref().expect("group is keyed by connection id");
            let request = match &p.value {
                ConvertedValue::Numeric(data_type, value) => build_plc_write_item(
                    deps.manager.registry(),
                    conn,
                    &p.entry,
                    *data_type,
                    &tag_row,
                    *value,
                ),
                ConvertedValue::Str(text) => build_plc_string_write_item(
                    deps.manager.registry(),
                    conn,
                    &p.entry,
                    &tag_row,
                    text,
                ),
            };
            match request {
                Ok(request) => {
                    requests.push(request);
                    sent_indices.push((i, audit_id));
                }
                Err(rejection) => {
                    let detail = write_target_detail(p.target, rejection.detail().as_deref());
                    if let Err(err) = deps
                        .write_audit
                        .set_result(audit_id, WriteAuditResult::Failed, detail.as_deref())
                        .await
                    {
                        eprintln!("banto-hub: 書き込み監査の確定(バッチ PLC)に失敗しました: {err}");
                    }
                    outcomes[i] = Some(BatchEntryOutcome {
                        tag: p.tag_name.clone(),
                        result: Err(rejection),
                    });
                }
            }
        }

        if sent_indices.is_empty() {
            continue;
        }

        // T15-4: 単票と同じ non-spawning peek のみを使う(このモジュール
        // doc comment「gate 8 は broker セッションを新規に張らない」節参照)。
        let Some(handle) = deps.manager.write_broker_handle_peek(connection_id) else {
            // 何も送っていないので監査は `failed`(#898)。
            for (i, audit_id) in sent_indices {
                let rejection = no_session_rejection();
                let detail = write_target_detail(prepared[i].target, rejection.detail().as_deref());
                if let Err(err) = deps
                    .write_audit
                    .set_result(audit_id, WriteAuditResult::Failed, detail.as_deref())
                    .await
                {
                    eprintln!("banto-hub: 書き込み監査の確定(バッチ PLC)に失敗しました: {err}");
                }
                outcomes[i] = Some(BatchEntryOutcome {
                    tag: prepared[i].tag_name.clone(),
                    result: Err(rejection),
                });
            }
            continue;
        };

        // 同一接続は1ジョブ(§3.3 の核心) - `requests` を丸ごと1回
        // `handle.write` へ渡す。送る前に、項目ごとの「保持レジスタのビット
        // か」を控える(#899、グループ全体の失敗でもヒントは該当項目だけ)。
        let register_bits: Vec<bool> = requests.iter().map(is_holding_register_bit).collect();
        match handle.write(requests).await {
            Ok(results) => {
                for (k, (i, audit_id)) in sent_indices.into_iter().enumerate() {
                    // 単票と同じ分類(#898、`item_outcome`)。
                    let outcome = item_outcome(results.get(k));
                    let final_result = match &outcome {
                        Ok(()) => WriteAuditResult::Ok,
                        Err(failure) => failure.audit,
                    };
                    let outcome = outcome.map_err(|failure| failure.rejection);
                    let failure_detail = outcome.as_ref().err().and_then(WriteRejection::detail);
                    let detail = write_target_detail(prepared[i].target, failure_detail.as_deref());
                    if let Err(err) = deps
                        .write_audit
                        .set_result(audit_id, final_result, detail.as_deref())
                        .await
                    {
                        eprintln!("banto-hub: 書き込み監査の確定(バッチ PLC)に失敗しました: {err}");
                    }
                    outcomes[i] = Some(BatchEntryOutcome {
                        tag: prepared[i].tag_name.clone(),
                        result: outcome,
                    });
                }
            }
            Err(err) => {
                // グループ全体が broker 呼び出し自体で失敗(単票の
                // `handle.write` の `Err(err)` 分岐と同じ扱い。監査の結果も
                // 同じ分類 - #898、`broker_failure`)。
                for (k, (i, audit_id)) in sent_indices.into_iter().enumerate() {
                    let register_bit = register_bits.get(k).copied().unwrap_or(false);
                    let PlcWriteFailure { rejection, audit } = broker_failure(&err, register_bit);
                    let detail =
                        write_target_detail(prepared[i].target, rejection.detail().as_deref());
                    if let Err(set_err) = deps
                        .write_audit
                        .set_result(audit_id, audit, detail.as_deref())
                        .await
                    {
                        eprintln!(
                            "banto-hub: 書き込み監査の確定(バッチ PLC)に失敗しました: {set_err}"
                        );
                    }
                    outcomes[i] = Some(BatchEntryOutcome {
                        tag: prepared[i].tag_name.clone(),
                        result: Err(rejection),
                    });
                }
            }
        }
    }

    // 6. per-entry 結果を入力順で返す。
    outcomes
        .into_iter()
        .map(|o| o.expect("every index was assigned an outcome above"))
        .collect()
}

/// gate 8 の PLC タグ分岐: 従来どおり `banto_tags::unscale` → プロトコル別
/// アドレス解決(R2b-2c 以降はドライバ + 橋、
/// [`crate::read_path::resolve_plc_address`])→ `BrokerHandle::write`。
/// `execute_write` から抽出しただけで
/// 挙動は変えていない(T6-2 前の唯一の書き込み経路そのもの)。
///
/// T15-4(このモジュールの doc comment「gate 8 は broker セッションを新規に
/// 張らない」節参照): broker handle の取得は non-spawning peek
/// (`CollectorManager::write_broker_handle_peek`)のみを使う - セッションが
/// 既に無ければ(≒ 収集停止と競合してセッションが落ちていた)、新規に
/// ダイヤルせずそのまま [`WriteRejection::WriteFailed`] を返す。
///
/// #898: Err は監査行に残す結果(`failed`/`uncertain`)を伴う
/// ([`PlcWriteFailure`]、このモジュールの doc comment「監査の `result` の
/// 分類」)。
async fn write_plc_tag(
    deps: &WriteDeps<'_>,
    conn: &banto_tags::PlcConnection,
    entry: &crate::hub::TagEntry,
    data_type: DataType,
    tag_row: &banto_tags::Tag,
    requested: f64,
    expected: Option<&WriteTargetFingerprint>,
) -> Result<(), PlcWriteFailure> {
    let request = build_plc_write_item(
        deps.manager.registry(),
        conn,
        entry,
        data_type,
        tag_row,
        requested,
    )?;
    let register_bit = is_holding_register_bit(&request);

    let Some(handle) = deps.manager.write_broker_handle_peek(conn.id) else {
        // T15-4: セッションが無い(収集停止・`stop_and_join`との競合など) -
        // 新規に実機へダイヤルしてはならないので fail closed する。
        // 何も送っていないので監査は `failed`(#898)。
        return Err(no_session_rejection().into());
    };

    match send_plc_write(&handle, vec![request], expected).await {
        Ok(results) => item_outcome(results.first()),
        Err(err) => Err(broker_failure(&err, register_bit)),
    }
}

/// broker へ渡す(単票の数値・文字列が共有する)。`expected` があれば(管理 UI の書き込み、
/// #1280。生存信号の書込みも、#1502 段 1b)、broker のタスクがセッションの指紋と比べてから送る。ほかの外部の口は `None` で、
/// 今までどおり `BrokerHandle::write`。
async fn send_plc_write(
    handle: &banto_broker::BrokerHandle,
    items: Vec<WriteItem>,
    expected: Option<&WriteTargetFingerprint>,
) -> banto_broker::WriteOutcome {
    match expected {
        Some(expected) => handle.write_expecting_target(items, expected.clone()).await,
        None => handle.write(items).await,
    }
}

/// gate 8 の PLC タグ分岐(数値/bit)が broker へ渡す [`WriteItem`] の
/// 組み立て(単票 [`write_plc_tag`] とバッチ [`execute_write_batch`] の
/// コミット段が**共有する**唯一の場所 - T20-3a、docs/hub/banto-hub-t20-design.md
/// §3.3「BatchWriteRequest 構築ロジックを単票と共有する」)。従来どおり
/// `banto_tags::unscale` → 範囲の検査(`validate_numeric_range`)→ アドレス
/// 解決(ドライバの `parse_address`、[`crate::read_path::resolve_plc_address`])
/// の順。**副作用は無い**(broker へは渡さない - 呼び出し元が `handle.write`
/// を呼ぶ)。
///
/// R2b-3a-2(docs/hub/driver/banto-hub-driver-io-design.md §4.2・§9): 組む先が
/// `BatchWriteRequest` から [`WriteItem`] になった。**ビット指定のアドレス
/// (`"D100.5"`)を読み・変えて・書く(RMW)にするかは、ここではなくドライバが
/// 決める** - Hub は `bit` つきのアドレスと `Numeric(Bit)` の kind と
/// `Value::Bit` を渡すだけ(以前の `matches!(address, Address::Slmp { bit:
/// Some(_), .. })` の判断は `banto-driver-slmp` の `write_request` へ移った。
/// Modbus はそれを `ItemError::Unsupported` にする)。単位の逆変換・範囲の
/// 検査・アドレスの解析の位置(監査行 `insert_pending` の後、2026-10-22 オーナー
/// 決定)は変えていない。
///
/// **T20 ①a**: `entry.data_type == STRING_DATA_TYPE` は [`convert_value`]
/// の gate 7 で `ConvertedValue::Str` に変換されるため、この関数の呼び出し元
/// は string タグに対してこの関数を呼ばない([`build_plc_string_write_item`]
/// を代わりに呼ぶ)。
fn build_plc_write_item(
    registry: &banto_driver_api::DriverRegistry,
    conn: &banto_tags::PlcConnection,
    entry: &crate::hub::TagEntry,
    data_type: DataType,
    tag_row: &banto_tags::Tag,
    requested: f64,
) -> Result<WriteItem, WriteRejection> {
    // スケーリング設定があれば工学値→raw に unscale する(無ければ工学値
    // そのものが raw)。`Scaling::from_parts` は永続化済みの行に対しては
    // 到達不能な Err のみを返す - 防御的に no-scaling へフォールバックする。
    let scaling = Scaling::from_parts(
        tag_row.raw_lo,
        tag_row.raw_hi,
        tag_row.eng_lo,
        tag_row.eng_hi,
        "scaling",
    )
    .unwrap_or(None);
    let raw = match scaling {
        Some(scaling) => unscale(requested, &scaling),
        None => requested,
    };

    let value = if data_type == DataType::Bit {
        Value::Bit(raw != 0.0)
    } else {
        match validate_numeric_range(data_type, raw) {
            Ok(()) => Value::F64(raw),
            Err(detail) => return Err(WriteRejection::ValueOutOfRange(detail)),
        }
    };

    // R2b-2c: the address is parsed by the connection's driver (registry)
    // (`crate::read_path::resolve_plc_address`) - no per-protocol branch here.
    // The parse stays exactly where it was: inside this builder, i.e. at the
    // same point of the gate sequence as the `Address::parse` it replaced.
    let spec = match crate::read_path::resolve_plc_address(registry, conn, entry, tag_row) {
        Ok(spec) => spec,
        Err(message) => {
            // catalog のアドレスは登録時に banto-tags で検証済みのはずの
            // 防御的分岐(手で書き換えた行だけがここに来る)。
            return Err(WriteRejection::InvalidAddress(message));
        }
    };

    // The kind is the gate's `data_type` (what this write was converted
    // for), as the `BatchWriteRequest` carried it before R2b-3a-2.
    Ok(WriteItem::new(
        TagSpec::new(spec.address, TagKind::numeric(data_type)),
        value,
    ))
}

/// gate 8 の PLC 分岐の失敗(#898): 呼び出し元へ返す拒否と、監査行に残す
/// 結果の組。拒否(= REST/gRPC の応答)も `audit` に沿って
/// `failed`/`uncertain` を分ける(このモジュールの doc comment「監査の
/// `result` の分類」)。
#[derive(Debug, Clone, PartialEq)]
struct PlcWriteFailure {
    rejection: WriteRejection,
    audit: WriteAuditResult,
}

impl PlcWriteFailure {
    /// 監査の結果と文から、拒否と組を作る(#1201)。`Uncertain` なら
    /// `WriteUncertain`、`Failed` なら `WriteFailed`。拒否と監査の結果が
    /// ずれないよう、gate 8 の失敗はここで作る。
    fn new(audit: WriteAuditResult, message: String) -> Self {
        let rejection = match audit {
            WriteAuditResult::Uncertain => WriteRejection::WriteUncertain(message),
            _ => WriteRejection::WriteFailed(message),
        };
        Self { rejection, audit }
    }
}

impl From<WriteRejection> for PlcWriteFailure {
    /// broker に渡す前の拒否(`build_*` の Err・セッション無し)は、何も
    /// 送っていないので `failed`。
    fn from(rejection: WriteRejection) -> Self {
        Self {
            rejection,
            audit: WriteAuditResult::Failed,
        }
    }
}

/// T15-4 の「セッションが無い」拒否(単票の数値・文字列とバッチで同じ文言)。
fn no_session_rejection() -> WriteRejection {
    WriteRejection::WriteFailed(
        "PLC への接続セッションがありません(書き込みは新しいセッションを開始しません。収集が稼働中か確認してください)"
            .to_string(),
    )
}

/// `BrokerHandle::write` 自体の Err を監査の結果に分類する(#898。表は
/// このモジュールの doc comment「監査の `result` の分類」)。
fn broker_error_audit_result(err: &banto_broker::BrokerError) -> WriteAuditResult {
    use banto_broker::BrokerError;
    match err {
        // 未接続で即時に断られた・セッションを作る前に断られた: 何も送っていない。
        BrokerError::Disconnected { .. }
        | BrokerError::UnsupportedProtocol { .. }
        | BrokerError::InvalidSettings { .. } => WriteAuditResult::Failed,
        // 生きたセッションで送っている最中の致命的な失敗(送信後のタイム
        // アウト・切断・応答の不一致)。PLC 側では効いている可能性がある。
        BrokerError::ConnectionFailed { .. } => WriteAuditResult::Uncertain,
        // `BrokerHandle::write` は「ジョブを投入できなかった」と「投入した
        // あと、応答する前に broker のタスクが終わった」の両方をこの値に
        // する。後者は送信済みの可能性があり、ここでは区別できないので
        // 安全側(「効いていない」と言い切らない)に倒す。
        BrokerError::TaskGone { .. } => WriteAuditResult::Uncertain,
    }
}

/// ドライバの項目ごとの Err を監査の結果に分類する(#898)。
fn item_error_audit_result(err: &ItemError) -> WriteAuditResult {
    match err {
        // PLC が完全な応答でエラーを返した・送る前の組み合わせの拒否・
        // ドライバの送る前の拒否。どれも効いていない。
        // #1280: `TargetChanged` は broker が送る前に断った(管理 UI と生存信号の書込みだけ)。
        ItemError::Device(_)
        | ItemError::Unsupported(_)
        | ItemError::Rejected(_)
        | ItemError::TargetChanged(_) => WriteAuditResult::Failed,
        // 送ったあとの確認読みの不一致(#902)。機器には効いているかもしれ
        // ないので、「効いていない」と言い切らない。
        ItemError::VerificationFailed(_) => WriteAuditResult::Uncertain,
        // `ItemError` は `#[non_exhaustive]`。意味の分からない値で
        // 「効いていない」と言い切らない。
        _ => WriteAuditResult::Uncertain,
    }
}

/// Modbus の保持レジスタのビット書込み(`4xxxx.N`)が無応答のときに、拒否の
/// 文言へ足すヒント(#899、2026-10-28 オーナー決定: 動きは変えず文言だけ)。
const FC22_TIMEOUT_HINT: &str = "(保持レジスタのビットの書込みは FC22 で送ります。応答が無い場合、機器が FC22 に対応していない可能性があります)";

/// 書込み項目が Modbus の保持レジスタのビット(`4xxxx.N`、WASM の Modbus
/// ドライバが FC22 Mask Write 1 本で送る)か(#899)。アドレスの構造
/// (area が `holding_register` で `bit` つき)で見る。SLMP の `D100.5` は
/// area が `D` なので当たらない。native の Modbus ドライバはこの組み合わせを
/// `Unsupported` で送る前に断る(`banto-driver-modbus` の `write_request`)ので、
/// ドライバ側の絞り込みは要らない。
fn is_holding_register_bit(item: &WriteItem) -> bool {
    let address = &item.spec.address;
    address.area == "holding_register" && address.bit.is_some()
}

/// `BrokerHandle::write` 自体の Err を、拒否と監査の結果にする(単票・バッチが
/// 共有する)。拒否の文言は従来どおり broker のエラーの文。ただし
/// `register_bit`(保持レジスタのビット)で、機器が応答しなかった
/// (`ConnectionFailed` の理由が `FatalError::Timeout` の文)ときだけ、
/// FC22 に未対応の可能性のヒントを添える(#899)。監査の結果・HTTP の分類は
/// 変えない。
fn broker_failure(err: &banto_broker::BrokerError, register_bit: bool) -> PlcWriteFailure {
    let mut message = err.to_string();
    if register_bit
        && matches!(
            err,
            banto_broker::BrokerError::ConnectionFailed { reason, .. }
                if *reason == banto_driver_api::FatalError::Timeout.to_string()
        )
    {
        message.push_str(FC22_TIMEOUT_HINT);
    }
    PlcWriteFailure::new(broker_error_audit_result(err), message)
}

/// `BrokerHandle::write` が `Ok(results)` を返したときの 1 件ぶんの結果を、
/// 拒否と監査の結果にする(単票・バッチが共有する)。結果が欠けた
/// (`None`)ときは、broker に渡したあとで結果が無いので `uncertain`。
fn item_outcome(result: Option<&Result<(), ItemError>>) -> Result<(), PlcWriteFailure> {
    match result {
        Some(Ok(())) => Ok(()),
        // #1280: broker が書き込み先の指紋の不一致で送らなかった。何も送っていないので
        // `failed`、呼び手には 409 `write_target_changed`。
        Some(Err(item_err @ ItemError::TargetChanged(_))) => Err(PlcWriteFailure {
            rejection: WriteRejection::WriteTargetChanged(item_err.to_string()),
            audit: WriteAuditResult::Failed,
        }),
        Some(Err(item_err)) => Err(PlcWriteFailure::new(
            item_error_audit_result(item_err),
            item_err.to_string(),
        )),
        None => Err(PlcWriteFailure::new(
            WriteAuditResult::Uncertain,
            "broker から応答がありませんでした".to_string(),
        )),
    }
}

/// gate 8 の文字列タグ分岐(T20 ①a、docs/hub/banto-hub-t20-design.md §3.1、
/// 案A「書き込みは write_path 経由（記録計の read/cache には触れない）」)。
/// 数値タグの [`write_plc_tag`] と並ぶ、string タグ専用の書き込み - broker
/// handle の取得規律(T15-4、non-spawning peek)は完全に同じ。文字列タグには
/// スケーリング・範囲チェック(`validate_numeric_range`)が存在しない
/// (`banto_tags::tag::validate_tag_input` が string タグへの raw/eng
/// 設定自体を登録時に拒否している)。
async fn write_plc_string_tag(
    deps: &WriteDeps<'_>,
    conn: &banto_tags::PlcConnection,
    entry: &crate::hub::TagEntry,
    tag_row: &banto_tags::Tag,
    value: &str,
    expected: Option<&WriteTargetFingerprint>,
) -> Result<(), PlcWriteFailure> {
    let request =
        build_plc_string_write_item(deps.manager.registry(), conn, entry, tag_row, value)?;

    let Some(handle) = deps.manager.write_broker_handle_peek(conn.id) else {
        // T15-4: 単票の write_plc_tag と同じ fail-closed(このモジュールの
        // doc comment「gate 8 は broker セッションを新規に張らない」参照)。
        return Err(no_session_rejection().into());
    };

    match send_plc_write(&handle, vec![request], expected).await {
        Ok(results) => item_outcome(results.first()),
        Err(err) => Err(broker_failure(&err, false)),
    }
}

/// `banto_tags::Tag::string_encoding` の文字列表現を
/// `banto_plc_write::StringEncoding`(=`banto_plc::StringEncoding` - T20 ①b
/// で banto-plc-write は banto-plc の型を再エクスポートするだけになった、
/// `crate::read_path`のモジュール doc comment参照)へマップする。CHECK 制約
/// (`migrations/0013_tags_add_string_encoding.sql`)により登録時に
/// `"utf8"`/`"shift_jis"` 以外は拒否されているはずなので、それ以外の値は
/// 防御的に既定の UTF-8 へフォールバックする(パニックしない)。`pub(crate)`
/// にしてあるのは、T20 ①b の `crate::read_path::execute_read_now` も同じ
/// マッピングを必要とするため(読み書き対称、二重実装しない)。
pub(crate) fn string_encoding_from_tag(tag_row: &banto_tags::Tag) -> StringEncoding {
    match tag_row.string_encoding.as_str() {
        "shift_jis" => StringEncoding::ShiftJis,
        _ => StringEncoding::Utf8,
    }
}

/// 文字列タグの [`WriteItem`] 組み立て(単票 [`write_plc_string_tag`]
/// とバッチのコミット段が共有する - 数値の [`build_plc_write_item`] と
/// 対になる、同じ「共有する唯一の場所」原則)。`tag_row.string_length` から
/// ワード数を、`tag_row.string_encoding` からエンコーディングを取る。
/// **副作用は無い**(broker へは渡さない)。
///
/// 文字列長チェック(422 相当、実装指示「文字列長は string_length を尊重
/// （超過は 422 相当の範囲エラー）」): `banto_plc_write::encode_string_value`
/// を直接呼んで、ワイヤに渡す前に容量オーバー・表現不能文字を検出する
/// (ドライバの中でも同じ関数がもう一度呼ばれる二重チェック)。R2b-3a-2:
/// この検査は関門の一部として Hub に残す(docs/hub/driver/banto-hub-driver-io-design.md §9)。
fn build_plc_string_write_item(
    registry: &banto_driver_api::DriverRegistry,
    conn: &banto_tags::PlcConnection,
    entry: &crate::hub::TagEntry,
    tag_row: &banto_tags::Tag,
    value: &str,
) -> Result<WriteItem, WriteRejection> {
    // R2b-2c: [`build_plc_write_item`] と同じアドレス解決(ドライバ)。
    // Modbus には文字列デバイスの対応が無い(`banto_plc_write`の
    // `modbus::planning`のモジュール doc 参照) - 文法として解決できても、
    // ドライバが per-item の `ItemError::Unsupported` にする
    // (`WriteRejection::WriteFailed`として返る)。
    let spec = crate::read_path::resolve_plc_address(registry, conn, entry, tag_row)
        .map_err(WriteRejection::InvalidAddress)?;

    let words = tag_row.string_length.unwrap_or(0).clamp(0, u16::MAX as i64) as u16;
    let encoding = string_encoding_from_tag(tag_row);

    if let Err(err) = banto_plc_write::encode_string_value(value, words, encoding) {
        return Err(WriteRejection::ValueOutOfRange(err.to_string()));
    }

    Ok(WriteItem::new(spec, Value::Str(value.to_string())))
}

/// gate 8 の internal タグ分岐(T6-2、docs/hub/tag-server-design.md §4.2「内部
/// タグ...タグ空間内で完結」): PLC アドレス・スケーリングは一切関与せず、
/// `crate::hub::CollectorManager::server_store` へ工学値をそのまま書くだけ
/// (banto-collect の収集タスクが `CurrentValuesHandle` へ書く値も既にスケー
/// ル済みの工学値なので、対称性を保つため raw への変換をしない)。
/// `retain == true` なら書き込み成功時に `hub_retained_values` へ upsert
/// する(§4.2「retain フラグで再起動時の最終値復元」、`crate::computed`の
/// モジュール doc comment参照)。
async fn write_internal_tag(
    deps: &WriteDeps<'_>,
    entry: &crate::hub::TagEntry,
    tag_id: i64,
    data_type: DataType,
    retain: bool,
    requested: f64,
) -> Result<(), WriteRejection> {
    if data_type != DataType::Bit {
        if let Err(detail) = validate_numeric_range(data_type, requested) {
            return Err(WriteRejection::ValueOutOfRange(detail));
        }
    }

    let now_ms = deps.manager.clock().now_ms();
    let server_store = deps.manager.server_store();
    server_store.set(&entry.tag_key, Some(requested), Quality::Good, now_ms);

    if retain {
        if let Err(err) =
            upsert_retained_value(&deps.manager.pool(), tag_id, requested, now_ms).await
        {
            eprintln!("banto-hub: retain 値の永続化に失敗しました(tag_id={tag_id}): {err}");
            // 永続化の失敗は書き込み自体の失敗にしない(ライブの
            // ServerTagStore への書き込みは既に成功している - 次回再起動
            // までの間、値はタグ空間上は正しく見える。再起動時にだけ古い
            // 値へ戻る可能性がある、という劣化に留める)。
        }
    }
    Ok(())
}

/// REST 応答用の `(error, detail?)` 文字列ペア - `crate::rest` がこれを
/// HTTP ステータス + JSON へ変換する(このモジュール自身は HTTP を知らない -
/// モジュール doc comment 参照)。`json!` に載せるための最小限の値のみ返す。
impl WriteRejection {
    /// REST 用の `(error コード, detail)`。HTTP ステータスは
    /// `crate::rest::write_rejection_response` がこの分岐と1対1で対応付ける。
    pub fn rest_error_code(&self) -> &'static str {
        match self {
            WriteRejection::CollectionNotRunning(_) => "collection_not_running",
            WriteRejection::NotFound => "not_found",
            WriteRejection::NotWritable => "not_writable",
            WriteRejection::TagDisabled => "tag_disabled",
            WriteRejection::UnsupportedProtocol => "write_unsupported_protocol",
            WriteRejection::WritesDisabled => "writes_disabled",
            WriteRejection::RateLimited => "rate_limited",
            WriteRejection::UnsupportedValueType(_) => "unsupported_value_type",
            WriteRejection::InvalidCorrelationId => "invalid_correlation_id",
            WriteRejection::InvalidOnBehalfOf => "invalid_on_behalf_of",
            WriteRejection::ValueOutOfRange(_) => "value_out_of_range",
            WriteRejection::InvalidAddress(_) => "invalid_address",
            WriteRejection::WriteFailed(_) => "write_failed",
            WriteRejection::WriteUncertain(_) => "write_uncertain",
            WriteRejection::AuditWriteFailed => "audit_write_failed",
            WriteRejection::Internal(_) => "internal",
            WriteRejection::BatchAborted => "batch_aborted",
            WriteRejection::DuplicateTagInBatch(_) => "duplicate_tag_in_batch",
            WriteRejection::BatchTooLarge => "batch_too_large",
            WriteRejection::WriteTargetChanged(_) => "write_target_changed",
        }
    }

    pub fn detail(&self) -> Option<String> {
        match self {
            WriteRejection::UnsupportedValueType(detail) => detail.clone(),
            WriteRejection::InvalidCorrelationId => Some(format!(
                "correlation_id は 1〜{MAX_CORRELATION_ID_CHARS} 文字の英数字と . _ : - だけにしてください"
            )),
            WriteRejection::InvalidOnBehalfOf => Some(format!(
                "on_behalf_of は 1〜{MAX_ON_BEHALF_OF_CHARS} 文字で、制御文字を含めないでください"
            )),
            WriteRejection::ValueOutOfRange(detail)
            | WriteRejection::InvalidAddress(detail)
            | WriteRejection::WriteFailed(detail)
            | WriteRejection::WriteUncertain(detail)
            | WriteRejection::WriteTargetChanged(detail)
            | WriteRejection::Internal(detail) => Some(detail.clone()),
            WriteRejection::BatchAborted => Some(
                "同じバッチ内の他のエントリがゲートで拒否されたため、書き込みを行いませんでした"
                    .to_string(),
            ),
            WriteRejection::DuplicateTagInBatch(tag) => {
                Some(format!("レシピ内でタグ '{tag}' が重複しています"))
            }
            WriteRejection::BatchTooLarge => Some(format!(
                "バッチのエントリ数が上限({MAX_BATCH_WRITE_ENTRIES} 件)を超えているため、書き込みを行いませんでした"
            )),
            _ => None,
        }
    }

    /// `json!({ "error": ..., "detail"?: ... })` - REST の元実装が返していた
    /// 本文と同一の形。
    pub fn to_json(&self) -> serde_json::Value {
        match self.detail() {
            Some(detail) => json!({ "error": self.rest_error_code(), "detail": detail }),
            None => json!({ "error": self.rest_error_code() }),
        }
    }
}

// 試験のファイルは `tests/` の下に置く(banto-hub-host の `registry_entrances` の走査が
// 試験として飛ばす場所。`rest/tests/` と同じ)。
#[cfg(test)]
#[path = "write_path/tests/admin_ui_target.rs"]
mod admin_ui_target_tests;

// #1502 段 1b: 生存信号の書込みの監査・状態・専用の上限。
#[cfg(test)]
#[path = "write_path/tests/heartbeat.rs"]
mod heartbeat_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::CollectionState;

    /// #1201: `correlation_id` は 1〜64 文字の `[A-Za-z0-9._:-]`。
    #[test]
    fn write_meta_correlation_id_boundaries() {
        let ok = |s: &str| WriteMeta::parse(Some(s.to_string()), None);
        assert!(ok("a").is_ok());
        assert!(ok(&"a".repeat(64)).is_ok());
        assert!(ok("Az09._:-").is_ok());
        assert_eq!(
            ok(&"a".repeat(65)),
            Err(WriteRejection::InvalidCorrelationId)
        );
        assert_eq!(ok(""), Err(WriteRejection::InvalidCorrelationId));
        for bad in ["a b", "a/b", "a\n", "あ", "a,b", "a@b"] {
            assert_eq!(
                ok(bad),
                Err(WriteRejection::InvalidCorrelationId),
                "{bad:?}"
            );
        }
        let meta = WriteMeta::parse(None, None).unwrap();
        assert_eq!(meta.correlation_id(), None);
        assert_eq!(meta.claim(), AuditClaim::default());
    }

    /// #1201: `on_behalf_of` は 1〜128 文字(char 数)、制御文字不可、trim しない。
    #[test]
    fn write_meta_on_behalf_of_boundaries() {
        let parse = |s: &str| WriteMeta::parse(None, Some(s.to_string()));
        assert!(parse("a").is_ok());
        assert!(parse(&"a".repeat(128)).is_ok());
        // マルチバイトは char 数で数える(バイト数ではない)。
        assert!(parse(&"あ".repeat(128)).is_ok());
        assert_eq!(
            parse(&"あ".repeat(129)),
            Err(WriteRejection::InvalidOnBehalfOf)
        );
        assert_eq!(
            parse(&"a".repeat(129)),
            Err(WriteRejection::InvalidOnBehalfOf)
        );
        assert_eq!(parse(""), Err(WriteRejection::InvalidOnBehalfOf));
        for bad in ["a\nb", "a\tb", "a\u{0}b", "a\u{7f}b", "\u{85}"] {
            assert_eq!(
                parse(bad),
                Err(WriteRejection::InvalidOnBehalfOf),
                "{bad:?}"
            );
        }
        // 前後の空白はそのまま、空白だけでも不正ではない。
        let meta = parse("  山田 ").unwrap();
        assert_eq!(meta.on_behalf_of(), Some("  山田 "));
        assert!(parse(" ").is_ok());
        assert_eq!(meta.claim().operator_claim.as_deref(), Some("  山田 "));
        // 両方不正なら correlation_id を先に断る。
        assert_eq!(
            WriteMeta::parse(Some(String::new()), Some(String::new())),
            Err(WriteRejection::InvalidCorrelationId)
        );
    }

    #[test]
    fn invalid_meta_rejections_map_to_422_codes() {
        assert_eq!(
            WriteRejection::InvalidCorrelationId.rest_error_code(),
            "invalid_correlation_id"
        );
        assert_eq!(
            WriteRejection::InvalidOnBehalfOf.rest_error_code(),
            "invalid_on_behalf_of"
        );
        assert!(WriteRejection::InvalidCorrelationId.detail().is_some());
    }

    #[test]
    fn collection_not_running_uses_shared_rest_mapping() {
        let rejection = WriteRejection::CollectionNotRunning(CollectionState::Stopped);

        assert_eq!(rejection.rest_error_code(), "collection_not_running");
        assert_eq!(rejection.detail(), None);
        assert_eq!(
            rejection.to_json(),
            json!({"error": "collection_not_running"})
        );
    }

    /// #363 (2026-09-15 オーナー決定): 実効シミュレーション中かどうかは
    /// 拒否理由ではなく、log-before-write の監査 `detail` に載る
    /// `target` になった。成功時は `target` のみ、失敗時は失敗理由を
    /// 同じ JSON に併記する（`set_result` が `detail` 列を必ず上書きする
    /// ため、target を残すには合成するしかない）。PLC 以外のタグ
    /// （`target == None`）は従来どおり失敗理由だけを残す。
    #[test]
    fn the_audit_detail_carries_the_write_target() {
        assert_eq!(
            write_target_detail(Some(WriteTarget::Simulator), None).as_deref(),
            Some(r#"{"target":"simulator"}"#)
        );
        assert_eq!(
            write_target_detail(Some(WriteTarget::Plc), Some("応答タイムアウト")).as_deref(),
            Some(r#"{"detail":"応答タイムアウト","target":"plc"}"#)
        );
        assert_eq!(write_target_detail(None, None), None);
        assert_eq!(
            write_target_detail(None, Some("書き戻し競合の可能性があります")).as_deref(),
            Some("書き戻し競合の可能性があります")
        );
    }

    /// T20 宿題#1: `RequestedValue::Str` は `value_requested`(REAL列)向けの
    /// `as_audit_value` では `None` のままだが、新設した `as_audit_text` は
    /// テキストをそのまま返す(`Num`/`Bool` はその逆)。
    #[test]
    fn requested_value_str_has_no_audit_f64_but_has_audit_text() {
        let requested = RequestedValue::Str("recipe-A".to_string());
        assert_eq!(requested.as_audit_value(), None);
        assert_eq!(requested.as_audit_text(), Some("recipe-A".to_string()));

        let num = RequestedValue::Num(1.5);
        assert_eq!(num.as_audit_value(), Some(1.5));
        assert_eq!(num.as_audit_text(), None);

        let boolean = RequestedValue::Bool(true);
        assert_eq!(boolean.as_audit_value(), Some(1.0));
        assert_eq!(boolean.as_audit_text(), None);
    }

    /// [`ConvertedValue`] 側(gate 7 通過後)も同じ非対称性を持つことの確認。
    #[test]
    fn converted_value_str_has_no_audit_f64_but_has_audit_text() {
        let converted = ConvertedValue::Str("recipe-A".to_string());
        assert_eq!(converted.as_audit_value(), None);
        assert_eq!(converted.as_audit_text(), Some("recipe-A".to_string()));

        let numeric = ConvertedValue::Numeric(DataType::F32, 1.5);
        assert_eq!(numeric.as_audit_value(), Some(1.5));
        assert_eq!(numeric.as_audit_text(), None);
    }

    /// #898: broker 自体の Err の分類。送ったあとで分からなくなったもの
    /// (`ConnectionFailed`)と区別できないもの(`TaskGone`)は `uncertain`、
    /// 何も送っていないものは `failed`。拒否(応答)は従来どおり
    /// `WriteFailed` + broker の文。
    #[test]
    fn broker_errors_split_into_failed_and_uncertain() {
        use banto_broker::BrokerError;
        for (err, audit) in [
            (
                BrokerError::Disconnected { connection_id: 1 },
                WriteAuditResult::Failed,
            ),
            (
                BrokerError::UnsupportedProtocol {
                    connection_id: 1,
                    protocol: "x".into(),
                },
                WriteAuditResult::Failed,
            ),
            (
                BrokerError::InvalidSettings {
                    connection_id: 1,
                    reason: "port".into(),
                },
                WriteAuditResult::Failed,
            ),
            (
                BrokerError::ConnectionFailed {
                    connection_id: 1,
                    reason: "応答タイムアウト".into(),
                },
                WriteAuditResult::Uncertain,
            ),
            (
                BrokerError::TaskGone { connection_id: 1 },
                WriteAuditResult::Uncertain,
            ),
        ] {
            assert_eq!(
                broker_failure(&err, false),
                PlcWriteFailure::new(audit, err.to_string()),
                "{err:?}"
            );
        }
    }

    fn write_item_at(area: &str, bit: Option<u8>) -> WriteItem {
        let mut address = banto_driver_api::DriverAddress::new(
            banto_driver_api::DriverId::new("modbus-fc3-wasm").unwrap(),
            "400001",
            area,
            true,
            1,
        );
        if let Some(bit) = bit {
            address = address.with_bit(bit);
        }
        WriteItem::new(
            TagSpec::new(address, TagKind::numeric(DataType::Bit)),
            Value::Bit(true),
        )
    }

    /// #899: 保持レジスタのビット(FC22)の無応答だけに、FC22 未対応の可能性の
    /// ヒントが付く。監査の結果は `uncertain` のまま。
    #[test]
    fn fc22_hint_only_on_holding_register_bit_timeout() {
        use banto_broker::BrokerError;
        let bit = write_item_at("holding_register", Some(3));
        let word = write_item_at("holding_register", None);
        let coil = write_item_at("coil", None);
        let slmp_bit = write_item_at("D", Some(5));
        assert!(is_holding_register_bit(&bit));
        assert!(!is_holding_register_bit(&word));
        assert!(!is_holding_register_bit(&coil));
        assert!(!is_holding_register_bit(&slmp_bit));

        let timeout = BrokerError::ConnectionFailed {
            connection_id: 1,
            reason: banto_driver_api::FatalError::Timeout.to_string(),
        };
        let with_hint = broker_failure(&timeout, true);
        assert_eq!(
            with_hint.rejection,
            WriteRejection::WriteUncertain(format!("{timeout}{FC22_TIMEOUT_HINT}"))
        );
        assert_eq!(with_hint.audit, WriteAuditResult::Uncertain);
        assert!(with_hint.rejection.detail().unwrap().contains("FC22"));
        // ワード・コイルなど(register_bit = false)にはヒントを付けない。
        let plain = broker_failure(&timeout, false);
        assert_eq!(
            plain.rejection,
            WriteRejection::WriteUncertain(timeout.to_string())
        );
        assert_eq!(plain.audit, WriteAuditResult::Uncertain);
        // 応答なし以外の ConnectionFailed(応答の不一致など)にも付けない。
        let mismatch = BrokerError::ConnectionFailed {
            connection_id: 1,
            reason: "応答のプロトコルが一致しません".into(),
        };
        let got = broker_failure(&mismatch, true);
        assert_eq!(
            got.rejection,
            WriteRejection::WriteUncertain(mismatch.to_string())
        );
        assert_eq!(got.audit, WriteAuditResult::Uncertain);
    }

    /// #898: `Ok(results)` の 1 件ぶん。PLC のエラー(`Device`)・送る前の
    /// 拒否は `failed`、結果が欠けたら `uncertain`、成功は `Ok`。
    #[test]
    fn item_results_split_into_failed_and_uncertain() {
        assert_eq!(item_outcome(Some(&Ok(()))), Ok(()));
        for item_err in [
            ItemError::Device(banto_driver_api::DeviceError::new(
                0xC059,
                "コマンドが違います",
            )),
            ItemError::Unsupported("coil に f32".into()),
            ItemError::Rejected("同じビットに true と false".into()),
        ] {
            assert_eq!(
                item_outcome(Some(&Err(item_err.clone()))),
                Err(PlcWriteFailure {
                    rejection: WriteRejection::WriteFailed(item_err.to_string()),
                    audit: WriteAuditResult::Failed,
                }),
                "{item_err:?}"
            );
        }
        assert_eq!(
            item_outcome(None),
            Err(PlcWriteFailure {
                rejection: WriteRejection::WriteUncertain(
                    "broker から応答がありませんでした".to_string()
                ),
                audit: WriteAuditResult::Uncertain,
            })
        );
    }

    /// #902: 送ったあとの確認読みの不一致は `uncertain`(送る前の
    /// `Rejected` は `failed`)。
    #[test]
    fn a_verification_mismatch_after_sending_is_uncertain() {
        let mismatch = ItemError::VerificationFailed("D100 のビット 5".into());
        assert_eq!(
            item_error_audit_result(&mismatch),
            WriteAuditResult::Uncertain
        );
        assert_eq!(
            item_outcome(Some(&Err(mismatch.clone()))),
            Err(PlcWriteFailure {
                rejection: WriteRejection::WriteUncertain(mismatch.to_string()),
                audit: WriteAuditResult::Uncertain,
            })
        );
        assert_eq!(
            item_error_audit_result(&ItemError::Rejected("同じビットに true と false".into())),
            WriteAuditResult::Failed
        );
    }

    /// #1201: 応答のコード(REST・MCP の `error`)は監査の結果に沿って分かれる。
    /// `failed` は `write_failed`、`uncertain` は `write_uncertain`。
    #[test]
    fn the_response_code_follows_the_audit_result() {
        let failed = PlcWriteFailure::new(WriteAuditResult::Failed, "f".into());
        assert_eq!(failed.rejection.rest_error_code(), "write_failed");
        let uncertain = PlcWriteFailure::new(WriteAuditResult::Uncertain, "u".into());
        assert_eq!(uncertain.rejection.rest_error_code(), "write_uncertain");
        assert_eq!(uncertain.rejection.to_json()["error"], "write_uncertain");
        assert_eq!(uncertain.rejection.detail().as_deref(), Some("u"));
    }

    /// #898: broker に渡す前の拒否(`build_*` の Err・セッション無し)は
    /// `failed`。
    #[test]
    fn a_refusal_before_the_broker_is_failed() {
        let failure = PlcWriteFailure::from(no_session_rejection());
        assert_eq!(failure.audit, WriteAuditResult::Failed);
        assert_eq!(failure.rejection, no_session_rejection());
    }
}
