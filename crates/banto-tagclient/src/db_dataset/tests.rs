use super::*;
use crate::db_command::tests::{client, quick, reply, serve, test_key, Then};
use serde_json::json;

pub(super) fn field(name: &str, data_type: &str, nullable: bool) -> DbDatasetField {
    DbDatasetField {
        name: name.into(),
        data_type: data_type.into(),
        nullable,
        max_bytes: (data_type == "string").then_some(8),
        precision: (data_type == "decimal").then_some(8),
        scale: (data_type == "decimal").then_some(2),
    }
}

pub(super) const TYPES: [&str; 9] = [
    "bool",
    "int16",
    "int32",
    "int64",
    "decimal",
    "float32",
    "float64",
    "string",
    "timestamp",
];

/// One column of every type (`c_bool` ...), all nullable.
fn schema() -> DbDatasetSchema {
    DbDatasetSchema {
        name: "recipe".into(),
        contract_version: "v-r17".into(),
        mode: "zeroOrOne".into(),
        max_rows: 1,
        operations: vec!["schema".into(), "rows".into()],
        args: vec![field("number", "int32", false)],
        columns: TYPES
            .iter()
            .map(|t| field(&format!("c_{t}"), t, true))
            .collect(),
        page: None,
        max_filters: None,
    }
}

fn row() -> Value {
    json!({
        "c_bool": true,
        "c_int16": -32768,
        "c_int32": 2147483647,
        "c_int64": "-9223372036854775808",
        "c_decimal": "-123456.50",
        "c_float32": f64::from(0.1f32),
        "c_float64": 0.1,
        "c_string": "\u{3042}ab",
        "c_timestamp": "2026-12-19T01:00:00.123456Z",
    })
}

fn answer(rows: Value) -> Value {
    json!({"contractVersion": "v-r17", "rows": rows, "nextCursor": null})
}

fn args() -> Vec<(String, DbValue)> {
    vec![("number".into(), DbValue::Int32(42))]
}

fn read(status: u16, body: &str) -> std::result::Result<Option<DbRow>, DbRowsError> {
    classify(
        StatusCode::from_u16(status).unwrap(),
        body.as_bytes(),
        &schema(),
    )
}

fn rejected(code: &str) -> DbRowsError {
    DbRowsError::Rejected { code: code.into() }
}

#[test]
fn a_row_of_every_type_is_read_in_the_schemas_order() {
    let row = read(200, &answer(json!([row()])).to_string())
        .unwrap()
        .unwrap();
    let expected = [
        DbValue::Bool(true),
        DbValue::Int16(i16::MIN),
        DbValue::Int32(i32::MAX),
        DbValue::Int64(i64::MIN),
        DbValue::Decimal("-123456.50".into()),
        DbValue::Float32(0.1),
        DbValue::Float64(0.1),
        DbValue::String("\u{3042}ab".into()),
        DbValue::Timestamp("2026-12-19T01:00:00.123456Z".into()),
    ];
    let names: Vec<_> = row.iter().map(|(name, _)| name.to_owned()).collect();
    let columns: Vec<_> = TYPES.iter().map(|t| format!("c_{t}")).collect();
    assert_eq!(names, columns);
    assert_eq!(row.get("c_int64"), Some(&expected[3]));
    assert_eq!(row.get("number"), None);
    let shown = format!("{row:?}");
    for hidden in ["32768", "2147483647", "123456", "0.1", "ab", "2026"] {
        assert!(!shown.contains(hidden), "{shown}");
    }
    assert!(shown.contains("c_decimal") && shown.contains("Decimal"));
    let values: Vec<_> = row.into_values().into_iter().map(|(_, v)| v).collect();
    assert_eq!(values, expected);
}

#[test]
fn zero_rows_is_none_and_nulls_need_a_nullable_column() {
    assert_eq!(read(200, &answer(json!([])).to_string()), Ok(None));
    let nulls: Map<String, Value> = TYPES
        .iter()
        .map(|t| (format!("c_{t}"), Value::Null))
        .collect();
    let body = answer(json!([nulls])).to_string();
    let row = read(200, &body).unwrap().unwrap();
    assert!(row.iter().all(|(_, value)| *value == DbValue::Null));
    for (index, data_type) in TYPES.iter().enumerate() {
        let mut strict = schema();
        strict.columns[index].nullable = false;
        assert_eq!(
            classify(StatusCode::OK, body.as_bytes(), &strict),
            Err(DbRowsError::Protocol),
            "{}",
            data_type
        );
    }
}

/// What the Hub can answer is not refused.
#[test]
fn the_edges_of_the_hubs_forms_are_accepted() {
    for (column, value) in [
        ("c_decimal", json!("0.00")),
        ("c_decimal", json!("-0.50")),
        ("c_decimal", json!("999999.99")),
        ("c_string", json!("")),
        ("c_string", json!("12345678")),
        ("c_timestamp", json!("2026-12-19T01:00:00Z")),
        ("c_timestamp", json!("2026-12-19T01:00:00.123Z")),
        ("c_timestamp", json!("0000-02-29T00:00:00Z")),
        ("c_timestamp", json!("9999-12-31T23:59:59.999999Z")),
        ("c_float32", json!(f64::from(f32::MAX))),
        ("c_float64", json!(f64::MAX)),
        ("c_float64", json!(0.0)),
        ("c_float32", json!(0.0)),
        ("c_float32", json!(-0.0)),
        // The smallest subnormal.
        ("c_float32", json!(f64::from(f32::from_bits(1)))),
        ("c_timestamp", json!("2000-02-29T00:00:00Z")),
        ("c_timestamp", json!("2024-02-29T00:00:00Z")),
        ("c_timestamp", json!("2026-02-28T00:00:00Z")),
        ("c_timestamp", json!("2026-01-31T00:00:00Z")),
        ("c_timestamp", json!("2026-04-30T00:00:00Z")),
    ] {
        let mut row = row();
        row[column] = value.clone();
        let read = read(200, &answer(json!([row])).to_string());
        assert!(matches!(read, Ok(Some(_))), "{column} {value}: {read:?}");
    }
    // Every bit of a float64 survives (`float_roundtrip`).
    let mut bits = 1u64;
    while bits < 0x7ff0_0000_0000_0000 {
        let number = f64::from_bits(bits);
        let mut row = row();
        row["c_float64"] = json!(number);
        let read = read(200, &answer(json!([row])).to_string())
            .unwrap()
            .unwrap();
        assert_eq!(read.get("c_float64"), Some(&DbValue::Float64(number)));
        bits += 0x0000_9abc_def1_2345;
    }
}

#[test]
fn an_answer_that_does_not_agree_returns_no_row() {
    let mut bodies = Vec::new();
    for (column, value) in [
        ("c_bool", json!(1)),
        ("c_bool", json!("true")),
        ("c_int16", json!(32768)),
        ("c_int16", json!(1.0)),
        ("c_int16", json!("1")),
        ("c_int32", json!(-2147483649i64)),
        ("c_int32", json!(1.5)),
        ("c_int64", json!(1)),
        ("c_int64", json!("01")),
        ("c_int64", json!("-0")),
        ("c_int64", json!("+1")),
        ("c_int64", json!("9223372036854775808")),
        ("c_decimal", json!(1.5)),
        ("c_decimal", json!("1.005")),
        ("c_decimal", json!("1000000")),
        ("c_decimal", json!("1e3")),
        ("c_decimal", json!("NaN")),
        ("c_float32", json!("1")),
        ("c_float32", json!(1e39)),
        ("c_float64", json!("1")),
        ("c_string", json!("123456789")),
        ("c_string", json!(1)),
        ("c_string", json!(["a"])),
        ("c_timestamp", json!("2026-12-19T01:00:00+09:00")),
        ("c_timestamp", json!("2026-12-19 01:00:00Z")),
        ("c_timestamp", json!(1)),
        ("c_float32", json!(1e-50)),
        ("c_float32", json!(-1e-50)),
        ("c_string", json!("a\u{0}b")),
        ("c_timestamp", json!("2026-02-31T00:00:00Z")),
        ("c_timestamp", json!("2026-04-31T00:00:00Z")),
        ("c_timestamp", json!("2026-02-29T00:00:00Z")),
        ("c_timestamp", json!("1900-02-29T00:00:00Z")),
        ("c_timestamp", json!("0000-02-30T00:00:00Z")),
    ] {
        let mut row = row();
        row[column] = value;
        bodies.push(answer(json!([row])).to_string());
    }
    let mut missing = row();
    missing.as_object_mut().unwrap().remove("c_bool");
    let mut extra = row();
    extra["other"] = json!(1);
    for rows in [
        json!([missing]),
        json!([extra]),
        json!([row(), row()]),
        json!([[1]]),
        json!({}),
        Value::Null,
    ] {
        bodies.push(answer(rows).to_string());
    }
    for (key, value) in [
        ("contractVersion", json!("v-r18")),
        ("contractVersion", Value::Null),
        ("nextCursor", json!("page-2")),
    ] {
        // Also with no row: it must not read as "no such row".
        for rows in [json!([row()]), json!([])] {
            let mut body = answer(rows);
            body[key] = value.clone();
            bodies.push(body.to_string());
        }
    }
    for key in ["contractVersion", "nextCursor", "rows"] {
        let mut body = answer(json!([]));
        body.as_object_mut().unwrap().remove(key);
        bodies.push(body.to_string());
    }
    let good = answer(json!([row()])).to_string();
    bodies.push(good.replacen(r#""c_bool":true"#, r#""c_bool":false,"c_bool":true"#, 1));
    bodies.push(good.replacen(r#""rows":["#, r#""rows":[],"rows":["#, 1));
    bodies.push(good[..good.len() - 1].to_owned());
    bodies.push(format!("{good}x"));
    bodies.extend(["", "[]", "null", "<html>", "{}"].map(str::to_owned));
    for body in bodies {
        assert_ne!(body, good);
        assert_eq!(read(200, &body), Err(DbRowsError::Protocol), "{body}");
    }
}

#[test]
fn errors_keep_the_hubs_code() {
    for (status, code) in [
        (401, "unauthorized"),
        (403, "forbidden"),
        (403, "https_required"),
        (404, "not_found"),
        (409, "multiple_rows"),
        (409, "contract_changed"),
        (409, "schema_changed"),
        (413, "request_too_large"),
        (422, "invalid_request"),
        (422, "invalid_value"),
        (502, "database_error"),
        (503, "busy"),
        (504, "timeout"),
        (422, "something_new"),
    ] {
        let body = json!({ "code": code }).to_string();
        assert_eq!(read(status, &body), Err(rejected(code)));
    }
    let pending = r#"{"kind":"reflectionPending","message":"x"}"#;
    assert_eq!(read(409, pending), Err(rejected("reflection_pending")));
    for (status, body) in [
        (503, pending),
        (409, r#"{"kind":"reflectionpending"}"#),
        (409, r#"{"kind":"conflict"}"#),
        (409, "{}"),
        (404, r#"{"kind":"not_found","resource":"api"}"#),
        (500, r#"{"code":"x"}"#),
        (302, r#"{"code":"x"}"#),
        (201, r#"{"code":"x"}"#),
        (409, r#"{"code":1}"#),
        (409, r#"{"code":""}"#),
        (409, r#"{"code":"a","code":"b"}"#),
        (502, "<html>"),
    ] {
        assert_eq!(read(status, body), Err(DbRowsError::Protocol), "{body}");
    }
}

#[test]
fn a_saved_schema_is_read_back_and_new_fields_are_ignored() {
    // As the Hub writes it: absent limits, and things this crate does not keep.
    let hub = json!({
        "name": "recipe", "contractVersion": "v-r17", "mode": "page", "maxRows": 500,
        "maxFilters": 256, "operations": ["schema"],
        "page": {"key": ["id"], "filters": [{"column": "w", "ops": ["gte", "like"]}],
            "sorts": [[{"column": "id", "direction": "desc"}]], "maxPageSize": 500, "added": 1},
        "args": [], "columns": [
            {"name": "id", "type": "int64", "nullable": false, "added": 1},
            {"name": "w", "type": "decimal", "nullable": true, "precision": 8, "scale": 2},
        ],
    });
    let read: DbDatasetSchema = serde_json::from_value(hub).unwrap();
    assert_eq!(read.columns[0].precision, None);
    assert_eq!(read.columns[1].scale, Some(2));
    for schema in [read, schema()] {
        let saved = serde_json::to_string(&schema).unwrap();
        assert!(!saved.contains("null,") && saved.contains(r#""contractVersion":"v-r17""#));
        assert!(saved.contains(r#""type":"decimal""#));
        assert_eq!(
            serde_json::from_str::<DbDatasetSchema>(&saved).unwrap(),
            schema
        );
    }
}

#[tokio::test]
async fn sends_one_exact_request() {
    let (url, seen) = serve(Then::Reply(reply("200 OK", &answer(json!([])).to_string()))).await;
    let read = client(&url).dataset_one(&schema(), "run-51", &args()).await;
    assert_eq!(read, Ok(None));
    let text = seen.text();
    assert!(text.starts_with("POST /api/v1/datasets/recipe/rows HTTP/1.1\r\n"));
    assert!(text
        .ends_with(r#"{"contractVersion":"v-r17","correlationId":"run-51","args":{"number":42}}"#));
    assert_eq!((seen.connections(), seen.requests()), (1, 1));
}

fn invalid(name: &str) -> DbRequestError {
    DbRequestError::InvalidSchema { name: name.into() }
}

fn many(count: usize) -> Vec<DbDatasetField> {
    (0..count)
        .map(|i| field(&format!("c{i}"), "bool", true))
        .collect()
}

/// The other side of each limit of a declaration.
#[test]
fn declarations_the_hub_can_make_are_accepted() {
    type Edit = fn(&mut DbDatasetSchema);
    let edits: [Edit; 6] = [
        |s| (s.columns[4].precision, s.columns[4].scale) = (Some(1), Some(0)),
        |s| (s.columns[4].precision, s.columns[4].scale) = (Some(1000), Some(1000)),
        |s| s.columns[7].max_bytes = Some(1),
        |s| s.columns[7].max_bytes = Some(65536),
        |s| s.columns = many(1),
        |s| s.columns = many(200),
    ];
    for edit in edits {
        let mut schema = schema();
        edit(&mut schema);
        assert!(encode(&schema, "r", &args()).is_ok(), "{schema:?}");
    }
    for (data_type, value) in [
        ("int16", DbValue::Int16(1)),
        ("int32", DbValue::Int32(1)),
        ("int64", DbValue::Int64(1)),
        ("string", DbValue::String("1".into())),
    ] {
        let mut schema = schema();
        schema.args = vec![field("a", data_type, false)];
        assert!(encode(&schema, "r", &[("a".into(), value)]).is_ok());
    }
}

/// Argument types that no `zeroOrOne` dataset has (kept for paged ones).
#[test]
fn argument_values_of_other_types_are_checked() {
    let name = || "a".to_owned();
    for (data_type, value, expected) in [
        (
            "decimal",
            DbValue::Decimal("1e3".into()),
            DbRequestError::InvalidDecimal { name: name() },
        ),
        (
            "timestamp",
            DbValue::Timestamp("2026-12-19".into()),
            DbRequestError::InvalidTimestamp { name: name() },
        ),
        (
            "float32",
            DbValue::Float32(f32::NAN),
            DbRequestError::NonFiniteFloat { name: name() },
        ),
        (
            "float64",
            DbValue::Float64(f64::INFINITY),
            DbRequestError::NonFiniteFloat { name: name() },
        ),
    ] {
        assert_eq!(
            check_argument(&field("a", data_type, false), &value),
            Err(expected)
        );
    }
}

#[tokio::test]
async fn refused_requests_do_not_connect() {
    let (url, seen) = serve(Then::Silence).await;
    let client = client(&url);
    let name = |name: &str| name.to_owned();
    type Edit = fn(&mut DbDatasetSchema);
    let cases: Vec<(Edit, DbRequestError)> = vec![
        (
            |s| s.name = "Recipe".into(),
            DbRequestError::InvalidDatasetName,
        ),
        (
            |s| s.name = "a/b".into(),
            DbRequestError::InvalidDatasetName,
        ),
        (|s| s.mode = "page".into(), DbRequestError::NotZeroOrOne),
        (
            |s| s.contract_version.clear(),
            DbRequestError::EmptyContractVersion,
        ),
        (
            |s| s.columns[0].name = "A".into(),
            DbRequestError::InvalidSchema { name: "A".into() },
        ),
        (
            |s| s.columns[1].name = "c_bool".into(),
            DbRequestError::InvalidSchema {
                name: "c_bool".into(),
            },
        ),
        (
            |s| s.columns[0].data_type = "uuid".into(),
            DbRequestError::InvalidSchema {
                name: "c_bool".into(),
            },
        ),
        (
            |s| s.columns[4].scale = None,
            DbRequestError::InvalidSchema {
                name: "c_decimal".into(),
            },
        ),
        (
            |s| s.columns[7].max_bytes = None,
            DbRequestError::InvalidSchema {
                name: "c_string".into(),
            },
        ),
        (
            |s| s.args.push(s.args[0].clone()),
            DbRequestError::InvalidSchema {
                name: "number".into(),
            },
        ),
        (
            |s| (s.columns[4].precision, s.columns[4].scale) = (Some(0), Some(0)),
            invalid("c_decimal"),
        ),
        (
            |s| s.columns[4].precision = Some(1001),
            invalid("c_decimal"),
        ),
        (|s| s.columns[4].scale = Some(9), invalid("c_decimal")),
        (|s| s.columns[4].max_bytes = Some(8), invalid("c_decimal")),
        (|s| s.columns[7].max_bytes = Some(0), invalid("c_string")),
        (
            |s| s.columns[7].max_bytes = Some(65537),
            invalid("c_string"),
        ),
        (|s| s.columns[7].precision = Some(8), invalid("c_string")),
        (|s| s.columns[7].scale = Some(0), invalid("c_string")),
        (|s| s.columns[0].max_bytes = Some(1), invalid("c_bool")),
        (|s| s.columns[1].precision = Some(1), invalid("c_int16")),
        (|s| s.columns[8].scale = Some(0), invalid("c_timestamp")),
        (|s| s.max_rows = 0, invalid("maxRows")),
        (|s| s.max_rows = 2, invalid("maxRows")),
        (|s| s.columns.clear(), invalid("columns")),
        (|s| s.columns = many(201), invalid("columns")),
        (|s| s.args.clear(), invalid("args")),
        (
            |s| s.args.push(field("other", "int32", false)),
            invalid("args"),
        ),
        (|s| s.args[0].nullable = true, invalid("number")),
        (|s| s.args[0].data_type = "bool".into(), invalid("number")),
        (
            |s| s.args[0].data_type = "float32".into(),
            invalid("number"),
        ),
        (
            |s| s.args[0].data_type = "float64".into(),
            invalid("number"),
        ),
        (
            |s| s.args[0].data_type = "timestamp".into(),
            invalid("number"),
        ),
        (
            |s| s.args[0] = field("number", "decimal", false),
            invalid("number"),
        ),
    ];
    for (edit, expected) in cases {
        let mut schema = schema();
        edit(&mut schema);
        assert_eq!(
            client.dataset_one(&schema, "run-51", &args()).await,
            Err(DbRowsError::InvalidRequest(expected))
        );
    }
    let number = |value: DbValue| vec![(name("number"), value)];
    let mismatch = DbRequestError::TypeMismatch {
        name: name("number"),
    };
    for (id, args, expected) in [
        ("", args(), DbRequestError::InvalidCorrelationId),
        ("a.b", args(), DbRequestError::InvalidCorrelationId),
        (
            "r",
            vec![],
            DbRequestError::MissingArgument {
                name: name("number"),
            },
        ),
        (
            "r",
            [args(), args()].concat(),
            DbRequestError::DuplicateValueName {
                name: name("number"),
            },
        ),
        (
            "r",
            [args(), vec![(name("other"), DbValue::Int32(1))]].concat(),
            DbRequestError::UnknownArgument {
                name: name("other"),
            },
        ),
        ("r", number(DbValue::Int16(1)), mismatch.clone()),
        ("r", number(DbValue::String("1".into())), mismatch.clone()),
        ("r", number(DbValue::Null), mismatch),
    ] {
        assert_eq!(
            client.dataset_one(&schema(), id, &args).await,
            Err(DbRowsError::InvalidRequest(expected))
        );
    }
    let mut text_argument = schema();
    text_argument.args = vec![field("a", "string", false)];
    let huge = DbValue::String("x".repeat(MAX_REQUEST_BYTES));
    assert_eq!(
        client
            .dataset_one(&text_argument, "r", &[(name("a"), huge)])
            .await,
        Err(DbRowsError::InvalidRequest(DbRequestError::RequestTooLarge))
    );
    let error = client.dataset_schema("Bad").await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidDatasetName);
    assert_eq!(seen.connections(), 0);
}

#[tokio::test]
async fn failures_on_the_wire_are_never_none_and_sent_once() {
    let too_large = format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{}",
        " ".repeat(MAX_ROWS_BYTES + 1)
    );
    for (then, expected) in [
        (Then::ReplyAndClose(String::new()), DbRowsError::Transport),
        (
            Then::ReplyAndClose("HTTP/1.1 200 OK\r\nContent-Length: 99\r\n\r\n{".into()),
            DbRowsError::Transport,
        ),
        (Then::Silence, DbRowsError::Transport),
        (Then::ReplyAndClose(too_large), DbRowsError::Protocol),
        (
            Then::Reply("HTTP/1.1 302 F\r\nLocation: /x\r\nContent-Length: 0\r\n\r\n".into()),
            DbRowsError::Protocol,
        ),
    ] {
        let (url, seen) = serve(then).await;
        let client = quick(client(&url), 2000, 1500);
        let read = client.dataset_one(&schema(), "r", &args()).await;
        assert_eq!(read, Err(expected));
        assert_eq!((seen.connections(), seen.requests()), (1, 1));
    }
    // Nothing listens.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let read = quick(client(&url), 3000, 1500)
        .dataset_one(&schema(), "r", &args())
        .await;
    assert_eq!(read, Err(DbRowsError::Transport));
}

#[tokio::test]
async fn reads_the_list_and_the_schema() {
    let list = r#"[{"name":"recipe","contractVersion":"v-r17"}]"#;
    let (url, seen) = serve(Then::Reply(reply("200 OK", list))).await;
    assert_eq!(
        client(&url).list_datasets().await.unwrap(),
        [DbDatasetEntry {
            name: "recipe".into(),
            contract_version: "v-r17".into()
        }]
    );
    assert!(seen.text().starts_with("GET /api/v1/datasets HTTP/1.1\r\n"));

    let body = serde_json::to_string(&schema()).unwrap();
    let (url, seen) = serve(Then::Reply(reply("200 OK", &body))).await;
    let client = client(&url);
    assert_eq!(client.dataset_schema("recipe").await.unwrap(), schema());
    assert!(seen
        .text()
        .starts_with("GET /api/v1/datasets/recipe/schema HTTP/1.1\r\n"));
    // The answer is about another dataset.
    let error = client.dataset_schema("other").await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::ProtocolError);
}

#[tokio::test]
async fn list_and_schema_errors_are_told_apart() {
    for (then, expected) in [
        (Then::Reply(reply("401 U", "{}")), ErrorKind::Unauthorized),
        (
            Then::Reply(reply("403 F", "{}")),
            ErrorKind::DatasetForbidden,
        ),
        // What a Hub without the route answers.
        (
            Then::Reply(reply("404 N", r#"{"kind":"not_found","resource":"api"}"#)),
            ErrorKind::DatasetsUnsupported,
        ),
        (
            Then::Reply(reply("409 C", r#"{"kind":"reflectionPending"}"#)),
            ErrorKind::DatasetUnavailable,
        ),
        (
            Then::Reply(reply("503 S", "{}")),
            ErrorKind::DatasetUnavailable,
        ),
        (
            Then::Reply(reply("200 OK", "<html>")),
            ErrorKind::ProtocolError,
        ),
        (Then::Silence, ErrorKind::Transport),
    ] {
        let (url, _seen) = serve(then).await;
        let client = quick(client(&url), 2000, 1500);
        assert_eq!(client.list_datasets().await.unwrap_err().kind(), expected);
        assert_eq!(
            client.dataset_schema("recipe").await.unwrap_err().kind(),
            expected
        );
    }
}

#[tokio::test]
async fn neither_errors_nor_logs_show_the_key_or_a_value() {
    let (log, _guard) = crate::test_support::capture();
    let mut row = row();
    row["c_string"] = json!("SECRET-too-long");
    let (url, _seen) = serve(Then::Reply(reply(
        "200 OK",
        &answer(json!([row])).to_string(),
    )))
    .await;
    let client = client(&format!("{url}/private-prefix"));
    let mut text = schema();
    text.args = vec![field("number", "string", false)];
    let args = [("number".to_owned(), DbValue::String("SECRET-arg".into()))];
    let error = client.dataset_one(&text, "r", &args).await.unwrap_err();
    assert_eq!(error, DbRowsError::Protocol);
    let refused = client.dataset_one(&schema(), "r", &args).await.unwrap_err();
    let shown = format!("{client:?} {error} {error:?} {refused} {refused:?}");
    assert!(log.contains("Dataset rows failed"));
    for hidden in ["SECRET", "private-prefix", "123456", &test_key()] {
        assert!(!shown.contains(hidden), "{shown}");
        assert!(!log.contains(hidden), "{hidden} was logged");
    }
}
