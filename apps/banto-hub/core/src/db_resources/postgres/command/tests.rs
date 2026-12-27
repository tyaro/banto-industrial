use super::super::Column;
use super::*;
use serde_json::json;

fn fixture() -> (Definition, Value) {
    let d=serde_json::from_value(json!({
        "connectionId":1,"schema":"hub_command_fixture","table":"batch.1",
        "recordName":"line1","uniqueConstraint":"batch\"identity","columns":[
            {"name":"record","column":"record","role":"recordName","dataType":"string","nullable":false,"maxBytes":32},
            {"name":"batch","column":"batch","role":"batchId","dataType":"string","nullable":false,"maxBytes":16},
            {"name":"at","column":"at","role":"triggeredAt","dataType":"timestamp","nullable":false},
            {"name":"ok","column":"ok","role":"value","dataType":"bool","nullable":false},
            {"name":"small","column":"small","role":"value","dataType":"int16","nullable":false},
            {"name":"count","column":"count","role":"value","dataType":"int32","nullable":false},
            {"name":"serial","column":"serial","role":"value","dataType":"int64","nullable":false},
            {"name":"weight","column":"weight","role":"value","dataType":"decimal","precision":6,"scale":2,"nullable":false},
            {"name":"rate","column":"rate","role":"value","dataType":"float32","nullable":false},
            {"name":"ratio","column":"ratio","role":"value","dataType":"float64","nullable":false},
            {"name":"label","column":"label","role":"value","dataType":"string","nullable":false,"maxBytes":10},
            {"name":"taken","column":"taken","role":"value","dataType":"timestamp","nullable":true}
        ]
    })).unwrap();
    let body = json!({"contractVersion":"v1","correlationId":"run-1","recordName":"line1","batchId":"00042",
        "triggeredAt":"2026-12-19T00:00:00.123456Z",
        "values":{"ok":true,"small":-32768,"count":2147483647,"serial":"9223372036854775807",
            "weight":"-9999.99","rate":1.5,"ratio":-0.25,"label":"商品'1","taken":null}});
    (d, body)
}

#[test]
fn strict_batch_parameters() {
    let (d, body) = fixture();
    assert!(validate(&d, &body));
    for (key, v) in [
        ("ok", json!(0)),
        ("ok", Value::Null),
        ("small", json!(-32769)),
        ("count", json!(2147483648_u64)),
        ("count", json!(1.0)),
        ("serial", json!("01")),
        ("serial", json!("-0")),
        ("serial", json!("+1")),
        ("serial", json!("9223372036854775808")),
        ("serial", json!(1)),
        ("weight", json!("1e2")),
        ("weight", json!("1.123")),
        ("weight", json!("10000.00")),
        ("weight", json!("NaN")),
        ("weight", json!(1.1)),
        ("rate", json!(1.0e40)),
        ("rate", json!(1.0e-60)),
        ("ratio", json!("0")),
        ("label", json!("商品番号")),
        ("label", json!("x\0")),
        ("extra", json!(0)),
        ("taken", json!("2026-02-29T00:00:00Z")),
        ("taken", json!("2026-02-28T00:00:00.1234567Z")),
        ("taken", json!("2026-02-28T00:00:00+00:00")),
        ("taken", json!("2026-02-28T00:00:60Z")),
    ] {
        let mut bad = body.clone();
        bad["values"][key] = v;
        assert!(!validate(&d, &bad), "{key}");
    }
    for (key, v) in [
        ("batchId", json!("")),
        ("batchId", json!(42)),
        ("recordName", json!("line2")),
        ("triggeredAt", Value::Null),
    ] {
        let mut bad = body.clone();
        bad[key] = v;
        assert!(!validate(&d, &bad), "{key}");
    }
    let mut missing = body;
    missing["values"].as_object_mut().unwrap().remove("taken");
    assert!(!validate(&d, &missing));
}

#[test]
fn disconnect_after_commit_dispatch_is_not_a_confirmed_failure() {
    let lost = || sqlx::Error::Io(std::io::ErrorKind::ConnectionReset.into());
    assert_eq!(db_error(lost()), Error::Database);
    assert_eq!(commit_error(lost()), Error::Unknown);
}

async fn attempt(pg: &mut PgConnection, d: &Definition, body: &Value) -> Result<(), Error> {
    let mut nested = pg.begin().await.unwrap();
    let result = insert(
        &mut nested,
        d,
        params::parse(d, body).unwrap(),
        Instant::now() + Duration::from_secs(5),
    )
    .await;
    if result.is_ok() {
        nested.commit().await.unwrap()
    } else {
        nested.rollback().await.unwrap()
    }
    result
}

// 隔離 PostgreSQL 専用。ロールと表を含めてロールバックし、試験間で共有しない。
#[tokio::test]
async fn postgres_command_roundtrip() {
    let Ok(url) = std::env::var("BANTO_TEST_PG_URL") else {
        return;
    };
    let mut pg = PgConnection::connect(&url)
        .await
        .expect("試験 DB への接続失敗");
    let mut tx = pg.begin().await.unwrap();
    let (mut d, mut body) = fixture();
    let mut extra = String::new();
    for n in 9..256 {
        let name = format!("value{n}");
        extra.push_str(&format!(",{name} integer NOT NULL"));
        body["values"][&name] = json!(n);
        d.columns.push(Column {
            name: name.clone(),
            column: name,
            ..d.columns[5].clone()
        });
    }
    super::super::validate_definition("command", &d).unwrap();
    assert_eq!(body["values"].as_object().unwrap().len(), 256);
    let columns = d
        .columns
        .iter()
        .map(|c| quote(&c.column))
        .collect::<Vec<_>>()
        .join(",");
    sqlx::raw_sql(AssertSqlSafe(format!(r#"
        CREATE ROLE hub_command_writer NOLOGIN;
        CREATE SCHEMA hub_command_fixture;
        CREATE TABLE hub_command_fixture."batch.1"(
            record varchar(32) NOT NULL, batch text NOT NULL, at timestamptz NOT NULL,
            ok boolean NOT NULL, small smallint NOT NULL, count integer NOT NULL, serial bigint NOT NULL,
            weight numeric(6,2) NOT NULL, rate real NOT NULL, ratio double precision NOT NULL,
            label text NOT NULL, taken timestamptz{extra},
            CONSTRAINT "batch""identity" UNIQUE(record,batch), UNIQUE(serial)
        );
        GRANT USAGE ON SCHEMA hub_command_fixture TO hub_command_writer;
        GRANT INSERT({columns}),SELECT(record,batch) ON hub_command_fixture."batch.1" TO hub_command_writer;
        SET LOCAL ROLE hub_command_writer;
        SET LOCAL search_path=pg_catalog;
    "#))).execute(&mut *tx).await.unwrap();

    let lock_query = r#"SELECT EXISTS(SELECT FROM pg_locks WHERE pid=pg_backend_pid()
        AND relation='hub_command_fixture."batch.1"'::regclass AND mode='RowExclusiveLock' AND granted)"#;
    assert!(!sqlx::query_scalar::<_, bool>(lock_query)
        .fetch_one(&mut *tx)
        .await
        .unwrap());
    tx.prepare(statement(&d).unwrap()).await.unwrap();
    assert!(sqlx::query_scalar::<_, bool>(lock_query)
        .fetch_one(&mut *tx)
        .await
        .unwrap());
    assert_eq!(attempt(&mut tx, &d, &body).await, Ok(()));
    body["correlationId"] = json!("run-2");
    assert_eq!(
        attempt(&mut tx, &d, &body).await,
        Err(Error::Duplicate(None))
    );
    body["batchId"] = json!("00043");
    assert_eq!(attempt(&mut tx, &d, &body).await, Err(Error::Database));
    body["values"]["serial"] = json!("1");

    sqlx::raw_sql(r#"
        RESET ROLE;
        CREATE FUNCTION hub_command_fixture.discard() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NULL; END';
        CREATE TRIGGER discard BEFORE INSERT ON hub_command_fixture."batch.1"
            FOR EACH ROW EXECUTE FUNCTION hub_command_fixture.discard();
        SET LOCAL ROLE hub_command_writer;
    "#).execute(&mut *tx).await.unwrap();
    assert_eq!(attempt(&mut tx, &d, &body).await, Err(Error::SchemaChanged));
    sqlx::query("RESET ROLE").execute(&mut *tx).await.unwrap();
    let saved: Vec<bool> = sqlx::query_scalar(
        r#"SELECT record='line1' AND batch='00042'
        AND at='2026-12-19 00:00:00.123456+00'::timestamptz AND ok AND small=-32768
        AND count=2147483647 AND serial=9223372036854775807 AND weight=-9999.99
        AND rate=1.5 AND ratio=-0.25 AND label='商品''1' AND taken IS NULL AND value255=255
        FROM hub_command_fixture."batch.1""#,
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert_eq!(saved, vec![true]);

    // 256 計測値の比較（#1710）。
    d.resend = Some("automatic".into());
    body["batchId"] = json!("00042");
    body["values"]["serial"] = json!("9223372036854775807");
    sqlx::raw_sql(
        r#"DROP TRIGGER discard ON hub_command_fixture."batch.1";
        GRANT SELECT ON hub_command_fixture."batch.1" TO hub_command_writer;
        SET LOCAL ROLE hub_command_writer;"#,
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    assert_eq!(
        attempt(&mut tx, &d, &body).await,
        Err(Error::Duplicate(Some(Content::Match)))
    );
    body["values"]["value255"] = json!(0);
    assert_eq!(
        attempt(&mut tx, &d, &body).await,
        Err(Error::Duplicate(Some(Content::Mismatch)))
    );
    tx.rollback().await.unwrap();
}

/// #1710: 型ごとの一致・相違。非決定的な照合順序の列でもバイト単位で比べる。
#[tokio::test]
async fn postgres_duplicate_content_by_type() {
    let Ok(url) = std::env::var("BANTO_TEST_PG_URL") else {
        return;
    };
    let mut pg = PgConnection::connect(&url)
        .await
        .expect("試験 DB への接続失敗");
    let mut tx = pg.begin().await.unwrap();
    let (mut d, mut body) = fixture();
    d.schema = "hub_compare_fixture".into();
    d.table = "batch".into();
    d.unique_constraint = Some("identity".into());
    d.resend = Some("automatic".into());
    body["values"]["weight"] = json!("11.50");
    body["values"]["rate"] = json!(1.1);
    body["values"]["ratio"] = json!(0.1);
    body["values"]["label"] = json!("Abc");
    body["batchId"] = json!("Key");
    sqlx::raw_sql(
        r#"CREATE ROLE hub_compare_writer NOLOGIN;
        CREATE SCHEMA hub_compare_fixture;
        CREATE COLLATION hub_compare_fixture.nocase
            (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
        CREATE TABLE hub_compare_fixture.batch(
            record text NOT NULL, batch text COLLATE hub_compare_fixture.nocase NOT NULL,
            at timestamptz NOT NULL, ok boolean NOT NULL, small smallint NOT NULL,
            count integer NOT NULL, serial bigint NOT NULL, weight numeric(6,2) NOT NULL,
            rate real NOT NULL, ratio double precision NOT NULL,
            label varchar(10) COLLATE hub_compare_fixture.nocase NOT NULL, taken timestamptz,
            CONSTRAINT identity UNIQUE(record,batch)
        );
        GRANT USAGE ON SCHEMA hub_compare_fixture TO hub_compare_writer;
        GRANT INSERT, SELECT ON hub_compare_fixture.batch TO hub_compare_writer;
        SET LOCAL ROLE hub_compare_writer;
        SET LOCAL search_path=pg_catalog;"#,
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    assert_eq!(attempt(&mut tx, &d, &body).await, Ok(()));

    let duplicate = |content| Err(Error::Duplicate(Some(content)));
    assert_eq!(
        attempt(&mut tx, &d, &body).await,
        duplicate(Content::Match),
        "NULL どうしを含めて同じ"
    );
    // 表記だけが違い、列に入れると同じ値。
    for (key, value) in [("weight", json!("11.5")), ("rate", json!(1.1000000001))] {
        let mut same = body.clone();
        same["values"][key] = value;
        assert_eq!(
            attempt(&mut tx, &d, &same).await,
            duplicate(Content::Match),
            "{key}"
        );
    }
    let mut same = body.clone();
    same["triggeredAt"] = json!("2026-12-19T00:00:00.123456Z");
    assert_eq!(attempt(&mut tx, &d, &same).await, duplicate(Content::Match));
    for (key, value) in [
        ("ok", json!(false)),
        ("small", json!(1)),
        ("count", json!(1)),
        ("serial", json!("1")),
        ("weight", json!("11.51")),
        ("rate", json!(1.2)),
        ("ratio", json!(0.10000000000000002)),
        ("label", json!("abc")),
        ("label", json!("Abc ")),
        ("taken", json!("2026-12-19T00:00:00Z")),
    ] {
        let mut different = body.clone();
        different["values"][key] = value;
        assert_eq!(
            attempt(&mut tx, &d, &different).await,
            duplicate(Content::Mismatch),
            "{key}"
        );
    }
    let mut different = body.clone();
    different["triggeredAt"] = json!("2026-12-19T00:00:00.123457Z");
    assert_eq!(
        attempt(&mut tx, &d, &different).await,
        duplicate(Content::Mismatch)
    );
    // 保存済みが値で、送ったのが NULL。
    let mut filled = body.clone();
    filled["batchId"] = json!("filled");
    filled["values"]["taken"] = json!("2026-12-19T00:00:00.5Z");
    assert_eq!(attempt(&mut tx, &d, &filled).await, Ok(()));
    let mut same = filled.clone();
    same["values"]["taken"] = json!("2026-12-19T00:00:00.500000Z");
    assert_eq!(attempt(&mut tx, &d, &same).await, duplicate(Content::Match));
    filled["values"]["taken"] = Value::Null;
    assert_eq!(
        attempt(&mut tx, &d, &filled).await,
        duplicate(Content::Mismatch)
    );
    // 一意制約は同じキーとみなすが、バイト列が違う識別子。
    let mut folded = body.clone();
    folded["batchId"] = json!("key");
    assert_eq!(
        attempt(&mut tx, &d, &folded).await,
        duplicate(Content::Unverified)
    );
    // 重複の判定の後に行が消えた場合は、比較の関数を直接呼ぶ。
    sqlx::raw_sql("RESET ROLE; DELETE FROM hub_compare_fixture.batch;")
        .execute(&mut *tx)
        .await
        .unwrap();
    let params = params::parse(&d, &body).unwrap();
    assert_eq!(
        compare(
            &mut tx,
            &d,
            &params,
            Instant::now() + Duration::from_secs(5)
        )
        .await,
        Ok(Content::Unverified)
    );
    // 比較の時間切れは failed（Timeout）。
    assert_eq!(
        compare(&mut tx, &d, &params, Instant::now()).await,
        Err(Error::Timeout)
    );

    // SELECT 権限の無い列があると、登録の前の照合で断る。
    sqlx::raw_sql(
        "REVOKE SELECT ON hub_compare_fixture.batch FROM hub_compare_writer;
        GRANT SELECT(record,batch) ON hub_compare_fixture.batch TO hub_compare_writer;
        SET LOCAL ROLE hub_compare_writer;",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    assert_eq!(attempt(&mut tx, &d, &body).await, Err(Error::SchemaChanged));
    d.resend = None;
    assert_eq!(attempt(&mut tx, &d, &body).await, Ok(()));
    assert_eq!(
        attempt(&mut tx, &d, &body).await,
        Err(Error::Duplicate(None))
    );
    tx.rollback().await.unwrap();
}
