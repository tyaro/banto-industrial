//! [`super`]（古い世代の掃除の配線）の試験。tstore のファイルを書き換えて世代 2 を作り、偽の時計を
//! 進めて掃除の巡回を確かめる。

use super::super::correct::tests::{
    closing_clock, correction_names, variant, write_overlapping_pair, write_rows,
};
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

/// ファイルの大きさを変えずに中ほどの 1 バイトを書き換える（同じ大きさで壊れた成果物）。
fn corrupt_in_place(path: &Path) {
    let mut bytes = std::fs::read(path).unwrap();
    let i = bytes.len() / 2;
    bytes[i] ^= 0xff;
    std::fs::write(path, bytes).unwrap();
}

/// 照合で合わなかった印 `marker` の警告があること。
fn assert_mismatch_warned(report: &PassReport, marker: &str) {
    assert!(
        report.cleanup_warnings.iter().any(|(target, reason)| {
            target.ends_with(marker) && reason.contains("SHA-256") && reason.contains("合いません")
        }),
        "{report:?}"
    );
}

#[tokio::test]
async fn a_newer_generation_corrupted_at_the_same_size_keeps_the_old_marker_and_artifacts() {
    let data = tempfile::tempdir().unwrap();
    let (clock, second) = two_generations(data.path()).await;
    let gen1 = generation_names(data.path(), 1);
    let gen2 = generation_names(data.path(), 2);
    let parquet = gen2.iter().find(|n| n.ends_with(".parquet")).unwrap();
    corrupt_in_place(&month_dir(data.path()).join(parquet));
    let (_tx, stop) = stop_rx();
    clock.advance_ms(second.written_at_ms + OLD_GENERATION_RETENTION_MS - clock.now_ms());

    let report = close_pass(&place(data.path()), &clock, &[], &stop).await;
    assert!(report.failed.is_empty(), "{report:?}");
    assert!(report.old_generations_removed.is_empty(), "{report:?}");
    assert_mismatch_warned(&report, &second.file_name());
    assert_eq!(generation_names(data.path(), 1), gen1);
    assert_eq!(generation_names(data.path(), 2), gen2);
}

#[tokio::test]
async fn a_newer_correction_corrupted_at_the_same_size_keeps_the_old_marker_and_artifacts() {
    let data = tempfile::tempdir().unwrap();
    write_overlapping_pair(data.path()).await;
    let clock = closing_clock();
    let (_tx, stop) = stop_rx();
    close_pass(&place(data.path()), &clock, &[], &stop).await;
    // B に書き足して元の世代 2 と補正の世代 2 を作る。
    write_rows(data.path(), variant(1), DAY1_MS + 2 * HOUR_MS, &[20], 100.0).await;
    clock.advance_ms(HOUR_MS);
    let report = close_pass(&place(data.path()), &clock, &[], &stop).await;
    assert_eq!(report.corrections.len(), 1, "{report:?}");
    let markers = correction_names(data.path());
    assert_eq!(markers.len(), 2);
    let second = read_correction(&PathDir::new(month_dir(data.path())), &markers[1]).unwrap();
    assert_eq!(second.generation, 2);
    let c1 = |data: &Path| -> Vec<String> {
        names_in_month(data)
            .into_iter()
            .filter(|n| n.contains(".c0001."))
            .collect()
    };
    let old_correction = c1(data.path());
    assert_eq!(old_correction.len(), 3, "{old_correction:?}");
    corrupt_in_place(&month_dir(data.path()).join(&second.files[0].path));
    clock.advance_ms(second.written_at_ms + OLD_GENERATION_RETENTION_MS - clock.now_ms());

    let report = close_pass(&place(data.path()), &clock, &[], &stop).await;
    assert!(report.failed.is_empty(), "{report:?}");
    assert_mismatch_warned(&report, &markers[1]);
    assert!(
        report
            .old_generations_removed
            .iter()
            .all(|p| !p.contains(".c0001.")),
        "{report:?}"
    );
    assert_eq!(c1(data.path()), old_correction);
    assert_eq!(correction_names(data.path()), markers);
}

/// `remove` を、`fails` が真を返す名前で失敗させる `ArchiveDir`。`sync_fails` なら `sync` も失敗させる。
#[derive(Debug)]
struct RemoveFails {
    inner: Arc<dyn ArchiveDir>,
    fails: fn(&str) -> bool,
    sync_fails: bool,
}

impl RemoveFails {
    fn wrap(inner: Arc<dyn ArchiveDir>, fails: fn(&str) -> bool) -> Arc<dyn ArchiveDir> {
        Arc::new(Self {
            inner,
            fails,
            sync_fails: false,
        })
    }

    fn failing_sync(inner: Arc<dyn ArchiveDir>) -> Arc<dyn ArchiveDir> {
        Arc::new(Self {
            inner,
            fails: |_| false,
            sync_fails: true,
        })
    }

    fn rewrap(&self, inner: Arc<dyn ArchiveDir>) -> Arc<dyn ArchiveDir> {
        Arc::new(Self {
            inner,
            fails: self.fails,
            sync_fails: self.sync_fails,
        })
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
        Ok(self.inner.open_dir(name)?.map(|dir| self.rewrap(dir)))
    }
    fn ensure_dir(&self, name: &str) -> std::io::Result<Arc<dyn ArchiveDir>> {
        Ok(self.rewrap(self.inner.ensure_dir(name)?))
    }
    fn sync(&self) -> std::io::Result<()> {
        if self.sync_fails {
            return Err(std::io::Error::other("注入した確定の失敗"));
        }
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
async fn leftovers_without_a_marker_stay_when_the_folder_cannot_be_synced() {
    let data = tempfile::tempdir().unwrap();
    let (clock, second) = two_generations(data.path()).await;
    let (_tx, stop) = stop_rx();
    clock.advance_ms(second.written_at_ms + OLD_GENERATION_RETENTION_MS - clock.now_ms());

    // 前の巡回: 印だけ消え、成果物は残る（印の無い残り）。
    let root = RemoveFails::wrap(PathDir::shared(data.path()), |name| {
        name.ends_with(".parquet")
    });
    close_pass_in(&place(data.path()), root, &clock, &[], &stop, None).await;
    let left = generation_names(data.path(), 1);
    assert!(!left.is_empty());
    assert!(left.iter().all(|name| name.ends_with(".parquet")));

    // 印を今回は消さない再試行でも、確定できなければ成果物を消さない。
    let dir = RemoveFails::failing_sync(PathDir::shared(month_dir(data.path())));
    let out = cleanup_month(&*dir, "2026/07", clock.now_ms());
    assert!(out.removed.is_empty(), "{out:?}");
    assert_eq!(out.warnings.len(), 1, "{out:?}");
    assert!(out.warnings[0].1.contains("確定できません"), "{out:?}");
    assert_eq!(generation_names(data.path(), 1), left);

    // 確定できれば消える。
    let out = cleanup_month(
        &*PathDir::shared(month_dir(data.path())),
        "2026/07",
        clock.now_ms(),
    );
    assert!(out.warnings.is_empty(), "{out:?}");
    assert_eq!(out.removed.len(), left.len());
    assert!(generation_names(data.path(), 1).is_empty());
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
