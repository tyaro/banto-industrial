use super::*;
use crate::db_resources::{validate_definition, Definition};
use serde_json::json;

fn fixture() -> Recipe {
    let definition:Definition=serde_json::from_value(json!({
        "connectionId":1,"schema":"plant","table":"secret_view","mode":"page",
        "columns":[
            {"name":"id","column":"internal","role":"output","dataType":"int32","nullable":false},
            {"name":"n","column":"amount","role":"output","dataType":"int32","nullable":false},
            {"name":"line","column":"line","role":"argument","dataType":"int16","nullable":true}
        ],
        "page":{"key":["id"],"filters":[{"column":"n","ops":["gte","isNull"]}],
        "sorts":[[{"column":"n","direction":"desc"}],[{"column":"id","direction":"asc"}]],"maxPageSize":5}
    })).unwrap();
    Recipe {
        id: 1,
        version: "v".into(),
        operations: vec!["rows".into()],
        definition,
    }
}

#[test]
fn page_requires_explicit_mode_stable_outputs_and_allow_lists() {
    let d = fixture().definition;
    assert!(validate_definition("dataset", &d).is_ok());
    for (field, value) in [
        ("key", json!([])),
        ("key", json!(["id", "id"])),
        ("key", json!(["line"])),
        ("filters", json!([{"column":"n","ops":["gt","gt"]}])),
        ("filters", json!([{"column":"n","ops":["like"]}])),
        ("sorts", json!([[]])),
        ("sorts", json!([[{"column":"id","direction":"ASC"}]])),
        ("maxPageSize", json!(0)),
        ("maxPageSize", json!(501)),
    ] {
        let mut raw = json!(d);
        raw["page"][field] = value;
        let bad = serde_json::from_value(raw).unwrap();
        assert!(validate_definition("dataset", &bad).is_err());
    }
    for i in 0..2 {
        let mut bad = d.clone();
        bad.columns[i].nullable = true;
        assert!(validate_definition("dataset", &bad).is_err());
    }
    let mut bad = d.clone();
    bad.mode = None;
    assert!(validate_definition("dataset", &bad).is_err());
    let mut bad = d;
    bad.page = None;
    assert!(validate_definition("dataset", &bad).is_err());
}

#[tokio::test]
async fn public_schema_includes_page_limits_without_physical_names() {
    use crate::db_resources::{
        create, dataset_list, dataset_schema, issue,
        tests::{dataset, grant, pool, publish},
    };
    let db = pool().await;
    let mut input = dataset();
    input.definition = fixture().definition;
    input.definition.connection_id = 901;
    let r = publish(&db, create(&db, "admin", input).await.unwrap()).await;
    let key = issue(&db, "admin", grant(&r, "schema")).await.unwrap();
    assert_eq!(
        dataset_list(&db, &key.secret).await.unwrap()[0]["name"],
        "recipe"
    );
    let schema = dataset_schema(&db, &key.secret, "recipe").await.unwrap();
    assert_eq!(schema["mode"], "page");
    assert_eq!(schema["page"]["key"], json!(["id"]));
    assert_eq!(schema["maxRows"], 5);
    assert_eq!(schema["maxFilters"], 256);
    for physical in ["secret_view", "internal", "amount"] {
        assert!(!schema.to_string().contains(physical));
    }
}

fn request() -> Value {
    json!({"correlationId":"first","contractVersion":"v","args":{"line":null}})
}

#[test]
fn request_rejects_duplicate_fields_wrong_types_and_unregistered_terms() {
    let r = fixture();
    let cursors = PageCursors::default();
    let check = |s: &str| assert!(matches!(parse(s.as_bytes(), &r, 1, &cursors), Err(Invalid)));
    for part in [
        r#""args":{"line":1,"line":2}"#,
        r#""args":{"line":1},"args":{"line":2}"#,
        r#""args":{"line":1},"filters":[{"column":"n","op":"gte","value":1,"value":2}]"#,
        r#""args":{"line":1},"sort":[{"column":"n","column":"n","direction":"desc"}]"#,
    ] {
        check(&format!(
            r#"{{"correlationId":"r","contractVersion":"v",{part}}}"#
        ));
    }
    for (key, value) in [
        ("args", json!({})),
        ("args", json!({"line":32768})),
        ("args", json!({"line":1,"n":2})),
        ("cursor", Value::Null),
        ("pageSize", json!(6)),
        ("pageSize", json!(0)),
        ("pageSize", Value::Null),
        ("sort", json!([])),
        ("sort", json!([["n", "desc"]])),
        ("sort", json!([{"column":"n","direction":"asc"}])),
        (
            "filters",
            json!([{"column":"n","op":"isNull","value":null}]),
        ),
        ("filters", json!([{"column":"n","op":"gte","value":null}])),
        ("filters", json!([{"column":"n","op":"gte","value":"2"}])),
        ("filters", json!([{"column":"id","op":"gte","value":2}])),
        ("filters", json!([{"column":"n","op":"gt","value":2}])),
        (
            "filters",
            Value::Array(vec![json!({"column":"n","op":"isNull"}); 257]),
        ),
    ] {
        let mut body = request();
        body[key] = value;
        check(&body.to_string());
    }
}

#[tokio::test]
async fn cursor_binds_subject_resource_contract_and_every_condition() {
    let r = fixture();
    let cursors = PageCursors::default();
    let read = |body: &Value, r: &Recipe, key| parse(body.to_string().as_bytes(), r, key, &cursors);
    let mut body = request();
    let (_, q, next) = read(&body, &r, 1).unwrap();
    assert_eq!(q.page_size, 5);
    assert_eq!(q.sort.len(), 2);
    assert_eq!(q.sort[1].column, "id");
    assert_eq!(q.sort[1].direction, "asc");
    let response = next
        .issue(&cursors, "v", vec![json!({"id":2,"n":17})])
        .unwrap();
    body["cursor"] = response["nextCursor"].clone();
    body["correlationId"] = json!("second");
    assert_eq!(
        read(&body, &r, 1).unwrap().1.after.unwrap(),
        vec![json!(17), json!(2)]
    );
    assert!(matches!(read(&body, &r, 2), Err(Invalid)));
    let mut other = fixture();
    other.id = 2;
    assert!(matches!(read(&body, &other, 1), Err(Invalid)));
    let mut updated = fixture();
    updated.version = "new".into();
    let mut renewed = body.clone();
    renewed["contractVersion"] = json!("new");
    assert!(matches!(read(&renewed, &updated, 1), Err(Invalid)));
    for (field, value) in [
        ("args", json!({"line":1})),
        ("pageSize", json!(1)),
        ("sort", json!([{"column":"id","direction":"asc"}])),
        ("filters", json!([{"column":"n","op":"gte","value":1}])),
    ] {
        let mut changed = body.clone();
        changed[field] = value;
        assert!(matches!(read(&changed, &r, 1), Err(Invalid)));
    }
    assert!(matches!(
        parse(body.to_string().as_bytes(), &r, 1, &PageCursors::default()),
        Err(DatasetError::CursorExpired)
    ));
}
