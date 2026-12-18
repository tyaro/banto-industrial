//! 完成版からの Excel 出力。完成版の追記と同じ DB 行で未出力を追跡する。
//! 収集エンジンの排他の中で 1 件ずつ処理し、停止時にも書き込みを切り離さない。
mod render;
#[cfg(test)]
mod tests;

use std::io::{ErrorKind, Write};
use std::sync::Arc;
use std::time::Duration;

use banto_safe_root::{guard::is_plain_child_name, SafeRootError};
use banto_tstore::{Clock, DataPlace};
use sqlx::SqlitePool;
use tokio::sync::watch;

use super::storage::{self, FinalKey};
use crate::reports::compute;

const COLLISION: &str =
    "同名のファイルがあるため上書きできません。既存ファイルを確認してください。";
const IO: &str = "Excel ファイルを保存できません。保存先の空き容量と権限を確認してください。";
const INVALID: &str = "完成版の内容を読み取れません。";
const RENDER: &str = "完成版を Excel に変換できません。";
type Result<T> = std::result::Result<T, &'static str>;

pub(crate) async fn run(
    pool: SqlitePool,
    place: DataPlace,
    clock: Arc<dyn Clock>,
    mut stop: watch::Receiver<bool>,
) {
    while !*stop.borrow() && stop.has_changed().is_ok() {
        match next(&pool, &place, clock.now_ms()).await {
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
            (None, Some(message), now.saturating_add(300_000))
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
    let mut target = Target::new(key, revision, name, false)?;
    // 定義名は一意でも、旧名の再利用や禁止文字の置換で同名になり得る。
    // 別帳票の出力と分かる場合だけ id を付加する。手置きファイルは衝突として扱う。
    let duplicate: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM report_finals
        WHERE xlsx_filename=? COLLATE NOCASE AND report_id<>?)",
    )
    .bind(target.relative())
    .bind(key.report_id)
    .fetch_one(pool)
    .await
    .map_err(|_| INVALID)?;
    if duplicate {
        target = Target::new(key, revision, name, true)?;
    }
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
    fn new(key: &FinalKey, revision: i64, name: &str, duplicate: bool) -> Result<Self> {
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
        let id = if duplicate {
            format!("_{}", key.report_id)
        } else {
            String::new()
        };
        let rev = if revision > 1 {
            format!("_r{revision}")
        } else {
            String::new()
        };
        let mut file = format!("{stem}{id}_{stamp}{rev}.xlsx");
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
