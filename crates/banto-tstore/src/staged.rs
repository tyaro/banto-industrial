//! 公開前の 1 日分の生成（#1209）。既存の収集ファイルには追記しない。
//! 呼出側が作業領域を専有し、成功後にのみ世代として公開する。エラーや中断時に
//! 作業領域が残っても再利用せず、公開済みの世代から作り直す。

use crate::{
    config::compute_config_hash, ptime_is_findable_in, schema, Clock, LocalDate, StoreConfig,
    SystemClock, TsReader, TstoreError,
};
use sqlx::{
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    SqlitePool,
};
use std::path::{Path, PathBuf};

/// 構成内のグループの添字（0 始まり）と UTC epoch ms、タグの並びに対応する値。
#[derive(Debug, Clone, PartialEq)]
pub struct StagedRow {
    pub group_index: usize,
    pub ptime: i64,
    pub values: Vec<Option<f64>>,
}

fn path_for(dir: &Path, date: LocalDate) -> Result<PathBuf, TstoreError> {
    if !(1..=9999).contains(&date.year)
        || !(1..=12).contains(&date.month)
        || !(1..=31).contains(&date.day)
        || LocalDate::from_epoch_ms(date.to_days_since_epoch() * 86_400_000, 0) != date
    {
        return Err(TstoreError::Config("日付が不正です".into()));
    }
    Ok(dir.join(schema::data_file_name(date, 1)))
}

fn group_rows<'a>(
    date: LocalDate,
    config: &StoreConfig,
    rows: &'a [StagedRow],
) -> Result<Vec<Vec<&'a StagedRow>>, TstoreError> {
    config.validate()?;
    let mut grouped = vec![Vec::new(); config.groups.len()];
    for row in rows {
        let group = config
            .groups
            .get(row.group_index)
            .ok_or_else(|| TstoreError::UnknownGroup(row.group_index.to_string()))?;
        if group.tags.len() != row.values.len() {
            return Err(TstoreError::ValueCountMismatch {
                group_key: group.key.clone(),
                expected: group.tags.len(),
                actual: row.values.len(),
            });
        }
        if row.values.iter().flatten().any(|v| !v.is_finite()) {
            return Err(TstoreError::Config("記録値が有限ではありません".into()));
        }
        if !ptime_is_findable_in(date, row.ptime) {
            return Err(TstoreError::PtimeOutsideFileDate {
                file_date: date,
                ptime_ms: row.ptime,
            });
        }
        grouped[row.group_index].push(row);
    }
    for group in &mut grouped {
        group.sort_unstable_by_key(|r| r.ptime);
        if group.windows(2).any(|pair| pair[0].ptime == pair[1].ptime) {
            return Err(TstoreError::Config(
                "グループ内の記録時刻が重複しています".into(),
            ));
        }
    }
    Ok(grouped)
}

/// 未作成の `dir` を作り、指定日の 001 ファイル 1 個に全行と付随記録を保存する。
/// 日付への振り分けは呼出側が行い、ここでは通常の検索で発見できる範囲を検査する。
/// ファイルを閉じ、通常の読み出しで全行と付随記録を照合してから成功を返す。
pub async fn write_day(
    dir: &Path,
    date: LocalDate,
    config: &StoreConfig,
    rows: &[StagedRow],
    evidence: &[u8],
) -> Result<(), TstoreError> {
    let path = path_for(dir, date)?;
    let grouped = group_rows(date, config, rows)?;
    std::fs::create_dir(dir)?;
    std::fs::File::create_new(&path)?;
    // 公開時に本体だけで完結するよう、追記用 WAL は使わない。
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&path)
                .foreign_keys(true),
        )
        .await?;
    let result = insert_day(&pool, date, config, &grouped, evidence).await;
    pool.close().await;
    result?;

    let reader = TsReader::open(&path).await?;
    let result = verify_rows(&reader, config, &grouped).await;
    reader.close().await;
    result?;
    if read_evidence(dir, date).await? != evidence {
        return Err(TstoreError::Storage("付随記録の照合に失敗しました".into()));
    }
    Ok(())
}

async fn insert_day(
    pool: &SqlitePool,
    date: LocalDate,
    config: &StoreConfig,
    grouped: &[Vec<&StagedRow>],
    evidence: &[u8],
) -> Result<(), TstoreError> {
    let mut tx = schema::begin_schema(
        pool,
        config,
        &compute_config_hash(config),
        date,
        SystemClock.now_ms(),
    )
    .await?
    .ok_or_else(|| TstoreError::Storage("作業ファイルが初期化済みです".into()))?;
    for (idx, group) in config.groups.iter().enumerate() {
        // 表名とプレースホルダーだけを列数から生成する。時刻と値はすべてバインド。
        let table = schema::table_name_for_index(idx);
        let sql: std::sync::Arc<str> = format!(
            "INSERT INTO {table} VALUES (?{})",
            ",?".repeat(group.tags.len())
        )
        .into();
        for row in &grouped[idx] {
            let mut query = sqlx::query(sqlx::AssertSqlSafe(sql.clone())).bind(row.ptime);
            for value in &row.values {
                query = query.bind(*value);
            }
            query.execute(&mut *tx).await?;
        }
    }
    sqlx::query(
        "CREATE TABLE tstore_evidence (id INTEGER PRIMARY KEY CHECK(id=1), payload BLOB NOT NULL)",
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO tstore_evidence(id,payload) VALUES(1,?)")
        .bind(evidence)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

async fn verify_rows(
    reader: &TsReader,
    config: &StoreConfig,
    grouped: &[Vec<&StagedRow>],
) -> Result<(), TstoreError> {
    let mut snapshot = reader.begin_snapshot().await?;
    for (group, rows) in config.groups.iter().zip(grouped) {
        let mut expected = rows.iter();
        let mut after = None;
        loop {
            let page = snapshot.next_rows(&group.key, after, 256).await?;
            for sample in &page {
                if !expected
                    .next()
                    .is_some_and(|r| r.ptime == sample.ptime_ms && r.values == sample.values)
                {
                    return Err(TstoreError::Storage("記録行が一致しません".into()));
                }
                after = Some(sample.ptime_ms);
            }
            if page.len() < 256 {
                break;
            }
        }
        if expected.next().is_some() {
            return Err(TstoreError::Storage("記録行が不足しています".into()));
        }
    }
    snapshot.finish().await
}

/// 指定日の 001 ファイルから、同じ取引で保存した付随記録を読み戻す。
pub async fn read_evidence(dir: &Path, date: LocalDate) -> Result<Vec<u8>, TstoreError> {
    let pool = schema::connect_readonly(&path_for(dir, date)?).await?;
    let result = async {
        if schema::read_file_meta(&pool).await?.local_date != date {
            return Err(TstoreError::IncompatibleFile("日付が一致しません".into()));
        }
        Ok(
            sqlx::query_scalar("SELECT payload FROM tstore_evidence WHERE id=1")
                .fetch_one(&pool)
                .await?,
        )
    }
    .await;
    pool.close().await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GroupConfig, TagColumn, MAX_OFFSET_PAD_MS};

    fn config() -> StoreConfig {
        StoreConfig {
            groups: ["A", "B"]
                .into_iter()
                .map(|key| GroupConfig {
                    key: key.into(),
                    name: key.into(),
                    period_ms: 1000,
                    tags: vec![TagColumn {
                        key: "level".into(),
                        name: "水位".into(),
                        data_type: "f64".into(),
                        unit: Some("m".into()),
                        decimals: 2,
                    }],
                })
                .collect(),
        }
    }

    fn row(ptime: i64) -> StagedRow {
        StagedRow {
            group_index: 0,
            ptime,
            values: vec![Some(1.25)],
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn day_is_self_contained_and_compatible_with_the_regular_reader() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("stage");
        let date = LocalDate::new(1970, 1, 1);
        // 読み戻しの 256 行境界、日付の検索可能範囲の両端、別グループの同時刻。
        let mut rows: Vec<_> = (0..256).rev().map(row).collect();
        rows.push(row(-MAX_OFFSET_PAD_MS));
        rows.push(row(86_400_000 + MAX_OFFSET_PAD_MS - 1));
        rows.push(StagedRow {
            group_index: 1,
            ptime: 0,
            values: vec![None],
        });
        let config = config();
        let evidence = [0, 255, 17];
        write_day(&dir, date, &config, &rows, &evidence)
            .await
            .unwrap();
        assert!(write_day(&dir, date, &config, &[], b"other").await.is_err());
        assert_eq!(read_evidence(&dir, date).await.unwrap(), evidence);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let files = crate::list_data_files(&dir).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!((files[0].date, files[0].seq), (date, 1));
        let reader = TsReader::open(&files[0].path).await.unwrap();
        assert_eq!(reader.data_version().await.unwrap(), Some(259));
        let a = reader.read_range("A", 0, 255).await.unwrap();
        assert_eq!(a.len(), 256);
        assert_eq!(a[0].ptime_ms, 0);
        assert_eq!(a[255].values, [Some(1.25)]);
        assert_eq!(
            reader.read_range("B", 0, 0).await.unwrap()[0].values,
            [None]
        );
        // 照合では件数だけでなく同じ時刻の値の違いも検出する。
        rows[0].values[0] = Some(1.26);
        let different = group_rows(date, &config, &rows).unwrap();
        assert!(verify_rows(&reader, &config, &different).await.is_err());
        reader.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rejects_invalid_input_before_creating_the_directory() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("stage");
        let date = LocalDate::new(1970, 1, 1);
        let config = config();
        for rows in [
            vec![row(0), row(1), row(0)],
            vec![row(-MAX_OFFSET_PAD_MS - 1)],
            vec![row(86_400_000 + MAX_OFFSET_PAD_MS)],
            vec![StagedRow {
                group_index: usize::MAX,
                ..row(0)
            }],
            vec![StagedRow {
                values: vec![],
                ..row(0)
            }],
            vec![StagedRow {
                values: vec![Some(f64::NAN)],
                ..row(0)
            }],
            vec![StagedRow {
                values: vec![Some(f64::INFINITY)],
                ..row(0)
            }],
        ] {
            assert!(write_day(&dir, date, &config, &rows, b"x").await.is_err());
        }
        assert!(
            write_day(&dir, LocalDate::new(2026, 2, 29), &config, &[], b"x")
                .await
                .is_err()
        );
        assert!(!dir.exists());
        std::fs::create_dir(&dir).unwrap();
        assert!(write_day(&dir, date, &config, &[], b"x").await.is_err());
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sqlite_insert_failure_rolls_back_both_schema_and_rows() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let date = LocalDate::new(1970, 1, 1);
        let sample = row(0);
        // 事前検査を迂回した重複でも、SQL 側で 2 行目が主キー違反になる。
        let groups = [vec![&sample, &sample], vec![]];
        let error = insert_day(&pool, date, &config(), &groups, b"x")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("UNIQUE"), "{error}");
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM sqlite_master")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
        pool.close().await;
    }
}
