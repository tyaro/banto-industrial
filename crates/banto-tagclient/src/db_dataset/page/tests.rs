use super::*;
use crate::db_command::tests::{client, quick, reply, serve, test_key, Then};
use crate::db_dataset::tests::{field, TYPES};
use crate::db_dataset::DbDatasetField;
use serde_json::json;

fn sort(columns: &[(&str, DbSortDirection)]) -> Vec<DbPageSort> {
    columns
        .iter()
        .map(|(column, direction)| DbPageSort {
            column: (*column).into(),
            direction: direction.clone(),
        })
        .collect()
}

/// A nullable column of every type (`c_bool` ...) and the key `id`; an
/// argument of every type (`a_bool` ...), all nullable.
fn schema() -> DbDatasetSchema {
    let mut columns = vec![field("id", "int32", false)];
    columns.extend(
        TYPES
            .iter()
            .map(|t| field(&format!("c_{t}"), t, true))
            .collect::<Vec<_>>(),
    );
    let ops = ["eq", "lt", "lte", "gt", "gte", "isNull", "isNotNull"];
    DbDatasetSchema {
        name: "batches".into(),
        contract_version: "v-b3".into(),
        mode: "page".into(),
        max_rows: 500,
        operations: vec!["rows".into()],
        args: TYPES
            .iter()
            .map(|t| field(&format!("a_{t}"), t, true))
            .collect(),
        columns,
        page: Some(DbPageDefinition {
            key: vec!["id".into()],
            filters: TYPES
                .iter()
                .map(|t| DbFilterRule {
                    column: format!("c_{t}"),
                    ops: ops.map(String::from).to_vec(),
                })
                .collect(),
            sorts: vec![
                sort(&[("id", DbSortDirection::Desc)]),
                sort(&[("id", DbSortDirection::Asc)]),
            ],
            max_page_size: 500,
        }),
        max_filters: Some(256),
    }
}

fn values() -> [DbValue; 9] {
    [
        DbValue::Bool(true),
        DbValue::Int16(-2),
        DbValue::Int32(3),
        DbValue::Int64(4),
        DbValue::Decimal("5.50".into()),
        DbValue::Float32(0.25),
        DbValue::Float64(0.5),
        DbValue::String("SECRET".into()),
        DbValue::Timestamp("2026-12-19T01:00:00Z".into()),
    ]
}

fn request() -> DbPageRequest {
    DbPageRequest {
        correlation_id: "list-01".into(),
        args: TYPES
            .iter()
            .zip(values())
            .map(|(t, value)| (format!("a_{t}"), value))
            .collect(),
        ..Default::default()
    }
}

fn filter(column: &str, op: DbFilterOp) -> DbFilter {
    DbFilter {
        column: column.into(),
        op,
    }
}

fn row(id: i32) -> Value {
    let mut row: serde_json::Map<String, Value> = TYPES
        .iter()
        .map(|t| (format!("c_{t}"), Value::Null))
        .collect();
    row.insert("id".into(), json!(id));
    Value::Object(row)
}

fn answer(rows: Value, next: Value) -> Value {
    json!({"contractVersion": "v-b3", "rows": rows, "nextCursor": next})
}

fn read(body: &str, page_size: u32, sent: Option<&str>) -> Result<DbPage, DbRowsError> {
    classify(StatusCode::OK, body.as_bytes(), &schema(), page_size, sent)
}

#[tokio::test]
async fn sends_exactly_what_was_given_and_nothing_else() {
    let empty = answer(json!([]), Value::Null).to_string();
    let args = concat!(
        r#""args":{"a_bool":true,"a_int16":-2,"a_int32":3,"a_int64":"4","#,
        r#""a_decimal":"5.50","a_float32":0.25,"a_float64":0.5,"a_string":"SECRET","#,
        r#""a_timestamp":"2026-12-19T01:00:00Z"}"#
    );
    let head = r#"{"contractVersion":"v-b3","correlationId":"list-01","#;

    let (url, seen) = serve(Then::Reply(reply("200 OK", &empty))).await;
    let page = client(&url).dataset_page(&schema(), &request()).await;
    assert_eq!(
        page,
        Ok(DbPage {
            rows: Vec::new(),
            next_cursor: None
        })
    );
    let text = seen.text();
    assert!(text.starts_with("POST /api/v1/datasets/batches/rows HTTP/1.1\r\n"));
    assert!(text.ends_with(&format!("\r\n\r\n{head}{args}}}")), "{text}");
    assert_eq!((seen.connections(), seen.requests()), (1, 1));

    let mut all = request();
    let [b, i2, i4, i8, d, f4, f8, s, t] = values();
    all.filters = vec![
        filter("c_bool", DbFilterOp::Eq(b)),
        filter("c_int16", DbFilterOp::Lt(i2)),
        filter("c_int32", DbFilterOp::Lte(i4)),
        filter("c_int64", DbFilterOp::Gt(i8)),
        filter("c_decimal", DbFilterOp::Gte(d)),
        filter("c_float32", DbFilterOp::Eq(f4)),
        filter("c_float64", DbFilterOp::Eq(f8)),
        filter("c_string", DbFilterOp::Eq(s)),
        filter("c_timestamp", DbFilterOp::Eq(t)),
        filter("c_bool", DbFilterOp::IsNull),
        filter("c_bool", DbFilterOp::IsNotNull),
    ];
    all.sort = Some(schema().page.unwrap().sorts[1].clone());
    all.page_size = Some(2);
    all.cursor = Some("token-1".into());
    // Null is a value of a nullable argument.
    all.args[0].1 = DbValue::Null;
    let filters = concat!(
        r#""filters":[{"column":"c_bool","op":"eq","value":true},"#,
        r#"{"column":"c_int16","op":"lt","value":-2},"#,
        r#"{"column":"c_int32","op":"lte","value":3},"#,
        r#"{"column":"c_int64","op":"gt","value":"4"},"#,
        r#"{"column":"c_decimal","op":"gte","value":"5.50"},"#,
        r#"{"column":"c_float32","op":"eq","value":0.25},"#,
        r#"{"column":"c_float64","op":"eq","value":0.5},"#,
        r#"{"column":"c_string","op":"eq","value":"SECRET"},"#,
        r#"{"column":"c_timestamp","op":"eq","value":"2026-12-19T01:00:00Z"},"#,
        r#"{"column":"c_bool","op":"isNull"},{"column":"c_bool","op":"isNotNull"}]"#
    );
    let args = args.replace(r#""a_bool":true"#, r#""a_bool":null"#);
    let tail = r#""sort":[{"column":"id","direction":"asc"}],"pageSize":2,"cursor":"token-1"}"#;
    let (url, seen) = serve(Then::Reply(reply("200 OK", &empty))).await;
    client(&url).dataset_page(&schema(), &all).await.unwrap();
    let text = seen.text();
    let body = format!("\r\n\r\n{head}{args},{filters},{tail}");
    assert!(text.ends_with(&body), "{text}");
}

#[test]
fn a_full_page_may_have_a_cursor_and_the_last_one_may_be_short() {
    let page = read(
        &answer(json!([row(2), row(1)]), json!("next")).to_string(),
        2,
        Some("sent"),
    )
    .unwrap();
    assert_eq!(page.next_cursor.as_deref(), Some("next"));
    let ids: Vec<_> = page.rows.iter().map(|r| r.get("id").cloned()).collect();
    assert_eq!(ids, [Some(DbValue::Int32(2)), Some(DbValue::Int32(1))]);
    for rows in [json!([]), json!([row(1)]), json!([row(1), row(2)])] {
        let len = rows.as_array().unwrap().len();
        let page = read(&answer(rows, Value::Null).to_string(), 2, Some("sent")).unwrap();
        assert_eq!((page.rows.len(), page.next_cursor), (len, None));
    }
}

#[test]
fn an_answer_that_does_not_agree_gives_no_page() {
    let two = || json!([row(1), row(2)]);
    let mut wrong = row(2);
    wrong["c_int32"] = json!("1");
    let mut extra = row(2);
    extra["other"] = json!(1);
    let mut missing = row(2);
    missing.as_object_mut().unwrap().remove("c_bool");
    let mut year_zero = row(2);
    year_zero["c_timestamp"] = json!("0000-02-29T00:00:00Z");
    let mut bodies = vec![
        answer(json!([row(1), row(2), row(3)]), Value::Null),
        answer(json!([row(1), row(2), row(3)]), json!("next")),
        answer(json!([row(1)]), json!("next")),
        answer(json!([]), json!("next")),
        answer(two(), json!("")),
        answer(two(), json!(1)),
        answer(two(), json!("sent")),
        answer(json!([row(1), wrong]), Value::Null),
        answer(json!([row(1), extra]), Value::Null),
        answer(json!([row(1), missing]), Value::Null),
        answer(json!([row(1), year_zero]), Value::Null),
        answer(json!({}), Value::Null),
        json!({"contractVersion": "v-b4", "rows": [], "nextCursor": null}),
        json!({"rows": [], "nextCursor": null}),
        json!({"contractVersion": "v-b3", "rows": []}),
        json!({"contractVersion": "v-b3", "nextCursor": null}),
        json!({"code": "timeout"}),
        json!([]),
    ]
    .into_iter()
    .map(|body| body.to_string())
    .collect::<Vec<_>>();
    // A key twice, in the answer and in the second row.
    let good = answer(two(), Value::Null).to_string();
    bodies.push(good.replacen(r#""rows":"#, r#""rows":[],"rows":"#, 1));
    bodies.push(good.replacen(r#""id":2"#, r#""id":2,"id":2"#, 1));
    bodies.push(String::new());
    for body in bodies {
        assert_eq!(
            read(&body, 2, Some("sent")),
            Err(DbRowsError::Protocol),
            "{body}"
        );
    }
    assert!(read(&good, 2, Some("sent")).is_ok());
    // The first and the last year of a list.
    for time in ["0001-01-01T00:00:00Z", "9999-12-31T23:59:59.999999Z"] {
        let mut row = row(1);
        row["c_timestamp"] = json!(time);
        let body = answer(json!([row]), Value::Null).to_string();
        assert!(read(&body, 2, None).is_ok(), "{time}");
    }
}

#[tokio::test]
async fn the_page_size_of_the_request_bounds_the_answer() {
    let rows = |count: i32| Value::Array((0..count).map(row).collect());
    // Left out: 100, or the largest page if that is less.
    for (max, size, expected) in [(500, None, 100), (7, None, 7), (500, Some(101), 101)] {
        let mut schema = schema();
        schema.max_rows = max;
        schema.page.as_mut().unwrap().max_page_size = max;
        let mut request = request();
        request.page_size = size;
        for (count, ok) in [(expected, true), (expected + 1, false)] {
            let body = answer(rows(count), Value::Null).to_string();
            let (url, _seen) = serve(Then::Reply(reply("200 OK", &body))).await;
            let read = client(&url).dataset_page(&schema, &request).await;
            assert_eq!(read.is_ok(), ok, "{max} {size:?} {count}");
        }
        let body = answer(rows(expected), json!("next")).to_string();
        let (url, _seen) = serve(Then::Reply(reply("200 OK", &body))).await;
        assert!(client(&url).dataset_page(&schema, &request).await.is_ok());
    }
}

#[test]
fn errors_keep_the_hubs_code() {
    for (status, body, code) in [
        (410, r#"{"code":"cursor_expired"}"#, "cursor_expired"),
        (422, r#"{"code":"invalid_request"}"#, "invalid_request"),
        (409, r#"{"kind":"reflectionPending"}"#, "reflection_pending"),
    ] {
        let status = StatusCode::from_u16(status).unwrap();
        assert_eq!(
            classify(status, body.as_bytes(), &schema(), 2, Some("sent")),
            Err(DbRowsError::Rejected { code: code.into() })
        );
    }
}

fn many(count: usize, data_type: &str) -> Vec<DbDatasetField> {
    (0..count)
        .map(|i| field(&format!("x{i}"), data_type, true))
        .collect()
}

fn page_of(s: &mut DbDatasetSchema) -> &mut DbPageDefinition {
    s.page.as_mut().unwrap()
}

/// `count` distinct orders in the most columns a list can have (200).
fn orders(s: &mut DbDatasetSchema, count: usize) {
    page_of(s).filters.clear();
    s.columns.truncate(1);
    s.columns.extend(
        (1..200)
            .map(|i| field(&format!("k{i}"), "int32", false))
            .collect::<Vec<_>>(),
    );
    let names: Vec<String> = s.columns.iter().map(|c| c.name.clone()).collect();
    page_of(s).sorts = (0..count)
        .map(|i| {
            let direction = if i < 200 {
                DbSortDirection::Asc
            } else {
                DbSortDirection::Desc
            };
            sort(&[(&names[i % 200], direction)])
        })
        .collect();
}

fn without_filters(s: &mut DbDatasetSchema) {
    page_of(s).filters.clear();
}

#[test]
fn declarations_the_hub_can_make_are_accepted() {
    type Edit = fn(&mut DbDatasetSchema);
    let edits: [Edit; 9] = [
        |s| {
            s.max_rows = 1;
            page_of(s).max_page_size = 1;
        },
        without_filters,
        |s| {
            without_filters(s);
            s.columns.truncate(1);
        },
        |s| {
            without_filters(s);
            s.columns = many(199, "bool");
            s.columns.push(field("id", "int32", false));
        },
        |s| orders(s, 200),
        // What a newer Hub may add.
        |s| page_of(s).filters[0].ops.push("like".into()),
        |s| {
            page_of(s).sorts.push(sort(&[(
                "id",
                DbSortDirection::Other("ascNullsFirst".into()),
            )]))
        },
        |s| s.max_filters = None,
        |s| s.max_filters = Some(1000),
    ];
    for (index, edit) in edits.into_iter().enumerate() {
        let mut schema = schema();
        edit(&mut schema);
        let mut request = request();
        request.sort = None;
        assert!(encode(&schema, &request).is_ok(), "{index}");
    }
    let mut schema = schema();
    schema.args = many(256, "bool");
    let mut request = request();
    request.args = (0..256)
        .map(|i| (format!("x{i}"), DbValue::Bool(true)))
        .collect();
    assert!(encode(&schema, &request).is_ok());
}

#[test]
fn the_limits_of_a_request() {
    let schema = schema();
    for size in [1, 500] {
        let mut request = request();
        request.page_size = Some(size);
        assert_eq!(encode(&schema, &request).unwrap().1, size);
    }
    let many = vec![filter("c_bool", DbFilterOp::IsNull); 256];
    let mut request = request();
    request.filters = many;
    assert!(encode(&schema, &request).is_ok());
    request.filters.push(filter("c_bool", DbFilterOp::IsNull));
    assert_eq!(
        encode(&schema, &request),
        Err(DbRequestError::TooManyValues)
    );
    let mut fewer = schema.clone();
    fewer.max_filters = Some(2);
    request.filters.truncate(2);
    assert!(encode(&fewer, &request).is_ok());
    request.filters.truncate(3);
    request.filters.push(filter("c_bool", DbFilterOp::IsNull));
    assert_eq!(encode(&fewer, &request), Err(DbRequestError::TooManyValues));
    // Exactly 1 MiB is sent.
    request.filters = vec![filter(
        "c_string",
        DbFilterOp::Eq(DbValue::String(String::new())),
    )];
    let spare = MAX_REQUEST_BYTES - encode(&schema, &request).unwrap().0.len();
    for (length, ok) in [(spare, true), (spare + 1, false)] {
        request.filters[0].op = DbFilterOp::Eq(DbValue::String("x".repeat(length)));
        let encoded = encode(&schema, &request);
        assert_eq!(encoded.is_ok(), ok);
        if !ok {
            assert_eq!(encoded, Err(DbRequestError::RequestTooLarge));
        }
    }
}

#[tokio::test]
async fn refused_requests_do_not_connect() {
    let (url, seen) = serve(Then::Silence).await;
    let client = client(&url);
    let name = |name: &str| name.to_owned();
    let invalid = |name: &str| DbRequestError::InvalidSchema { name: name.into() };
    type Edit = fn(&mut DbDatasetSchema);
    let schemas: Vec<(Edit, DbRequestError)> = vec![
        (
            |s| s.name = "a/b".into(),
            DbRequestError::InvalidDatasetName,
        ),
        (|s| s.mode = "zeroOrOne".into(), DbRequestError::NotPaged),
        (
            |s| s.contract_version.clear(),
            DbRequestError::EmptyContractVersion,
        ),
        (|s| s.page = None, invalid("page")),
        (
            |s| s.columns[1].data_type = "uuid".into(),
            invalid("c_bool"),
        ),
        (|s| s.args[1].name = "a_bool".into(), invalid("a_bool")),
        (
            |s| {
                s.max_rows = 0;
                page_of(s).max_page_size = 0;
            },
            invalid("maxPageSize"),
        ),
        (
            |s| {
                s.max_rows = 501;
                page_of(s).max_page_size = 501;
            },
            invalid("maxPageSize"),
        ),
        (|s| s.max_rows = 499, invalid("maxRows")),
        (|s| s.columns.clear(), invalid("columns")),
        (
            |s| {
                s.columns = many(200, "bool");
                s.columns.push(field("id", "int32", false));
            },
            invalid("columns"),
        ),
        (|s| s.args = many(257, "bool"), invalid("args")),
        (|s| page_of(s).key.clear(), invalid("key")),
        (|s| page_of(s).key = vec!["c_bool".into()], invalid("key")),
        (|s| page_of(s).key = vec!["none".into()], invalid("key")),
        (|s| page_of(s).key.push("id".into()), invalid("key")),
        (
            |s| page_of(s).filters[0].column = "none".into(),
            invalid("filters"),
        ),
        (
            |s| page_of(s).filters[0].column = "c_int16".into(),
            invalid("filters"),
        ),
        (|s| page_of(s).filters[0].ops.clear(), invalid("filters")),
        (
            |s| page_of(s).filters[0].ops.push("eq".into()),
            invalid("filters"),
        ),
        (|s| page_of(s).sorts.clear(), invalid("sorts")),
        (|s| page_of(s).sorts.push(Vec::new()), invalid("sorts")),
        (
            |s| {
                let first = page_of(s).sorts[0].clone();
                page_of(s).sorts.push(first);
            },
            invalid("sorts"),
        ),
        (
            |s| page_of(s).sorts[0][0].column = "c_bool".into(),
            invalid("sorts"),
        ),
        (
            |s| {
                let first = page_of(s).sorts[0][0].clone();
                page_of(s).sorts[0].push(first);
            },
            invalid("sorts"),
        ),
        (|s| orders(s, 201), invalid("sorts")),
    ];
    for (edit, expected) in schemas {
        let mut schema = schema();
        edit(&mut schema);
        let read = client.dataset_page(&schema, &request()).await;
        assert_eq!(read, Err(DbRowsError::InvalidRequest(expected)));
    }

    type Change = fn(&mut DbPageRequest);
    let not_allowed = |name: &str| DbRequestError::FilterNotAllowed { name: name.into() };
    let mismatch = |name: &str| DbRequestError::TypeMismatch { name: name.into() };
    let requests: Vec<(Change, DbRequestError)> = vec![
        (
            |r| r.correlation_id = "a b".into(),
            DbRequestError::InvalidCorrelationId,
        ),
        (
            |r| {
                r.args.pop();
            },
            DbRequestError::MissingArgument {
                name: name("a_timestamp"),
            },
        ),
        (
            |r| r.args.push(("other".into(), DbValue::Bool(true))),
            DbRequestError::UnknownArgument {
                name: name("other"),
            },
        ),
        (
            |r| r.args.push(r.args[0].clone()),
            DbRequestError::DuplicateValueName {
                name: name("a_bool"),
            },
        ),
        (|r| r.args[0].1 = DbValue::Int16(1), mismatch("a_bool")),
        (
            |r| r.filters = vec![filter("id", DbFilterOp::IsNull)],
            not_allowed("id"),
        ),
        (
            |r| r.filters = vec![filter("none", DbFilterOp::IsNull)],
            not_allowed("none"),
        ),
        (
            |r| r.filters = vec![filter("c_int32", DbFilterOp::Eq(DbValue::Int16(1)))],
            mismatch("c_int32"),
        ),
        (
            |r| r.filters = vec![filter("c_int32", DbFilterOp::Eq(DbValue::Null))],
            mismatch("c_int32"),
        ),
        (
            |r| {
                r.filters = vec![filter(
                    "c_decimal",
                    DbFilterOp::Lt(DbValue::Decimal("1e3".into())),
                )]
            },
            DbRequestError::InvalidDecimal {
                name: name("c_decimal"),
            },
        ),
        (
            |r| r.sort = Some(Vec::new()),
            DbRequestError::SortNotAllowed,
        ),
        (
            |r| r.sort = Some(sort(&[("c_bool", DbSortDirection::Asc)])),
            DbRequestError::SortNotAllowed,
        ),
        (
            |r| {
                let mut both = sort(&[("id", DbSortDirection::Asc)]);
                both.extend(sort(&[("id", DbSortDirection::Desc)]));
                r.sort = Some(both)
            },
            DbRequestError::SortNotAllowed,
        ),
        (|r| r.page_size = Some(0), DbRequestError::InvalidPageSize),
        (|r| r.page_size = Some(501), DbRequestError::InvalidPageSize),
        (
            |r| r.cursor = Some(String::new()),
            DbRequestError::EmptyCursor,
        ),
    ];
    for (change, expected) in requests {
        let mut request = request();
        change(&mut request);
        let read = client.dataset_page(&schema(), &request).await;
        assert_eq!(read, Err(DbRowsError::InvalidRequest(expected)));
    }
    // An operator that the column does not have.
    let mut only_eq = schema();
    page_of(&mut only_eq).filters[2].ops = vec!["eq".into()];
    let mut ordered = request();
    ordered.filters = vec![filter("c_int32", DbFilterOp::Gt(DbValue::Int32(1)))];
    assert_eq!(
        client.dataset_page(&only_eq, &ordered).await,
        Err(DbRowsError::InvalidRequest(not_allowed("c_int32")))
    );
    // A page schema is still not one for `dataset_one`.
    assert_eq!(
        client.dataset_one(&schema(), "r", &[]).await,
        Err(DbRowsError::InvalidRequest(DbRequestError::NotZeroOrOne))
    );
    assert_eq!(seen.connections(), 0);
}

#[tokio::test]
async fn a_failure_is_never_an_empty_page_and_is_sent_once() {
    for (then, expected) in [
        (Then::ReplyAndClose(String::new()), DbRowsError::Transport),
        (Then::Silence, DbRowsError::Transport),
        (
            Then::Reply(reply("410 G", r#"{"code":"cursor_expired"}"#)),
            DbRowsError::Rejected {
                code: "cursor_expired".into(),
            },
        ),
        (Then::Reply(reply("500 E", "{}")), DbRowsError::Protocol),
    ] {
        let (url, seen) = serve(then).await;
        let client = quick(client(&url), 2000, 1500);
        let mut request = request();
        request.cursor = Some("token-1".into());
        assert_eq!(
            client.dataset_page(&schema(), &request).await,
            Err(expected)
        );
        assert_eq!((seen.connections(), seen.requests()), (1, 1));
    }
}

#[tokio::test]
async fn neither_debug_errors_nor_logs_show_a_value_or_a_cursor() {
    let (log, _guard) = crate::test_support::capture();
    let mut shown_row = row(1);
    shown_row["c_string"] = json!("SECRET");
    let body = answer(json!([shown_row]), json!("CURSOR-next")).to_string();
    let (url, _seen) = serve(Then::Reply(reply("200 OK", &body))).await;
    let db = client(&url);
    let mut request = request();
    request.page_size = Some(1);
    request.cursor = Some("CURSOR-sent".into());
    request.filters = vec![filter(
        "c_string",
        DbFilterOp::Eq(DbValue::String("SECRET".into())),
    )];
    let page = db.dataset_page(&schema(), &request).await.unwrap();
    // The same cursor as was sent: refused.
    request.cursor = Some("CURSOR-next".into());
    let error = db.dataset_page(&schema(), &request).await.unwrap_err();
    assert_eq!(error, DbRowsError::Protocol);
    let shown = format!("{request:?} {page:?} {error} {error:?}");
    assert!(shown.contains("<redacted>"));
    assert!(log.contains("Dataset rows failed"));
    for hidden in ["SECRET", "CURSOR", "5.50", &test_key()] {
        assert!(!shown.contains(hidden), "{shown}");
        assert!(!log.contains(hidden), "{hidden} was logged");
    }
}

#[test]
fn a_saved_page_schema_is_read_back() {
    let mut newer = schema();
    page_of(&mut newer).filters[0].ops.push("like".into());
    page_of(&mut newer)
        .sorts
        .push(sort(&[("id", DbSortDirection::Other("random".into()))]));
    let saved = serde_json::to_value(&newer).unwrap();
    // As the Hub writes it.
    assert_eq!(saved["maxFilters"], 256);
    assert_eq!(saved["page"]["maxPageSize"], 500);
    assert_eq!(saved["page"]["key"], json!(["id"]));
    assert_eq!(saved["page"]["filters"][0]["ops"][7], "like");
    assert_eq!(
        saved["page"]["sorts"][0],
        json!([{"column": "id", "direction": "desc"}])
    );
    assert_eq!(saved["page"]["sorts"][2][0]["direction"], "random");
    assert_eq!(
        serde_json::from_value::<DbDatasetSchema>(saved).unwrap(),
        newer
    );
}
