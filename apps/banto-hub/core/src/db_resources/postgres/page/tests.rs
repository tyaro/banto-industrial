use super::*;
use crate::db_resources::PageSort;
use serde_json::json;
use sqlx::Connection;
use std::time::Duration;

fn definition() -> Definition {
    serde_json::from_value(json!({
        "connectionId":1,"schema":"hub_page_fixture","table":"production.log","mode":"page",
        "columns":[
            {"role":"argument","name":"plant","column":"plant","dataType":"string","maxBytes":32,"nullable":true},
            {"role":"output","name":"line","column":"line","dataType":"int16","nullable":false},
            {"role":"output","name":"id","column":"batch\"id","dataType":"int64","nullable":false},
            {"role":"output","name":"weight","column":"weight","dataType":"decimal","precision":8,"scale":2,"nullable":false},
            {"role":"output","name":"note","column":"note","dataType":"string","maxBytes":65536,"nullable":true}
        ],
        "page":{"key":["line","id"],"maxPageSize":500,
            "filters":[{"column":"weight","ops":["gte"]},{"column":"note","ops":["isNull","isNotNull"]}],
            "sorts":[[{"column":"weight","direction":"desc"}]]}
    })).unwrap()
}
fn query() -> PageQuery {
    PageQuery {
        args: json!({"plant":"A'1"}).as_object().unwrap().clone(),
        filters: vec![PageFilter {
            column: "weight".into(),
            op: "gte".into(),
            value: Some(json!("1.00")),
        }],
        sort: [("weight", "desc"), ("line", "asc"), ("id", "asc")]
            .into_iter()
            .map(|(column, direction)| PageSort {
                column: column.into(),
                direction: direction.into(),
            })
            .collect(),
        page_size: 1,
        after: None,
    }
}

#[test]
fn only_typed_non_null_values_are_bindable() {
    let mut c = definition().columns[1].clone();
    for (ty, good, bad) in [
        ("bool", json!(true), json!(1)),
        ("int16", json!(42), json!(32768)),
        ("int32", json!(-42), json!(1.2)),
        ("int64", json!("9007199254740993"), json!(42)),
        ("string", json!("abc"), json!("日本語")),
        ("decimal", json!("11.25"), json!("1.001")),
        ("float32", json!(1.5), json!(1e50)),
        ("float64", json!(1.5), json!("1.5")),
        (
            "timestamp",
            json!("2026-01-01T00:00:00.123456Z"),
            json!("2026-01-01T00:00:00+00:00"),
        ),
    ] {
        c.data_type = ty.into();
        c.max_bytes = Some(4);
        c.precision = Some(4);
        c.scale = Some(2);
        assert!(valid_page_value(&c, &good), "{ty}");
        assert!(!valid_page_value(&c, &bad), "{ty}");
        assert!(!valid_page_value(&c, &Value::Null), "{ty}");
    }
}

async fn read(pg: &mut PgConnection, d: &Definition, q: &PageQuery) -> Result<Vec<Value>, Error> {
    crate::db_resources::validate_definition("dataset", d).unwrap();
    select(pg, d, q, Instant::now() + Duration::from_secs(5)).await
}

#[tokio::test]
async fn postgres_page_rows_contract() {
    let Ok(url) = std::env::var("BANTO_TEST_PG_URL") else {
        return;
    };
    let mut pg = PgConnection::connect(&url)
        .await
        .expect("試験 DB への接続失敗");
    let mut tx = pg.begin().await.unwrap();
    sqlx::raw_sql(r#"
        CREATE ROLE hub_page_reader NOLOGIN;
        CREATE SCHEMA hub_page_fixture;
        CREATE TABLE hub_page_fixture."production.log" (
          line smallint NOT NULL,"batch""id" bigint NOT NULL,weight numeric(8,2) NOT NULL,plant text,note text,
          PRIMARY KEY("batch""id",line)
        );
        INSERT INTO hub_page_fixture."production.log" VALUES
          (1,1,3.50,'A''1',NULL),(1,2,3.50,'A''1','x'),(2,1,3.50,'A''1','y'),
          (1,3,1.50,'A''1','z'),(1,4,0.50,'A''1','out'),(1,5,5.00,NULL,'null');
        INSERT INTO hub_page_fixture."production.log"
          SELECT 3,n,1.00,'wide',repeat('a',65536) FROM generate_series(1,70) n;
        CREATE VIEW hub_page_fixture.duplicate AS
          SELECT * FROM hub_page_fixture."production.log" WHERE line=1 AND "batch""id"=1
          UNION ALL SELECT * FROM hub_page_fixture."production.log" WHERE line=1 AND "batch""id"=1;
        CREATE VIEW hub_page_fixture.nullable AS
          SELECT NULL::smallint AS line,"batch""id",weight,plant,note FROM hub_page_fixture."production.log";
        CREATE VIEW hub_page_fixture.year_zero AS
          SELECT *, TIMESTAMPTZ '0001-01-01 00:00:00+00 BC' AS recorded
          FROM hub_page_fixture."production.log";
        GRANT USAGE ON SCHEMA hub_page_fixture TO hub_page_reader;
        GRANT SELECT ON ALL TABLES IN SCHEMA hub_page_fixture TO hub_page_reader;
        SET LOCAL ROLE hub_page_reader;
        SET LOCAL search_path=pg_catalog;
    "#).execute(&mut *tx).await.unwrap();
    let mut d = definition();
    let mut q = query();
    for (line, id, weight, more) in [
        (1, "1", "3.50", true),
        (1, "2", "3.50", true),
        (2, "1", "3.50", true),
        (1, "3", "1.50", false),
    ] {
        let rows = read(&mut tx, &d, &q).await.unwrap();
        assert_eq!(rows.len(), if more { 2 } else { 1 });
        assert_eq!(rows[0]["line"], line);
        assert_eq!(rows[0]["id"], id);
        assert_eq!(rows[0]["weight"], weight);
        q.after = Some(vec![json!(weight), json!(line), json!(id)]);
    }
    assert!(read(&mut tx, &d, &q).await.unwrap().is_empty());
    q.after = None;
    q.args.insert("plant".into(), json!("' OR true --"));
    assert!(read(&mut tx, &d, &q).await.unwrap().is_empty());
    q.args.insert("plant".into(), Value::Null);
    assert_eq!(read(&mut tx, &d, &q).await.unwrap()[0]["id"], "5");
    q = query();
    q.filters.push(PageFilter {
        column: "note".into(),
        op: "isNull".into(),
        value: None,
    });
    let rows = read(&mut tx, &d, &q).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["note"], Value::Null);
    q = query();
    let mut bad_key = d.clone();
    bad_key.page.as_mut().unwrap().key.pop();
    assert_eq!(read(&mut tx, &bad_key, &q).await, Err(Error::SchemaChanged));
    for view in ["duplicate", "nullable"] {
        d.table = view.into();
        assert_eq!(read(&mut tx, &d, &q).await, Err(Error::InvalidValue));
    }
    d.table = "year_zero".into();
    d.columns.push(serde_json::from_value(json!({
        "role":"output","name":"recorded","column":"recorded","dataType":"timestamp","nullable":false
    })).unwrap());
    d.page.as_mut().unwrap().sorts[0][0].column = "recorded".into();
    let mut by_time = query();
    by_time.sort[0].column = "recorded".into();
    assert_eq!(read(&mut tx, &d, &by_time).await, Err(Error::InvalidValue));
    q.page_size = 500;
    q.args.insert("plant".into(), json!("wide"));
    assert_eq!(read(&mut tx, &definition(), &q).await, Err(Error::TooLarge));
    tx.rollback().await.unwrap();
}
