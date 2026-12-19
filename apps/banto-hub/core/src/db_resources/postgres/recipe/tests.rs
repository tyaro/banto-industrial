use super::*;
use serde_json::json;

fn sample() -> Definition {
    serde_json::from_value(json!({
        "mode":"zeroOrOne","connectionId":1,"schema":"hub_recipe_fixture","table":"line.1",
        "columns":[
            {"name":"number","column":"number","dataType":"int32","nullable":false,"role":"argument"},
            {"name":"ok","column":"ok","dataType":"bool","nullable":false,"role":"output"},
            {"name":"small","column":"small","dataType":"int16","nullable":false,"role":"output"},
            {"name":"rpm","column":"rpm","dataType":"int32","nullable":false,"role":"output"},
            {"name":"serial","column":"serial","dataType":"int64","nullable":false,"role":"output"},
            {"name":"amount","column":"amount","dataType":"decimal","precision":8,"scale":2,"nullable":false,"role":"output"},
            {"name":"weight","column":"weight","dataType":"float32","nullable":false,"role":"output"},
            {"name":"rate","column":"rate","dataType":"float64","nullable":false,"role":"output"},
            {"name":"product","column":"product\"code","dataType":"string","maxBytes":64,"nullable":false,"role":"output"},
            {"name":"at","column":"at","dataType":"timestamp","nullable":false,"role":"output"},
            {"name":"optional","column":"optional","dataType":"string","maxBytes":5,"nullable":true,"role":"output"}
        ]
    })).unwrap()
}

#[test]
fn only_recipe_allows_year_zero() {
    let first_ad = -63_082_281_600_000_000;
    assert_eq!(
        timestamp(first_ad - 1, Mode::Page),
        Err(Error::InvalidValue)
    );
    assert_eq!(
        timestamp(first_ad - 1, Mode::Recipe).unwrap(),
        "0000-12-31T23:59:59.999999Z"
    );
    assert_eq!(
        timestamp(first_ad, Mode::Page).unwrap(),
        "0001-01-01T00:00:00Z"
    );
}

#[test]
fn individual_identifiers_are_quoted_and_nonfinite_values_are_rejected() {
    assert_eq!(ident("a.b\"c"), "\"a.b\"\"c\"");
    for n in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
        assert_eq!(finite(n), Err(Error::InvalidValue));
    }
}

#[tokio::test]
async fn full_queue_does_not_accept_another_reader() {
    let slots = super::super::slots(i64::MAX - 20).unwrap();
    let waiting = slots.waiting.try_acquire_many(8).unwrap();
    assert!(slots.reserve("dataset").await.is_err());
    drop(waiting);
    let held = slots.read.try_acquire_many(2).unwrap();
    assert!(timeout(Duration::from_millis(10), slots.reserve("dataset"))
        .await
        .is_err());
    assert_eq!(slots.waiting.available_permits(), 8);
    drop(held);
    assert!(slots.reserve("dataset").await.is_ok());
}

async fn rows(pg: &mut PgConnection, d: &Definition, arg: Value) -> Result<Vec<Value>, Error> {
    crate::db_resources::validate_definition("dataset", d).unwrap();
    select(pg, d, &arg, Instant::now() + Duration::from_secs(5)).await
}

/// 隔離 DB のみ。対象表・ビュー・ロールごと試験トランザクションを破棄する。
#[tokio::test]
async fn postgres_recipe_rows_contract() {
    let Ok(url) = std::env::var("BANTO_TEST_PG_URL") else {
        return;
    };
    let mut pg = PgConnection::connect(&url)
        .await
        .expect("試験 DB への接続失敗");
    let mut tx = pg.begin().await.unwrap();
    sqlx::raw_sql(r#"
        CREATE ROLE hub_recipe_reader NOLOGIN;
        CREATE SCHEMA hub_recipe_fixture;
        CREATE TABLE hub_recipe_fixture."line.1" (
          number integer NOT NULL, ok boolean NOT NULL, small smallint NOT NULL,
          rpm integer NOT NULL, serial bigint NOT NULL, amount numeric(8,2) NOT NULL,
          weight real NOT NULL, rate double precision NOT NULL,
          "product""code" varchar(64) NOT NULL, at timestamptz NOT NULL, optional text);
        INSERT INTO hub_recipe_fixture."line.1" VALUES
          (42,true,-123,810,9223372036854775807,-1234.50,1.5,0.25,'商品''1','2026-01-01 09:00:00.123456+09',NULL),
          (43,true,0,0,0,0,0,0,'b',now(),'日本'),
          (44,true,0,0,0,0,'Infinity',0,'c',now(),NULL),
          (45,true,0,0,0,'NaN',0,0,'d',now(),NULL),
          (46,true,0,0,0,0,0,0,'e','infinity',NULL);
        GRANT USAGE ON SCHEMA hub_recipe_fixture TO hub_recipe_reader;
        GRANT SELECT ON hub_recipe_fixture."line.1" TO hub_recipe_reader;
        SET LOCAL ROLE hub_recipe_reader;
        SET LOCAL search_path=pg_catalog;
    "#).execute(&mut *tx).await.unwrap();
    let mut d = sample();
    let expected = json!({"ok":true,"small":-123,"rpm":810,"serial":"9223372036854775807",
        "amount":"-1234.50","weight":1.5,"rate":0.25,"product":"商品'1",
        "at":"2026-01-01T00:00:00.123456Z","optional":null});
    assert_eq!(
        rows(&mut tx, &d, json!(42)).await.unwrap(),
        vec![expected.clone()]
    );
    assert_eq!(rows(&mut tx, &d, json!(43)).await, Err(Error::TooLarge));
    for n in 44..=46 {
        assert_eq!(rows(&mut tx, &d, json!(n)).await, Err(Error::InvalidValue));
    }
    for (index, arg) in [
        (2, json!(-123)),
        (4, json!("9223372036854775807")),
        (8, json!("商品'1")),
    ] {
        d.columns[0] = Column {
            role: "argument".into(),
            name: "number".into(),
            ..d.columns[index].clone()
        };
        assert_eq!(
            rows(&mut tx, &d, arg).await.unwrap(),
            vec![expected.clone()]
        );
    }
    assert!(rows(&mut tx, &d, json!("' OR true --"))
        .await
        .unwrap()
        .is_empty());
    sqlx::raw_sql(
        r#"
        RESET ROLE;
        ALTER TABLE hub_recipe_fixture."line.1" ALTER COLUMN rpm TYPE bigint;
        SET LOCAL ROLE hub_recipe_reader;
    "#,
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    assert_eq!(
        rows(&mut tx, &d, json!("商品'1")).await,
        Err(Error::SchemaChanged)
    );
    sqlx::raw_sql(r#"
        RESET ROLE;
        ALTER TABLE hub_recipe_fixture."line.1" ALTER COLUMN rpm TYPE integer, ALTER COLUMN rpm DROP NOT NULL;
        SET LOCAL ROLE hub_recipe_reader;
    "#).execute(&mut *tx).await.unwrap();
    assert_eq!(
        rows(&mut tx, &d, json!("商品'1")).await,
        Err(Error::SchemaChanged)
    );

    let mut wide = sample();
    wide.table = "wide".into();
    wide.columns.truncate(1);
    let mut projections = Vec::new();
    for i in 0..200 {
        let name = format!("c{i}");
        projections.push(format!("repeat('a', number) AS {name}"));
        wide.columns.push(Column {
            name: name.clone(),
            column: name,
            max_bytes: Some(65536),
            ..d.columns[8].clone()
        });
    }
    let sql = format!(
        "RESET ROLE;
        CREATE VIEW hub_recipe_fixture.wide AS SELECT number,{}
        FROM (VALUES (1),(22000)) AS lines(number);
        GRANT SELECT ON hub_recipe_fixture.wide TO hub_recipe_reader;
        SET LOCAL ROLE hub_recipe_reader;",
        projections.join(",")
    );
    sqlx::raw_sql(AssertSqlSafe(sql))
        .execute(&mut *tx)
        .await
        .unwrap();
    let out = rows(&mut tx, &wide, json!(1)).await.unwrap();
    assert_eq!(out[0].as_object().unwrap().len(), 200);
    assert_eq!(out[0]["c199"], "a");
    assert_eq!(
        rows(&mut tx, &wide, json!(22000)).await,
        Err(Error::TooLarge)
    );
    tx.rollback().await.unwrap();
}
