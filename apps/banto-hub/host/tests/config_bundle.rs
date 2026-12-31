//! #1584: 設計例を組み込みの SLMP ドライバーで検査する。Hub の起動・PLC 接続は不要。
mod common;

use banto_hub_core::config_bundle::parse;
use serde_json::{json, Value};

fn example() -> &'static str {
    include_str!("../../../../docs/hub/config-bundle-design.md")
        .split_once("```json")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0
}

#[test]
fn documented_slmp_bundle_round_trips_after_normalization() {
    let drivers = common::hub_drivers();
    let bundle = parse(&drivers.registry, example().as_bytes()).unwrap();
    let normalized = serde_json::to_value(bundle).unwrap();
    assert_eq!(normalized["tags"][0]["name"], "alive");
    assert_eq!(normalized["tags"][1]["address"], "D100");
    assert_eq!(normalized["wordBlocks"][0]["wordCount"], 320016);
    let mut equivalent: Value = serde_json::from_str(example()).unwrap();
    equivalent["tags"][0]["address"] = json!("d00100");
    for body in [&normalized, &equivalent] {
        let again = parse(&drivers.registry, &serde_json::to_vec(body).unwrap()).unwrap();
        assert_eq!(serde_json::to_value(again).unwrap(), normalized);
    }
}

#[test]
fn native_slmp_bundle_errors_identify_the_offending_field() {
    let drivers = common::hub_drivers();
    let invalid = |body: &Value, field: &str| {
        let error = parse(&drivers.registry, &serde_json::to_vec(body).unwrap())
            .err()
            .unwrap_or_else(|| panic!("accepted invalid {field}"));
        assert_eq!(error.field, field, "{}", error.message);
        assert!(!error.message.trim().is_empty(), "{field}");
    };
    let original: Value = serde_json::from_str(example()).unwrap();
    for (pointer, value, field) in [
        (
            "/connections/0/settings/cpu_type",
            json!("L"),
            "connections[0].settings.cpu_type",
        ),
        (
            "/connections/0/settings/port",
            json!(0),
            "connections[0].settings.port",
        ),
        ("/tags/0/address", json!("D100.1"), "tags[0].address"),
        ("/tags/1/writeKind", json!("other"), "tags[1].writeKind"),
        ("/groups/0/writable", json!("true"), "groups[0].writable"),
        ("/version", json!(1), "version"),
        (
            "/wordBlocks/0/address",
            json!("@plan"),
            "wordBlocks[0].address",
        ),
        (
            "/wordBlocks/0/address",
            json!("ZR16777215"),
            "wordBlocks[0].address",
        ),
    ] {
        let mut body = original.clone();
        *body.pointer_mut(pointer).unwrap() = value;
        invalid(&body, field);
    }
    let mut body = original.clone();
    body["tags"][0]["writable"] = json!(true);
    invalid(&body, "tags[0].writable");
    // 末尾自体は有効だが、2 語を使う i32 は次の番地が範囲外。
    let mut body = original;
    body["tags"][0]["address"] = json!("D16777215");
    body["tags"][0]["dataType"] = json!("i32");
    invalid(&body, "tags[0].address");
}
