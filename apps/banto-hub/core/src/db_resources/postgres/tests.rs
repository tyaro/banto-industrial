use super::*;
use serde_json::json;

fn batch() -> Definition {
    serde_json::from_value(json!({
        "connectionId":1,"schema":"hub_db_probe_fixture","table":"batches",
        "recordName":"line1","uniqueConstraint":"batch_identity","columns":[
            {"name":"record","column":"record","dataType":"string","maxBytes":32,"nullable":false,"role":"recordName"},
            {"name":"batch","column":"batch","dataType":"int64","nullable":false,"role":"batchId"},
            {"name":"at","column":"at","dataType":"timestamp","nullable":false,"role":"triggeredAt"},
            {"name":"weight","column":"weight","dataType":"decimal","precision":8,"scale":2,"nullable":true,"role":"value"}
        ]})).unwrap()
}

#[test]
fn command_requires_three_distinct_mandatory_columns_and_at_most_256_values() {
    let mut d = batch();
    let valid = |d: &Definition| validate_definition("command", d).is_ok();
    assert!(valid(&d));
    d.columns[0].nullable = true;
    assert!(!valid(&d));
    d.columns[0].nullable = false;
    d.columns[0].max_bytes = Some(2);
    assert!(!valid(&d));
    d.columns[0].max_bytes = Some(32);
    d.columns[1].data_type = "float32".into();
    assert!(!valid(&d));
    d.columns[1].data_type = "int64".into();
    let value = d.columns.pop().unwrap();
    assert!(!valid(&d));
    for n in 0..256 {
        d.columns.push(Column {
            name: format!("v{n}"),
            column: format!("v{n}"),
            ..value.clone()
        });
    }
    assert!(valid(&d));
    d.columns.push(value);
    assert!(!valid(&d));
}

#[test]
fn verify_full_unless_explicit_literal_loopback() {
    for host in ["127.0.0.1", "::1"] {
        assert!(matches!(ssl_mode(host, true), Ok(PgSslMode::Disable)));
        assert!(matches!(ssl_mode(host, false), Ok(PgSslMode::VerifyFull)));
    }
    for host in ["localhost", "192.0.2.1", "example.com", "/tmp", ""] {
        assert!(ssl_mode(host, true).is_err());
    }
    assert!(ssl_mode("/tmp", false).is_err());
}

#[tokio::test]
async fn usage_counts_waiting_until_cancel_and_in_use_until_release() {
    let local = Slots::new(1, 1, 2);
    let stats = Usage::new();
    let first = local.reserve_counted("command", &stats).await.unwrap();
    let view = || stats.snapshot("command", 1, &local);
    assert_eq!(view().in_use, 1);
    assert_eq!(view().waiting, 0);
    let mut blocked = Box::pin(local.reserve_counted("command", &stats));
    assert!(futures_util::poll!(&mut blocked).is_pending());
    assert_eq!(view().waiting, 1);
    drop(blocked);
    assert_eq!(view().waiting, 0);
    assert_eq!(view().timeouts, 0);
    drop(first);
    assert_eq!(view().in_use, 0);
}

#[tokio::test]
async fn a_connection_reserves_separate_slots_for_read_and_write() {
    let a = slots(i64::MAX).unwrap();
    let b = slots(i64::MAX).unwrap();
    let _write = a.for_kind("command").acquire().await.unwrap();
    assert!(b.for_kind("command").try_acquire().is_err());
    let _read = b.for_kind("dataset").acquire_many(2).await.unwrap();
    assert!(a.for_kind("dataset").try_acquire().is_err());
}

/// 隔離 DB 専用。試験の準備は管理者、検証自体は列の権限だけのロールで行う。
/// DDL はすべて試験のトランザクションに閉じ、最後に破棄する。
#[tokio::test]
async fn postgres_resource_catalog_never_writes() {
    let Ok(url) = std::env::var("BANTO_TEST_PG_URL") else {
        return;
    };
    let mut pg = PgConnection::connect(&url)
        .await
        .expect("試験 DB への接続失敗");
    let mut tx = pg.begin().await.unwrap();
    sqlx::raw_sql("
        CREATE ROLE hub_db_probe_client NOLOGIN;
        CREATE SCHEMA hub_db_probe_fixture;
        CREATE TABLE hub_db_probe_fixture.batches(
            record varchar(32) NOT NULL, batch bigint NOT NULL, at timestamptz NOT NULL,
            weight numeric(8,2), extra int,
            CONSTRAINT batch_identity UNIQUE (batch,record),
            CONSTRAINT other_key UNIQUE (batch,at)
        );
        GRANT USAGE ON SCHEMA hub_db_probe_fixture TO hub_db_probe_client;
        GRANT INSERT(record,batch,at,weight), SELECT(weight) ON hub_db_probe_fixture.batches TO hub_db_probe_client;
        SET LOCAL ROLE hub_db_probe_client;
    ").execute(&mut *tx).await.unwrap();
    let mut d = batch();
    assert!(check_catalog(&mut tx, "command", &d)
        .await
        .unwrap_err()
        .contains("SELECT"));
    sqlx::raw_sql("RESET ROLE; GRANT SELECT(record,batch) ON hub_db_probe_fixture.batches TO hub_db_probe_client; SET LOCAL ROLE hub_db_probe_client;").execute(&mut *tx).await.unwrap();
    check_catalog(&mut tx, "command", &d).await.unwrap();
    d.unique_constraint = Some("other_key".into());
    assert!(check_catalog(&mut tx, "command", &d)
        .await
        .unwrap_err()
        .contains("一意制約"));
    d = batch();
    d.columns[3].scale = Some(1);
    assert!(check_catalog(&mut tx, "command", &d)
        .await
        .unwrap_err()
        .contains("型"));
    d = batch();
    d.columns[3].column = "extra".into();
    assert!(check_catalog(&mut tx, "command", &d)
        .await
        .unwrap_err()
        .contains("権限"));
    let mut read = batch();
    read.columns.drain(0..3);
    read.columns[0].role = "output".into();
    read.record_name = None;
    read.unique_constraint = None;
    check_catalog(&mut tx, "dataset", &read).await.unwrap();
    read.columns[0].column = "extra".into();
    assert!(check_catalog(&mut tx, "dataset", &read)
        .await
        .unwrap_err()
        .contains("権限"));
    sqlx::query("RESET ROLE").execute(&mut *tx).await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM hub_db_probe_fixture.batches")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(count, 0);
    tx.rollback().await.unwrap();
}
