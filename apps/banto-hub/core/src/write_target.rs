//! #1280（docs/hub/hub-manual-write-design.md §4.3）: 管理画面からの手動書き込みの
//! 書き込み先の識別子と、確認のモーダルに見せる書き込み先。
//!
//! 画面は確認のモーダルを開くときに `GET /api/tags/{id}/write-target` で書き込み先を読み、
//! 「書き込む」で識別子（`target`）を `expectedTarget` として送り返す。サーバーは送るのに
//! 使う一組（接続の行・タグの行・送り先の種類）を一度だけ読み、同じ作り方の識別子と照合して
//! から、その一組だけで組み立てて送る（`crate::write_path` の管理 UI の経路）。
//!
//! ## 識別子に入れるもの
//!
//! - **接続の行の全部**: `banto_broker::WriteTargetFingerprint::of_connection`（broker の
//!   セッションが持つ指紋と同じ作り方。除く欄は `banto_broker::CONNECTION_EXCLUDED_FIELDS`）。
//! - **タグの行の全部**: 行を JSON の object にしてから [`TAG_EXCLUDED_FIELDS`] の鍵だけを
//!   消す。どの欄が書き込みに効くかを数え上げない（文字列タグの `string_length`・
//!   `string_encoding` は書く範囲と送るバイトを変える）。**新しい欄は既定で入る**。
//! - 送り先の種類（`plc` / `simulator`）と、収集の形（全部シミュレーションか）。
//!
//! 現在値・品質・`write_enabled`・収集の状態は入れない（送る直前の関門で見る）。
//!
//! 識別子は SHA-256 の 16 進。画面は中を見ない。

use banto_broker::{canonical_json, canonical_json_without, WriteTargetFingerprint};
use banto_tags::{PlcConnection, Tag};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// タグの行（`banto_tags::Tag` を JSON にした object の鍵）のうち、識別子に入れない欄。
/// ここに無い欄は全部入る。足すときは、その欄を変えても送る中身・送る先が変わらない理由を書く。
pub const TAG_EXCLUDED_FIELDS: &[&str] = &[
    // 表示だけ: タグの説明。
    "comment",
    // 表示だけ: 単位の文字（スケーリングは raw_lo〜eng_hi の欄で入る）。
    "unit", // 表示だけ: 表示の小数桁（送る値は丸めない）。
    "decimals",
    // 行の版: 説明だけを直しても増える。中身の欄はそれぞれ入っているので、版は要らない。
    "revision",
];

/// 送り先の種類の語（`write_path` の `WriteTarget::as_str` と同じ）。
pub const DESTINATION_SIMULATOR: &str = "simulator";

/// 接続の部分の指紋（broker のセッションに載せる指紋と同じ）。`destination` が
/// `simulator` ならシミュレータのセッションの指紋。
pub fn connection_fingerprint(
    conn: &PlcConnection,
    destination: Option<&str>,
) -> WriteTargetFingerprint {
    WriteTargetFingerprint::of_connection(conn, destination == Some(DESTINATION_SIMULATOR))
}

/// 書き込み先の識別子（このモジュールの doc）。`conn` は PLC タグの接続の行（internal タグは
/// `None`）、`destination` は送り先の種類（`plc` / `simulator`、internal タグは `None`）。
pub fn target_identifier(
    conn: Option<&PlcConnection>,
    tag_row: &Tag,
    destination: Option<&str>,
    all_simulation: bool,
) -> String {
    let connection = conn.map(|conn| {
        connection_fingerprint(conn, destination)
            .as_str()
            .to_string()
    });
    let tag = serde_json::to_value(tag_row).unwrap_or(Value::Null);
    let tag = canonical_json_without(&tag, TAG_EXCLUDED_FIELDS);
    let whole = json!({
        "connection": connection,
        "tag": tag,
        "destination": destination,
        "allSimulation": all_simulation,
    });
    let mut hasher = Sha256::new();
    hasher.update(b"banto-write-target/v1\n");
    hasher.update(canonical_json(&whole).as_bytes());
    hex::encode(hasher.finalize())
}

/// `GET /api/tags/{id}/write-target` の応答（§4.3）。画面は書き込み先をこの応答から描き、
/// `target` を書き込みの `expectedTarget` に送り返す。
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AdminWriteTarget {
    pub tag_id: i64,
    /// 外部名（`接続.グループ.タグ`）。
    pub tag: String,
    pub writable: bool,
    /// 書けないときの理由（§7.1）: `not_writable`・`computed_tag`・`db_tag`・`tag_disabled`・
    /// `write_unsupported_protocol`・`writes_disabled`・`collection_not_running`、
    /// `settings_not_applied`（catalog と DB の設定が揃っていない。設定の反映を待っている
    /// ので、少し待ってから開き直す。PR #1381 のレビュー P2）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    /// 書き込み先の識別子（不透明）。
    pub target: String,
    /// 送り先の種類（`plc` / `simulator`。internal タグは `null`）。
    pub destination: Option<&'static str>,
    /// PLC タグの接続（internal タグは `null`）。
    pub connection: Option<AdminWriteConnection>,
    pub address: String,
    pub data_type: String,
    pub tag_kind: String,
    pub scaling: Option<AdminWriteScaling>,
    pub string_length: Option<i64>,
    pub string_encoding: String,
    pub unit: Option<String>,
}

/// 書き込み先の接続（画面に見せるもの）。`settings` はドライバの設定のうち秘密の参照を
/// 除いた全部（Modbus の `unit_id` など、届く機器を決める欄を含む）。
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AdminWriteConnection {
    pub id: i64,
    pub name: String,
    pub protocol: String,
    pub host: Option<String>,
    pub port: Option<i64>,
    pub settings: serde_json::Map<String, Value>,
}

impl AdminWriteConnection {
    pub fn of(conn: &PlcConnection) -> Self {
        let settings: serde_json::Map<String, Value> = conn
            .settings
            .iter()
            .filter(|(_, value)| !banto_tags::settings_json::is_secret_ref(value))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        Self {
            id: conn.id,
            name: conn.name.clone(),
            protocol: conn.protocol.clone(),
            host: settings
                .get("host")
                .and_then(Value::as_str)
                .map(str::to_string),
            port: settings.get("port").and_then(Value::as_i64),
            settings,
        }
    }
}

/// スケーリング（raw ↔ 工学値）。
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AdminWriteScaling {
    pub raw_lo: f64,
    pub raw_hi: f64,
    pub eng_lo: f64,
    pub eng_hi: f64,
}

impl AdminWriteScaling {
    pub fn of(tag_row: &Tag) -> Option<Self> {
        tag_row.scaling().map(|s| Self {
            raw_lo: s.raw_lo,
            raw_hi: s.raw_hi,
            eng_lo: s.eng_lo,
            eng_hi: s.eng_hi,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn() -> PlcConnection {
        let Value::Object(settings) = json!({
            "host": "127.0.0.1", "port": 502, "unit_id": 1, "word_order": "high_low",
        }) else {
            unreachable!()
        };
        PlcConnection::from_settings(
            3,
            "line-1".into(),
            "modbus-tcp".into(),
            true,
            false,
            settings,
            1,
        )
    }

    fn tag() -> Tag {
        Tag {
            id: 11,
            name: "level".into(),
            comment: "タンクの液位".into(),
            collection_group_id: 5,
            address: "40001".into(),
            data_type: "string".into(),
            string_length: Some(4),
            string_encoding: "utf8".into(),
            raw_lo: None,
            raw_hi: None,
            eng_lo: None,
            eng_hi: None,
            unit: Some("mm".into()),
            decimals: 1,
            enabled: true,
            stored_writable: true,
            write_kind: "normal".to_string(),
            tag_kind: "plc".into(),
            expression: None,
            retain: false,
            revision: 1,
        }
    }

    fn id_of(conn: &PlcConnection, tag: &Tag) -> String {
        target_identifier(Some(conn), tag, Some("plc"), false)
    }

    #[test]
    fn the_display_only_fields_do_not_change_the_identifier() {
        let base = id_of(&conn(), &tag());
        let mut c = conn();
        c.name = "line-1（改名）".into();
        assert_eq!(id_of(&c, &tag()), base, "接続の名前");
        let mut t = tag();
        t.comment = "説明を直した".into();
        t.revision += 1;
        assert_eq!(id_of(&conn(), &t), base, "タグの説明と行の版");
        let mut t = tag();
        t.unit = Some("cm".into());
        t.decimals = 3;
        assert_eq!(id_of(&conn(), &t), base, "単位と表示の桁");
    }

    #[test]
    fn every_field_outside_the_tables_changes_the_identifier() {
        let base = id_of(&conn(), &tag());
        let mut c = conn();
        c.settings.insert("unit_id".into(), json!(2));
        assert_ne!(id_of(&c, &tag()), base, "unit_id");
        let mut c = conn();
        c.settings.insert("a_future_setting".into(), json!("x"));
        assert_ne!(id_of(&c, &tag()), base, "新しい設定の鍵も入る");
        type Change = Box<dyn Fn(&mut Tag)>;
        let changes: Vec<(&str, Change)> = vec![
            ("address", Box::new(|t| t.address = "40002".into())),
            ("data_type", Box::new(|t| t.data_type = "u16".into())),
            ("string_length", Box::new(|t| t.string_length = Some(5))),
            (
                "string_encoding",
                Box::new(|t| t.string_encoding = "shift_jis".into()),
            ),
            ("raw_lo", Box::new(|t| t.raw_lo = Some(0.0))),
            ("eng_hi", Box::new(|t| t.eng_hi = Some(100.0))),
            ("group", Box::new(|t| t.collection_group_id = 6)),
            ("id", Box::new(|t| t.id = 12)),
            ("name", Box::new(|t| t.name = "level2".into())),
            ("tag_kind", Box::new(|t| t.tag_kind = "internal".into())),
        ];
        for (label, change) in changes {
            let mut t = tag();
            change(&mut t);
            assert_ne!(id_of(&conn(), &t), base, "{label}");
        }
        assert_ne!(
            target_identifier(Some(&conn()), &tag(), Some("simulator"), false),
            base,
            "送り先の種類"
        );
        assert_ne!(
            target_identifier(Some(&conn()), &tag(), Some("plc"), true),
            base,
            "収集の形"
        );
    }

    #[test]
    fn a_new_tag_column_is_in_by_default() {
        // 行の object に鍵が増えたら(= 新しい欄)、表に足さない限り識別子が変わる。
        let row = serde_json::to_value(tag()).unwrap();
        let mut grown = row.clone();
        grown["aNewColumn"] = json!(1);
        assert_ne!(
            canonical_json_without(&grown, TAG_EXCLUDED_FIELDS),
            canonical_json_without(&row, TAG_EXCLUDED_FIELDS)
        );
    }
}
