//! [`TsReader`]: the minimal read-back primitive over one data file - "I4の
//! 土台。範囲クエリ・間引きはI4でやるのでここは最小限" (design principle).
//! Deliberately does *not* do windowing, downsampling, or multi-file range
//! resolution (that is I4's job, using [`crate::files::list_data_files`] to
//! find candidate files and one `TsReader` per file); this type only opens
//! one file, exposes its self-described metadata, and answers one range
//! query per call.

use std::path::Path;

use sqlx::{Row, SqlitePool};

use crate::error::TstoreError;
use crate::meta::GroupMeta;
use crate::place::{DataPlace, ReadOnlyFile};
use crate::schema;

/// One row from a `samples_<n>` table: the UTC epoch-ms `ptime` key plus one
/// `Option<f64>` per column, in the same order as the owning
/// [`GroupMeta::columns`] (`None` = the missing-sample NULL the design
/// principle "NULL=欠測" describes).
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub ptime_ms: i64,
    pub values: Vec<Option<f64>>,
}

/// A read-only handle on one data file, opened via its own embedded
/// `tstore_meta`/`tstore_groups`/`tstore_columns` metadata - no
/// `StoreConfig`/tag registry needed to interpret it (this crate's central
/// self-description principle).
#[derive(Debug)]
pub struct TsReader {
    pool: SqlitePool,
    groups: Vec<GroupMeta>,
    file_id: Option<String>,
    /// [`TsReader::open_in`] の Managed の握り（[`ReadOnlyFile`]。`pool` と同じ pool を持つ）。
    /// フィールドの順で `pool` より後に捨てる。
    file: Option<ReadOnlyFile>,
}

impl TsReader {
    /// Open `path` read-only and load its metadata. Fails with
    /// [`TstoreError::Uninitialized`] if the file exists but has no
    /// `banto-tstore` schema at all yet (e.g. a reader raced
    /// [`crate::writer::TsWriter::open`]'s file-creation transaction - see
    /// that variant's doc comment), or [`TstoreError::IncompatibleFile`] if
    /// it has a `tstore_meta` table but is not a `banto-tstore` file this
    /// build understands (unsupported `format_version`, or another required
    /// key/table missing).
    pub async fn open(path: &Path) -> Result<Self, TstoreError> {
        let pool = schema::connect_readonly(path).await?;
        let file_meta = schema::read_file_meta(&pool).await?;
        Ok(Self {
            pool,
            groups: file_meta.groups,
            file_id: file_meta.file_id,
            file: None,
        })
    }

    /// [`TsReader::open`] の、置き場の中の名前 `name` で開く版（#623 PR7）。Managed は本体・
    /// `-wal`・`-shm` を握ってから読み取り専用で開く（[`DataPlace::open_readonly`]）。握りは
    /// [`TsReader::close`] で pool を閉じ終えた後に離す。失敗の種類は [`TsReader::open`] と同じ。
    pub async fn open_in(place: &DataPlace, name: &str) -> Result<Self, TstoreError> {
        let file = place.open_readonly(name).await?;
        let file_meta = match schema::read_file_meta(file.pool()).await {
            Ok(meta) => meta,
            Err(error) => {
                file.close().await;
                return Err(error);
            }
        };
        Ok(Self {
            pool: file.pool().clone(),
            groups: file_meta.groups,
            file_id: file_meta.file_id,
            file: Some(file),
        })
    }

    /// pool を閉じ終えてから（[`TsReader::open_in`] なら）握りを離す。drop でも閉じるが、
    /// 閉じ終えを待たない。
    pub async fn close(self) {
        match self.file {
            Some(file) => file.close().await,
            None => self.pool.close().await,
        }
    }

    /// ファイルを作るときの乱数の id（32 桁の 16 進）。同じ名前で作り直されたファイルを
    /// 見分ける。古いファイルには無い（`None`）。
    pub fn file_id(&self) -> Option<&str> {
        self.file_id.as_deref()
    }

    /// 行の変更 1 件ごとに 1 以上進む単調な「元の版」を、呼ぶたびに読み直す。
    /// ファイルの中のトリガで進むので、旧版の書き手や外からの書き込みでも進む（PR #1416 のレビュー）。
    /// 鍵の無い古いファイルは `Ok(None)`、数でなければ [`TstoreError::IncompatibleFile`]。
    /// Parquet の書き出しは生の値と版を同じ読み取りのトランザクションで読む必要があり、
    /// その口は後の PR（banto-tarchive）で足す。
    pub async fn data_version(&self) -> Result<Option<i64>, TstoreError> {
        let row = sqlx::query("SELECT value FROM tstore_meta WHERE key = 'data_version'")
            .fetch_optional(&self.pool)
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let value: String = row.get("value");
        value.parse().map(Some).map_err(|_| {
            TstoreError::IncompatibleFile("tstore_meta.data_version が不正です".to_string())
        })
    }

    /// Every group this file describes, in the same order its `samples_<n>`
    /// tables were created (i.e. `groups()[i].table_name == "samples_{i+1}"`).
    pub fn groups(&self) -> &[GroupMeta] {
        &self.groups
    }

    /// Convenience lookup by `group_key` - what [`Self::read_range`] uses
    /// internally, exposed for callers that want a group's column metadata
    /// (units/decimals/tag names) without doing their own linear search over
    /// [`Self::groups`].
    pub fn group(&self, group_key: &str) -> Option<&GroupMeta> {
        self.groups.iter().find(|g| g.key == group_key)
    }

    /// [`Self::read_range`] の、列を絞り行数を打ち切る版（両端を含む、`ptime` 昇順）。
    /// `column_indices` は `GroupMeta::columns` への添字で、返す各行の `values` はこの順。
    /// SQL には `ptime` と要求された列だけを選び、`LIMIT limit` で SQLite 側が打ち切る
    /// ので、メモリは `limit` 行 × 要求列数で頭打ちになる（取得中に書き手が追記しても超えない）。
    /// 呼び出し側は「上限 + 1」を渡して、上限を超えたかを返った行数で判定できる。
    /// `column_indices` が空なら `ptime` だけを読み、各行の `values` は空になる。
    pub async fn read_range_columns(
        &self,
        group_key: &str,
        column_indices: &[usize],
        from_ms: i64,
        to_ms: i64,
        limit: usize,
    ) -> Result<Vec<(i64, Vec<Option<f64>>)>, TstoreError> {
        let group = self
            .group(group_key)
            .ok_or_else(|| TstoreError::UnknownGroup(group_key.to_string()))?;

        let mut column_list = String::from("ptime");
        let mut names: Vec<&str> = Vec::with_capacity(column_indices.len());
        for &index in column_indices {
            let column = group.columns.get(index).ok_or_else(|| {
                TstoreError::Config(format!(
                    "列の添字 {index} が範囲外です（group {group_key}、列数 {}）",
                    group.columns.len()
                ))
            })?;
            column_list.push_str(", ");
            // GroupMeta 由来の "c1".."cN" のみ（`read_range` と同じ）。
            column_list.push_str(&column.column_name);
            names.push(column.column_name.as_str());
        }

        let sql = format!(
            "SELECT {column_list} FROM {} WHERE ptime >= ? AND ptime <= ? \
             ORDER BY ptime ASC LIMIT ?",
            group.table_name
        );
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);

        // AssertSqlSafe: `column_list`/`group.table_name` は `read_range` と同じく
        // `samples_<n>`/`c<i>` 形式の生成済み識別子のみ（GroupMeta から取る）。
        // バインド値は from_ms/to_ms/limit のみ。
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(from_ms)
            .bind(to_ms)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;

        Ok(rows
            .into_iter()
            .map(|row| {
                let ptime_ms: i64 = row.get("ptime");
                let values = names
                    .iter()
                    .map(|name| row.get::<Option<f64>, _>(*name))
                    .collect();
                (ptime_ms, values)
            })
            .collect())
    }

    /// Every sample for `group_key` with `from_ms <= ptime_ms <= to_ms`
    /// (both bounds inclusive), ordered ascending by `ptime_ms`.
    pub async fn read_range(
        &self,
        group_key: &str,
        from_ms: i64,
        to_ms: i64,
    ) -> Result<Vec<Sample>, TstoreError> {
        let group = self
            .group(group_key)
            .ok_or_else(|| TstoreError::UnknownGroup(group_key.to_string()))?;

        let mut column_list = String::from("ptime");
        for column in &group.columns {
            column_list.push_str(", ");
            // Always "c1".."cN" (assigned by `schema.rs`, read back
            // verbatim) - never a caller-influenced string, so this is safe
            // to splice directly (see `schema.rs`'s module doc).
            column_list.push_str(&column.column_name);
        }

        let sql = format!(
            "SELECT {column_list} FROM {} WHERE ptime >= ? AND ptime <= ? ORDER BY ptime ASC",
            group.table_name
        );

        // AssertSqlSafe: `column_list`/`group.table_name` は schema.rs の
        // モジュール doc の通り `samples_<n>`/`c<i>` 形式の生成済み識別子のみで
        // 構成され、呼び出し元の `group_key` などユーザー入力は含まれない
        // （バインド値として from_ms/to_ms のみを渡す）。
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(from_ms)
            .bind(to_ms)
            .fetch_all(&self.pool)
            .await?;

        let samples = rows
            .into_iter()
            .map(|row| {
                let ptime_ms: i64 = row.get("ptime");
                let values = group
                    .columns
                    .iter()
                    .map(|column| row.get::<Option<f64>, _>(column.column_name.as_str()))
                    .collect();
                Sample { ptime_ms, values }
            })
            .collect();
        Ok(samples)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    /// A fresh temp *file path* for one test (not a directory - unlike
    /// `writer::tests::TempDir`, these tests open bare `.sqlite3` files
    /// directly with `schema::connect_writable`/`TsReader::open`). Cleans up
    /// the `.sqlite3` file itself plus its WAL sidecars (`-wal`/`-shm`,
    /// sqlite's standard naming - appended to the full filename, not
    /// replacing the extension) on drop - see `crate::test_support`'s
    /// module doc for why this retries and requires a multi-thread runtime.
    struct TempFile(PathBuf);

    impl TempFile {
        fn new(label: &str) -> Self {
            let id = COUNTER.fetch_add(1, Ordering::SeqCst);
            // Nanosecond timestamp alongside the PID + counter guards
            // against PID reuse colliding with an old, already-initialized
            // file from a previous run (same reasoning as
            // `apps/banto-hub/core/tests/common/mod.rs`'s `TempEnv::new`).
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock")
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "banto-tstore-test-reader-{}-{label}-{id}-{nanos}.sqlite3",
                std::process::id()
            ));
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn wal_path(&self) -> PathBuf {
            let mut s = self.0.clone().into_os_string();
            s.push("-wal");
            PathBuf::from(s)
        }

        fn shm_path(&self) -> PathBuf {
            let mut s = self.0.clone().into_os_string();
            s.push("-shm");
            PathBuf::from(s)
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            crate::test_support::retry_remove(&self.0, |p| std::fs::remove_file(p));
            crate::test_support::retry_remove(&self.wal_path(), |p| std::fs::remove_file(p));
            crate::test_support::retry_remove(&self.shm_path(), |p| std::fs::remove_file(p));
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn open_missing_file_is_a_storage_error() {
        let file = TempFile::new("missing");
        let err = TsReader::open(file.path()).await.unwrap_err();
        assert!(matches!(err, TstoreError::Storage(_)));
    }

    // H7フォローアップ（TsQuery「未初期化ファイル」対応、2026-08-09）:
    // 以前はこのケース（`tstore_meta` テーブルが無い）を
    // `TstoreError::IncompatibleFile` として扱っていたが、これは
    // ライター側のスキーマ作成トランザクション未コミット（レース）と
    // 「本当に壊れた/無関係なファイル」を区別できない誤ったエラー種別
    // だった（`crates/banto-tsquery` がこれを見て範囲クエリ全体を
    // ハードエラーにしてしまっていた）。`tstore_meta` テーブル自体が
    // 存在しない、という条件だけで判定できる以上、「壊れたファイル」と
    // 「まだ書き込み中のファイル」を区別する材料はこの時点では無い -
    // よって両方とも `Uninitialized` に倒す（`error.rs::TstoreError::
    // Uninitialized` の doc comment 参照）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn open_file_with_an_unrelated_table_and_no_tstore_meta_is_uninitialized() {
        let file = TempFile::new("foreign");
        // A real, connectable SQLite file with some other table, but no
        // `tstore_meta` - indistinguishable, from this crate's point of
        // view, from the writer-race window `Uninitialized` documents.
        let pool = schema::connect_writable(file.path()).await.unwrap();
        sqlx::query("CREATE TABLE not_tstore (id INTEGER)")
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;

        let err = TsReader::open(file.path()).await.unwrap_err();
        assert!(matches!(err, TstoreError::Uninitialized(_)), "{err:?}");
    }

    /// The literal writer-race window `TstoreError::Uninitialized`'s doc
    /// comment describes: `connect_writable` (`create_if_missing(true)`)
    /// brings the physical file into existence, but this test deliberately
    /// stops there - never running `schema::create_schema`'s transaction -
    /// so the file has zero tables, exactly what a reader can observe if it
    /// opens the file in the gap between `TsWriter::open`'s file creation
    /// and that transaction's commit.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn open_file_with_zero_tables_is_uninitialized() {
        let file = TempFile::new("zero-tables");
        let pool = schema::connect_writable(file.path()).await.unwrap();
        pool.close().await;

        let err = TsReader::open(file.path()).await.unwrap_err();
        assert!(matches!(err, TstoreError::Uninitialized(_)), "{err:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn open_file_with_unsupported_format_version_is_incompatible() {
        let file = TempFile::new("bad-version");
        let pool = schema::connect_writable(file.path()).await.unwrap();
        sqlx::query("CREATE TABLE tstore_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO tstore_meta (key, value) VALUES ('format_version', '999')")
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;

        let err = TsReader::open(file.path()).await.unwrap_err();
        match err {
            TstoreError::IncompatibleFile(message) => assert!(message.contains("999")),
            other => panic!("expected IncompatibleFile, got {other:?}"),
        }
    }
}
