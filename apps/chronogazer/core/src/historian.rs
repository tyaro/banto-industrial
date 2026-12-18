//! ヒストリアンの crate（`banto-historian`、#1554 H1）と ChronoGazer の継ぎ目。
//!
//! 2 段目の締め・片付け（`banto_historian::archive`）と保持期間の掃除（`banto_historian::retention`）は
//! crate へ移した。crate は収集サービスも設定 DB も知らないので、ここで次の 2 つだけを合わせる。
//!
//! * [`CollectorService`] → `banto_historian::StoreOwner`（置き場・書き手が開いている日付・
//!   書き手のロックの下での判定つきの片付け）。中身は `CollectorService` の固有のメソッドに
//!   **そのまま委譲**するだけで、ゲートの取り方・書き手のロックの下で続けて行うこと・書き手が無いときに
//!   置き場で直に行うことは `collect.rs` の側（契約は `StoreOwner` の doc）。
//! * [`SettingsService`] → `banto_historian::retention::RetentionDays`（掃除のたびに設定 DB から
//!   `retention.days` を読む。読めなければ `Err` で、crate は何も消さずにやり直す）。

use banto_historian::retention::RetentionDays;
use banto_historian::StoreOwner;
use banto_tstore::{DataFileInfo, DataPlace, LocalDate, PruneAction, PruneReport, TstoreError};
use std::future::Future;
use std::sync::Arc;

use crate::collect::CollectorService;
use crate::settings::{store_config, SettingsService};

pub mod event_writer;

impl StoreOwner for CollectorService {
    // 固有のメソッドを明示して呼ぶ（`self.data_place()` と書くと、同じ名前のこの trait の
    // メソッドへ戻って再帰しうるので、`CollectorService::…(self)` の形にする）。
    fn data_place(&self) -> DataPlace {
        CollectorService::data_place(self)
    }

    fn pinned_data_dates(&self) -> impl Future<Output = Vec<LocalDate>> + Send {
        CollectorService::pinned_data_dates(self)
    }

    fn prune_data_files_checked_as<F, Fut>(
        &self,
        retention_days: u32,
        today: LocalDate,
        action: &PruneAction,
        may_delete: F,
    ) -> impl Future<Output = Result<PruneReport, TstoreError>> + Send
    where
        F: FnMut(DataFileInfo) -> Fut + Send,
        Fut: Future<Output = bool> + Send,
    {
        CollectorService::prune_data_files_checked_as(
            self,
            retention_days,
            today,
            action,
            may_delete,
        )
    }
}

/// 設定 DB の `retention.days` を、掃除のたびに読む [`RetentionDays`]。未設定は既定値
/// （[`crate::settings::StoreSettings::default`]）、`0` 以下は無制限（`Ok(None)`）。読み取りの失敗は
/// `Err`（既定値には倒さない）。
pub fn retention_days_from(settings: SettingsService) -> RetentionDays {
    Arc::new(move || {
        let settings = settings.clone();
        Box::pin(async move {
            store_config(&settings)
                .await
                .map(|config| config.retention_days)
                .map_err(|err| err.to_string())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{migrate_memory, Db};
    use crate::settings::{set_store_config, StoreSettings};
    use banto_historian::archive::close_pass;
    use banto_historian::archive::prune::{prune_archived, Hold, EVACUATED_DIR};
    use banto_historian::retention::{pruner_for, sweep_once, Pruner, SweepOutcome};
    use banto_tstore::{GroupConfig, ManualClock, StoreConfig, TagColumn, TsWriter};
    use std::path::{Path, PathBuf};
    use tokio::sync::watch;

    const OFFSET_MS: i64 = 9 * 3_600_000;
    const HOUR_MS: i64 = 3_600_000;
    const DAY_MS: i64 = 86_400_000;
    /// 2026-07-12T00:00:00Z（= 日本時間 09:00）。
    const DAY1_MS: i64 = 20_646 * DAY_MS;
    /// 日本時間 07-13 00:00（D1 の翌日の 0 時）。
    const NEXT_MIDNIGHT_MS: i64 = DAY1_MS + 15 * HOUR_MS;
    /// 締める巡回の時刻（D1 の翌日の 1 時）= 世代 1 の `written_at_ms`。
    const T0: i64 = NEXT_MIDNIGHT_MS + HOUR_MS;
    const D1_FILE: &str = "20260712-001.sqlite3";

    fn date(offset_days: i64) -> LocalDate {
        LocalDate::from_epoch_ms(DAY1_MS + offset_days * DAY_MS, OFFSET_MS)
    }

    fn touch(dir: &tempfile::TempDir, d: LocalDate) -> PathBuf {
        let path = dir.path().join(format!("{}-001.sqlite3", d.to_yyyymmdd()));
        std::fs::write(&path, b"").expect("touch");
        path
    }

    /// ディレクトリを直接 `prune_files` する削除役（書き手なしのテスト用）。
    fn dir_pruner(path: &Path) -> Pruner {
        let path = path.to_path_buf();
        Arc::new(move |days, today| {
            let path = path.clone();
            Box::pin(async move {
                banto_tstore::prune_files(&path, days, today)
                    .map(|report| report.deleted.len())
                    .map_err(|err| err.to_string())
            })
        })
    }

    async fn settings_with(retention_days: Option<i64>) -> SettingsService {
        let pool = migrate_memory().await.expect("migrate_memory");
        let svc = SettingsService::new(Db::Sqlite(pool));
        set_store_config(
            &svc,
            &StoreSettings {
                data_dir: "./data".to_string(),
                retention_days,
            },
        )
        .await
        .unwrap();
        svc
    }

    fn today_at(now_ms: i64) -> LocalDate {
        LocalDate::from_epoch_ms(now_ms, OFFSET_MS)
    }

    fn tag(key: &str, name: &str, data_type: &str) -> TagColumn {
        TagColumn {
            key: key.to_string(),
            name: name.to_string(),
            data_type: data_type.to_string(),
            unit: None,
            decimals: 1,
        }
    }

    /// g1（値のあるグループ）と g2（行の無いグループ）。
    fn config() -> StoreConfig {
        StoreConfig {
            groups: vec![
                GroupConfig {
                    key: "g1".to_string(),
                    name: "グループ1".to_string(),
                    period_ms: 1000,
                    tags: vec![tag("t1", "temp", "f32"), tag("t2", "run", "bit")],
                },
                GroupConfig {
                    key: "g2".to_string(),
                    name: "グループ2".to_string(),
                    period_ms: 1000,
                    tags: vec![tag("t3", "flow", "f32")],
                },
            ],
        }
    }

    /// 時計 `at_ms` の日付のファイルへ、g1 に `rows` 行を書いて閉じる。
    async fn write_day(dir: &Path, at_ms: i64, rows: i64) {
        let clock = Arc::new(ManualClock::new(at_ms, OFFSET_MS));
        let writer = TsWriter::open(dir, config(), clock).await.expect("open");
        for i in 0..rows {
            writer
                .append(
                    "g1",
                    at_ms + i * 1000,
                    &[Some(i as f64), Some((i % 2) as f64)],
                )
                .await
                .expect("append");
        }
        writer.close().await.expect("close");
    }

    /// `now_ms` の時刻に締める巡回を 1 回回す。
    async fn close_at(place: &DataPlace, now_ms: i64) {
        let (_tx, stop) = watch::channel(false);
        let report = close_pass(place, &ManualClock::new(now_ms, OFFSET_MS), &[], &stop).await;
        assert!(report.failed.is_empty(), "{:?}", report.failed);
    }

    fn held(name: &str, hold: Hold) -> Vec<(String, Hold)> {
        vec![(name.to_string(), hold)]
    }

    /// `data` に `name` で始まる項目（本体・`-wal`・`-shm`）が残っていないか。
    fn gone(data: &Path, name: &str) -> bool {
        !std::fs::read_dir(data).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(name)
        })
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// 継ぎ目の trait は固有のメソッドへ委譲する（同じ名前の trait のメソッドへ戻って再帰しない）。
    #[tokio::test]
    async fn the_store_owner_impl_delegates_to_the_inherent_methods() {
        let dir = tempfile::tempdir().unwrap();
        let pool = migrate_memory().await.expect("migrate_memory");
        let collect = CollectorService::new(
            pool,
            dir.path().to_path_buf(),
            crate::test_support::drivers(),
        );
        fn through_trait<S: StoreOwner>(s: &S) -> DataPlace {
            s.data_place()
        }
        assert_eq!(
            format!("{:?}", through_trait(&collect)),
            format!("{:?}", collect.data_place())
        );
        assert!(StoreOwner::pinned_data_dates(&collect).await.is_empty());
        let report = StoreOwner::prune_data_files_checked_as(
            &collect,
            7,
            date(100),
            &PruneAction::Delete,
            |_| async { true },
        )
        .await
        .unwrap();
        assert!(report.deleted.is_empty());
    }

    /// 設定を読めない（DB が使えない）ときは、既定の 90 日に倒さず何も消さない。
    /// 設定が 365 日でも 90 日で消してしまうことを防ぐ。
    #[tokio::test]
    async fn an_unreadable_setting_deletes_nothing_instead_of_falling_back_to_default() {
        let dir = tempfile::tempdir().unwrap();
        let ancient = touch(&dir, date(-1000));
        let pool = migrate_memory().await.expect("migrate_memory");
        let svc = SettingsService::new(Db::Sqlite(pool.clone()));
        pool.close().await; // 以後の読み取りはすべて失敗する
        let clock = ManualClock::new(DAY1_MS, OFFSET_MS);
        let outcome = sweep_once(&retention_days_from(svc), &dir_pruner(dir.path()), &clock).await;
        assert!(
            matches!(outcome, SweepOutcome::SettingsUnreadable(_)),
            "{outcome:?}"
        );
        assert!(ancient.exists(), "読めなかったら消さない");
    }

    /// 収集が走っていないときは、サービス経由でもそのまま消せる。
    #[tokio::test]
    async fn the_service_prunes_when_collection_is_not_running() {
        let dir = tempfile::tempdir().unwrap();
        let old = touch(&dir, date(0));
        let today_file = touch(&dir, date(100));
        let pool = migrate_memory().await.expect("migrate_memory");
        let collect = CollectorService::new(
            pool,
            dir.path().to_path_buf(),
            crate::test_support::drivers(),
        );
        let report = collect
            .prune_data_files_checked(7, date(100), |_| async { true })
            .await
            .unwrap();
        assert_eq!(report.deleted, vec![old.clone()]);
        assert!(!old.exists());
        assert!(today_file.exists());
    }

    /// 設定を変えたら次の掃除から効く: 90 日では残った 30 日前のファイルが、
    /// 7 日に変えたあとの掃除で消える。
    #[tokio::test]
    async fn a_changed_setting_takes_effect_on_the_next_sweep() {
        let dir = tempfile::tempdir().unwrap();
        let thirty_ago = touch(&dir, date(70));
        let svc = settings_with(Some(90)).await;
        let days = retention_days_from(svc.clone());
        let clock = ManualClock::new(DAY1_MS + 100 * DAY_MS, OFFSET_MS);

        sweep_once(&days, &dir_pruner(dir.path()), &clock).await;
        assert!(thirty_ago.exists(), "90 日設定では残る");

        set_store_config(
            &svc,
            &StoreSettings {
                data_dir: "./data".to_string(),
                retention_days: Some(7),
            },
        )
        .await
        .unwrap();
        assert!(thirty_ago.exists(), "設定の保存だけでは消さない");

        sweep_once(&days, &dir_pruner(dir.path()), &clock).await;
        assert!(!thirty_ago.exists(), "次の掃除で 7 日設定が効く");
    }

    /// 本番の口（収集サービス経由、収集は止まっている）も同じ条件: 書き出していない日は消さない。
    #[tokio::test]
    async fn the_collector_path_without_a_writer_keeps_unexported_files() {
        let data = tempfile::tempdir().unwrap();
        write_day(data.path(), DAY1_MS, 3).await;
        let pool = migrate_memory().await.expect("migrate_memory");
        let collect = CollectorService::new(
            pool,
            data.path().to_path_buf(),
            crate::test_support::drivers(),
        );
        let now = T0 + 2 * DAY_MS;
        let report = prune_archived(&collect, 0, today_at(now), now)
            .await
            .unwrap();
        assert_eq!(report.held, held(D1_FILE, Hold::NotExported));
        assert!(data.path().join(D1_FILE).exists());

        close_at(&DataPlace::Path(data.path().to_path_buf()), T0).await;
        let report = prune_archived(&collect, 0, today_at(now), now)
            .await
            .unwrap();
        assert_eq!(report.deleted, vec![data.path().join(D1_FILE)]);
        // 消さずに、退避した時刻を名前に入れて退避へ移す（#1306 ⑤b）。
        let evacuated = data.path().join(EVACUATED_DIR);
        assert!(gone(data.path(), D1_FILE));
        assert_eq!(
            names_in(&evacuated),
            vec![banto_tstore::evacuated_name(D1_FILE, now)]
        );
    }

    /// 本番の口（`pruner_for`）は有効（#1306 ⑤b）: 有効な印から 24 時間たった元を、消さずに退避へ移す。
    #[tokio::test]
    async fn the_production_pruner_evacuates_instead_of_deleting() {
        let data = tempfile::tempdir().unwrap();
        write_day(data.path(), DAY1_MS, 3).await;
        close_at(&DataPlace::Path(data.path().to_path_buf()), T0).await;
        let pool = migrate_memory().await.expect("migrate_memory");
        let collect = CollectorService::new(
            pool,
            data.path().to_path_buf(),
            crate::test_support::drivers(),
        );
        let now = T0 + 2 * DAY_MS;
        let clock = Arc::new(ManualClock::new(now, OFFSET_MS));
        let pruner = pruner_for(collect, clock);
        assert_eq!(pruner(0, today_at(now)).await, Ok(1));
        assert!(gone(data.path(), D1_FILE));
        assert_eq!(
            names_in(&data.path().join(EVACUATED_DIR)),
            vec![banto_tstore::evacuated_name(D1_FILE, now)]
        );
    }
}
