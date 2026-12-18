//! 印を読み直すときも、操作するファイル名は日付・世代から組み立てる。

use std::collections::BTreeMap;
use std::io::{self, BufReader};

use banto_tarchive::{
    naming::{event_file_names, temp_file_name, TEMP_SUFFIX},
    ArchiveDir, ArtifactHasher, FileSha256, SourceDate, OLD_GENERATION_RETENTION_MS,
};
use serde::{Deserialize, Serialize};

use crate::events::{DayActivity, DayCompletion, EventSnapshot};

#[derive(Serialize, Deserialize)]
pub(super) struct Marker {
    format_version: u32,
    day: String,
    store_id: String,
    version: i64,
    generation: u32,
    pub(super) written_at_ms: i64,
    pub(super) rows: u64,
    pub(super) size: u64,
    pub(super) hash: Option<String>,
    first_alive_ms: Option<i64>,
    last_alive_ms: Option<i64>,
    alive_minutes: i64,
    producers: Vec<Producer>,
    gaps: Vec<Gap>,
}

#[derive(Serialize, Deserialize)]
struct Producer {
    producer: String,
    label: String,
    completion: Completion,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Completion {
    ByGaps,
    Complete,
    Incomplete,
}

#[derive(Serialize, Deserialize)]
struct Gap {
    gap_id: i64,
    producer: String,
    reason: String,
    first_day: String,
    last_day: String,
    seq: Option<(i64, i64)>,
    time_ms: Option<(i64, i64)>,
    count: Option<i64>,
    producer_event_id: Option<String>,
    detail: Option<String>,
    recorded_at_ms: i64,
}

/// 番号ごとに最終の印があるか。一時の名前と成果物だけの番号は掃除のために拾うが、
/// 次の番号を決めるときは数えない。
type Generations = BTreeMap<u32, bool>;

pub(super) fn generations(dir: &dyn ArchiveDir, date: SourceDate) -> io::Result<Generations> {
    let mut found = Generations::new();
    let prefix = format!("{date}.events.g");
    for name in dir.list_names()? {
        let Some((digits, _)) = name.strip_prefix(&prefix).and_then(|s| s.split_once('.')) else {
            continue;
        };
        let Ok(generation) = digits.parse::<u32>() else {
            continue;
        };
        let (marker, parquet) = event_file_names(date, generation);
        let final_name = name.strip_suffix(TEMP_SUFFIX).unwrap_or(&name);
        if generation > 0 && (final_name == marker || final_name == parquet) {
            *found.entry(generation).or_default() |= name == marker;
        }
    }
    Ok(found)
}

pub(super) fn latest_number(generations: &Generations) -> u32 {
    generations
        .iter()
        .rev()
        .find(|(_, marked)| **marked)
        .map_or(0, |(&number, _)| number)
}

impl Marker {
    pub(super) fn new(snapshot: EventSnapshot, store_id: &str, generation: u32) -> Self {
        let activity = snapshot.activity;
        Self {
            format_version: 1,
            day: snapshot.day.to_yyyymmdd(),
            store_id: store_id.into(),
            version: activity.version,
            generation,
            written_at_ms: 0,
            rows: 0,
            size: 0,
            hash: None,
            first_alive_ms: activity.first_alive_ms,
            last_alive_ms: activity.last_alive_ms,
            alive_minutes: activity.alive_minutes,
            producers: snapshot
                .producers
                .into_iter()
                .map(|p| Producer {
                    producer: p.producer,
                    label: p.label,
                    completion: match p.completion {
                        DayCompletion::ByGaps => Completion::ByGaps,
                        DayCompletion::Complete => Completion::Complete,
                        DayCompletion::Incomplete => Completion::Incomplete,
                    },
                })
                .collect(),
            gaps: snapshot
                .gaps
                .into_iter()
                .map(|g| Gap {
                    gap_id: g.gap_id,
                    producer: g.producer,
                    reason: g.reason.as_str().into(),
                    first_day: g.first_day.to_yyyymmdd(),
                    last_day: g.last_day.to_yyyymmdd(),
                    seq: g.seq,
                    time_ms: g.time_ms,
                    count: g.count,
                    producer_event_id: g.producer_event_id,
                    detail: g.detail,
                    recorded_at_ms: g.recorded_at_ms,
                })
                .collect(),
        }
    }

    pub(super) fn file_size(&self) -> Option<u64> {
        (self.rows != 0).then_some(self.size)
    }

    pub(super) fn matches(&self, store_id: &str, activity: DayActivity) -> bool {
        // 時計が戻った日に mark_alive だけが書かれても版は進まない。
        self.store_id == store_id
            && self.version == activity.version
            && self.first_alive_ms == activity.first_alive_ms
            && self.last_alive_ms == activity.last_alive_ms
            && self.alive_minutes == activity.alive_minutes
    }

    fn read(dir: &dyn ArchiveDir, date: SourceDate, generation: u32) -> io::Result<Option<Self>> {
        let (name, _) = event_file_names(date, generation);
        let Some(file) = dir.open_read(&name)? else {
            return Ok(None);
        };
        match serde_json::from_reader::<_, Self>(BufReader::new(file)) {
            Ok(m)
                if m.format_version == 1
                    && m.day == date.to_string()
                    && m.generation == generation =>
            {
                Ok(Some(m))
            }
            Err(err) if err.is_io() => Err(err.into()),
            _ => Ok(None),
        }
    }

    pub(super) fn latest(
        dir: &dyn ArchiveDir,
        date: SourceDate,
        generations: &Generations,
    ) -> io::Result<Option<Self>> {
        let generation = latest_number(generations);
        if generation == 0 {
            return Ok(None);
        }
        let Some(m) = Self::read(dir, date, generation)? else {
            return Ok(None);
        };
        Ok(m.complete(dir, date)?.then_some(m))
    }

    fn complete(&self, dir: &dyn ArchiveDir, date: SourceDate) -> io::Result<bool> {
        let (_, parquet) = event_file_names(date, self.generation);
        Ok(if self.rows == 0 {
            self.size == 0 && self.hash.is_none()
        } else {
            self.size > 0
                && self
                    .hash
                    .as_ref()
                    .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                && dir.file_size(&parquet)? == Some(self.size)
        })
    }

    /// 新しい世代の公開から 30 日。消す直前には SHA-256 まで照合する。
    /// 印の削除が前回済みでも、成果物を消す前には必ずフォルダを確定する。
    pub(super) fn cleanup(
        dir: &dyn ArchiveDir,
        date: SourceDate,
        generations: &Generations,
        store_id: &str,
        now: i64,
    ) -> io::Result<Vec<String>> {
        let mut removed = Vec::new();
        // 古い日への追記が続く場合も、最新世代の 30 日経過を待たずに掃除する。
        let mut anchor = None;
        for (&generation, &marked) in generations
            .iter()
            .rev()
            .take(generations.len().saturating_sub(1))
        {
            if !marked {
                continue;
            }
            let Some(marker) = Self::read(dir, date, generation)? else {
                continue;
            };
            if marker.store_id == store_id
                && now.saturating_sub(marker.written_at_ms) >= OLD_GENERATION_RETENTION_MS
                && marker.complete(dir, date)?
            {
                anchor = Some(marker);
                break;
            }
        }
        let Some(anchor) = anchor else {
            return Ok(removed);
        };
        let mut targets = Vec::new();
        for (&generation, &marked) in generations.range(..anchor.generation) {
            if marked && !Self::read(dir, date, generation)?.is_some_and(|m| m.store_id == store_id)
            {
                continue;
            }
            targets.push(event_file_names(date, generation));
        }
        if targets.is_empty() {
            return Ok(removed);
        }
        if let Some(expected) = &anchor.hash {
            let (_, parquet) = event_file_names(date, anchor.generation);
            if FileSha256::new(dir).hash(&parquet)? != *expected {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{parquet} のハッシュが違います"),
                ));
            }
        }
        let mut remove = |name: &str| -> io::Result<()> {
            if dir.remove(name)? {
                removed.push(format!("{:04}/{:02}/{name}", date.year, date.month));
            }
            Ok(())
        };
        for (marker, _) in &targets {
            remove(marker)?;
        }
        dir.sync()?;
        for (marker, parquet) in targets {
            remove(&parquet)?;
            remove(&temp_file_name(&parquet))?;
            remove(&temp_file_name(&marker))?;
        }
        dir.sync()?;
        Ok(removed)
    }
}
