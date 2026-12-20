//! 公開前の 1 日分の生成（#1209）。既存の収集ファイルには追記しない。
//! 呼出側が作業領域を専有し、成功後にのみ世代として公開する。エラーや中断時に
//! 作業領域が残っても再利用せず、公開済みの世代から作り直す。

use crate::{
    config::compute_config_hash, ptime_is_findable_in, schema, Clock, LocalDate, StoreConfig,
    SystemClock, TsReader, TstoreError,
};
use sqlx::{
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    SqliteConnection, SqlitePool,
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
/// ファイルを閉じ、[`verify_day`] と同じ検査で全行と付随記録を照合してから成功を返す。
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

    verify_file(dir, &path, date, config, &grouped, evidence).await
}

/// 未公開の指定日 001 ファイルを読み取り専用で開き、正本から再計算した内容と照合する。
/// 通常検索が認識するファイルはこの 1 個に限る。呼出側は照合開始から公開まで
/// 日別作業ディレクトリを専有し、ファイルの追加・変更・差し替えを防ぐこと。
pub async fn verify_day(
    dir: &Path,
    date: LocalDate,
    config: &StoreConfig,
    rows: &[StagedRow],
    evidence: &[u8],
) -> Result<(), TstoreError> {
    let path = path_for(dir, date)?;
    let grouped = group_rows(date, config, rows)?;
    verify_file(dir, &path, date, config, &grouped, evidence).await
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

async fn verify_file(
    dir: &Path,
    path: &Path,
    date: LocalDate,
    config: &StoreConfig,
    grouped: &[Vec<&StagedRow>],
    evidence: &[u8],
) -> Result<(), TstoreError> {
    // 001 の内容が一致しても、別の連番や別日のファイルがあれば検索結果が変わり得る。
    let files = crate::list_data_files(dir)?;
    if !matches!(files.as_slice(), [file] if file.path == path) {
        return Err(TstoreError::IncompatibleFile(
            "日別作業領域の検索対象が指定日の 001 ファイル 1 個と一致しません".into(),
        ));
    }
    let reader = TsReader::open(path).await?;
    let result = verify_rows(&reader, date, config, grouped, evidence).await;
    reader.close().await;
    result
}

async fn verify_layout(
    reader: &TsReader,
    conn: &mut SqliteConnection,
    date: LocalDate,
    config: &StoreConfig,
) -> Result<(), TstoreError> {
    let mismatch = || TstoreError::IncompatibleFile("日付または記録構成が一致しません".into());
    // ハッシュとメタデータを両方照合する。未使用の表や孤立した列も検出する。
    let (day, hash, tables, columns): (String, String, i64, i64) = sqlx::query_as(
        "SELECT (SELECT value FROM tstore_meta WHERE key='local_date'),
                (SELECT value FROM tstore_meta WHERE key='config_hash'),
                (SELECT count(*) FROM sqlite_master WHERE type='table' AND name GLOB 'samples_*'),
                (SELECT count(*) FROM tstore_columns)",
    )
    .fetch_one(&mut *conn)
    .await?;
    if day != date.to_yyyymmdd()
        || hash != compute_config_hash(config)
        || reader.groups().len() != config.groups.len()
        || tables != config.groups.len() as i64
        || columns
            != config
                .groups
                .iter()
                .map(|g| g.tags.len() as i64)
                .sum::<i64>()
    {
        return Err(mismatch());
    }
    for (index, group) in config.groups.iter().enumerate() {
        let meta = reader.group(&group.key).ok_or_else(mismatch)?;
        if meta.name != group.name
            || meta.period_ms != group.period_ms
            || meta.table_name != schema::table_name_for_index(index)
            || meta.columns.len() != group.tags.len()
        {
            return Err(mismatch());
        }
        // 通常の reader はメタデータに記載された列だけを読む。物理列も別に検査する。
        let layout: Vec<(String, String, i64, i64, Option<i64>)> = sqlx::query_as(
            "SELECT p.name,p.type,p.pk,p.hidden,c.column_index FROM pragma_table_xinfo(?) p
             LEFT JOIN tstore_columns c ON c.column_name=p.name AND c.group_key=? ORDER BY p.cid",
        )
        .bind(&meta.table_name)
        .bind(&group.key)
        .fetch_all(&mut *conn)
        .await?;
        if layout.len() != group.tags.len() + 1
            || !matches!(layout.first(), Some((n,t,1,0,None)) if n=="ptime" && t=="INTEGER")
        {
            return Err(mismatch());
        }
        for (i, (column, tag)) in meta.columns.iter().zip(&group.tags).enumerate() {
            if column.column_name != schema::column_name_for_index(i)
                || !matches!(&layout[i+1], (n,t,0,0,Some(idx)) if n==&column.column_name && t=="REAL" && *idx==i as i64)
                || column.tag_key != tag.key
                || column.tag_name != tag.name
                || column.data_type != tag.data_type
                || column.unit != tag.unit
                || column.decimals != tag.decimals
            {
                return Err(mismatch());
            }
        }
    }
    Ok(())
}

async fn verify_rows(
    reader: &TsReader,
    date: LocalDate,
    config: &StoreConfig,
    grouped: &[Vec<&StagedRow>],
    evidence: &[u8],
) -> Result<(), TstoreError> {
    let mut snapshot = reader.begin_snapshot().await?;
    verify_layout(reader, snapshot.staged_connection(), date, config).await?;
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
    let matches: bool = sqlx::query_scalar(
        "SELECT count(*)=1 AND count(*) FILTER (WHERE id=1 AND payload=?)=1 FROM tstore_evidence",
    )
    .bind(evidence)
    .fetch_one(snapshot.staged_connection())
    .await?;
    if !matches {
        return Err(TstoreError::Storage("付随記録の照合に失敗しました".into()));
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
        reader.close().await;
        assert!(verify_day(&dir, date, &config, &rows, &evidence)
            .await
            .is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn verify_day_does_not_create_files_or_repair_missing_data() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("stage");
        let date = LocalDate::new(1970, 1, 1);
        let config = config();
        let rows = [row(0)];
        assert!(verify_day(&dir, date, &config, &rows, b"x").await.is_err());
        assert!(!dir.exists());
        write_day(&dir, date, &config, &rows, b"x").await.unwrap();
        verify_day(&dir, date, &config, &rows, b"x").await.unwrap();
        let mut other = config.clone();
        other.groups[0].tags[0].unit = None;
        assert!(verify_day(&dir, date, &other, &rows, b"x").await.is_err());
        assert!(verify_day(&dir, date, &config, &[], b"x").await.is_err());
        assert!(verify_day(&dir, date, &config, &rows, b"y").await.is_err());
        assert!(
            verify_day(&dir, LocalDate::new(1970, 1, 2), &config, &rows, b"x")
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn verify_day_ignores_unrelated_files() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("stage");
        let date = LocalDate::new(1970, 1, 1);
        let config = config();
        let rows = [row(0)];
        write_day(&dir, date, &config, &rows, b"x").await.unwrap();
        let note = dir.join("note.txt");
        std::fs::write(&note, b"note").unwrap();
        verify_day(&dir, date, &config, &rows, b"x").await.unwrap();
        assert_eq!(std::fs::read(note).unwrap(), b"note");
    }

    async fn reject_extra_file(extra_name: &str) {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("stage");
        let date = LocalDate::new(1970, 1, 1);
        let config = config();
        let rows = [row(0)];
        write_day(&dir, date, &config, &rows, b"x").await.unwrap();
        let original = path_for(&dir, date).unwrap();
        let extra = dir.join(extra_name);
        let before = std::fs::read(&original).unwrap();
        std::fs::copy(&original, &extra).unwrap();
        assert_eq!(crate::list_data_files(&dir).unwrap().len(), 2);
        let result = verify_day(&dir, date, &config, &rows, b"x").await;
        assert_eq!(std::fs::read(original).unwrap(), before);
        assert_eq!(std::fs::read(extra).unwrap(), before);
        assert!(
            result.is_err(),
            "余分な検索対象を受理しました: {extra_name}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn verify_day_rejects_extra_sequence() {
        reject_extra_file("19700101-002.sqlite3").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn verify_day_rejects_extra_date() {
        reject_extra_file("19700102-001.sqlite3").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn verify_day_detects_modified_rows_evidence_and_layout() {
        let root = tempfile::tempdir().unwrap();
        let date = LocalDate::new(1970, 1, 1);
        let config = config();
        let rows = [row(0)];
        for (i, change) in [
            "UPDATE samples_1 SET c1=NULL",
            "UPDATE samples_1 SET c1='invalid'",
            "DELETE FROM samples_1",
            "UPDATE tstore_evidence SET payload=x'00'",
            "DELETE FROM tstore_evidence",
            "UPDATE tstore_meta SET value='19700102' WHERE key='local_date'",
            "UPDATE tstore_meta SET value='other' WHERE key='config_hash'",
            "UPDATE tstore_groups SET group_name='changed' WHERE group_key='B'",
            "UPDATE tstore_columns SET unit='cm'",
            "UPDATE tstore_columns SET column_index=1",
            "ALTER TABLE samples_2 ADD COLUMN c2 REAL",
            "CREATE TABLE samples_3 (ptime INTEGER PRIMARY KEY)",
        ]
        .into_iter()
        .enumerate()
        {
            let dir = root.path().join(i.to_string());
            write_day(&dir, date, &config, &rows, b"x").await.unwrap();
            let path = path_for(&dir, date).unwrap();
            let pool = SqlitePool::connect_with(SqliteConnectOptions::new().filename(&path))
                .await
                .unwrap();
            sqlx::query(change).execute(&pool).await.unwrap();
            pool.close().await;
            let before = std::fs::read(&path).unwrap();
            assert!(
                verify_day(&dir, date, &config, &rows, b"x").await.is_err(),
                "{change}"
            );
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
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
