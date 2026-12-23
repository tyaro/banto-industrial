//! 1 日の始まりが 0 時でない期間の完成（#1628 段 3）: 締めの時刻、朝から記録が始まる日、保存の
//! ときの設定の版の照合、巡回、長い日の Excel。

use std::io;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

use super::*;
use crate::reports::sweep::{sweep, sweep_with_pause};
use banto_tarchive::ArchiveDir;
use calamine::{Reader, Xlsx};
use CompletionOutcome::{AlreadyComplete, Created, Pending};

const MIN: i64 = 60_000;
/// 08:30。
const OPEN: i64 = 510 * MIN;
const HALF_PAST: [(&str, i64); 1] = [("2026-01-01", 510)];

fn day(offset: i64) -> String {
    format!("2026-12-{:02}", offset + 1)
}

/// 12/1 から `offset` 日後の 1 時。
fn one(offset: i64) -> i64 {
    start() + offset * DAY_MS + HOUR_MS
}

impl Env {
    /// 種類だけ違う帳票を、十分に前から作ったことにして足す。
    async fn report(&self, kind: &str) -> i64 {
        let mut payload = self.payload.clone();
        payload.kind = kind.into();
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM reports")
            .fetch_one(&self.pool)
            .await
            .unwrap();
        payload.name = format!("{kind} {count}");
        let report = ReportService::new(self.pool.clone())
            .create(&payload)
            .await
            .unwrap();
        sqlx::query("UPDATE reports SET created_at='2020-01-01 00:00:00' WHERE id=?")
            .bind(report.id)
            .execute(&self.pool)
            .await
            .unwrap();
        report.id
    }

    /// 12/1 から `days` 日分、30 分ごと（1 時間に満たない行にも記録が入る）。
    async fn write_half_hours(&self, days: i64) {
        for offset in 0..days {
            self.write(offset, (0..48).map(|i| i * 30)).await;
        }
    }

    async fn created_at(&self, at_ms: i64) {
        sqlx::query("UPDATE reports SET created_at=datetime(?,'unixepoch') WHERE id=?")
            .bind(at_ms / 1000)
            .bind(self.key.report_id)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    async fn automatic(&self, id: i64, period: &str, now: i64) -> CompletionOutcome {
        self.service().automatic(id, period, now).await.unwrap()
    }

    async fn status_of(&self, kind: &str, id: i64, period: &str, now: i64) -> actions::FinalStatus {
        let target = actions::FinalTarget {
            report_id: id,
            kind: kind.into(),
            period: period.into(),
        };
        self.service().status(target, now).await.unwrap()
    }

    async fn stored(&self, kind: &str, id: i64, period: &str) -> Option<FinalSnapshot> {
        let key = FinalKey {
            report_id: id,
            kind: kind.into(),
            period: period.into(),
        };
        storage::latest(&self.pool, &key).await.unwrap()
    }

    async fn finals(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT period FROM report_finals ORDER BY period")
            .fetch_all(&self.pool)
            .await
            .unwrap()
    }

    async fn sweep(&self, now: i64) {
        let (_tx, stop) = tokio::sync::watch::channel(false);
        sweep(&self.service(), &ManualClock::new(now, JST), &stop).await;
    }

    /// 完成状況を確かめ、「記録なし」を受け入れて手で完成させる。
    async fn accept(&self, period: &str, now: i64) -> FinalSnapshot {
        let id = self.key.report_id;
        let status = self.status_of("daily", id, period, now).await;
        assert!(status.can_complete, "{period}: {}", status.message);
        let request = ManualCompletion {
            confirmation_id: &status.confirmation_id.unwrap(),
            ..editor(0)
        };
        let service = self.service();
        let outcome = service.manual(id, period, now, request).await.unwrap();
        assert_eq!(outcome, Created { revision: 1 });
        self.stored("daily", id, period).await.unwrap()
    }

    /// 自動の完成を、保存の直前まで進める。
    async fn computed(&self, kind: &str, id: i64, period: &str, now: i64) -> FinalSnapshot {
        let report = ReportService::new(self.pool.clone()).get(id).await.unwrap();
        let starts = DayStarts::load(&self.pool).await.unwrap();
        let service = self.service();
        let completed = service
            .assess(&starts, &report, period, now, None, false)
            .await
            .unwrap()
            .unwrap();
        let key = FinalKey {
            report_id: id,
            kind: kind.into(),
            period: period.into(),
        };
        FinalService::snapshot(key, &report, completed, now, None).unwrap()
    }

    /// `offset` 日後の元の SQLite と 2 段目の成果物を消す（印は残す）。
    fn lose(&self, offset: i64) {
        let prefix = day(offset).replace('-', "");
        let mut dirs = vec![self.data.clone()];
        let mut removed = 0;
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                if path.is_dir() {
                    dirs.push(path);
                } else if name.starts_with(&prefix) && !name.ends_with(".json") {
                    std::fs::remove_file(path).unwrap();
                    removed += 1;
                }
            }
        }
        assert!(removed > 1, "SQLite と 2 段目の成果物を消す");
    }

    /// `offset` 日後の `hour` 時の値を書き換え、元の版を進める。
    async fn rewrite(&self, offset: i64, hour: i64) {
        let prefix = day(offset).replace('-', "");
        let file = std::fs::read_dir(&self.data)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| {
                let name = p.file_name().unwrap().to_string_lossy().into_owned();
                name.starts_with(&prefix) && name.ends_with(".sqlite3")
            })
            .unwrap();
        let options = sqlx::sqlite::SqliteConnectOptions::new().filename(file);
        let mut conn = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        let done = sqlx::query("UPDATE samples_1 SET c1=99 WHERE ptime=?")
            .bind(start() + offset * DAY_MS + hour * HOUR_MS)
            .execute(&mut conn)
            .await
            .unwrap();
        assert_eq!(done.rows_affected(), 1);
        conn.close().await.unwrap();
    }
}

fn windows(s: &FinalSnapshot) -> Vec<(i64, i64)> {
    s.sources
        .windows
        .iter()
        .map(|w| (w.start_ms, w.end_ms))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_period_can_complete_from_one_oclock_after_its_last_local_date() {
    let e = Env::setup_days(None, &[]).await;
    let monthly = e.report("monthly").await;
    let yearly = e.report("yearly").await;
    e.created_at(0).await;
    let daily = e.key.report_id;
    let at = |year, month, day| {
        LocalDate::new(year, month, day).to_days_since_epoch() * DAY_MS - JST + HOUR_MS
    };
    let shorter = [("2026-01-01", 510), ("2026-12-24", 0)];
    let longer = [("2026-12-24", 510)];
    for (starts, id, period, due) in [
        (&[][..], daily, DAY, due()),
        (&[], monthly, "2026-12", at(2027, 1, 1)),
        (&[], yearly, "2026", at(2027, 4, 1)),
        (&HALF_PAST, daily, DAY, due() + DAY_MS),
        (&HALF_PAST, monthly, "2026-12", at(2027, 1, 2)),
        (&HALF_PAST, yearly, "2026", at(2027, 4, 2)),
        (&longer, daily, "2026-12-22", at(2026, 12, 23)),
        (&longer, daily, "2026-12-23", at(2026, 12, 25)),
        (&shorter, daily, "2026-12-22", at(2026, 12, 24)),
        (&shorter, daily, "2026-12-23", at(2026, 12, 24)),
    ] {
        set_day_starts(&e.pool, starts).await;
        assert_eq!(
            e.automatic(id, period, due - 1).await,
            Pending(PendingReason::BeforeClose),
            "{starts:?} {period}"
        );
        // 元が 1 つも無いので、締めの時刻からは次の判定で止まる。
        assert_eq!(
            e.automatic(id, period, due).await,
            Pending(PendingReason::MissingDay),
            "{starts:?} {period}"
        );
        // 通知の期限も同じ時刻から 7 日。
        let notices = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM report_final_notices WHERE report_id=? AND period=?",
            )
            .bind(id)
            .bind(period)
            .fetch_one(&e.pool)
            .await
            .unwrap()
        };
        sqlx::query("DELETE FROM report_final_notices")
            .execute(&e.pool)
            .await
            .unwrap();
        e.automatic(id, period, due + 7 * DAY_MS - 1).await;
        assert_eq!(notices().await, 0);
        e.automatic(id, period, due + 7 * DAY_MS).await;
        assert_eq!(notices().await, 1);
    }
    e.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sweep_completes_up_to_the_last_closable_day_from_the_day_it_was_created() {
    let e = Env::setup_days(None, &[0, 1, 2, 3, 4]).await;
    set_day_starts(&e.pool, &HALF_PAST).await;
    e.seal(one(5)).await;
    // 12/2 の 8 時に作った帳票は、まだ 12/1 のうち。
    e.created_at(start() + DAY_MS + 8 * HOUR_MS).await;
    e.sweep(one(4) - 1).await;
    assert_eq!(e.finals().await, [day(0), day(1)]);
    e.sweep(one(5)).await;
    assert_eq!(e.finals().await, [day(0), day(1), day(2), day(3)]);
    assert_eq!(
        e.automatic(e.key.report_id, &day(4), one(5)).await,
        Pending(PendingReason::BeforeClose)
    );
    e.close().await;

    let e = Env::setup_days(None, &[0, 1, 2]).await;
    set_day_starts(&e.pool, &HALF_PAST).await;
    e.seal(one(3)).await;
    e.created_at(start() + DAY_MS + OPEN).await;
    e.sweep(one(3)).await;
    assert_eq!(e.finals().await, [day(1)], "8:30 からは 12/2");
    e.close().await;
}

/// 変更の境目の 32 時間 30 分・15 時間 30 分の日。隙間も重なりもなく完成する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sweep_completes_the_longer_and_shorter_days_around_a_change() {
    let e = Env::setup_days(None, &[]).await;
    e.write_half_hours(5).await;
    set_day_starts(&e.pool, &[("2026-12-02", 510), ("2026-12-04", 0)]).await;
    e.seal(one(5)).await;
    for (now, done) in [
        (one(1), 0),
        (one(2), 1),
        (one(3), 3),
        (one(4), 4),
        (one(5), 5),
    ] {
        e.sweep(now).await;
        assert_eq!(e.finals().await.len(), done, "{now}");
    }
    let mut from = start();
    for (i, minutes) in [1950, 1440, 930, 1440, 1440].into_iter().enumerate() {
        let id = e.key.report_id;
        let s = e.stored("daily", id, &day(i as i64)).await.unwrap();
        assert_eq!((s.from_ms, s.to_ms), (from, from + minutes * MIN));
        from = s.to_ms;
    }
    e.close().await;
}

/// 毎日 9 時〜17 時だけ記録する現場。D+1 日の記録が期間に掛からなくても、D+1 日の元が締まって
/// いれば D 日を完成できる。記録のない夜の行は、0 時始まりと同じく確認が要る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn days_that_start_recording_after_the_day_start_can_be_completed() {
    let e = Env::setup_days(None, &[]).await;
    for offset in 0..5 {
        e.write(offset, hours(9..18)).await;
    }
    set_day_starts(&e.pool, &HALF_PAST).await;
    let id = e.key.report_id;
    e.seal(one(4)).await;
    let now = one(6);
    assert_eq!(
        e.automatic(id, &day(3), now).await,
        Pending(PendingReason::Unsealed),
        "12/5 が締まっていない"
    );
    e.seal(one(5)).await;
    for offset in 0..4 {
        let period = day(offset);
        assert_eq!(
            e.automatic(id, &period, now).await,
            Pending(PendingReason::NoRecord),
            "{period}"
        );
        let saved = e.accept(&period, now).await;
        assert_eq!(saved.table["sourcesSealed"], true);
        let from = start() + offset * DAY_MS;
        assert_eq!(
            windows(&saved),
            [
                (from + OPEN, from + DAY_MS + OPEN),
                (from + DAY_MS, from + 2 * DAY_MS)
            ],
            "期間と、翌日まるごと"
        );
        let key = saved.key.clone();
        assert!(!e.service().recheck(&key, 1, now).await.unwrap());
    }
    // 最後の日は、翌日の元が 1 つも無い。手でも完成できない。
    assert_eq!(
        e.automatic(id, &day(4), now).await,
        Pending(PendingReason::MissingDay)
    );
    assert!(!e.status_of("daily", id, &day(4), now).await.can_complete);

    // 完成の後に、期間に掛からない翌日の元が変わる・加わる。
    e.rewrite(1, 10).await;
    let key = |offset| FinalKey {
        period: day(offset),
        ..e.key.clone()
    };
    assert!(e.service().recheck(&key(0), 1, now).await.unwrap());
    assert!(e.service().recheck(&key(1), 1, now).await.unwrap());
    assert!(!e.service().recheck(&key(2), 1, now).await.unwrap());
    let mut e = e;
    let mut extra = e.groups[0].tags[0].clone();
    extra.key = "tag:9999".into();
    e.groups[0].tags.push(extra);
    e.write(4, hours(20..21)).await;
    let key = FinalKey {
        period: day(3),
        ..e.key.clone()
    };
    assert!(e.service().recheck(&key, 1, now).await.unwrap());
    let saved = e.stored("daily", id, &day(3)).await.unwrap();
    assert!(
        saved
            .changes
            .iter()
            .any(|c| matches!(c.reason, ChangeReason::Added { .. })),
        "{:?}",
        saved.changes
    );
    e.close().await;
}

/// 翌日の元が読めないときは、期間に掛かる記録が無くても完成させない。表は読める。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreadable_next_day_outside_the_period_blocks_completion() {
    let e = Env::setup_days(None, &[0]).await;
    e.write(1, hours(9..18)).await;
    set_day_starts(&e.pool, &HALF_PAST).await;
    e.seal(one(2)).await;
    e.lose(1);
    let id = e.key.report_id;
    assert_eq!(
        e.automatic(id, DAY, one(2)).await,
        Pending(PendingReason::Unreadable)
    );
    assert!(!e.status_of("daily", id, DAY, one(2)).await.can_complete);
    let date = LocalDate::new(2026, 12, 1);
    let table = compute::daily(&e.pool, &e.query, &ZONE, id, date, one(2))
        .await
        .unwrap();
    assert!(!table.sources_sealed);
    e.close().await;
}

/// 2 段目の根。元の一覧を集めるたびに 1 回ずつ開かれるので、`fail_at` 回目だけ失敗させる。
#[derive(Debug)]
struct FlakyRoot {
    inner: Arc<dyn ArchiveDir>,
    opens: AtomicUsize,
    /// 0 なら失敗しない。
    fail_at: AtomicUsize,
}

impl FlakyRoot {
    fn reset(&self, fail_at: usize) {
        self.opens.store(0, SeqCst);
        self.fail_at.store(fail_at, SeqCst);
    }
}

impl ArchiveDir for FlakyRoot {
    fn open_dir(&self, name: &str) -> io::Result<Option<Arc<dyn ArchiveDir>>> {
        if self.opens.fetch_add(1, SeqCst) + 1 == self.fail_at.load(SeqCst) {
            return Err(io::Error::other("注入した一時的な失敗"));
        }
        self.inner.open_dir(name)
    }
    fn create_new(&self, name: &str) -> io::Result<Option<std::fs::File>> {
        self.inner.create_new(name)
    }
    fn open_read(&self, name: &str) -> io::Result<Option<std::fs::File>> {
        self.inner.open_read(name)
    }
    fn exists(&self, name: &str) -> io::Result<bool> {
        self.inner.exists(name)
    }
    fn remove(&self, name: &str) -> io::Result<bool> {
        self.inner.remove(name)
    }
    fn rename_no_replace(&self, from: &str, to: &str) -> io::Result<bool> {
        self.inner.rename_no_replace(from, to)
    }
    fn list_names(&self) -> io::Result<Vec<String>> {
        self.inner.list_names()
    }
    fn ensure_dir(&self, name: &str) -> io::Result<Arc<dyn ArchiveDir>> {
        self.inner.ensure_dir(name)
    }
    fn sync(&self) -> io::Result<()> {
        self.inner.sync()
    }
    fn display_path(&self) -> PathBuf {
        self.inner.display_path()
    }
}

/// 翌日の元の一覧が、表を作るときだけ読めず、完成の判定では読めた場合。途中の計算の表は「締め済み」
/// にしないが、完成版は判定に使った元のとおり「締め済み」で保存する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_next_day_that_becomes_readable_again_is_saved_as_sealed() {
    let mut e = Env::setup_days(None, &[]).await;
    for offset in 0..2 {
        e.write(offset, hours(9..18)).await;
    }
    set_day_starts(&e.pool, &HALF_PAST).await;
    e.seal(one(2)).await;
    let place = DataPlace::Path(e.data.clone());
    let root = Arc::new(FlakyRoot {
        inner: archive_root(&place),
        opens: AtomicUsize::new(0),
        fail_at: AtomicUsize::new(0),
    });
    e.query = TsQuery::with_place(place).with_archive(root.clone());
    let (id, now) = (e.key.report_id, one(2));
    let sealed = || async {
        let date = LocalDate::new(2026, 12, 1);
        let table = compute::daily(&e.pool, &e.query, &ZONE, id, date, now).await;
        table.unwrap().sources_sealed
    };

    // 表を作るときの最後の 1 回が、翌日の元の一覧。
    assert!(sealed().await);
    let last = root.opens.load(SeqCst);
    assert!(last > 1, "期間の元と、翌日の元");
    root.reset(last);
    assert!(!sealed().await, "途中の計算");
    assert_eq!(root.opens.load(SeqCst), last);

    let report = ReportService::new(e.pool.clone()).get(id).await.unwrap();
    root.reset(last);
    let c = compute::completion(&e.pool, &e.query, &ZONE, &report, DAY, now)
        .await
        .unwrap();
    assert_eq!(root.opens.load(SeqCst), last + 1, "1 回だけ読み直した");
    assert_eq!(c.table["sourcesSealed"], true);

    root.reset(0);
    let status = e.status_of("daily", id, DAY, now).await;
    let request = ManualCompletion {
        confirmation_id: &status.confirmation_id.unwrap(),
        ..editor(0)
    };
    root.reset(last);
    let outcome = e.service().manual(id, DAY, now, request).await.unwrap();
    assert_eq!(outcome, Created { revision: 1 });
    assert!(root.opens.load(SeqCst) > last, "保存のときも 1 回失敗した");
    assert_eq!(e.latest().await.table["sourcesSealed"], true);
    e.close().await;
}

/// 期間の始めの側: D 日の記録が 08:30 より前だけ。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_day_recorded_only_before_the_day_start_can_be_completed() {
    let e = Env::setup_days(None, &[1]).await;
    set_day_starts(&e.pool, &HALF_PAST).await;
    e.seal(one(2)).await;
    let id = e.key.report_id;
    assert_eq!(
        e.automatic(id, DAY, one(2)).await,
        Pending(PendingReason::MissingDay),
        "12/1 の元が無い"
    );
    e.write(0, hours(6..8)).await;
    assert_eq!(
        e.automatic(id, DAY, one(2)).await,
        Pending(PendingReason::Unsealed)
    );
    e.seal(one(2) + 1).await;
    let saved = e.accept(DAY, one(2) + 1).await;
    assert_eq!(
        windows(&saved),
        [
            (start(), start() + DAY_MS),
            (start() + OPEN, start() + DAY_MS + OPEN)
        ]
    );
    e.close().await;
}

/// 0 時始まりと、両端の日に記録が掛かる 08:30 始まりでは、期間の窓だけを保存する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_extra_window_is_saved_when_the_period_already_shows_its_days() {
    let e = Env::setup_days(None, &[1]).await;
    e.write(0, hours(9..18)).await;
    e.seal(one(2)).await;
    let saved = e.accept(DAY, due()).await;
    assert_eq!(windows(&saved), [(start(), start() + DAY_MS)]);
    assert_eq!(saved.sources.windows[0].sources.len(), 1);
    e.close().await;

    let e = Env::setup_days(None, &[0, 1]).await;
    set_day_starts(&e.pool, &HALF_PAST).await;
    e.seal(one(2)).await;
    assert_eq!(e.auto(one(2)).await, Created { revision: 1 });
    assert_eq!(
        windows(&e.latest().await),
        [(start() + OPEN, start() + DAY_MS + OPEN)]
    );
    e.close().await;
}

/// 計算の後・保存の前に設定が変わると、巡回・手での完成・作り直しのどれも保存しない。月の途中
/// だけが変わり、月報の両端が同じ場合。月報は朝から記録が始まる日だけでも自動で完成する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_in_the_middle_of_the_month_never_saves_the_old_boundaries() {
    let e = Env::setup_days(None, &[]).await;
    for offset in 0..32 {
        e.write(offset, hours(9..18)).await;
    }
    let now = one(32);
    e.seal(now).await;
    let id = e.report("monthly").await;
    let month = "2026-12";
    let before = HALF_PAST;
    let after = [
        ("2026-01-01", 510),
        ("2026-12-10", 600),
        ("2026-12-20", 510),
    ];
    let service = e.service();

    // 巡回。次の回で新しい区切りになる。
    set_day_starts(&e.pool, &before).await;
    let old = e.computed("monthly", id, month, now).await;
    set_day_starts(&e.pool, &after).await;
    assert_eq!(
        service.save(&old, 0).await.unwrap(),
        Pending(PendingReason::DayStartChanged)
    );
    assert!(e.stored("monthly", id, month).await.is_none());
    assert_eq!(e.automatic(id, month, now).await, Created { revision: 1 });
    let saved = e.stored("monthly", id, month).await.unwrap();
    assert_eq!((saved.from_ms, saved.to_ms), (old.from_ms, old.to_ms));
    assert_ne!(saved.table, old.table);
    assert_eq!(saved.table["dayStartChanges"][0]["date"], "2026-12-10");
    assert_eq!(saved.table["periodStart"], "2026-12-01 08:30");
    assert_eq!(saved.table["periodEnd"], "2027-01-01 08:30");
    // 別の巡回が新しい区切りで完成させた後なら、古い計算は成功扱いで捨てる。
    assert_eq!(service.save(&old, 0).await.unwrap(), AlreadyComplete);
    assert_eq!(e.stored("monthly", id, month).await.unwrap(), saved);

    // 作り直し: 確認の後と、計算の後のそれぞれで変わる。
    let request = |revision, confirmation_id| ManualCompletion {
        kind: "monthly",
        confirmation_id,
        ..editor(revision)
    };
    let confirm = || async {
        let status = e.status_of("monthly", id, month, now).await;
        status.confirmation_id.unwrap()
    };
    let seen = confirm().await;
    set_day_starts(&e.pool, &before).await;
    let result = service.manual(id, month, now, request(1, &seen)).await;
    assert!(is_revision_conflict(&result.unwrap_err()), "確認の後");
    let seen = confirm().await;
    let rebuilt = service
        .manual_snapshot(id, month, now, request(1, &seen))
        .await
        .unwrap();
    set_day_starts(&e.pool, &after).await;
    let result = actions::commit(&e.pool, rebuilt.clone()).await;
    assert!(is_revision_conflict(&result.unwrap_err()), "作り直し");
    let result = service.save(&rebuilt, 1).await;
    assert!(is_revision_conflict(&result.unwrap_err()));
    assert_eq!(e.stored("monthly", id, month).await.unwrap(), saved);

    // 手での初回の完成。
    let id = e.report("monthly").await;
    let status = e.status_of("monthly", id, month, now).await;
    let seen = status.confirmation_id.unwrap();
    let first = service
        .manual_snapshot(id, month, now, request(0, &seen))
        .await
        .unwrap();
    set_day_starts(&e.pool, &before).await;
    let result = actions::commit(&e.pool, first).await;
    assert!(is_revision_conflict(&result.unwrap_err()), "手での完成");
    assert!(e.stored("monthly", id, month).await.is_none());
    e.close().await;
}

/// 設定の口での変更が計算と保存の間に入れば、古い計算は残らない。完成した後は、その日に掛かる変更を断る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_setting_added_while_computing_discards_the_old_table_and_a_saved_day_blocks_changes() {
    use crate::reports::day_start::settings::{self, ReportDayStartPayload};
    let e = Env::setup_days(None, &[]).await;
    e.write_half_hours(4).await;
    let now = one(4);
    e.seal(now).await;
    let id = e.key.report_id;
    let payload = |date: &str, revision| ReportDayStartPayload {
        apply_from: date.into(),
        time: "08:30".into(),
        expected_revision: Some(revision),
    };
    let daily = |offset: i64| {
        let e = &e;
        async move {
            let date = LocalDate::new(2026, 12, offset as u32 + 1);
            let table = compute::daily(&e.pool, &e.query, &ZONE, id, date, now)
                .await
                .unwrap();
            let table = serde_json::to_value(table).unwrap();
            let rows = table["rows"].as_array().unwrap();
            let from = rows[0]["startMs"].as_i64().unwrap() - start() - offset * DAY_MS;
            (
                table["dayStart"].as_str().unwrap().to_owned(),
                from / MIN,
                rows.len(),
            )
        }
    };
    assert_eq!(daily(1).await, ("00:00".into(), 0, 24));

    let old = e.computed("daily", id, &day(1), now).await;
    settings::add(&e.pool, &ZONE, now, "boss", &payload(&day(1), 0))
        .await
        .unwrap();
    let service = e.service();
    assert_eq!(
        service.save(&old, 0).await.unwrap(),
        Pending(PendingReason::DayStartChanged)
    );
    assert!(e.stored("daily", id, &day(1)).await.is_none());
    // 境目の前の日は長くなり、その日からは 8:30 始まりになる。
    assert_eq!(daily(0).await, ("00:00".into(), 0, 33));
    assert_eq!(daily(1).await, ("08:30".into(), 510, 24));

    // 取り消すと元の区切りに戻る。
    settings::remove(&e.pool, &ZONE, now, &day(1), Some(1))
        .await
        .unwrap();
    assert_eq!(daily(0).await, ("00:00".into(), 0, 24));
    assert_eq!(daily(1).await, ("00:00".into(), 0, 24));

    assert_eq!(e.automatic(id, &day(1), now).await, Created { revision: 1 });
    let saved = e.stored("daily", id, &day(1)).await.unwrap();
    let add = |date: String| {
        let e = &e;
        async move { settings::add(&e.pool, &ZONE, now, "boss", &payload(&date, 2)).await }
    };
    assert!(matches!(
        add(day(2)).await,
        Err(BantoError::Validation { .. })
    ));
    add(day(3)).await.unwrap();
    assert_eq!(e.stored("daily", id, &day(1)).await.unwrap(), saved);
    e.close().await;
}

/// 確認の後に、期間と関係のない日付の設定だけが変わる。表は同じでも、確認し直すまで完成させない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_outside_the_period_after_the_confirmation_needs_a_new_one() {
    let e = Env::setup_days(None, &[0, 1]).await;
    set_day_starts(&e.pool, &HALF_PAST).await;
    let (id, now) = (e.key.report_id, one(2));
    e.seal(now).await;
    let service = e.service();
    let report = ReportService::new(e.pool.clone()).get(id).await.unwrap();
    let compute = || async {
        compute::completion(&e.pool, &e.query, &ZONE, &report, DAY, now)
            .await
            .unwrap()
    };
    let confirm = || async {
        let status = e.status_of("daily", id, DAY, now).await;
        status.confirmation_id.unwrap()
    };
    let request = |confirmation_id| ManualCompletion {
        confirmation_id,
        ..editor(0)
    };

    let seen = confirm().await;
    let before = compute().await;
    set_day_starts(&e.pool, &[HALF_PAST[0], ("2027-03-01", 600)]).await;
    let after = compute().await;
    assert_eq!((before.table, before.used), (after.table, after.used));
    let result = service.manual(id, DAY, now, request(&seen)).await;
    assert!(is_revision_conflict(&result.unwrap_err()));
    assert!(e.stored("daily", id, DAY).await.is_none());

    let seen = confirm().await;
    let outcome = service.manual(id, DAY, now, request(&seen)).await.unwrap();
    assert_eq!(outcome, Created { revision: 1 });
    e.close().await;
}

/// 年報の行は月ごとなので、月の途中の変更では両端も行も同じ。それでも確認の番号が変わる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_inside_a_month_of_a_year_changes_the_confirmation() {
    let e = Env::setup_days(None, &[]).await;
    let id = e.report("yearly").await;
    let report = ReportService::new(e.pool.clone()).get(id).await.unwrap();
    let mut seen = Vec::new();
    for starts in [&[][..], &[("2026-12-10", 510), ("2026-12-20", 0)]] {
        set_day_starts(&e.pool, starts).await;
        let c = compute::completion(&e.pool, &e.query, &ZONE, &report, "2026", i64::MAX)
            .await
            .unwrap();
        seen.push((c.table["rows"].clone(), confirmation_id(&c).unwrap()));
    }
    assert_eq!(seen[0].0, seen[1].0);
    assert_ne!(seen[0].1, seen[1].1);
    e.close().await;
}

/// 設定が読めない回は完成だけを見送り、既存の版の見直しと通知は続ける。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_broken_setting_skips_completion_but_keeps_rechecking() {
    let e = Env::setup_days(None, &[0, 1]).await;
    e.seal(one(2)).await;
    assert_eq!(e.auto(due()).await, Created { revision: 1 });
    e.rewrite(0, 1).await;
    sqlx::query("DELETE FROM report_day_start_version")
        .execute(&e.pool)
        .await
        .unwrap();
    let (_tx, stop) = tokio::sync::watch::channel(false);
    let clock = ManualClock::new(one(2), JST);
    sweep_with_pause(&e.service(), &clock, &stop, Default::default()).await;
    assert_eq!(e.finals().await, [day(0)], "12/2 は見送る");
    assert_eq!(e.latest().await.changed_at_ms, Some(one(2)));
    assert_eq!(e.reports().await, ["report_source_changed"]);
    e.close().await;
}

/// 32 時間 30 分の日と、08:30 から次の日の 10:00 までの日の Excel。見出しは重ならない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_day_is_exported_with_distinct_row_labels() {
    let e = Env::setup_days(None, &[]).await;
    e.write_half_hours(4).await;
    set_day_starts(&e.pool, &[("2026-12-02", 510), ("2026-12-03", 600)]).await;
    e.seal(one(4)).await;
    let id = e.key.report_id;
    for (period, rows, first, last, range) in [
        (
            day(0),
            33,
            "0 時",
            "翌 8 時",
            "2026-12-01 00:00 〜 2026-12-02 08:30",
        ),
        (
            day(1),
            26,
            "08:30",
            "翌 09:30",
            "2026-12-02 08:30 〜 2026-12-03 10:00",
        ),
    ] {
        assert_eq!(
            e.automatic(id, &period, one(4)).await,
            Created { revision: 1 }
        );
        let target = actions::FinalTarget {
            report_id: id,
            kind: "daily".into(),
            period,
        };
        let bytes = xlsx::download(&e.pool, target, 1).await.unwrap();
        let mut book = Xlsx::new(std::io::Cursor::new(bytes)).unwrap();
        let sheet = book.worksheet_range_at(0).unwrap().unwrap();
        // 表題の下に期間の行があるので、本体は 9 行目（0 始まり）から。
        assert_eq!(sheet[(1, 0)].to_string(), range);
        let labels: Vec<String> = (9..9 + rows).map(|r| sheet[(r, 0)].to_string()).collect();
        assert_eq!(labels[0], first);
        assert_eq!(labels[rows - 1], last);
        assert_eq!(labels.iter().collect::<BTreeSet<_>>().len(), rows);
        assert_eq!(sheet[(9 + rows, 0)].to_string(), "最大");
        if rows == 26 {
            assert_eq!(labels[24], "翌 08:30");
        }
    }
    e.close().await;
}

/// 12/24 から 08:30 の行があり、12/23 の元は締まっている。
async fn half_past_from_the_24th() -> Env {
    use crate::reports::day_start::settings::{self, ReportDayStartPayload};
    let e = Env::setup_days(None, &[]).await;
    e.created_at(start() + 22 * DAY_MS).await;
    e.write(22, (0..48).map(|i| i * 30)).await;
    e.seal(one(23)).await;
    let payload = ReportDayStartPayload {
        apply_from: "2026-12-24".into(),
        time: "08:30".into(),
        expected_revision: Some(0),
    };
    settings::add(&e.pool, &ZONE, one(22), "boss", &payload)
        .await
        .unwrap();
    // 始まりが 8:30 の間は、12/23 の日報は 12/25 の 1 時まで完成しない。
    e.sweep(one(23) + HOUR_MS).await;
    assert!(e.finals().await.is_empty());
    e
}

/// 時刻を「取り消し → 追加」で直すと、間の巡回が 0 時の区切りで完成させ、追加が断られる。この動きは
/// 残るので、時刻の変更は 1 つの操作（`settings::replace`）で行う。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sweep_between_removing_and_adding_saves_the_wrong_day_and_blocks_the_addition() {
    use crate::reports::day_start::settings::{self, ReportDayStartPayload};
    let e = half_past_from_the_24th().await;
    // 12/24 02:00。
    let now = one(23) + HOUR_MS;
    settings::remove(&e.pool, &ZONE, now, "2026-12-24", Some(1))
        .await
        .unwrap();
    e.sweep(now).await;
    assert_eq!(e.finals().await, ["2026-12-23"]);
    let id = e.key.report_id;
    let saved = e.stored("daily", id, "2026-12-23").await.unwrap();
    let from = start() + 22 * DAY_MS;
    assert_eq!((saved.from_ms, saved.to_ms), (from, from + DAY_MS));
    let payload = ReportDayStartPayload {
        apply_from: "2026-12-24".into(),
        time: "07:30".into(),
        expected_revision: Some(2),
    };
    let Err(BantoError::Validation { field_errors }) =
        settings::add(&e.pool, &ZONE, now, "boss", &payload).await
    else {
        panic!("完成版があるので足せない");
    };
    assert_eq!(field_errors[0].field, "applyFrom");
    assert!(field_errors[0].message.contains("2026-12-23 まで"));
    e.close().await;
}

/// 同じ場面で時刻だけを変えると、間の区切りは現れず、12/25 の 1 時に新しい区切りで完成する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replacing_the_time_never_exposes_the_day_boundary_without_the_row() {
    use crate::reports::day_start::settings::{self, ReportDayStartTimePayload};
    let e = half_past_from_the_24th().await;
    let now = one(23) + HOUR_MS;
    let payload = ReportDayStartTimePayload {
        time: "07:30".into(),
        expected_revision: Some(1),
    };
    settings::replace(&e.pool, &ZONE, now, "boss", "2026-12-24", &payload)
        .await
        .unwrap();
    e.sweep(now).await;
    assert!(e.finals().await.is_empty());
    e.write(23, (0..48).map(|i| i * 30)).await;
    e.seal(one(24)).await;
    e.sweep(one(24) - 1).await;
    assert!(e.finals().await.is_empty());
    e.sweep(one(24)).await;
    assert_eq!(e.finals().await, ["2026-12-23"]);
    let id = e.key.report_id;
    let saved = e.stored("daily", id, "2026-12-23").await.unwrap();
    let from = start() + 22 * DAY_MS;
    assert_eq!(
        (saved.from_ms, saved.to_ms),
        (from, from + DAY_MS + 450 * MIN)
    );
    e.close().await;
}

/// 計算と保存の間に時刻を変えれば、古い計算は保存されない。完成した後は変えられない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_time_replaced_while_computing_discards_the_old_table() {
    use crate::reports::day_start::settings::{self, ReportDayStartTimePayload};
    let e = Env::setup_days(None, &[]).await;
    e.write_half_hours(4).await;
    set_day_starts(&e.pool, &[("2026-12-02", 510)]).await;
    let now = one(4);
    e.seal(now).await;
    let id = e.key.report_id;
    let replace = |time: &str, revision| {
        let payload = ReportDayStartTimePayload {
            time: time.into(),
            expected_revision: Some(revision),
        };
        let pool = &e.pool;
        async move { settings::replace(pool, &ZONE, now, "boss", "2026-12-02", &payload).await }
    };
    let old = e.computed("daily", id, &day(1), now).await;
    let revision = replace("07:30", 1).await.unwrap().settings.revision;
    assert_eq!(
        e.service().save(&old, 0).await.unwrap(),
        Pending(PendingReason::DayStartChanged)
    );
    assert!(e.stored("daily", id, &day(1)).await.is_none());
    assert_eq!(e.automatic(id, &day(1), now).await, Created { revision: 1 });
    let saved = e.stored("daily", id, &day(1)).await.unwrap();
    let from = start() + DAY_MS + 450 * MIN;
    assert_eq!((saved.from_ms, saved.to_ms), (from, from + DAY_MS));
    assert!(matches!(
        replace("06:30", revision).await,
        Err(BantoError::Validation { .. })
    ));
    assert_eq!(e.stored("daily", id, &day(1)).await.unwrap(), saved);
    e.close().await;
}
