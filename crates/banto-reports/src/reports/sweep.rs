//! 完成版の巡回（#1232 段 4c）。締めの終了だけを watch で受ける。
//! 作業中に複数回締めた場合も次の 1 回で全期間を見るため、通知をまとめられる。

use std::sync::Arc;
use std::time::Duration;

use banto_historian::{archive::archive_root, events::EventStore};
use banto_tsquery::TsQuery;
use banto_tstore::{Clock, DataPlace, LocalDate};
use sqlx::SqlitePool;
use tokio::sync::watch;

use super::compute::{LocalZone, SystemZone, DAY_MS};
use super::day_start::DayStarts;
use super::finals::{close_ms, local_close, storage::FinalKey, FinalService};
use super::{DEFAULT_FISCAL_YEAR_START_MONTH, KIND_DAILY, KIND_MONTHLY, KIND_YEARLY};

const PAGE: usize = 64;
const AUTO_BATCH: usize = 16;
const AUTO_PAUSE: Duration = Duration::from_secs(5);

pub async fn run(
    pool: SqlitePool,
    place: DataPlace,
    events: Option<Arc<EventStore>>,
    clock: Arc<dyn Clock>,
    passes: watch::Receiver<()>,
    stop: watch::Receiver<bool>,
) {
    let query = TsQuery::with_place(place.clone()).with_archive(archive_root(&place));
    let service = FinalService {
        pool: &pool,
        query: &query,
        zone: &SystemZone,
        events: events.as_deref(),
    };
    listen(&service, clock.as_ref(), passes, stop).await;
}

fn stopped(stop: &watch::Receiver<bool>) -> bool {
    stop.has_changed().is_err() || *stop.borrow()
}

async fn deliver(service: &FinalService<'_>, stop: &watch::Receiver<bool>) {
    let Some(store) = service.events else { return };
    if let Err(error) =
        super::finals::storage::dispatch_while(service.pool, store, || !stopped(stop)).await
    {
        eprintln!("banto: 帳票の出来事の再送に失敗しました: {error:?}");
    }
}

pub(super) async fn listen(
    service: &FinalService<'_>,
    clock: &dyn Clock,
    mut passes: watch::Receiver<()>,
    mut stop: watch::Receiver<bool>,
) {
    // 締めが長引いても前回の未送信分は先に送れる。
    if !stopped(&stop) {
        deliver(service, &stop).await;
    }
    while !stopped(&stop) {
        tokio::select! {
            biased;
            _ = stop.changed() => continue,
            pass = passes.changed() => if pass.is_err() { return; },
        }
        sweep(service, clock, &stop).await;
    }
}

pub(super) async fn sweep(
    service: &FinalService<'_>,
    clock: &dyn Clock,
    stop: &watch::Receiver<bool>,
) {
    sweep_with_pause(service, clock, stop, AUTO_PAUSE).await;
}

pub(super) async fn sweep_with_pause(
    service: &FinalService<'_>,
    clock: &dyn Clock,
    stop: &watch::Receiver<bool>,
    pause: Duration,
) {
    // 長期間の未完成分よりも既存の完成版の見直しを優先する。
    // この後に新しく完成した版は保存時に照合済みなので、次の巡回から見直す。
    let queue = FinalService {
        events: None,
        ..*service
    };
    if let Err(error) = recheck(&queue, clock, stop).await {
        eprintln!("banto: 見直す帳票を検索できません: {error}");
    }
    deliver(service, stop).await;
    if let Err(error) = complete(service, clock, stop, pause).await {
        eprintln!("banto: 未完成の帳票を検索できません: {error}");
    }
    if !stopped(stop) {
        deliver(service, stop).await;
    }
}

fn date(day: i64) -> LocalDate {
    LocalDate::from_epoch_ms(day * DAY_MS, 0)
}

// 完成できる最後の日の翌日（この日より前の日は締めの時刻を過ぎている）。完成の判定と同じ
// `close_ms` で決める。D 日の終わりは D+1 日の始まりなので、境の日の始まりで比べる。
fn cutoff(zone: &dyn LocalZone, starts: &DayStarts, now: i64) -> LocalDate {
    let mut until = LocalDate::from_epoch_ms(now.saturating_add(zone.offset_at_ms(now)), 0)
        .to_days_since_epoch();
    while now < close_ms(zone, starts.start_ms(zone, date(until))) {
        until -= 1;
    }
    date(until)
}

/// 締めの境を含む期間の 1 つ前から、定義を作った日を含む期間まで。新しい順。
fn periods(
    kind: &str,
    fiscal: u32,
    first: LocalDate,
    until: LocalDate,
) -> impl Iterator<Item = String> + '_ {
    let mut end = match kind {
        KIND_DAILY => until,
        KIND_MONTHLY => LocalDate::new(until.year, until.month, 1),
        KIND_YEARLY => LocalDate::new(until.year - i32::from(until.month < fiscal), fiscal, 1),
        _ => first,
    };
    std::iter::from_fn(move || {
        if end <= first {
            return None;
        }
        let last = LocalDate::from_epoch_ms((end.to_days_since_epoch() - 1) * DAY_MS, 0);
        Some(match kind {
            KIND_DAILY => {
                end = last;
                format!("{:04}-{:02}-{:02}", last.year, last.month, last.day)
            }
            KIND_MONTHLY => {
                end = LocalDate::new(last.year, last.month, 1);
                format!("{:04}-{:02}", last.year, last.month)
            }
            KIND_YEARLY => {
                end = LocalDate::new(end.year - 1, fiscal, 1);
                format!("{:04}", end.year)
            }
            _ => return None,
        })
    })
}

// 日報は今回の締めから 7 日超過の初日までの 8 回分。月報・年報は直近 1 回分。1 日の始まりを
// 早めた境目では 2 日分が同じ回に締まるので、日報は日数でなく締めの時刻で数える。
// 境は巡回開始時に固定し、巡回中に日付が変わっても重複や取りこぼしを作らない。
fn priority_start(
    zone: &dyn LocalZone,
    starts: &DayStarts,
    kind: &str,
    fiscal: u32,
    until: LocalDate,
) -> LocalDate {
    match kind {
        KIND_DAILY => {
            let closed = |end: i64| local_close(zone, starts.start_ms(zone, date(end)));
            let end = until.to_days_since_epoch();
            let oldest = closed(end) - 7 * DAY_MS;
            let mut first = end - 1;
            while closed(first) >= oldest {
                first -= 1;
            }
            date(first)
        }
        KIND_MONTHLY => {
            let previous = LocalDate::from_epoch_ms(
                (LocalDate::new(until.year, until.month, 1).to_days_since_epoch() - 1) * DAY_MS,
                0,
            );
            LocalDate::new(previous.year, previous.month, 1)
        }
        KIND_YEARLY => LocalDate::new(until.year - i32::from(until.month < fiscal) - 1, fiscal, 1),
        _ => until,
    }
}

async fn complete(
    service: &FinalService<'_>,
    clock: &dyn Clock,
    stop: &watch::Receiver<bool>,
    pause: Duration,
) -> Result<(), sqlx::Error> {
    let queue = FinalService {
        events: None,
        ..*service
    };
    let now = clock.now_ms();
    // 計算が扱えない時計では、膨大な期間を列挙しない。
    if !(0..LocalDate::new(9002, 1, 1).to_days_since_epoch() * DAY_MS).contains(&now) {
        return Ok(());
    }
    // 途中で変わっても、個々の完成が読み直して判定し、保存のときに版を照合する。
    let starts = match DayStarts::load(service.pool).await {
        Ok(starts) => starts,
        Err(error) => {
            eprintln!(
                "banto: 1 日の始まりの設定を読めないため、帳票の自動完成を見送ります: {error:?}"
            );
            return Ok(());
        }
    };
    let initial = cutoff(service.zone, &starts, now);
    let mut until = initial;
    // 全定義の直近分を先に回し、過去分だけに待ち時間を設ける。
    for recent in [true, false] {
        let mut attempts = 0;
        let mut cursor = 0_i64;
        while !stopped(stop) {
            let rows: Vec<(i64, String, Option<i64>, Option<i64>)> = sqlx::query_as(
                "SELECT id,kind,fiscal_year_start_month,unixepoch(created_at)*1000
             FROM reports WHERE enabled=1 AND id>? ORDER BY id LIMIT ?",
            )
            .bind(cursor)
            .bind(PAGE as i64)
            .fetch_all(service.pool)
            .await?;
            if rows.is_empty() {
                break;
            }
            for (id, kind, fiscal, created) in rows {
                if stopped(stop) {
                    return Ok(());
                }
                cursor = id;
                let Some(created) = created.filter(|&t| t >= 0 && t <= now) else {
                    continue;
                };
                let first = starts.date_at(service.zone, created);
                let fiscal = fiscal.unwrap_or(DEFAULT_FISCAL_YEAR_START_MONTH) as u32;
                let split = priority_start(service.zone, &starts, &kind, fiscal, initial);
                let first = if recent { first.max(split) } else { first };
                let upper = |end: LocalDate| if recent { end } else { end.min(split) };
                let mut candidates = periods(&kind, fiscal, first, upper(until));
                'pages: while !stopped(stop) {
                    let page: Vec<_> = candidates.by_ref().take(PAGE).collect();
                    let (Some(newest), Some(oldest)) = (page.first(), page.last()) else {
                        break;
                    };
                    // 既存の版は表や使用元の JSON を開かずに飛ばす。計算中は接続を保持しない。
                    let done: Vec<String> = sqlx::query_scalar(
                        "SELECT DISTINCT period FROM report_finals
                     WHERE report_id=? AND kind=? AND period BETWEEN ? AND ? ORDER BY period",
                    )
                    .bind(id)
                    .bind(&kind)
                    .bind(oldest)
                    .bind(newest)
                    .fetch_all(service.pool)
                    .await?;
                    for period in page {
                        if stopped(stop) {
                            return Ok(());
                        }
                        if done.binary_search(&period).is_ok() {
                            continue;
                        }
                        // DB のページ数ではなく、全帳票を通した実際の計算依頼数で区切る。
                        // ここでは接続を持たず、次の期間と反復位置だけを保って再開する。
                        if attempts == AUTO_BATCH {
                            deliver(service, stop).await;
                            if stopped(stop) {
                                return Ok(());
                            }
                            if !recent {
                                let mut halt = stop.clone();
                                tokio::select! {
                                    biased;
                                    _ = halt.wait_for(|&value| value) => return Ok(()),
                                    _ = tokio::time::sleep(pause) => {}
                                }
                            }
                            attempts = 0;
                        }
                        // 長い巡回中に時計が戻っても、開始時刻で 7 日超過を確定しない。
                        // 締めの境も戻ったら未来の候補をまとめて飛ばし、古い未完成分は拾う。
                        let at = clock.now_ms();
                        if at < now {
                            let revised = cutoff(service.zone, &starts, at.max(0));
                            if revised < until {
                                until = revised;
                                candidates = periods(&kind, fiscal, first, upper(until));
                                continue 'pages;
                            }
                        }
                        attempts += 1;
                        match queue.automatic(id, &period, at).await {
                            Ok(super::finals::CompletionOutcome::Ineligible) => break 'pages,
                            Err(error) => eprintln!(
                                "banto: 帳票 {id} {period} の自動完成に失敗しました: {error:?}"
                            ),
                            _ => {}
                        }
                    }
                }
            }
        }
        if recent {
            deliver(service, stop).await;
        }
    }
    Ok(())
}

// 無効化・削除された定義の完成版も残る。定義から辿らず、期間ごとの最新版だけを調べる。
async fn recheck(
    service: &FinalService<'_>,
    clock: &dyn Clock,
    stop: &watch::Receiver<bool>,
) -> Result<(), sqlx::Error> {
    let mut cursor = (0_i64, String::new(), String::new());
    while !stopped(stop) {
        let rows: Vec<(i64, String, String, i64)> = sqlx::query_as(
            "SELECT f.report_id,f.kind,f.period,f.revision FROM report_finals f
             WHERE (f.report_id,f.kind,f.period) > (?,?,?)
             AND NOT EXISTS (SELECT 1 FROM report_finals newer WHERE newer.report_id=f.report_id
                AND newer.kind=f.kind AND newer.period=f.period AND newer.revision>f.revision)
             AND NOT EXISTS (SELECT 1 FROM report_final_notices n WHERE n.report_id=f.report_id
                AND n.kind=f.kind AND n.period=f.period AND n.revision=f.revision)
             ORDER BY f.report_id,f.kind,f.period LIMIT ?",
        )
        .bind(cursor.0)
        .bind(&cursor.1)
        .bind(&cursor.2)
        .bind(PAGE as i64)
        .fetch_all(service.pool)
        .await?;
        if rows.is_empty() {
            break;
        }
        for (report_id, kind, period, revision) in rows {
            if stopped(stop) {
                return Ok(());
            }
            cursor = (report_id, kind.clone(), period.clone());
            let key = FinalKey {
                report_id,
                kind,
                period,
            };
            if let Err(error) = service.recheck(&key, revision, clock.now_ms()).await {
                eprintln!("banto: 帳票 {key:?} 第 {revision} 版の見直しに失敗しました: {error:?}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
