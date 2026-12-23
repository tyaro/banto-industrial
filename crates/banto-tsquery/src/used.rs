//! 帳票の読みが実際に使った元の記録と、その記録を今の読み分けと比べる口（#1232 段 4a、
//! docs/chronogazer/report-design.md §7.3・§7.4、historian-archive-design.md §6・§7）。
//!
//! ## 何を記録するか
//!
//! [`crate::RowsSession`] を通した全部の窓（主の窓・リングカウンタのさかのぼりの 1 日ずつの窓）
//! で、**その窓で実際に作った読み分け**（`Routing::routes`、`banto_tarchive::route_sources`）が
//! 返し、求めたグループの読みに掛かった元を集める（[`UsedSources`]）。セッションの写し
//! （`LoadCache`）からではなく、読みが組み立てた元の一覧（2 段目の `Query::collect_pieces` の元、
//! 読み分けの `find_gaps` の読めない元）から取る。元ごとに:
//!
//! - 名前（`YYYYMMDD-NNN`）・ファイルの id・`created_at_ms`（読めない印だけで知った元は無い）。
//! - 読み先（[`SourceRead`]）: tstore なら今の `data_version`、2 段目なら印の元の版と世代、
//!   読めない元（欠測の元・読めない印だけの元）は [`SourceRead::Unreadable`]。
//! - その窓のどのグループの読みに掛かったか。
//!
//! 窓（`[start_ms, end_ms)`）ごとに、その窓で求めたグループの鍵も持つ（比べ直しで「記録に無い元が
//! 加わった」を見るため。そのグループに元が 1 つも無かった窓も残す）。並びは窓の範囲の昇順、
//! 窓の中の元は名前・id の昇順、鍵は昇順（保存して比べても差が出ない）。同じセッションで同じ
//! 窓を何度読んでも、グループの鍵と元を合わせた 1 つの窓にする（セッションの中では同じ窓は
//! 同じ読み分けなので、同じ元の読み先が食い違うことはない）。
//!
//! 値を読まずに元だけを記録する窓もある（[`crate::RowsSession::record_sources`]、#1628）。元の選び方は
//! 比べ直しと同じ（`list_sources`）なので、普通の窓と区別せずに比べられる。
//!
//! 補正の集計（historian ③b-2）はまだ読みに配線されていないので記録しない。配線するときは
//! [`SourceRead`] に補正の印の世代と記録した元を足す（[`SourceRead`] は `tier` で区別する
//! タグ付きの形なので、種類を足しても今の記録は読める）。
//!
//! ## 比べる口（[`crate::TsQuery::check_used_sources`]）
//!
//! 記録の窓ごとに、**その場で新しく**元を集め直し（`archive_raw::load`。セッションの写しは使わない）、
//! 読み分けをやり直し、記録したグループごとに同じ規則（`Query::used_orders` と `find_gaps`。
//! 2 段目の Parquet は開かない）で今の元の一覧を作って比べる。理由（[`ChangeReason`]）:
//!
//! - 記録に無い元が加わった（[`ChangeReason::Added`]）。
//! - 記録した元が今は期間の読みに出ない（[`ChangeReason::Vanished`]。tstore も印も無くなった）。
//! - 記録した元が今は読めない（[`ChangeReason::Unreadable`]。印が読めない・成果物が欠けた等で欠測）。
//! - 記録では読めなかった元が今は読める（[`ChangeReason::NowReadable`]）。
//! - 記録では 2 段目だったのに今は tstore から読む（[`ChangeReason::NowTstore`]。印が無効になった:
//!   時計の戻りで版が変わった・成果物が欠けた）。
//! - 版が違う（[`ChangeReason::VersionChanged`]）。tstore の `data_version` と印の
//!   `SourceVersion::DataVersion` は同じ版の数として比べる（記録が tstore、今が同じ版の 2 段目なら
//!   違いではない）。
//! - 世代が違う（[`ChangeReason::GenerationChanged`]。版は同じで 2 段目どうし）。
//! - 掛かるグループが違う（[`ChangeReason::GroupsChanged`]）。
//!
//! **元が消えても**（tstore の保持の削除・古い世代の掃除）、読み分けが同じ版の同じ世代の 2 段目を
//! 返すなら違いにしない（読み分けは tstore が消えた後も一番新しい世代の印の版で決まる。
//! `banto_tarchive::valid_manifest`）。
//!
//! 確かめるのは読み分けと同じ「一覧のファイルがあり大きさが合う」までで、成果物の SHA-256 は
//! 比べ直しでは確かめない（中身だけ壊れた成果物は、帳票を作り直すときの読みが誤りにする）。
//!
//! ## 締め残しの判定の材料（[`UsedSources::all_from_archive`]）
//!
//! 記録の全部の元が有効な印つきで 2 段目から読めた（tstore から読んだ元・読めない元が無い）か。
//! この条件のとき、その計算の値は印で固定された 2 段目（印の一覧の成果物。大きさと SHA-256 を
//! 確かめて読む）だけから作られているので、セッションの鮮度の話（[`mod@crate::rows`] の
//! 「セッションと鮮度」: tstore へ回した元はその後の書き足しも読む・元によって更新の見え方が
//! 違いうる）は及ばない。後から元が変われば、比べる口がそれを理由として返す。

use std::collections::BTreeMap;
use std::sync::Arc;

use banto_tarchive::{ArchiveDir, SourceRoute, SourceVersion, Tier};
use banto_tstore::DataPlace;
use serde::{Deserialize, Serialize};

use crate::archive_decimate::{Budgets, Query};
use crate::archive_raw::{self, find_gaps, FoundManifests, Gap, LoadCache, Routing, TstoreSource};
use crate::error::TsQueryError;
use crate::types::RowRange;

/// 帳票の 1 回の計算が実際に使った元（モジュール冒頭「何を記録するか」）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UsedSources {
    /// 窓の範囲の昇順。
    pub windows: Vec<UsedWindow>,
}

/// 1 つの窓の読みが使った元。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UsedWindow {
    /// 窓 `[start_ms, end_ms)`（UTC の epoch ms、どちらも分にそろう。正時とは限らない。#1628）。
    pub start_ms: i64,
    pub end_ms: i64,
    /// この窓で求めたグループの鍵（昇順・重複なし）。
    pub group_keys: Vec<String>,
    /// 名前・id の昇順。
    pub sources: Vec<UsedSource>,
}

/// 窓の読みに掛かった元 1 つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UsedSource {
    /// tstore のファイル名から拡張子を除いた `YYYYMMDD-NNN`。
    pub name: String,
    /// tstore の `file_id`（id の無い古い元は `None`）。名前と id で同じ元かを決める。
    pub file_id: Option<String>,
    /// `tstore_meta.created_at_ms`。読めない印だけで知った元は `None`。
    pub created_at_ms: Option<i64>,
    /// この窓のどのグループの読みに掛かったか（昇順）。
    pub group_keys: Vec<String>,
    pub read: SourceRead,
}

/// 元 1 つをどこから読んだか。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "tier", rename_all = "camelCase", deny_unknown_fields)]
pub enum SourceRead {
    /// 1 段目（tstore の SQLite）。読み分けの時の `data_version`（版の数の無い古いファイルは `None`）。
    #[serde(rename_all = "camelCase")]
    Tstore { data_version: Option<i64> },
    /// 2 段目（有効な完了の印の成果物）。印の元の版と世代。
    #[serde(rename_all = "camelCase")]
    Archive {
        source_version: SourceVersion,
        generation: u32,
    },
    /// 読めない元（欠測の元、読めない印だけの元）。
    Unreadable,
}

/// 記録と今の読み分けの違い 1 つ（[`crate::TsQuery::check_used_sources`]）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceChange {
    /// 記録の窓。
    pub start_ms: i64,
    pub end_ms: i64,
    /// 元の名前と id。
    pub name: String,
    pub file_id: Option<String>,
    pub reason: ChangeReason,
}

/// 違いの理由（モジュール冒頭「比べる口」）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum ChangeReason {
    /// 記録に無い元が期間に加わった。
    Added { current: SourceRead },
    /// 記録した元が今は期間の読みに出ない。
    Vanished { recorded: SourceRead },
    /// 記録した元が今は読めない。
    Unreadable { recorded: SourceRead },
    /// 記録では読めなかった元が今は読める。
    NowReadable { current: SourceRead },
    /// 記録では 2 段目だったのに今は tstore から読む（印が無効になった）。
    NowTstore {
        recorded: SourceRead,
        current: SourceRead,
    },
    /// 版が違う。
    VersionChanged {
        recorded: SourceRead,
        current: SourceRead,
    },
    /// 版は同じで、2 段目の世代が違う。
    GenerationChanged { recorded: u32, current: u32 },
    /// 掛かるグループが違う。
    #[serde(rename_all = "camelCase")]
    GroupsChanged {
        recorded: Vec<String>,
        current: Vec<String>,
    },
}

impl UsedSources {
    /// 全部の元が有効な印つきで 2 段目から読めたか（モジュール冒頭「締め残しの判定の材料」）。
    /// 窓が 1 つも無い記録（何も読んでいない）は偽。
    pub fn all_from_archive(&self) -> bool {
        !self.windows.is_empty()
            && self.windows.iter().all(|w| {
                w.sources
                    .iter()
                    .all(|s| matches!(s.read, SourceRead::Archive { .. }))
            })
    }
}

/// [`crate::RowsSession`] の中で、窓ごとに使った元を集める。
#[derive(Default)]
pub(crate) struct UsedRecorder {
    windows: std::sync::Mutex<BTreeMap<(i64, i64), UsedWindow>>,
}

impl UsedRecorder {
    /// 窓 `[start_ms, end_ms)` の読みが `group_keys` で使った元を足す。
    pub(crate) fn record(
        &self,
        start_ms: i64,
        end_ms: i64,
        group_keys: &[String],
        sources: Vec<UsedSource>,
    ) {
        let mut windows = self
            .windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let window = windows
            .entry((start_ms, end_ms))
            .or_insert_with(|| UsedWindow {
                start_ms,
                end_ms,
                group_keys: Vec::new(),
                sources: Vec::new(),
            });
        window.group_keys.extend(group_keys.iter().cloned());
        window.group_keys.sort();
        window.group_keys.dedup();
        for source in sources {
            match window
                .sources
                .iter_mut()
                .find(|s| s.name == source.name && s.file_id == source.file_id)
            {
                Some(known) => {
                    // 同じセッションの同じ窓は同じ読み分けなので、読み先は同じ。
                    debug_assert_eq!(known.read, source.read);
                    known.group_keys.extend(source.group_keys);
                    known.group_keys.sort();
                    known.group_keys.dedup();
                }
                None => window.sources.push(source),
            }
        }
        window
            .sources
            .sort_by(|a, b| (&a.name, &a.file_id).cmp(&(&b.name, &b.file_id)));
    }

    pub(crate) fn snapshot(&self) -> UsedSources {
        let windows = self
            .windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        UsedSources {
            windows: windows.values().cloned().collect(),
        }
    }
}

/// 1 つのグループの読みに掛かった元: 読んだ元の `routes` の番号と、読めない元。
pub(crate) struct GroupUse<'g> {
    pub(crate) group_key: &'g str,
    pub(crate) orders: Vec<usize>,
    pub(crate) gaps: &'g [Gap],
}

/// 窓の元の一覧（名前・id の昇順。モジュール冒頭）。
pub(crate) fn window_sources(routes: &[SourceRoute<'_>], uses: &[GroupUse<'_>]) -> Vec<UsedSource> {
    let mut map: BTreeMap<(String, Option<String>), UsedSource> = BTreeMap::new();
    let mut add = |name: &str,
                   file_id: Option<&str>,
                   created_at_ms: Option<i64>,
                   group_key: &str,
                   read: SourceRead| {
        let entry = map
            .entry((name.to_string(), file_id.map(str::to_string)))
            .or_insert_with(|| UsedSource {
                name: name.to_string(),
                file_id: file_id.map(str::to_string),
                created_at_ms,
                group_keys: Vec::new(),
                read,
            });
        if !entry.group_keys.iter().any(|g| g == group_key) {
            entry.group_keys.push(group_key.to_string());
            entry.group_keys.sort();
        }
    };
    for group in uses {
        for &order in &group.orders {
            let route = &routes[order];
            let read = match route.tier {
                Tier::Tstore => SourceRead::Tstore {
                    data_version: route.tstore.and_then(|t| t.data_version),
                },
                Tier::Archive(checked) => SourceRead::Archive {
                    source_version: checked.manifest().source_version.clone(),
                    generation: checked.manifest().generation,
                },
                Tier::Missing => SourceRead::Unreadable,
            };
            let source = route.source;
            add(
                source.stem(),
                source.file_id(),
                Some(source.created_at_ms()),
                group.group_key,
                read,
            );
        }
        for gap in group.gaps {
            let created_at_ms = gap.order.map(|order| routes[order].source.created_at_ms());
            add(
                &gap.stem,
                gap.file_id.as_deref(),
                created_at_ms,
                group.group_key,
                SourceRead::Unreadable,
            );
        }
    }
    map.into_values().collect()
}

/// [`crate::TsQuery::check_used_sources`]（モジュール冒頭「比べる口」）。
pub(crate) async fn check(
    place: &DataPlace,
    root: &Arc<dyn ArchiveDir>,
    used: &UsedSources,
) -> Result<Vec<SourceChange>, TsQueryError> {
    let mut changes = Vec::new();
    for window in &used.windows {
        let current = current_sources(place, root, window).await?;
        compare_window(window, &current, &mut changes);
    }
    Ok(changes)
}

/// 窓の今の元の一覧（新しく集め直す。記録と同じ規則）。
async fn current_sources(
    place: &DataPlace,
    root: &Arc<dyn ArchiveDir>,
    window: &UsedWindow,
) -> Result<Vec<UsedSource>, TsQueryError> {
    let (from_ms, to_ms) = (window.start_ms, window.end_ms - 1);
    let (sources, markers) = archive_raw::load(place, root, from_ms, to_ms).await?;
    list_sources(
        place,
        &sources,
        &markers,
        &window.group_keys,
        from_ms,
        to_ms,
    )
    .await
}

/// [`crate::RowsSession::record_sources`]: 窓 `[start_ms, end_ms)` の元を、値を読まずに記録する。
pub(crate) async fn record_sources(
    place: &DataPlace,
    root: &Arc<dyn ArchiveDir>,
    loads: &LoadCache,
    used: &UsedRecorder,
    group_keys: &[String],
    start_ms: i64,
    end_ms: i64,
) -> Result<(), TsQueryError> {
    crate::rows::check_input(group_keys, &[], &[RowRange { start_ms, end_ms }], 0)?;
    let (from_ms, to_ms) = (start_ms, end_ms - 1);
    let loaded = loads.load(place, root, from_ms, to_ms).await?;
    let sources = list_sources(
        place,
        &loaded.sources,
        &loaded.markers,
        group_keys,
        from_ms,
        to_ms,
    )
    .await?;
    used.record(start_ms, end_ms, group_keys, sources);
    Ok(())
}

/// 集めた元を読み分け、`[from_ms, to_ms]` の `group_keys` の読みに掛かる元の一覧を作る。値は
/// 読まない（2 段目の Parquet は開かない）。
async fn list_sources(
    place: &DataPlace,
    sources: &[TstoreSource],
    markers: &FoundManifests,
    group_keys: &[String],
    from_ms: i64,
    to_ms: i64,
) -> Result<Vec<UsedSource>, TsQueryError> {
    let routing = Routing::new(sources, markers);
    let routes = routing.routes(markers);
    let gaps: Vec<Vec<Gap>> = group_keys
        .iter()
        .map(|g| find_gaps(&routes, markers, g, from_ms, to_ms))
        .collect();
    let mut uses = Vec::with_capacity(group_keys.len());
    for (group_key, gaps) in group_keys.iter().zip(&gaps) {
        let query = Query {
            place,
            sources,
            markers,
            routing: &routing,
            routes: &routes,
            gaps: &[],
            group_key,
            tag_keys: &[],
            from_ms,
            to_ms,
            budgets: Budgets::default(),
        };
        uses.push(GroupUse {
            group_key,
            orders: query.used_orders().await?,
            gaps,
        });
    }
    Ok(window_sources(&routes, &uses))
}

/// 記録した窓 1 つと今の一覧を比べる（モジュール冒頭「比べる口」）。
fn compare_window(window: &UsedWindow, current: &[UsedSource], out: &mut Vec<SourceChange>) {
    let key = |s: &UsedSource| (s.name.clone(), s.file_id.clone());
    let recorded: BTreeMap<_, &UsedSource> = window.sources.iter().map(|s| (key(s), s)).collect();
    let now: BTreeMap<_, &UsedSource> = current.iter().map(|s| (key(s), s)).collect();
    let mut keys: Vec<&(String, Option<String>)> = recorded.keys().chain(now.keys()).collect();
    keys.sort();
    keys.dedup();
    for k in keys {
        let mut push = |reason: ChangeReason| {
            out.push(SourceChange {
                start_ms: window.start_ms,
                end_ms: window.end_ms,
                name: k.0.clone(),
                file_id: k.1.clone(),
                reason,
            })
        };
        match (recorded.get(k), now.get(k)) {
            (None, Some(c)) => push(ChangeReason::Added {
                current: c.read.clone(),
            }),
            (Some(r), None) => push(ChangeReason::Vanished {
                recorded: r.read.clone(),
            }),
            (Some(r), Some(c)) => {
                if let Some(reason) = read_change(&r.read, &c.read) {
                    push(reason);
                }
                if r.group_keys != c.group_keys {
                    push(ChangeReason::GroupsChanged {
                        recorded: r.group_keys.clone(),
                        current: c.group_keys.clone(),
                    });
                }
            }
            (None, None) => {}
        }
    }
}

/// 同じ元の記録と今の読み先の違い。
fn read_change(recorded: &SourceRead, current: &SourceRead) -> Option<ChangeReason> {
    use SourceRead::{Archive, Tstore, Unreadable};
    let both = || (recorded.clone(), current.clone());
    match (recorded, current) {
        (Unreadable, Unreadable) => None,
        (_, Unreadable) => Some(ChangeReason::Unreadable {
            recorded: recorded.clone(),
        }),
        (Unreadable, _) => Some(ChangeReason::NowReadable {
            current: current.clone(),
        }),
        (Archive { .. }, Tstore { .. }) => {
            let (recorded, current) = both();
            Some(ChangeReason::NowTstore { recorded, current })
        }
        (
            Archive {
                generation: recorded_generation,
                ..
            },
            Archive {
                generation: current_generation,
                ..
            },
        ) if version_of(recorded) == version_of(current) => {
            (recorded_generation != current_generation).then_some(ChangeReason::GenerationChanged {
                recorded: *recorded_generation,
                current: *current_generation,
            })
        }
        _ if version_of(recorded) == version_of(current) => None,
        _ => {
            let (recorded, current) = both();
            Some(ChangeReason::VersionChanged { recorded, current })
        }
    }
}

/// 比べるための版（tstore の `data_version` と印の `DataVersion` は同じ数）。
fn version_of(read: &SourceRead) -> Option<SourceVersion> {
    match read {
        SourceRead::Tstore { data_version } => data_version.map(SourceVersion::DataVersion),
        SourceRead::Archive { source_version, .. } => Some(source_version.clone()),
        SourceRead::Unreadable => None,
    }
}
