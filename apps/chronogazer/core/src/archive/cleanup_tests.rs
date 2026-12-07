//! [`super`]（古い世代の掃除の配線）の試験。tstore のファイルを書き換えて世代 2 を作り、偽の時計を
//! 進めて掃除の巡回を確かめる。

use super::super::tests::{
    month_dir, place, stop_rx, valid_for, write_day, D1_FILE, DAY1_MS, HOUR_MS, NEXT_MIDNIGHT_MS,
    OFFSET_MS,
};
use super::super::{close_pass, close_pass_in, load_manifests, Manifest, PassReport};
use super::*;
use banto_tarchive::{valid_manifest, PathDir, SourceRef, OLD_GENERATION_RETENTION_MS};
use banto_tstore::ManualClock;
use std::path::{Path, PathBuf};

fn names_in_month(data: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(month_dir(data))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn generation_names(data: &Path, g: u32) -> Vec<String> {
    let token = format!(".g{g:04}.");
    names_in_month(data)
        .into_iter()
        .filter(|name| name.contains(&token))
        .collect()
}

/// D1 を締めて世代 1 を書き、元を書き換えて世代 2 を書く。返す時計は世代 2 を書いた時刻のまま。
async fn two_generations(data: &Path) -> (ManualClock, Manifest) {
    write_day(data, DAY1_MS, 3).await;
    let clock = ManualClock::new(NEXT_MIDNIGHT_MS + HOUR_MS, OFFSET_MS);
    let (_tx, stop) = stop_rx();
    close_pass(&place(data), &clock, &[], &stop).await;
    {
        use sqlx::Connection;
        let options = sqlx::sqlite::SqliteConnectOptions::new().filename(data.join(D1_FILE));
        let mut conn = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query("UPDATE samples_1 SET c1 = 99 WHERE ptime = ?")
            .bind(DAY1_MS + 1000)
            .execute(&mut conn)
            .await
            .unwrap();
        conn.close().await.unwrap();
    }
    clock.advance_ms(HOUR_MS);
    let report = close_pass(&place(data), &clock, &[], &stop).await;
    assert_eq!(report.exported, vec![(D1_FILE.to_string(), 2)]);
    let second = valid_for(data, D1_FILE).await.expect("世代 2");
    assert_eq!(second.generation, 2);
    assert!(!generation_names(data, 1).is_empty());
    (clock, second)
}

/// tstore が消えた後の読み分けの結果（印だけで）。
fn valid_without_tstore(data: &Path, source: &SourceRef) -> Option<u32> {
    let (checked, unreadable) = load_manifests(&PathDir::new(data), source).unwrap();
    valid_manifest(source, None, &checked, &unreadable).map(|c| c.manifest().generation)
}

#[tokio::test]
async fn the_old_generation_goes_30_days_after_the_new_one_and_routing_is_unchanged() {
    let data = tempfile::tempdir().unwrap();
    let (clock, second) = two_generations(data.path()).await;
    let gen1 = generation_names(data.path(), 1);
    let gen2 = generation_names(data.path(), 2);
    let (_tx, stop) = stop_rx();

    // 30 日に 1 ms 足りない: 消さない。
    let wait = second.written_at_ms + OLD_GENERATION_RETENTION_MS - clock.now_ms();
    clock.advance_ms(wait - 1);
    let report = close_pass(&place(data.path()), &clock, &[], &stop).await;
    assert!(report.old_generations_removed.is_empty(), "{report:?}");
    assert_eq!(generation_names(data.path(), 1), gen1);
    assert_eq!(
        valid_for(data.path(), D1_FILE).await.map(|m| m.generation),
        Some(2)
    );
    assert_eq!(valid_without_tstore(data.path(), &second.source), Some(2));

    // ちょうど 30 日: 世代 1 だけが消える（印が先）。
    clock.advance_ms(1);
    let report = close_pass(&place(data.path()), &clock, &[], &stop).await;
    assert!(report.failed.is_empty(), "{report:?}");
    assert!(report.cleanup_warnings.is_empty(), "{report:?}");
    let mut removed: Vec<String> = report
        .old_generations_removed
        .iter()
        .map(|p| p.rsplit('/').next().unwrap().to_string())
        .collect();
    assert!(removed[0].ends_with(".manifest.json"), "{removed:?}");
    removed.sort();
    assert_eq!(removed, gen1);
    assert!(report.old_generations_removed[0].starts_with("2026/07/"));
    assert!(generation_names(data.path(), 1).is_empty());
    assert_eq!(generation_names(data.path(), 2), gen2);
    assert_eq!(
        valid_for(data.path(), D1_FILE).await.map(|m| m.generation),
        Some(2)
    );
    assert_eq!(valid_without_tstore(data.path(), &second.source), Some(2));

    // もう一度回しても何も消さない。
    clock.advance_ms(HOUR_MS);
    let report = close_pass(&place(data.path()), &clock, &[], &stop).await;
    assert_eq!(report.old_generations_removed, Vec::<String>::new());
    assert_eq!(generation_names(data.path(), 2), gen2);
}

/// `remove` を、`fails` が真を返す名前で失敗させる `ArchiveDir`。
#[derive(Debug)]
struct RemoveFails {
    inner: Arc<dyn ArchiveDir>,
    fails: fn(&str) -> bool,
}

impl RemoveFails {
    fn wrap(inner: Arc<dyn ArchiveDir>, fails: fn(&str) -> bool) -> Arc<dyn ArchiveDir> {
        Arc::new(Self { inner, fails })
    }
}

impl ArchiveDir for RemoveFails {
    fn create_new(&self, name: &str) -> std::io::Result<Option<std::fs::File>> {
        self.inner.create_new(name)
    }
    fn open_read(&self, name: &str) -> std::io::Result<Option<std::fs::File>> {
        self.inner.open_read(name)
    }
    fn exists(&self, name: &str) -> std::io::Result<bool> {
        self.inner.exists(name)
    }
    fn remove(&self, name: &str) -> std::io::Result<bool> {
        if (self.fails)(name) {
            return Err(std::io::Error::other("注入した削除の失敗"));
        }
        self.inner.remove(name)
    }
    fn rename_no_replace(&self, from: &str, to: &str) -> std::io::Result<bool> {
        self.inner.rename_no_replace(from, to)
    }
    fn list_names(&self) -> std::io::Result<Vec<String>> {
        self.inner.list_names()
    }
    fn open_dir(&self, name: &str) -> std::io::Result<Option<Arc<dyn ArchiveDir>>> {
        Ok(self
            .inner
            .open_dir(name)?
            .map(|dir| RemoveFails::wrap(dir, self.fails)))
    }
    fn ensure_dir(&self, name: &str) -> std::io::Result<Arc<dyn ArchiveDir>> {
        Ok(RemoveFails::wrap(self.inner.ensure_dir(name)?, self.fails))
    }
    fn sync(&self) -> std::io::Result<()> {
        self.inner.sync()
    }
    fn display_path(&self) -> PathBuf {
        self.inner.display_path()
    }
}

#[tokio::test]
async fn a_failed_removal_is_only_a_warning_and_the_next_pass_finishes_the_leftovers() {
    let data = tempfile::tempdir().unwrap();
    let (clock, second) = two_generations(data.path()).await;
    let gen1 = generation_names(data.path(), 1);
    let (_tx, stop) = stop_rx();
    clock.advance_ms(second.written_at_ms + OLD_GENERATION_RETENTION_MS - clock.now_ms());

    // 印を消せない: 世代 1 のファイルは何も消さない。巡回は失敗にしない。
    let root = RemoveFails::wrap(PathDir::shared(data.path()), |name| {
        name.ends_with(".manifest.json") && name.contains(".g0001.")
    });
    let report = close_pass_in(&place(data.path()), root, &clock, &[], &stop, None).await;
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(report.cleanup_warnings.len(), 1, "{report:?}");
    assert!(report.old_generations_removed.is_empty());
    assert_eq!(generation_names(data.path(), 1), gen1);

    // 成果物を消せない: 印だけ消え、成果物は警告で残る。
    let root = RemoveFails::wrap(PathDir::shared(data.path()), |name| {
        name.ends_with(".parquet")
    });
    let report = close_pass_in(&place(data.path()), root, &clock, &[], &stop, None).await;
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(report.old_generations_removed.len(), 1, "{report:?}");
    assert!(report.old_generations_removed[0].ends_with(".g0001.manifest.json"));
    assert_eq!(report.cleanup_warnings.len(), gen1.len() - 1, "{report:?}");
    let left = generation_names(data.path(), 1);
    assert_eq!(left.len(), gen1.len() - 1);
    assert!(left.iter().all(|name| name.ends_with(".parquet")));

    // 次の巡回: 印の無い古い世代の残りとして消える。
    clock.advance_ms(HOUR_MS);
    let report = close_pass(&place(data.path()), &clock, &[], &stop).await;
    assert!(report.cleanup_warnings.is_empty(), "{report:?}");
    assert_eq!(report.old_generations_removed.len(), left.len());
    assert!(generation_names(data.path(), 1).is_empty());
    assert_eq!(
        valid_for(data.path(), D1_FILE).await.map(|m| m.generation),
        Some(2)
    );
}

#[tokio::test]
async fn a_pass_for_deferred_dates_only_does_not_clean_up() {
    let data = tempfile::tempdir().unwrap();
    let (clock, second) = two_generations(data.path()).await;
    let gen1 = generation_names(data.path(), 1);
    let (_tx, stop) = stop_rx();
    clock.advance_ms(second.written_at_ms + OLD_GENERATION_RETENTION_MS - clock.now_ms());
    let only = [banto_tstore::LocalDate::new(2026, 7, 12)];
    let report = close_pass_in(
        &place(data.path()),
        PathDir::shared(data.path()),
        &clock,
        &[],
        &stop,
        Some(&only),
    )
    .await;
    assert_eq!(
        report,
        PassReport {
            up_to_date: 1,
            ..PassReport::default()
        }
    );
    assert_eq!(generation_names(data.path(), 1), gen1);
}
