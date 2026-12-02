//! #1280（docs/hub/hub-manual-write-design.md §4.3）: 書き込み先の指紋。
//!
//! 管理画面からの手動書き込みは、確認のモーダルで見せた書き込み先へだけ送る。Hub は送る
//! のに使う接続の行から指紋を作って書き込みの要求に載せ（[`crate::BrokerHandle::write_expecting_target`]）、
//! broker は**自分のタスクの中で、要求をセッションへ渡す直前に**、セッションを始めたときの
//! 接続の行から作った指紋と比べる。違えば送らない（`ItemError::TargetChanged`）。比べるのも
//! 送るのも同じタスクの中なので、比べてから送るまでの間にセッションが入れ替わることは無い
//! （セッションを新しい設定で作り直すと、新しいタスクになる。`SessionDirectory::stop_and_join`）。
//!
//! ## 入れるもの・除くもの
//!
//! 指紋は**接続の行の全部**から作る。どの欄が届く機器を決めるかをドライバごとに数え上げると
//! 漏れる（Modbus の `unit_id` は接続の ID・ホスト・ポートが同じでも別の機器に届く）ので、
//! 行を JSON の object にしてから、[`CONNECTION_EXCLUDED_FIELDS`] の鍵だけを消す。**新しい欄は
//! 既定で入る**（表に足さない限り入る）。ドライバの設定（`settings`）は鍵の順を揃えた JSON
//! （[`canonical_json`]）にする。秘密は参照（`{"$secret": "<ref>"}`）だけが行にあり、値は入らない。
//!
//! 送り先の種類（実機かシミュレータか）は、行の `simulation` ではなく `simulated` の印で入れる
//! （全部シミュレーションの運転は、行を複製して `simulation` を立てた上でセッションを始めるので、
//! DB の行とセッションの行でこの欄だけが食い違う）。
//!
//! 現在値・品質・書き込みの受付・収集の状態は入れない（送る直前の関門で見る）。
//!
//! 指紋は SHA-256 の 16 進で、プロセスをまたいでも同じ行なら同じ値になる（Hub は同じ作り方の
//! 値を画面へ渡す識別子の一部にする）。

use banto_tags::PlcConnection;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// 接続の行（`PlcConnection` を JSON にした object の鍵）のうち、指紋に入れない欄。
/// ここに無い欄は全部入る。足すときは、その欄を変えても届く機器が変わらない理由を書く。
pub const CONNECTION_EXCLUDED_FIELDS: &[&str] = &[
    // 表示だけ: 接続の名前。届く機器はプロトコルと設定で決まり、名前を変えても同じ機器に届く。
    "name",
    // 送り先の種類は `simulated` の印で別に入れる。全部シミュレーションの運転は複製した行で
    // この欄を立てるので、行の値のまま入れると DB の行とセッションで食い違う。
    "simulation",
];

/// 書き込み先の接続の部分の指紋（このモジュールの doc）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WriteTargetFingerprint(String);

impl WriteTargetFingerprint {
    /// `conn` の行と送り先の種類（`simulated`: シミュレータのセッションか）から作る。
    /// broker のセッション（`SessionDirectory` が始めたときの行）と Hub の照合（DB から読んだ
    /// 行）が、同じこの関数を使う。
    pub fn of_connection(conn: &PlcConnection, simulated: bool) -> Self {
        let row = serde_json::to_value(conn).unwrap_or(Value::Null);
        let mut hasher = Sha256::new();
        hasher.update(b"banto-write-target/connection/v1\n");
        hasher.update(canonical_json_without(&row, CONNECTION_EXCLUDED_FIELDS).as_bytes());
        hasher.update(if simulated {
            &b"\nsimulator"[..]
        } else {
            &b"\nplc"[..]
        });
        Self(hex::encode(hasher.finalize()))
    }

    /// 16 進の文字列。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// `value` を鍵の順を揃えた JSON の文字列にする（object の鍵は辞書順、配列は順のまま）。
/// `serde_json` の `Map` の順は feature（`preserve_order`）で変わるので、自分で並べる。
pub fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

/// `value` が object なら、一番外の鍵のうち `excluded` に挙がったものを除いて
/// [`canonical_json`] にする（入れ子の鍵は除かない）。object でなければそのまま。
pub fn canonical_json_without(value: &Value, excluded: &[&str]) -> String {
    match value {
        Value::Object(map) => {
            let mut kept = map.clone();
            for key in excluded {
                kept.remove(*key);
            }
            canonical_json(&Value::Object(kept))
        }
        other => canonical_json(other),
    }
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                write_canonical(&map[key.as_str()], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn modbus(unit_id: u8) -> PlcConnection {
        let Value::Object(settings) = json!({
            "host": "127.0.0.1", "port": 502, "unit_id": unit_id, "word_order": "high_low",
        }) else {
            unreachable!()
        };
        PlcConnection::from_settings(
            7,
            "line-1".into(),
            "modbus-tcp".into(),
            true,
            false,
            settings,
            1,
        )
    }

    #[test]
    fn the_name_and_the_simulation_column_do_not_change_it() {
        let base = WriteTargetFingerprint::of_connection(&modbus(1), false);
        let mut renamed = modbus(1);
        renamed.name = "line-1（改名）".into();
        assert_eq!(WriteTargetFingerprint::of_connection(&renamed, false), base);
        let mut flagged = modbus(1);
        flagged.simulation = true;
        assert_eq!(WriteTargetFingerprint::of_connection(&flagged, false), base);
    }

    #[test]
    fn every_other_column_and_setting_changes_it() {
        let base = WriteTargetFingerprint::of_connection(&modbus(1), false);
        assert_ne!(
            WriteTargetFingerprint::of_connection(&modbus(2), false),
            base
        );
        assert_ne!(
            WriteTargetFingerprint::of_connection(&modbus(1), true),
            base
        );
        let mut other_id = modbus(1);
        other_id.id = 8;
        assert_ne!(
            WriteTargetFingerprint::of_connection(&other_id, false),
            base
        );
        let mut other_protocol = modbus(1);
        other_protocol.protocol = "slmp".into();
        assert_ne!(
            WriteTargetFingerprint::of_connection(&other_protocol, false),
            base
        );
        let mut other_version = modbus(1);
        other_version.settings_version = 2;
        assert_ne!(
            WriteTargetFingerprint::of_connection(&other_version, false),
            base
        );
        let mut new_setting = modbus(1);
        new_setting.settings.insert("future_key".into(), json!(1));
        assert_ne!(
            WriteTargetFingerprint::of_connection(&new_setting, false),
            base
        );
    }

    #[test]
    fn canonical_json_orders_keys_and_drops_only_the_listed_top_level_keys() {
        let a = json!({ "b": 1, "a": { "y": [2, 1], "x": null }, "name": "n" });
        assert_eq!(
            canonical_json_without(&a, &["name"]),
            r#"{"a":{"x":null,"y":[2,1]},"b":1}"#
        );
        // 新しい鍵は既定で入る。
        let mut with_new = a.clone();
        with_new["c"] = json!(true);
        assert_ne!(
            canonical_json_without(&with_new, &["name"]),
            canonical_json_without(&a, &["name"])
        );
    }
}
