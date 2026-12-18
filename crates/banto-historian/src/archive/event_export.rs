//! 出来事の日の締め（event-store-design §4）。正本の削除はしない。
//! 世代番号は別の正本の印や読めない印も含めて進め、掃除は同じ正本に限る。

use std::io;
use std::sync::Arc;

use banto_tarchive::{
    naming::{event_file_names, temp_file_name},
    publish_event_generation, ArchiveDir, SourceDate,
};
use banto_tstore::{Clock, LocalDate};
use tokio::sync::watch;

use super::{
    blocking, closing_cutoff, event_parquet::EventParquet, stop_requested, PassReport, ARCHIVE_DIR,
};
use crate::events::{DayActivity, DayCompletion, DayRecord, EventSnapshot, EventStore};
use marker::{generations, Marker};

mod marker;
#[cfg(test)]
pub(super) mod tests;

/// 動いていた時間と欠けは [`DayRecord`] も併せて見る。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventDayState {
    NoRecord,
    Unsealed,
    Partial,
    Complete,
}

fn date_of(day: LocalDate) -> Result<SourceDate, String> {
    if !(1..=9999).contains(&day.year)
        || !(1..=12).contains(&day.month)
        || !(1..=31).contains(&day.day)
    {
        return Err(format!("出来事の日付が範囲外です: {day:?}"));
    }
    Ok(SourceDate {
        year: day.year as u16,
        month: day.month as u8,
        day: day.day as u8,
    })
}

fn month(
    mut dir: Arc<dyn ArchiveDir>,
    date: SourceDate,
    create: bool,
) -> io::Result<Option<Arc<dyn ArchiveDir>>> {
    for name in [
        ARCHIVE_DIR.to_string(),
        format!("{:04}", date.year),
        format!("{:02}", date.month),
    ] {
        dir = if create {
            let child = dir.ensure_dir(&name)?;
            dir.sync()?;
            child
        } else if let Some(child) = dir.open_dir(&name)? {
            child
        } else {
            return Ok(None);
        };
    }
    Ok(Some(dir))
}

/// 指定の正本から読み取った日の状態。読み取りではフォルダを作らない。
pub async fn event_day_state(
    data_root: &Arc<dyn ArchiveDir>,
    store_id: &str,
    record: &DayRecord,
) -> Result<EventDayState, String> {
    let Some(activity) = record.activity else {
        return Ok(EventDayState::NoRecord);
    };
    let date = date_of(record.day)?;
    let root = data_root.clone();
    let marker = blocking(move || -> io::Result<_> {
        let Some(dir) = month(root, date, false)? else {
            return Ok(None);
        };
        let generations = generations(&*dir, date)?;
        Marker::latest(&*dir, date, &generations)
    })
    .await?
    .map_err(|e| e.to_string())?;
    if !marker.is_some_and(|m| m.matches(store_id, activity)) {
        return Ok(EventDayState::Unsealed);
    }
    if record
        .producers
        .iter()
        .any(|p| p.completion == DayCompletion::Incomplete)
    {
        Ok(EventDayState::Partial)
    } else {
        Ok(EventDayState::Complete)
    }
}

/// 巡回した範囲の境（その日は含まない）を返す。時計が戻ったときは最初に見送った日。
/// 書き出しの失敗は従来どおり report.failed で再試行するので、境を戻さない。
pub(super) async fn close_pass(
    store: &EventStore,
    data_root: &Arc<dyn ArchiveDir>,
    cutoff: LocalDate,
    clock: &dyn Clock,
    stop: &watch::Receiver<bool>,
    report: &mut PassReport,
) -> LocalDate {
    let log = super::StoreLog {
        clock,
        store: Some(store),
    };
    if report.stopped || stop_requested(stop) {
        report.stopped = true;
        return cutoff;
    }
    let days = match store.archive_days(cutoff).await {
        Ok(days) => days,
        Err(err) => {
            eprintln!("banto: 出来事の締める日を読めません: {err}");
            log.failed("event_list", "出来事の日一覧", serde_json::Value::Null)
                .await;
            report.failed.push(("event_days".into(), err.to_string()));
            return cutoff;
        }
    };
    for (day, activity) in days {
        if stop_requested(stop) {
            report.stopped = true;
            break;
        }
        // 古い順なので、時計が戻って締められない日以降は次の巡回に任せる。
        if day >= closing_cutoff(clock) {
            return day;
        }
        let name = format!("{}.events", day.to_yyyymmdd());
        match close_day(store, data_root.clone(), day, activity, clock, stop, report).await {
            Ok(true) => {}
            Ok(false) => return day,
            Err(err) => {
                eprintln!("banto: {name} を締められません（後でやり直します）: {err}");
                log.failed(
                    "events",
                    &format!("出来事（{}）", day.to_yyyymmdd()),
                    serde_json::json!({
                        "day": day.to_yyyymmdd(), "version": activity.version,
                    }),
                )
                .await;
                report.failed.push((name, err));
            }
        }
    }
    cutoff
}

/// 印が最新か公開できたら true、停止か時計の巻き戻しで中断したら false。
async fn close_day(
    store: &EventStore,
    root: Arc<dyn ArchiveDir>,
    day: LocalDate,
    activity: DayActivity,
    clock: &dyn Clock,
    stop: &watch::Receiver<bool>,
    report: &mut PassReport,
) -> Result<bool, String> {
    let date = date_of(day)?;
    let now = clock.now_ms();
    let store_id = store.store_id().to_string();
    let (dir, latest_number, latest, cleanup) = blocking(move || -> io::Result<_> {
        let dir = month(root, date, true)?.expect("作成を指定した");
        let generations = generations(&*dir, date)?;
        let latest = Marker::latest(&*dir, date, &generations)?;
        // 前回、印の改名後の確定だけ失敗した場合もここで確定する。
        dir.sync()?;
        let cleanup = Marker::cleanup(&*dir, date, &generations, &store_id, now);
        Ok((dir, marker::latest_number(&generations), latest, cleanup))
    })
    .await?
    .map_err(|e| e.to_string())?;
    match cleanup {
        Ok(removed) => report.old_generations_removed.extend(removed),
        Err(reason) => {
            eprintln!("banto: {date} の出来事の古い世代を掃除できません: {reason}");
            report
                .cleanup_warnings
                .push((format!("{date}.events"), reason.to_string()));
        }
    }
    if latest.is_some_and(|m| m.matches(store.store_id(), activity)) {
        report.up_to_date += 1;
        return Ok(true);
    }
    let generation = latest_number
        .checked_add(1)
        .ok_or("出来事の世代番号が上限です")?;
    let (name, parquet) = event_file_names(date, generation);
    let temp = temp_file_name(&parquet);
    let result = write_day(store, day, &dir, &temp, generation, clock, stop).await;
    let published = match result {
        Ok(Some(mut marker)) if !stop_requested(stop) && day < closing_cutoff(clock) => {
            marker.written_at_ms = clock.now_ms();
            let dir = dir.clone();
            blocking(move || {
                let bytes = serde_json::to_vec(&marker).map_err(|e| e.to_string())?;
                publish_event_generation(&*dir, date, generation, &bytes, marker.file_size())
                    .map(|()| true)
                    .map_err(|e| e.to_string())
            })
            .await?
        }
        Ok(_) => {
            report.stopped = stop_requested(stop);
            Ok(false)
        }
        Err(err) => Err(err),
    };
    if !matches!(published, Ok(true)) {
        let _ = blocking(move || dir.remove(&temp)).await;
    } else {
        report.exported.push((name, generation));
    }
    published
}

/// 最初の行が来るまではファイルを作らない。読み終えたら公開前に読み取りを解く。
async fn write_day(
    store: &EventStore,
    day: LocalDate,
    dir: &Arc<dyn ArchiveDir>,
    temp: &str,
    generation: u32,
    clock: &dyn Clock,
    stop: &watch::Receiver<bool>,
) -> Result<Option<Marker>, String> {
    let mut snapshot: EventSnapshot = store
        .archive_snapshot(day)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("締める日の行が無くなりました")?;
    let mut writer: Option<EventParquet> = None;
    loop {
        if stop_requested(stop) || day >= closing_cutoff(clock) {
            return Ok(None);
        }
        let rows = snapshot.next_chunk().await.map_err(|e| e.to_string())?;
        if rows.is_empty() {
            break;
        }
        let (dir, temp) = (dir.clone(), temp.to_string());
        writer = Some(
            blocking(move || -> Result<_, String> {
                let mut writer = match writer {
                    Some(writer) => writer,
                    None => {
                        dir.remove(&temp).map_err(|e| e.to_string())?;
                        let file = dir
                            .create_new(&temp)
                            .map_err(|e| e.to_string())?
                            .ok_or_else(|| format!("{temp} は既にあります"))?;
                        EventParquet::new(file)?
                    }
                };
                writer.write_rows(&rows)?;
                Ok(writer)
            })
            .await??,
        );
    }
    let mut marker = Marker::new(snapshot, store.store_id(), generation);
    if let Some(writer) = writer {
        let file = blocking(move || writer.finish()).await??;
        marker.rows = file.rows;
        marker.size = file.size;
        marker.hash = Some(file.hash);
    }
    #[cfg(test)]
    tests::before_publish();
    Ok(Some(marker))
}
