//! Read-on-demand(「その場読み」、T20 ①b、docs/hub/banto-hub-t20-design.md §3.1、
//! 案A「分離経路」)の共有実装。
//!
//! ## ①a(write_path.rs)との対称性・非対称性
//!
//! ①a は「文字列タグへの書き込みは write_path 経由のみ、記録計の
//! read/current_values/tstore には触れない」という境界を書き込み側に敷いた。
//! ①b はその読み取り版 - **文字列タグは収集パイプラインから意図的に
//! スキップされている**(`banto_collect::config`の S1 制約)ため、
//! `GET /api/v1/values/{tag}`(cache 読み、`crate::hub::read_current`
//! 経由)では文字列タグの値を一切取得できない。この経路はそれを埋める
//! 「その場で PLC から直接読む」別経路であり、**current_values/tstore/
//! 収集タスクの string スキップのいずれにも触れない**(案A の境界その
//! ものをそのまま踏襲)。
//!
//! ①a の書き込みゲート(1〜8: catalog解決→writable→enabled→simulation→
//! protocol→write_enabled→rate limit→値変換→log-before-write)と違い、
//! こちらは**副作用が無い読み取り**なので、writable・write_enabled・
//! レート制限・監査は一切無い。ゲートは以下のみ:
//!
//! 1. catalog 解決(未定義 → [`ReadNowRejection::NotFound`])
//! 2. `tag_kind != "plc"`(internal/computed タグは PLC 接続を経由しない。
//!    §4.2「internal タグ...タグ空間内で完結」「computed タグ...式で決まる」
//!    のとおり、このその場読み経路が意味を持たないので
//!    [`ReadNowRejection::NotPlcBacked`]。cache 読みを使うべき)
//! 3. 接続のプロトコルに broker ドライバが登録されていない →
//!    [`ReadNowRejection::UnsupportedProtocol`](①a の gate 5 と同じ
//!    `HubSessions::is_broker_managed` が唯一の正)
//! 4. peek handle が無い(収集停止中等、新規にはダイヤルしない) →
//!    [`ReadNowRejection::NoSession`]
//! 5. broker からの応答が per-request Bad、または `handle.read` 自体が
//!    `Err` → [`ReadNowRejection::ReadFailed`]
//!
//! ## peek handle(非スポーン、T15-4/T12 と同じ規律)
//!
//! ①a の書き込みは `CollectorManager::write_broker_handle_peek`
//! (T15-4、write 専用の non-spawning peek)を使う。この読み取り経路は
//! その読み取り版として `CollectorManager::sessions().handle_for`
//! (T12、`crate::rest`の接続テストが既に使っている non-spawning
//! `ReadOnlyHandle` peek)を使う - どちらも「セッションが既に生きていれば
//! それを覗くだけ、無ければ新規にダイヤルしない(fail closed)」という
//! 同じ契約(`crate::broker_glue::HubSessions`のモジュール doc「T15-4」節
//! 参照)。
//!
//! ## スケーリング(オーナー方針: cache 読みと揃える)
//!
//! 数値タグは `crate::hub::read_current`(cache 読み)と同じ
//! `banto_tags::scale_raw` を適用し、工学値を返す - read-on-demand と
//! キャッシュ読みで同じタグの数字が食い違うと利用者が混乱するため
//! (「決めてコメントに明記」の実装指示に基づくオーナー方針の明文化)。
//! 文字列にスケーリングは無い(`banto_tags::tag::validate_tag_input`が
//! string タグへの raw/eng 設定を登録時に拒否している -
//! `crate::write_path::build_plc_string_write_request`のdoc comment と
//! 同じ理由)。ビットも(cache 読みと同じく、`banto_collect::task::record_group`
//! 参照)スケーリングしない。

use banto_core::BantoError;
use banto_driver_api::TagSpec;
use banto_plc::PlcValue;
use banto_tags::{scale_raw, Scaling, PLC_TAG_KIND};

use crate::hub::CollectorManager;

pub mod together;

/// 拒否理由([`crate::write_path::WriteRejection`]の読み取り版)。監査・
/// レート制限・writable/実効enabled検査は無い - このモジュールの doc
/// comment参照。
#[derive(Debug, Clone, PartialEq)]
pub enum ReadNowRejection {
    NotFound,
    /// internal/computed タグ(PLC 接続を経由しない) - このモジュールの
    /// doc comment gate 2 参照。
    NotPlcBacked,
    UnsupportedProtocol,
    /// T12/T15-4 と同じ non-spawning peek: 収集セッションが無い(収集停止中
    /// 等)。新規にはダイヤルしない(fail closed)。
    NoSession,
    InvalidAddress(String),
    ReadFailed(String),
    Internal(String),
}

impl ReadNowRejection {
    /// REST 用の `(error コード, detail)`。HTTP ステータスは
    /// `crate::rest::read_now_rejection_response` がこの分岐と対応付ける
    /// (`crate::write_path::WriteRejection::rest_error_code`と同じ形)。
    pub fn rest_error_code(&self) -> &'static str {
        match self {
            ReadNowRejection::NotFound => "not_found",
            ReadNowRejection::NotPlcBacked => "not_plc_backed",
            ReadNowRejection::UnsupportedProtocol => "read_unsupported_protocol",
            ReadNowRejection::NoSession => "no_session",
            ReadNowRejection::InvalidAddress(_) => "invalid_address",
            ReadNowRejection::ReadFailed(_) => "read_failed",
            ReadNowRejection::Internal(_) => "internal",
        }
    }

    pub fn detail(&self) -> Option<String> {
        match self {
            ReadNowRejection::InvalidAddress(detail)
            | ReadNowRejection::ReadFailed(detail)
            | ReadNowRejection::Internal(detail) => Some(detail.clone()),
            _ => None,
        }
    }

    /// `json!({ "error": ..., "detail"?: ... })` - MCP `read_tag_now` が
    /// (`crate::write_path::WriteRejection::to_json`と同じ形で)そのまま
    /// `tool_error` に載せる。
    pub fn to_json(&self) -> serde_json::Value {
        match self.detail() {
            Some(detail) => {
                serde_json::json!({ "error": self.rest_error_code(), "detail": detail })
            }
            None => serde_json::json!({ "error": self.rest_error_code() }),
        }
    }
}

fn map_registry_error(err: BantoError) -> ReadNowRejection {
    ReadNowRejection::Internal(err.to_string())
}

/// [`execute_read_now`] の成功結果。
#[derive(Debug, Clone, PartialEq)]
pub struct ReadNowValue {
    pub tag: String,
    /// 数値は scale 済み(cache 読みと同じ工学値)、文字列/ビットはそのまま
    /// (このモジュールの doc comment「スケーリング」節参照)。
    pub value: PlcValue,
}

/// `banto_plc::PlcValue` を REST/MCP のワイヤ値(数値・真偽値・文字列)へ
/// 変換する - [`crate::rest`]の `ReadNowResponse` と `crate::mcp` の
/// `read_tag_now` ツールが共有する(二重実装を避ける、`banto_plc::PlcValue`
/// は外部型なので inherent メソッドを生やせず、ここに自由関数として置く)。
pub fn plc_value_to_json(value: &PlcValue) -> serde_json::Value {
    match value {
        PlcValue::F64(x) => serde_json::json!(x),
        PlcValue::Bit(b) => serde_json::json!(b),
        PlcValue::Str(s) => serde_json::json!(s),
    }
}

/// T20 ①b(案A、docs/hub/banto-hub-t20-design.md §3.1)の唯一の入口: `tag`
/// (外部名)を PLC からその場で読む。**current_values/tstore/収集タスクの
/// string スキップには一切触れない**(このモジュールの doc comment参照) -
/// catalog から接続情報を引き、`CollectorManager::sessions().handle_for`
/// (non-spawning read-only peek)で既存セッションを覗くだけ。
pub async fn execute_read_now(
    manager: &CollectorManager,
    tag: &str,
) -> Result<ReadNowValue, ReadNowRejection> {
    execute_read_now_in(manager, tag, &manager.tag_map()).await
}

/// REST・MCP は経路別の公開範囲で解決し、応答時にも同じタグを公開中か確認する。
pub(crate) async fn execute_read_now_in(
    manager: &CollectorManager,
    tag: &str,
    map: &crate::hub::TagMap,
) -> Result<ReadNowValue, ReadNowRejection> {
    // gate 1: catalog 解決
    let Some(entry) = map.get(tag) else {
        return Err(ReadNowRejection::NotFound);
    };

    let result = read_resolved(manager, tag, map, entry).await;
    // broker の応答を待つ間に公開が止まったり、同名の別タグになったときは値を返さない。
    if let Some(route) = map.publication_route() {
        if manager.published(route).get(tag).map(|t| t.ids) != Some(entry.ids) {
            return Err(ReadNowRejection::NotFound);
        }
    }
    result
}

async fn read_resolved(
    manager: &CollectorManager,
    tag: &str,
    map: &crate::hub::TagMap,
    entry: &crate::hub::TagEntry,
) -> Result<ReadNowValue, ReadNowRejection> {
    require_plc_backed(entry)?;
    let (spec, tag_row) = resolve_read_target(manager, map, entry).await?;

    // gate 4: non-spawning peek(このモジュールの doc comment参照) - 新規に
    // 実機へダイヤルしない。
    let Some(handle) = manager.sessions().handle_for(entry.ids.0) else {
        return Err(ReadNowRejection::NoSession);
    };

    // gate 5: broker への読み取り（R2b-3a-2: 要求は `TagSpec`、結果はタグごとの
    // `Result<Value, ItemError>`。broker はジョブに上限を掛けるので、応答しない
    // セッションでも時間切れで返る - docs/hub/driver/banto-hub-driver-io-design.md §5.5）。
    let results = handle
        .read(vec![spec])
        .await
        .map_err(|err| ReadNowRejection::ReadFailed(err.to_string()))?;
    let value = match results.into_iter().next() {
        Some(Ok(v)) => v,
        Some(Err(err)) => return Err(ReadNowRejection::ReadFailed(err.to_string())),
        None => {
            return Err(ReadNowRejection::ReadFailed(
                "broker から応答がありませんでした".to_string(),
            ))
        }
    };

    Ok(ReadNowValue {
        tag: tag.to_string(),
        value: engineering_value(&tag_row, value),
    })
}

/// gate 2: PLC タグのみ対象(このモジュールの doc comment参照) - internal/
/// computed タグは PLC 接続を経由しないので、その場読みという概念自体が
/// 意味を持たない(cache 読みを使うべき)。
fn require_plc_backed(entry: &crate::hub::TagEntry) -> Result<(), ReadNowRejection> {
    if entry.tag_kind != PLC_TAG_KIND {
        return Err(ReadNowRejection::NotPlcBacked);
    }
    Ok(())
}

/// PLC タグ 1 件の接続と番地を確かめ、読取りの [`TagSpec`] とタグの行にする
/// (単票と [`together`] が共有する)。何も送らない。
async fn resolve_read_target(
    manager: &CollectorManager,
    map: &crate::hub::TagMap,
    entry: &crate::hub::TagEntry,
) -> Result<(TagSpec, banto_tags::Tag), ReadNowRejection> {
    let (connection_id, _group_id, tag_id) = entry.ids;

    let conn = manager
        .plc_connections()
        .get(connection_id)
        .await
        .map_err(map_registry_error)?;

    // gate 3: ①a の gate 5 と同じプロトコルゲート。
    if !manager.sessions().is_broker_managed(&conn.protocol) {
        return Err(ReadNowRejection::UnsupportedProtocol);
    }

    let tag_row = manager
        .tags()
        .get(tag_id)
        .await
        .map_err(map_registry_error)?;

    // catalog の適用待ちで DB 側だけ非公開グループへ移った場合も値を読まない。
    if !map.group_visible(tag_row.collection_group_id) {
        return Err(ReadNowRejection::NotFound);
    }
    let spec = build_plc_read_spec(manager.registry(), &conn, entry, &tag_row)?;
    Ok((spec, tag_row))
}

/// スケーリング(このモジュールの doc comment「スケーリング」節参照):
/// 数値のみ cache 読みと同じ scale_raw を適用する。`Scaling::from_parts`
/// は永続化済みの行に対しては到達不能な Err のみを返す - 防御的に
/// no-scaling へフォールバックする(`crate::write_path::build_plc_write_request`
/// の unscale と同じ流儀)。
fn engineering_value(tag_row: &banto_tags::Tag, value: PlcValue) -> PlcValue {
    match value {
        PlcValue::F64(raw) => {
            let scaling = Scaling::from_parts(
                tag_row.raw_lo,
                tag_row.raw_hi,
                tag_row.eng_lo,
                tag_row.eng_hi,
                "scaling",
            )
            .unwrap_or(None);
            let scaled = match scaling {
                Some(scaling) => scale_raw(raw, &scaling),
                None => raw,
            };
            PlcValue::F64(scaled)
        }
        other => other,
    }
}

/// R2b-2c(docs/hub/driver/banto-hub-driver-address-design.md §4.1・§4.2)/ R2b-3a-2
/// (docs/hub/driver/banto-hub-driver-io-design.md §4.2): 読み取り・書き込み(数値・文字列)が
/// 共有する、PLC タグのアドレス解決。`conn.protocol` のドライバ(`registry`)の
/// `parse_address` にタグの [`banto_tags::tag_kind`] を渡して
/// [`banto_driver_api::DriverAddress`] を得て、その kind と組にした
/// [`TagSpec`] を返す。broker はこれをそのままドライバのセッションへ渡す
/// (R2b-3a-2 で `banto_plc::Address` へ戻す橋をやめた。ビット指定の `bit` を
/// RMW にするかもドライバが決める)。プロトコル名による文法の分岐はここには無い。
/// ドライバが無い・kind が作れない・解析の失敗はすべて `Err(メッセージ)` で、
/// 呼び出し元がそれぞれ `ReadNowRejection::InvalidAddress` /
/// `WriteRejection::InvalidAddress`(422、broker へは渡さない)にする。
/// **副作用は無い**。
pub(crate) fn resolve_plc_address(
    registry: &banto_driver_api::DriverRegistry,
    conn: &banto_tags::PlcConnection,
    entry: &crate::hub::TagEntry,
    tag_row: &banto_tags::Tag,
) -> Result<TagSpec, String> {
    let Some(kind) = banto_tags::tag_kind(
        &tag_row.data_type,
        tag_row.string_length,
        &tag_row.string_encoding,
    ) else {
        return Err(format!("未対応のデータ型です: {}", tag_row.data_type));
    };
    let Some(driver) = registry.get(&conn.protocol) else {
        return Err(format!("ドライバ {} がありません", conn.protocol));
    };
    let driver_address = driver
        .base()
        .parse_address(entry.address.trim(), &kind)
        .map_err(|err| err.message().to_string())?;
    Ok(TagSpec::new(driver_address, kind))
}

/// `entry`/`tag_row` から読み取りの [`TagSpec`] を組み立てる
/// (`crate::write_path::build_plc_write_item`/
/// `build_plc_string_write_item` の読み取り版 - アドレス解決は
/// [`resolve_plc_address`] を共有する)。**副作用は無い**(broker へは
/// 渡さない)。文字列タグの語数・符号化は [`banto_tags::tag_kind`] が
/// `string_length`・`string_encoding` から作る。
///
/// bit-in-word アドレス(T8、`"D100.5"`)は write と違って特別扱いが要らない
/// (ドライバの計画が `bit` つきのアドレスから語を読んでビットを取り出す)。
fn build_plc_read_spec(
    registry: &banto_driver_api::DriverRegistry,
    conn: &banto_tags::PlcConnection,
    entry: &crate::hub::TagEntry,
    tag_row: &banto_tags::Tag,
) -> Result<TagSpec, ReadNowRejection> {
    resolve_plc_address(registry, conn, entry, tag_row).map_err(ReadNowRejection::InvalidAddress)
}
