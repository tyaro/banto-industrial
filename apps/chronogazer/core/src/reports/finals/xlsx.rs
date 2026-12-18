//! 完成版からの Excel 出力。完成版の追記と同じ DB 行で未出力を追跡する。
//! 収集エンジンの排他の中で 1 件ずつ処理し、停止時にも書き込みを切り離さない。
mod render;
#[cfg(test)]
mod tests;

use std::io::{ErrorKind, Write};
use std::sync::Arc;
use std::time::Duration;

use banto_core::BantoError;
use banto_safe_root::{guard::is_plain_child_name, SafeRootError};
use banto_tstore::{Clock, DataPlace};
use sqlx::SqlitePool;
use tokio::sync::{watch, Semaphore};
use tokio::time::Instant;

use super::actions::{self, FinalTarget};
use super::storage::{self, FinalKey};
use crate::reports::compute;

const COLLISION: &str =
    "同名のファイルがあるため上書きできません。既存ファイルを確認してください。";
const IO: &str = "Excel ファイルを保存できません。保存先の空き容量と権限を確認してください。";
const INVALID: &str = "完成版の内容を読み取れません。";
const RENDER: &str = "完成版を Excel に変換できません。";
type Result<T> = std::result::Result<T, &'static str>;
const RETRY_MS: i64 = 300_000;

/// 配布用は出力先のファイルを開かず、指定版を DB から読み直す。出力状態も変えない。
pub(crate) async fn download(
    pool: &SqlitePool,
    target: FinalTarget,
    revision: i64,
) -> std::result::Result<Vec<u8>, BantoError> {
    // 大きな表の読み込み前から同時実行数を絞る。切断後も変換が終わるまで枠を保持する。
    static SLOTS: Semaphore = Semaphore::const_new(2);
    let failed = || BantoError::Storage(RENDER.into());
    let permit = SLOTS.acquire().await.map_err(|_| failed())?;
    let snapshot = actions::load(pool, target, revision).await?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        render::render(&snapshot).map_err(|_| failed())
    })
    .await
    .map_err(|_| failed())?
}

// DB には再起動をまたげる時刻を残すが、稼働中の待ち時間に壁時計の補正を反映しない。
pub(super) struct RetryClock {
    origin_ms: i64,
    started: Instant,
    initialized: bool,
}

impl RetryClock {
    pub(super) fn new(clock: &dyn Clock) -> Self {
        Self {
            origin_ms: clock.now_ms(),
            started: Instant::now(),
            initialized: false,
        }
    }

    pub(super) async fn next(
        &mut self,
        pool: &SqlitePool,
        place: &DataPlace,
    ) -> std::result::Result<bool, sqlx::Error> {
        if !self.initialized {
            // 旧プロセスと時計がずれていても起動から 5 分を上限とする。
            // DB が一時的に使えない場合にも期限を先送りせず同じ上限で再試行する。
            let cap = self.origin_ms.saturating_add(RETRY_MS);
            sqlx::query(
                "UPDATE report_finals SET xlsx_retry_at=?1
                WHERE xlsx_filename IS NULL AND xlsx_retry_at>?1 AND xlsx_error IS NOT NULL",
            )
            .bind(cap)
            .execute(pool)
            .await?;
            self.initialized = true;
        }
        let elapsed = i64::try_from(self.started.elapsed().as_millis()).unwrap_or(i64::MAX);
        next(pool, place, self.origin_ms.saturating_add(elapsed)).await
    }
}

pub(crate) async fn run(
    pool: SqlitePool,
    place: DataPlace,
    clock: Arc<dyn Clock>,
    mut stop: watch::Receiver<bool>,
) {
    let mut retries = RetryClock::new(clock.as_ref());
    while !*stop.borrow() && stop.has_changed().is_ok() {
        match retries.next(&pool, &place).await {
            Ok(true) => continue,
            Ok(false) => (),
            Err(e) => eprintln!("banto: 帳票の Excel 出力状態を更新できません: {e}"),
        }
        tokio::select! {
            _ = stop.changed() => (),
            _ = tokio::time::sleep(Duration::from_secs(5)) => (),
        }
    }
}

// 一件の失敗で他の期間を塞がない。初回は待たず、失敗時は 5 分後に再試行する。
pub(super) async fn next(
    pool: &SqlitePool,
    place: &DataPlace,
    now: i64,
) -> std::result::Result<bool, sqlx::Error> {
    let row = sqlx::query_as::<_, (i64, String, String, i64, Option<String>)>(
        "SELECT report_id,kind,period,revision,xlsx_error FROM report_finals
         WHERE xlsx_filename IS NULL AND xlsx_retry_at<=?
         ORDER BY xlsx_retry_at,created_at_ms LIMIT 1",
    )
    .bind(now)
    .fetch_optional(pool)
    .await?;
    let Some((report_id, kind, period, revision, old_error)) = row else {
        return Ok(false);
    };
    let key = FinalKey {
        report_id,
        kind,
        period,
    };
    let (path, error, retry) = match export(pool, place, &key, revision).await {
        Ok(path) => (Some(path), None, 0),
        Err(message) => {
            if old_error.as_deref() != Some(message) {
                eprintln!("banto: 帳票 {key:?} 第 {revision} 版の Excel 出力: {message}");
            }
            (None, Some(message), now.saturating_add(RETRY_MS))
        }
    };
    sqlx::query(
        "UPDATE report_finals SET xlsx_filename=?,xlsx_error=?,xlsx_retry_at=?
        WHERE report_id=? AND kind=? AND period=? AND revision=? AND xlsx_filename IS NULL",
    )
    .bind(path)
    .bind(error)
    .bind(retry)
    .bind(report_id)
    .bind(&key.kind)
    .bind(&key.period)
    .bind(revision)
    .execute(pool)
    .await?;
    Ok(true)
}

async fn export(
    pool: &SqlitePool,
    place: &DataPlace,
    key: &FinalKey,
    revision: i64,
) -> Result<String> {
    let snapshot = storage::get(pool, key, revision)
        .await
        .map_err(|_| INVALID)?
        .ok_or(INVALID)?;
    let name = snapshot.definition["name"].as_str().ok_or(INVALID)?;
    let target = Target::new(key, revision, name)?;
    let place = place.clone();
    tokio::task::spawn_blocking(move || {
        let bytes = render::render(&snapshot).map_err(|_| RENDER)?;
        target.save(&place, &bytes)?;
        Ok(target.relative())
    })
    .await
    .map_err(|_| RENDER)?
}

struct Target {
    dirs: [String; 3],
    file: String,
}

impl Target {
    fn new(key: &FinalKey, revision: i64, name: &str) -> Result<Self> {
        let date = &key.period;
        let stamp = match key.kind.as_str() {
            "daily" if compute::parse_report_date(date).is_ok() => date.replace('-', ""),
            "monthly" if compute::parse_report_month(date).is_ok() => date.replace('-', ""),
            "yearly" if compute::parse_report_year(date).is_ok() => format!("FY{date}"),
            _ => return Err(INVALID),
        };
        let year = date
            .get(..4)
            .filter(|s| s.bytes().all(|c| c.is_ascii_digit()))
            .ok_or(INVALID)?;
        let mut stem = String::new();
        for c in name.chars() {
            if stem.len() + c.len_utf8() > 180 {
                break;
            }
            stem.push(if c.is_control() || r#"\/:*?"<>|"#.contains(c) {
                '_'
            } else {
                c
            });
        }
        let stem = stem.trim_matches([' ', '.']);
        let stem = if stem.is_empty() { "帳票" } else { stem };
        let rev = if revision > 1 {
            format!("_r{revision}")
        } else {
            String::new()
        };
        // ファイルシステムの大文字・小文字の扱いに関係なく、別帳票は常に別名にする。
        let mut file = format!("{stem}_id{}_{stamp}{rev}.xlsx", key.report_id);
        if !is_plain_child_name(&file) {
            file.insert(0, '_');
        }
        if !is_plain_child_name(&file) {
            return Err(INVALID);
        }
        Ok(Self {
            dirs: ["reports".into(), key.kind.clone(), year.into()],
            file,
        })
    }

    fn relative(&self) -> String {
        format!("{}/{}", self.dirs.join("/"), self.file)
    }

    fn save(&self, place: &DataPlace, bytes: &[u8]) -> Result<()> {
        match place {
            DataPlace::Managed { dir, .. } => {
                let mut nonce = [0; 16];
                getrandom::fill(&mut nonce).map_err(|_| IO)?;
                let tmp = format!("report-{:032x}.tmp", u128::from_le_bytes(nonce));
                // archive と同じく、継承する DACL の下で子を一つずつ握る。
                let mut dest = dir.clone();
                for child in &self.dirs {
                    dest = Arc::new(dest.ensure_child_dir(child, None).map_err(|_| IO)?);
                }
                let file = dest.create_new(&tmp).map_err(|_| IO)?.ok_or(IO)?;
                let result = write(file, bytes).and_then(|()| {
                    match dest.move_no_replace(&tmp, &dest, &self.file) {
                        Ok(true) => Ok(()),
                        Err(SafeRootError::Io {
                            kind: ErrorKind::AlreadyExists,
                            ..
                        }) => Err(COLLISION),
                        _ => Err(IO),
                    }
                });
                if result.is_err() {
                    let _ = dest.remove(&tmp);
                }
                result
            }
            DataPlace::Path(root) => {
                let dir = root.join(self.dirs.join("/"));
                std::fs::create_dir_all(&dir).map_err(|_| IO)?;
                // 同じフォルダで書き切ってから、既存名を置き換えずに公開する。
                // Windows はハードリンクを作れないボリュームでも移動できる。
                let mut temp = tempfile::Builder::new()
                    .prefix("report-")
                    .suffix(".tmp")
                    .tempfile_in(&dir)
                    .map_err(|_| IO)?;
                temp.write_all(bytes)
                    .and_then(|()| temp.as_file().sync_all())
                    .map_err(|_| IO)?;
                temp.persist_noclobber(dir.join(&self.file))
                    .map(|_| ())
                    .map_err(|e| {
                        if e.error.kind() == ErrorKind::AlreadyExists {
                            COLLISION
                        } else {
                            IO
                        }
                    })
            }
        }
    }
}

fn write(mut file: std::fs::File, bytes: &[u8]) -> Result<()> {
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|_| IO)
}
