//! 状態値の継続時間。保存時の周期・型を読み、時刻が重なる行は生の値と同じ順で解決する。
//! 連続した区間だけを残し、次の行が来るまで直前の 1 件を保留する。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use banto_tarchive::{visit_raw_tags, RawVisit};
use serde::Serialize;

use crate::{
    archive_decimate::{overlap_groups, Piece, PieceKind, Query},
    archive_raw::{find_gaps, list_tstore_files, load, open_tstore_source, Routing},
    raw::visit_file_rows,
    TsQuery, TsQueryError,
};

const MAX_SPAN: i64 = 31 * 86_400_000;
const MAX_INTERVALS: usize = 100_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateInterval {
    pub from_ms: i64,
    pub to_ms: i64,
    /// 欠測・未記録は None。
    pub value: Option<i64>,
    pub duration_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateTotal {
    pub value: i64,
    pub duration_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateIntervals {
    pub from_ms: i64,
    pub to_ms: i64,
    pub intervals: Vec<StateInterval>,
    /// 期間内に現れた既知の値ごとに、値の昇順。
    pub totals: Vec<StateTotal>,
    pub running_ms: i64,
    pub stopped_ms: i64,
    pub unknown_ms: i64,
}

impl TsQuery {
    /// 記録済みの bit・整数タグを [from_ms, to_ms) の状態区間にする。
    /// 次の記録までの間隔が記録周期の 1.5 倍未満ならその時刻まで、それ以外は
    /// 1 周期までとする。NULL で直ちに不明になる。最大 31 日、10 万区間。
    ///
    /// `max_period_ms` は過去の設定も含めて呼び出し側が保証するグループの最大周期。
    /// その 1.5 倍を前後に読み足す。読み取った元がこの上限を超えれば拒否するが、
    /// 読み足した範囲の外だけにある長周期の記録は検出できない。
    pub async fn read_state_intervals(
        &self,
        group_key: &str,
        tag_key: &str,
        from_ms: i64,
        to_ms: i64,
        running_values: &[i64],
        max_period_ms: u32,
    ) -> Result<StateIntervals, TsQueryError> {
        if group_key.is_empty() || tag_key.is_empty() {
            return Err(TsQueryError::InvalidInput(
                "グループとタグを指定してください".into(),
            ));
        }
        if from_ms >= to_ms || to_ms.saturating_sub(from_ms) > MAX_SPAN {
            return Err(TsQueryError::InvalidInput(
                "状態の読み取り期間は 0 より長く 31 日以内にしてください".into(),
            ));
        }
        if max_period_ms == 0 {
            return Err(TsQueryError::InvalidInput(
                "最大記録周期は正の値を指定してください".into(),
            ));
        }
        let margin = i64::from(max_period_ms) + i64::from(max_period_ms.div_ceil(2));
        let lo = from_ms.saturating_sub(margin);
        let hi = to_ms.saturating_add(margin);
        let (sources, markers) = match &self.archive {
            Some(root) => load(&self.place, root, lo, hi).await?,
            None => (
                list_tstore_files(&self.place, lo, hi).await?,
                Default::default(),
            ),
        };
        let routing = Routing::new(&sources, &markers);
        let routes = routing.routes(&markers);
        let gaps = find_gaps(&routes, &markers, group_key, lo, hi);
        let query = Query {
            place: &self.place,
            sources: &sources,
            markers: &markers,
            routing: &routing,
            routes: &routes,
            gaps: &gaps,
            group_key,
            tag_keys: &[tag_key.to_owned()],
            from_ms: lo,
            to_ms: hi,
            budgets: Default::default(),
        };
        let pieces = query.collect_pieces().await?;
        if pieces
            .iter()
            .any(|p| p.period_ms > i64::from(max_period_ms))
        {
            return Err(TsQueryError::InvalidInput(format!(
                "保存された記録周期が指定した上限 {max_period_ms} ms を超えています"
            )));
        }
        let spans = query.spans(&pieces);
        let mut builder = Builder {
            from_ms,
            to_ms,
            intervals: Vec::new(),
            pending: None,
        };
        for group in overlap_groups(&pieces) {
            if let [piece] = group.as_slice() {
                builder = query.stream_state(piece, builder).await?;
            } else {
                // 重なりのある元だけ、同時刻なら後の元の行（NULL を含む）で置き換える。
                // 一度に最大 4 時間。時刻がずれた複数の元で上限を超えたら窓を半分にして読む。
                let mut orders = BTreeMap::new();
                let mut first = i64::MAX;
                let mut last = i64::MIN;
                for piece in group {
                    if let Some((lo, hi)) = piece.span {
                        first = first.min(lo);
                        last = last.max(hi);
                        orders.insert(piece.order, Source::new(&query, piece));
                    }
                }
                let mut width = 4 * 3_600_000;
                while first <= last {
                    let end = last.min(first.saturating_add(width - 1));
                    let rows = match query
                        .merge(orders.keys().copied(), first, end, 250_000, &spans)
                        .await
                    {
                        Err(TsQueryError::TooManyRows { .. }) if width > 1 => {
                            width /= 2;
                            continue;
                        }
                        result => result?,
                    };
                    for (time, (order, values)) in rows {
                        builder.sample(&orders[&order], time, values[0])?;
                    }
                    if end == last {
                        break;
                    }
                    first = end + 1;
                }
            }
        }
        builder.finish(running_values)
    }
}

struct Source {
    period: i64,
    integer: bool,
    gaps: Vec<(i64, i64, usize)>,
}

impl Source {
    fn new(query: &Query<'_>, piece: &Piece<'_>) -> Self {
        let integer = matches!(
            piece.data_types[0].as_deref(),
            Some("bit" | "i16" | "u16" | "i32" | "u32" | "i64" | "u64")
        );
        Self {
            period: piece.period_ms,
            integer,
            gaps: query.hiding_ranges(piece.order),
        }
    }
}

struct Sample {
    time: i64,
    period: i64,
    value: f64,
    integer: bool,
    cut: i64,
}

struct Builder {
    from_ms: i64,
    to_ms: i64,
    intervals: Vec<StateInterval>,
    pending: Option<Sample>,
}

impl Builder {
    fn sample(
        &mut self,
        source: &Source,
        time: i64,
        value: Option<f64>,
    ) -> Result<(), TsQueryError> {
        self.flush(Some(time))?;
        if let Some(value) = value {
            // 後の元が読めない範囲に入ったら古い値を見せない。
            let cut = source
                .gaps
                .iter()
                .filter(|(_, end, _)| *end > time)
                .map(|(start, _, _)| *start)
                .min()
                .unwrap_or(i64::MAX);
            self.pending = Some(Sample {
                time,
                period: source.period,
                integer: source.integer,
                value,
                cut,
            });
        }
        Ok(())
    }

    fn flush(&mut self, next: Option<i64>) -> Result<(), TsQueryError> {
        let Some(s) = self.pending.take() else {
            return Ok(());
        };
        let start = s.time.max(self.from_ms);
        let end = next
            .filter(|&time| (i128::from(time) - i128::from(s.time)) * 2 < i128::from(s.period) * 3)
            .unwrap_or_else(|| s.time.saturating_add(s.period))
            .min(self.to_ms)
            .min(s.cut);
        if start >= end {
            return Ok(());
        }
        // 余白にあるだけの旧型で断らない。f64 で隣の整数と区別できない値も丸めない。
        if !s.integer || s.value.fract() != 0.0 || s.value.abs() > 9_007_199_254_740_991.0 {
            return Err(TsQueryError::InvalidInput(
                "状態には正確に表せる bit・整数の記録が必要です".into(),
            ));
        }
        self.push(start, None)?;
        self.push(end, Some(s.value as i64))
    }

    fn push(&mut self, end: i64, value: Option<i64>) -> Result<(), TsQueryError> {
        let start = self.intervals.last().map_or(self.from_ms, |i| i.to_ms);
        if start >= end {
            return Ok(());
        }
        if let Some(last) = self.intervals.last_mut().filter(|last| last.value == value) {
            last.to_ms = end;
            last.duration_ms = end - last.from_ms;
        } else {
            if self.intervals.len() >= MAX_INTERVALS {
                return Err(TsQueryError::InvalidInput(
                    "状態が 10 万区間を超えます。期間を狭めてください".into(),
                ));
            }
            self.intervals.push(StateInterval {
                from_ms: start,
                to_ms: end,
                value,
                duration_ms: end - start,
            });
        }
        Ok(())
    }

    fn finish(mut self, running_values: &[i64]) -> Result<StateIntervals, TsQueryError> {
        self.flush(None)?;
        self.push(self.to_ms, None)?;
        let mut durations = BTreeMap::new();
        let mut unknown_ms = 0;
        for interval in &self.intervals {
            if let Some(value) = interval.value {
                *durations.entry(value).or_insert(0_i64) += interval.duration_ms;
            } else {
                unknown_ms += interval.duration_ms;
            }
        }
        let running: BTreeSet<_> = running_values.iter().copied().collect();
        let mut running_ms = 0;
        let totals = durations
            .into_iter()
            .map(|(value, duration_ms)| {
                if running.contains(&value) {
                    running_ms += duration_ms;
                }
                StateTotal { value, duration_ms }
            })
            .collect();
        Ok(StateIntervals {
            from_ms: self.from_ms,
            to_ms: self.to_ms,
            intervals: self.intervals,
            totals,
            running_ms,
            stopped_ms: self.to_ms - self.from_ms - running_ms - unknown_ms,
            unknown_ms,
        })
    }
}

// 単独の元は、SQLite のページまたは Parquet のバッチから順に区間へ畳む。
// 100ms の 1 日（864,000 行）でも生の行の一覧は作らない。
impl<'a> Query<'a> {
    async fn stream_state(
        &self,
        piece: &Piece<'a>,
        mut builder: Builder,
    ) -> Result<Builder, TsQueryError> {
        let Some(span) = piece.span else {
            return Ok(builder);
        };
        let meta = Source::new(self, piece);
        let budget = self.budgets.stream;
        match &piece.kind {
            PieceKind::Tstore(index) => {
                let source = &self.sources[*index];
                let reader = open_tstore_source(self.place, source).await?;
                let matching = reader.group(self.group_key).is_some_and(|g| {
                    i64::from(g.period_ms) == piece.period_ms
                        && g.columns
                            .iter()
                            .find(|c| c.tag_key == self.tag_keys[0])
                            .map(|c| c.data_type.as_str())
                            == piece.data_types[0].as_deref()
                });
                if !matching {
                    reader.close().await;
                    return Err(TsQueryError::IncompatibleFile {
                        path: source.info.path.clone(),
                        message: "記録周期または型が読み分けの後で変わりました".into(),
                    });
                }
                let result = visit_file_rows(
                    &reader,
                    self.group_key,
                    self.tag_keys,
                    span,
                    budget,
                    &mut |time, values| builder.sample(&meta, time, values[0]),
                )
                .await;
                reader.close().await;
                result?;
                Ok(builder)
            }
            PieceKind::Archive { found, entry } => {
                let dir = Arc::clone(&found.dir);
                let source = found.checked.manifest().source.clone();
                let entry = entry.clone();
                let tags = self.tag_keys.to_vec();
                let path = dir.display_path().join(&entry.path);
                let error = |message| TsQueryError::Archive {
                    path: path.clone(),
                    message,
                };
                let (result, builder) = tokio::task::spawn_blocking(move || {
                    let mut failure = None;
                    let stop = std::cell::Cell::new(false);
                    let result = visit_raw_tags(
                        &*dir,
                        &source,
                        &entry,
                        &[(span.0, span.1.saturating_add(1))],
                        &tags,
                        budget,
                        &|| stop.get(),
                        &mut |time, values| {
                            if let Err(err) = builder.sample(&meta, time, values[0]) {
                                failure = Some(err);
                                stop.set(true);
                            }
                        },
                    );
                    match failure {
                        Some(err) => Err(err),
                        None => Ok((result, builder)),
                    }
                })
                .await
                .map_err(|err| TsQueryError::Storage(err.to_string()))??;
                match result.map_err(|err| error(err.to_string()))? {
                    RawVisit::Done { group } => {
                        self.check_verified(piece, i64::from(group.period_ms), &group.columns)
                            .map_err(error)?;
                        if group
                            .columns
                            .iter()
                            .find(|c| c.tag_key == self.tag_keys[0])
                            .map(|c| c.data_type.as_str())
                            != piece.data_types[0].as_deref()
                        {
                            return Err(error("記録の型が読み分けの後で変わりました".into()));
                        }
                        Ok(builder)
                    }
                    RawVisit::OverBudget => Err(TsQueryError::TooManyValues { max: budget }),
                    RawVisit::Stopped => Err(error("読み込みが止まりました".into())),
                }
            }
        }
    }
}
