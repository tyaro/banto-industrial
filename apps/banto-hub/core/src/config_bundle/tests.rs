use super::*;
use serde_json::json;

fn check(input: Value) -> Result<Bundle, FieldError> {
    let registry = crate::test_support::test_drivers().registry;
    parse(&registry, &serde_json::to_vec(&input).unwrap())
}

fn tag(name: &str) -> Value {
    json!({"connection":"line1","group":"status","name":name,"enabled":true,
        "address":"D100","dataType":"i16","writeKind":"normal"})
}

#[test]
fn strict_json_does_not_echo_supplied_fields_or_values() {
    let registry = crate::test_support::test_drivers().registry;
    for body in [
        r#"{"version":2,"ver\u0073ion":2,"bundle":"private"}"#,
        r#"{"version":2,"bundle":"private","privateKey":"private"}"#,
        r#"{"version":2,"bundle":"private","tags":null}"#,
        r#"{"version":2,"bundle":"private","tags":[[]]}"#,
        r#"{"version":2,"bundle":"private","connections":[{"name":"c","protocol":"slmp","settings":{"host":"a","port":1,"port":2},"enabled":true,"simulation":false}]}"#,
        r#"{"version":2,"bundle":"private","connections":[{"name":"c","protocol":"slmp","settings":{"host":"a","port":1,"password":null},"enabled":true,"simulation":false}]}"#,
        r#"[1,"private",false,[],[],[],[]]"#,
    ] {
        let err = parse(&registry, body.as_bytes()).unwrap_err();
        assert!(!err.field.contains("private") && !err.message.contains("private"));
    }
}

#[test]
fn prune_needs_four_explicit_lists_and_version_is_required() {
    let sparse = json!({"version":2,"bundle":"project"});
    assert!(!check(sparse).unwrap().prune);
    let full = json!({"version":2,"bundle":"project","prune":true,"connections":[],"groups":[],"tags":[],"wordBlocks":[]});
    assert!(check(full.clone()).unwrap().prune);
    for key in [
        "version",
        "bundle",
        "connections",
        "groups",
        "tags",
        "wordBlocks",
    ] {
        let mut input = full.clone();
        input.as_object_mut().unwrap().remove(key);
        assert!(check(input.clone()).is_err());
        input[key] = Value::Null;
        assert!(check(input).is_err());
    }
    assert!(check(json!({"version":2,"bundle":"test","prune":"false"})).is_err());
}

#[test]
fn stable_order_defaults_and_saved_parents() {
    let mut original = json!({"version":2,"bundle":"test","connections":[{"name":"other","protocol":"slmp",
        "enabled":true,"simulation":false,"settings":{"host":"192.0.2.10","port":5007}}],
        "tags":[tag("b"),tag("a")]});
    let normalized = serde_json::to_value(check(original.clone()).unwrap()).unwrap();
    assert_eq!(normalized["tags"][0]["name"], "a");
    original["connections"][0]["settings"]["cpu_type"] = json!("R");
    original["connections"][0]["settings"]["word_order"] = json!("low_high");
    original["tags"].as_array_mut().unwrap().reverse();
    original["prune"] = json!(false);
    original["groups"] = json!([]);
    original["wordBlocks"] = json!([]);
    assert_eq!(normalized, original);
    for (key, value) in [
        ("port", json!("5007")),
        ("cpu_type", json!("private")),
        ("password", json!("private")),
    ] {
        let mut input = original.clone();
        input["connections"][0]["settings"][key] = value;
        let err = check(input).unwrap_err();
        assert!(!err.message.contains("private"));
    }
    assert!(parse(
        &DriverRegistry::new(),
        &serde_json::to_vec(&original).unwrap()
    )
    .is_err());
}

#[test]
fn group_period_and_all_publication_routes_are_explicit() {
    let mut input = json!({"version":2,"bundle":"x","groups":[{"name":"g","connection":"line1","periodMs":100,
        "enabled":true,"writable":true,"publication":{"rest":true,"grpc":false,"opcua":false,"mcp":false,"mqtt":false}}]});
    check(input.clone()).unwrap();
    for route in ["rest", "grpc", "opcua", "mcp", "mqtt"] {
        let mut invalid = input.clone();
        invalid["groups"][0]["publication"]
            .as_object_mut()
            .unwrap()
            .remove(route);
        assert!(check(invalid).is_err());
    }
    input["groups"][0]["periodMs"] = json!(123);
    assert_eq!(
        check(input.clone()).unwrap_err().field,
        "groups[0].periodMs"
    );
    input["groups"][0]["periodMs"] = json!(100);
    input["groups"][0]["publication"] = json!([true, false, false, false, false]);
    assert!(check(input).is_err());
}

#[test]
fn normalized_names_are_unique_and_word_blocks_share_connection_timing() {
    let connection = json!({"name":"line1","protocol":"slmp","enabled":true,"simulation":false,
        "settings":{"host":"192.0.2.10","port":5007}});
    let group = json!({"name":"status","connection":"line1","periodMs":1000,"enabled":true,"writable":false,
        "publication":{"rest":true,"grpc":false,"opcua":false,"mcp":false,"mqtt":false}});
    let block = json!({"name":"line1.plan.rows","connection":"line1","address":"ZR100000","wordCount":320016,"writable":true});
    let mut input = json!({"version":2,"bundle":"x","connections":[connection],"groups":[group],"wordBlocks":[block]});
    for field in ["connections", "groups", "wordBlocks"] {
        let mut duplicate = input.clone();
        let row = duplicate[field][0].clone();
        duplicate[field].as_array_mut().unwrap().push(row);
        if field == "connections" {
            duplicate[field][1]["name"] = json!(" line1 ");
        }
        assert_eq!(
            check(duplicate).unwrap_err().field,
            format!("{field}[1].name")
        );
    }
    input["wordBlocks"].as_array_mut().unwrap().push(json!({
        "name":"line1.plan.extra","connection":"line1","address":"D0","wordCount":1,"writable":false,
        "timing":{"deadlineMs":1000,"reserveMs":300,"stepMs":50}
    }));
    assert_eq!(
        check(input.clone()).unwrap_err().field,
        "wordBlocks[1].timing"
    );
    input["connections"][0]["simulation"] = json!(true);
    assert_eq!(check(input).unwrap_err().field, "wordBlocks[0].connection");
}

#[test]
fn rejects_invalid_tag_fields_and_colliding_external_names() {
    let mut input = json!({"version":2,"bundle":"x","tags":[tag("a"),tag("b")]});
    for (field, value) in [
        ("address", "private"),
        ("dataType", "private"),
        ("writeKind", "private"),
        ("name", "a"),
    ] {
        let mut invalid = input.clone();
        invalid["tags"][1][field] = json!(value);
        let err = check(invalid).unwrap_err();
        assert_eq!(err.field, format!("tags[1].{field}"));
        assert!(!err.message.contains("private"));
    }
    input["tags"][0]["name"] = json!("a.b");
    input["tags"][1]["group"] = json!("status.a");
    assert_eq!(check(input.clone()).unwrap_err().field, "tags[1].name");
    input["tags"] = json!([tag("a")]);
    input["wordBlocks"] = json!([{"name":"line1.status.a","connection":"line1","address":"D0","wordCount":10,"writable":false}]);
    assert_eq!(check(input).unwrap_err().field, "wordBlocks[0].name");
}

/// 版 1 の形は、何を直すかが分かる位置と理由で断る。値は返さない。
#[test]
fn version_1_and_its_rows_are_refused_with_the_way_to_fix_them() {
    // 版の検査は行の解釈より先。
    let old = json!({"version":1,"bundle":"x","groups":[{"private":1}]});
    let err = check(old).unwrap_err();
    assert_eq!(err.field, "version");
    for hint in ["groups[]", "tags[]", "writable"] {
        assert!(err.message.contains(hint), "{}", err.message);
    }
    assert_eq!(
        check(json!({"version":3,"bundle":"x"})).unwrap_err().field,
        "version"
    );

    let group = json!({"name":"g","connection":"line1","periodMs":1000,"enabled":true,"writable":true,
        "publication":{"rest":true,"grpc":false,"opcua":false,"mcp":false,"mqtt":false}});
    let mut without = group.clone();
    without.as_object_mut().unwrap().remove("writable");
    let mut text = group.clone();
    text["writable"] = json!("private");
    for bad in [without, text] {
        let err =
            check(json!({"version":2,"bundle":"x","groups":[group.clone(), bad]})).unwrap_err();
        assert_eq!(err.field, "groups[1].writable");
        assert!(!err.message.contains("private"));
    }
    for value in [json!(true), json!(false), json!("private")] {
        let mut old = tag("b");
        old["writable"] = value;
        let err = check(json!({"version":2,"bundle":"x","tags":[tag("a"), old]})).unwrap_err();
        assert_eq!(err.field, "tags[1].writable");
        assert!(err.message.contains("groups[].writable"), "{}", err.message);
        assert!(!err.message.contains("private"));
    }
}

/// 読み取り専用の番地には、通常のタグは置けるが、生存信号は置けない。
#[test]
fn a_heartbeat_needs_a_writable_address() {
    let mut registry = DriverRegistry::new();
    let driver = crate::test_support::FakePlcDriver::with_grammar("slmp", "modbus-tcp");
    registry
        .register(banto_driver_api::DriverEntry::session(std::sync::Arc::new(
            driver,
        )))
        .unwrap();
    let parse = |address: &str, kind: &str| {
        let mut row = tag("a");
        row["address"] = json!(address);
        row["writeKind"] = json!(kind);
        let body = json!({"version":2,"bundle":"x","tags":[row]});
        parse(&registry, &serde_json::to_vec(&body).unwrap())
    };
    parse("30001", "normal").unwrap();
    parse("40001", "heartbeat").unwrap();
    assert_eq!(
        parse("30001", "heartbeat").unwrap_err().field,
        "tags[0].writeKind"
    );
}
