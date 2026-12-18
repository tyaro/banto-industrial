//! [`crate::TsQuery::read_range`]'s second-tier path (#1306 読み出し ①,
//! docs/historian/historian-archive-design.md §6 / §12): used only when the
//! handle was given an archive root ([`crate::TsQuery::with_archive`]);
//! without one, `read_range` stays the plain tstore concatenation in
//! [`crate::raw`].
//!
//! ## Sources
//!
//! A *source* is one tstore file, identified by file name **and** file id
//! (`banto_tarchive::SourceRef`). They are gathered from two places over the
//! same date window - [`banto_tstore::candidate_date_range`], the definition
//! `candidate_files` already uses (never a separately computed window):
//!
//! - the candidate tstore files (opened briefly; `file_id`/`created_at_ms`/current
//!   `data_version` become a `banto_tarchive::TstoreFile`; an `Uninitialized`
//!   file is skipped exactly as in [`crate::raw`]). An old file without a
//!   version counter gets no `content_hash`, so a manifest for it is never
//!   "current" and the file is read from tstore;
//! - the completion markers under `<root>/archive/<YYYY>/<MM>` whose name's
//!   date falls in that window. A readable marker is checked with
//!   `CheckedManifest::check(.., None)` (every listed file present at its
//!   recorded size); a final-named marker that cannot be read/accepted is kept
//!   by name only (`parse_manifest_file_name`) as "unreadable".
//!
//! `banto_tarchive::route_sources` then decides per source: **Tstore** (read
//! the SQLite file as [`crate::raw`] does), **Archive** (read that marker's raw
//! Parquet entry for `group_key`, size and SHA-256 checked before reading -
//! `banto_tarchive::read_raw_tags`, only the requested tags' columns) or
//! **Missing** (contributes nothing: a gap).
//!
//! ## Gaps that would hide a newer value
//!
//! A gap must not let an older value pass for the newest one (#1449, owner's
//! review 2026-12-07): if a source with nothing readable would have won a
//! `ptime` (it was written later), the row an earlier source gives for that
//! `ptime` is not the right value, and the read is a
//! [`TsQueryError::Archive`] error instead. Only such rows are an error; a
//! range the gap cannot touch reads as usual. A gap that hides nothing is not
//! an error either, but it is returned in [`RawRange::gaps`] (owner's review of
//! #1450, 2026-12-07) so a caller that promises complete output (the period
//! CSV) can refuse it; "no record at all" leaves `gaps` empty.
//!
//! - A **Missing** source's span is its newest-generation readable marker's
//!   `ptime` span of `group_key` (the group absent there = no rows, no
//!   effect). If its newest generation is an unreadable marker, the span is
//!   unknown and is estimated from the name's date ([`estimated_span`], the
//!   same span as ChronoGazer's correction pass). A row inside it from a
//!   source written **before** it is an error; a later source's row wins over
//!   it anyway.
//! - A source with **only unreadable markers** (no tstore file and no readable
//!   marker of the same name and id) is not in `route_sources`' list at all,
//!   and its write order is unknown: a row of **any** source inside its
//!   estimated span is an error.
//!
//! ## Overlapping sources
//!
//! Sources normally never overlap in time, but they can (clock changes, a
//! file re-created under the same name - §7). For one `ptime`, the row of the
//! source written later (`route_sources`' order, `cmp_write_order`) is used
//! **as a whole** - its NULLs are not filled from an earlier source (same
//! promise as `banto_tarchive::merge_rows`). The result is ascending by
//! `ptime`; for non-overlapping sources it is exactly the plain concatenation.
//!
//! ## Units
//!
//! [`RawRange::unit_spans`] (`crate::units`): for each tag, the spans of the
//! stored unit of the sources whose rows give it a value in the result (a
//! Tstore source's `tstore_columns.unit`, an Archive source's Parquet column
//! metadata), by the rows' `ptime`. A row that lost to a later source's row
//! does not count. A unit that changes inside the range is not an error
//! (#1306, owner decision 2026-12-07): the values are returned as stored.
//!
//! ## Row limit
//!
//! `max_rows` keeps its meaning: the number of result rows (after resolving
//! overlaps). Every source's own fetch is capped at `max_rows + 1` rows (a
//! single source above `max_rows` already makes the result exceed it, since
//! the result holds every distinct `ptime`), and the merged map is checked
//! after each source, so memory stays within about twice the limit.
//!
//! ## Versions are read once, files are not kept open
//!
//! Each candidate tstore file is opened one at a time to take its id and
//! `data_version`, and closed at once; a source routed to **Tstore** is
//! re-opened only for its own turn and closed right after reading (never more
//! than one open, however many files the range covers). Its `data_version` is
//! thus read once when routing, not in the same transaction as its rows, and
//! the gap is wider than if the files were kept open: a file edited between
//! the two is read from whichever tier the version at routing time selected
//! (closed days are not normally written to - accepted). A file whose id
//! changed in between (replaced), or that is `Uninitialized` on its re-open
//! although it was initialized when routing, is an `IncompatibleFile` error.
//!
//! ## Range ends
//!
//! The Parquet reader takes half-open `[start, end)` ranges; the inclusive
//! `[from_ms, to_ms]` (first clipped to the marker's `ptime` span of the
//! group) becomes `[start, end + 1)`, held at `i64::MAX` when `end` is
//! `i64::MAX`. That drops only a `ptime == i64::MAX` row, which tstore never
//! accepts (its file-name dates end at year 9999 -
//! [`banto_tstore::ptime_is_findable_in`]).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use banto_tarchive::naming::{self, ManifestName, ARCHIVE_DIR};
use banto_tarchive::{
    read_manifest, read_raw_tags, route_sources, ArchiveDir, ArtifactKind, CheckError,
    CheckedManifest, DirProbe, RawRead, SourceRef, SourceRoute, Tier, TstoreFile,
};
use banto_tstore::{
    candidate_date_range, DataFileInfo, DataPlace, LocalDate, TsReader, TstoreError,
};

use crate::error::TsQueryError;
use crate::files::candidate_files;
use crate::plan::file_name;
use crate::raw::{read_file, DEFAULT_MAX_RAW_ROWS};
use crate::types::{RawGap, RawRange, RawRow};
use crate::units::{units_of, SpanBuilder};

/// A readable marker and the `<YYYY>/<MM>` folder it was found in (its
/// artifacts are read from the same folder).
pub(crate) struct FoundManifest {
    pub(crate) checked: CheckedManifest,
    pub(crate) dir: Arc<dyn ArchiveDir>,
}

/// Every marker in the date window: readable ones, and final-named ones that
/// could not be read/accepted (by name only).
#[derive(Default)]
pub(crate) struct FoundManifests {
    pub(crate) found: Vec<FoundManifest>,
    pub(crate) unreadable: Vec<ManifestName>,
    /// The path of each `unreadable` marker (same order), for error messages.
    unreadable_paths: Vec<PathBuf>,
}

pub(crate) async fn read_range(
    place: &DataPlace,
    root: &Arc<dyn ArchiveDir>,
    group_key: &str,
    tag_keys: &[String],
    from_ms: i64,
    to_ms: i64,
    max_rows: Option<usize>,
) -> Result<RawRange, TsQueryError> {
    if from_ms > to_ms {
        return Err(TsQueryError::InvalidInput(format!(
            "from_ms ({from_ms}) は to_ms ({to_ms}) 以下である必要があります"
        )));
    }
    let max_rows = max_rows.unwrap_or(DEFAULT_MAX_RAW_ROWS);

    let (sources, markers) = load(place, root, from_ms, to_ms).await?;
    read_routed(
        place, &sources, &markers, group_key, tag_keys, from_ms, to_ms, max_rows,
    )
    .await
}

/// The sources of `[from_ms, to_ms]`: the candidate tstore files and the
/// markers of the same date window (module doc "Sources").
pub(crate) async fn load(
    place: &DataPlace,
    root: &Arc<dyn ArchiveDir>,
    from_ms: i64,
    to_ms: i64,
) -> Result<(Vec<TstoreSource>, FoundManifests), TsQueryError> {
    let sources = list_tstore_files(place, from_ms, to_ms).await?;
    let (from_date, to_date) = candidate_date_range(from_ms, to_ms);
    let markers = {
        let root = Arc::clone(root);
        tokio::task::spawn_blocking(move || find_manifests(&*root, from_date, to_date))
            .await
            .map_err(|err| TsQueryError::Storage(err.to_string()))??
    };
    Ok((sources, markers))
}

/// One [`load`]'s result, shared by every read of the same range in one
/// [`LoadCache`].
pub(crate) struct Loaded {
    pub(crate) sources: Vec<TstoreSource>,
    pub(crate) markers: FoundManifests,
}

/// [`load`]'s results by **exact** range `(from_ms, to_ms)`, for the lifetime
/// of one [`crate::RowsSession`] (#1232: one report computation calls
/// `read_rows` once per set of candidate groups, over the same windows). A
/// range is loaded once and its result reused only for the very same range -
/// never a wider range's result for a narrower one. Nothing here outlives the
/// session (no keys by file size or time: the session is the freshness
/// boundary - [`mod@crate::rows`] "セッションと鮮度").
#[derive(Default)]
pub(crate) struct LoadCache {
    loaded: std::sync::Mutex<std::collections::HashMap<(i64, i64), Arc<Loaded>>>,
    /// How many times [`load`] actually ran (`RowsSession::loads`).
    loads: std::sync::atomic::AtomicUsize,
}

impl LoadCache {
    /// The sources of `[from_ms, to_ms]` - loaded on the first call for this
    /// exact range, the same `Arc` afterwards. Two concurrent first calls may
    /// both load; the first stored result is kept and returned to both later.
    pub(crate) async fn load(
        &self,
        place: &DataPlace,
        root: &Arc<dyn ArchiveDir>,
        from_ms: i64,
        to_ms: i64,
    ) -> Result<Arc<Loaded>, TsQueryError> {
        let key = (from_ms, to_ms);
        if let Some(loaded) = self.lock().get(&key) {
            return Ok(Arc::clone(loaded));
        }
        let (sources, markers) = load(place, root, from_ms, to_ms).await?;
        self.loads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let loaded = Arc::new(Loaded { sources, markers });
        Ok(Arc::clone(self.lock().entry(key).or_insert(loaded)))
    }

    pub(crate) fn loads(&self) -> usize {
        self.loads.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn lock(
        &self,
    ) -> std::sync::MutexGuard<'_, std::collections::HashMap<(i64, i64), Arc<Loaded>>> {
        // A panic while holding the lock leaves only complete entries behind.
        self.loaded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// What `route_sources` routes over: every tstore file and readable marker
/// (the routes borrow from it - [`Self::routes`]).
pub(crate) struct Routing {
    tstore_files: Vec<TstoreFile>,
    checked: Vec<CheckedManifest>,
}

impl Routing {
    pub(crate) fn new(sources: &[TstoreSource], markers: &FoundManifests) -> Self {
        Self {
            tstore_files: sources.iter().map(|s| s.file.clone()).collect(),
            checked: markers.found.iter().map(|f| f.checked.clone()).collect(),
        }
    }

    /// `route_sources`' order: later-written sources come later.
    pub(crate) fn routes<'a>(&'a self, markers: &'a FoundManifests) -> Vec<SourceRoute<'a>> {
        route_sources(&self.tstore_files, &self.checked, &markers.unreadable)
    }

    /// The index (in the `sources` passed to [`Self::new`]) of a Tstore route.
    pub(crate) fn tstore_index(&self, route: &SourceRoute<'_>) -> usize {
        self.tstore_files
            .iter()
            .position(|f| route.tstore.is_some_and(|t| std::ptr::eq(f, t)))
            .expect("a Tstore route points at one of the passed files")
    }

    /// The index (in `markers.found`) of an Archive route's marker.
    pub(crate) fn archive_index(&self, manifest: &CheckedManifest) -> usize {
        self.checked
            .iter()
            .position(|c| std::ptr::eq(c, manifest))
            .expect("an Archive route points at one of the passed markers")
    }
}

/// Merged result rows: per `ptime`, the index (in `routes`) of the source the
/// row came from and its values.
pub(crate) type Merged = BTreeMap<i64, (usize, Vec<Option<f64>>)>;

/// A candidate tstore file as seen when routing. It is **not** kept open: the
/// file is re-opened only when its own turn to be read comes.
pub(crate) struct TstoreSource {
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    /// As listed (the second tier's decimation re-opens it with
    /// [`crate::plan::plan_routed_file`]).
    pub(crate) info: DataFileInfo,
    pub(crate) file: TstoreFile,
}

/// Look at every candidate tstore file one at a time (open, take its id and
/// version, close at once - also on an error), so at most one is open.
pub(crate) async fn list_tstore_files(
    place: &DataPlace,
    from_ms: i64,
    to_ms: i64,
) -> Result<Vec<TstoreSource>, TsQueryError> {
    let mut sources = Vec::new();
    for file in candidate_files(place, from_ms, to_ms)? {
        let name = file_name(&file)?;
        let incompatible = |message: String| TsQueryError::IncompatibleFile {
            path: file.path.clone(),
            message,
        };
        let reader = match TsReader::open_in(place, &name).await {
            Ok(reader) => reader,
            // Same as `raw::read_range`: not yet initialized = no rows.
            Err(TstoreError::Uninitialized(_)) => continue,
            Err(err) => return Err(incompatible(err.to_string())),
        };
        let identity = SourceRef::new(
            &name,
            reader.file_id().map(str::to_string),
            reader.created_at_ms(),
        );
        let version = reader.data_version().await;
        reader.close().await;
        let (source, data_version) = match (identity, version) {
            (Ok(source), Ok(version)) => (source, version),
            (Err(err), _) => return Err(incompatible(err.to_string())),
            (_, Err(err)) => return Err(incompatible(err.to_string())),
        };
        sources.push(TstoreSource {
            name,
            path: file.path.clone(),
            info: file.clone(),
            file: TstoreFile {
                source,
                data_version,
                // An old file without a version counter is read from tstore
                // (module doc): its current content hash is not computed.
                content_hash: None,
            },
        });
    }
    Ok(sources)
}

/// Re-open one tstore file for its turn, read it, and close it again (also on
/// an error). A different file id than when routing = replaced in between.
/// Also returns the requested tags' stored units in the file (`crate::units`).
pub(crate) async fn read_tstore_source(
    place: &DataPlace,
    source: &TstoreSource,
    group_key: &str,
    tag_keys: &[String],
    from_ms: i64,
    to_ms: i64,
    max_rows: usize,
) -> Result<(Vec<RawRow>, Vec<Option<String>>), TsQueryError> {
    let reader = open_tstore_source(place, source).await?;
    let mut rows = Vec::new();
    let result = read_file(
        &reader, group_key, tag_keys, from_ms, to_ms, max_rows, &mut rows,
    )
    .await
    .map(|units| (rows, units));
    reader.close().await;
    result
}

/// Re-open one routed tstore file (the caller closes it): a different file id
/// than when routing, or a file no longer initialized, = replaced in between
/// ([`TsQueryError::IncompatibleFile`]).
pub(crate) async fn open_tstore_source(
    place: &DataPlace,
    source: &TstoreSource,
) -> Result<TsReader, TsQueryError> {
    let incompatible = |message: String| TsQueryError::IncompatibleFile {
        path: source.path.clone(),
        message,
    };
    let reader = match TsReader::open_in(place, &source.name).await {
        Ok(reader) => reader,
        // It was initialized when routing: replaced in between (as a changed
        // id below), not "empty" - empty would let an earlier source's rows
        // show through.
        Err(TstoreError::Uninitialized(_)) => {
            return Err(incompatible(
                "ファイルが読み分けの後で差し替えられました".to_string(),
            ))
        }
        Err(err) => return Err(incompatible(err.to_string())),
    };
    if reader.file_id() != source.file.source.file_id() {
        reader.close().await;
        return Err(incompatible(
            "ファイルが読み分けの後で差し替えられました".to_string(),
        ));
    }
    Ok(reader)
}

/// Route every source and merge their rows (module doc).
#[allow(clippy::too_many_arguments)]
async fn read_routed(
    place: &DataPlace,
    sources: &[TstoreSource],
    markers: &FoundManifests,
    group_key: &str,
    tag_keys: &[String],
    from_ms: i64,
    to_ms: i64,
    max_rows: usize,
) -> Result<RawRange, TsQueryError> {
    let routing = Routing::new(sources, markers);
    let routes = routing.routes(markers);
    let gaps = find_gaps(&routes, markers, group_key, from_ms, to_ms);
    let (merged, source_units) = merge_routes(
        place,
        sources,
        markers,
        &routing,
        &routes,
        0..routes.len(),
        group_key,
        tag_keys,
        from_ms,
        to_ms,
        max_rows,
        None,
    )
    .await?;
    check_gaps(&gaps, &merged)?;

    // 値を出した行の元の単位だけを数える（後から書かれた元の行がまるごと勝つので、負けた行の
    // 元の単位は数えない）。行は時刻の昇順。
    let mut units = SpanBuilder::new(tag_keys.len());
    let mut rows = Vec::with_capacity(merged.len());
    for (ptime_ms, (order, values)) in merged {
        for (tag, value) in values.iter().enumerate() {
            if value.is_some() {
                units.push(tag, ptime_ms, source_units[order].get(tag).unwrap_or(&None));
            }
        }
        rows.push(RawRow { ptime_ms, values });
    }

    Ok(RawRange {
        tag_keys: tag_keys.to_vec(),
        rows,
        gaps: raw_gaps(&gaps),
        unit_spans: units.finish(),
    })
}

/// The rows of the routes at `orders` (ascending - a later source's whole
/// row replaces an earlier one's) in `[from_ms, to_ms]`, at most `max_rows`
/// merged rows (more is [`TsQueryError::TooManyRows`]). Missing routes add
/// nothing; gaps are the caller's ([`check_gaps`]).
///
/// `spans` (by order; `read_range` gives `None`): each source is read only
/// inside its `[first, last]` fixed when planning, a `None` entry = not read
/// (`crate::archive_decimate`'s fixed spans).
///
/// Also returns, by order, each read source's stored units of the requested
/// tags (`crate::units`; empty for a source not read).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn merge_routes(
    place: &DataPlace,
    sources: &[TstoreSource],
    markers: &FoundManifests,
    routing: &Routing,
    routes: &[SourceRoute<'_>],
    orders: impl IntoIterator<Item = usize>,
    group_key: &str,
    tag_keys: &[String],
    from_ms: i64,
    to_ms: i64,
    max_rows: usize,
    spans: Option<&[Option<(i64, i64)>]>,
) -> Result<(Merged, Vec<Vec<Option<String>>>), TsQueryError> {
    let mut merged = Merged::new();
    let mut units = vec![Vec::new(); routes.len()];
    for order in orders {
        let route = &routes[order];
        let (from_ms, to_ms) = match spans.map(|spans| spans[order]) {
            None => (from_ms, to_ms),
            Some(None) => continue,
            Some(Some((first, last))) => (from_ms.max(first), to_ms.min(last)),
        };
        if from_ms > to_ms {
            continue;
        }
        let (rows, source_units) = match route.tier {
            Tier::Missing => continue,
            Tier::Tstore => {
                let index = routing.tstore_index(route);
                read_tstore_source(
                    place,
                    &sources[index],
                    group_key,
                    tag_keys,
                    from_ms,
                    to_ms,
                    max_rows,
                )
                .await?
            }
            Tier::Archive(manifest) => {
                let index = routing.archive_index(manifest);
                read_archived(
                    &markers.found[index],
                    group_key,
                    tag_keys,
                    from_ms,
                    to_ms,
                    max_rows,
                )
                .await?
            }
        };
        units[order] = source_units;
        // Later sources come later: their whole row replaces an earlier one.
        for row in rows {
            merged.insert(row.ptime_ms, (order, row.values));
        }
        if merged.len() > max_rows {
            return Err(TsQueryError::TooManyRows {
                count: merged.len(),
                max: max_rows,
            });
        }
    }

    Ok((merged, units))
}

/// The public form of `gaps` ([`RawRange::gaps`]).
pub(crate) fn raw_gaps(gaps: &[Gap]) -> Vec<RawGap> {
    gaps.iter()
        .map(|gap| RawGap {
            start_ms: gap.start_ms,
            end_ms: gap.end_ms,
            source: gap.label.clone(),
        })
        .collect()
}

/// A source with nothing readable (module doc "Gaps that would hide a newer
/// value").
#[derive(Clone)]
pub(crate) struct Gap {
    /// Its index in `route_sources`' order; `None` = write order unknown (only
    /// unreadable markers), so every source's row in the span is affected.
    pub(crate) order: Option<usize>,
    /// The `ptime` span it may hold, half-open `[start_ms, end_ms)`.
    pub(crate) start_ms: i64,
    pub(crate) end_ms: i64,
    /// The source's name stem and id (the record of the sources a read used -
    /// [`mod@crate::used`]).
    pub(crate) stem: String,
    pub(crate) file_id: Option<String>,
    /// `<stem>`(id) for the message.
    label: String,
    /// The marker that decided the span (for the error's path).
    path: PathBuf,
}

impl Gap {
    /// Whether a result row at `ptime_ms` from the source at `order` should
    /// have been this source's value.
    pub(crate) fn hides(&self, ptime_ms: i64, order: usize) -> bool {
        self.start_ms <= ptime_ms
            && ptime_ms < self.end_ms
            && self.order.is_none_or(|gap| order < gap)
    }

    /// Whether `other` is the same source's gap over the same span.
    pub(crate) fn same_span(&self, other: &Gap) -> bool {
        self.order == other.order && self.start_ms == other.start_ms && self.end_ms == other.end_ms
    }
}

fn source_label(stem: &str, file_id: Option<&str>) -> String {
    format!("{stem}（id {}）", file_id.unwrap_or(naming::NO_ID))
}

/// Every gap that may touch `[from_ms, to_ms]` for `group_key`.
pub(crate) fn find_gaps(
    routes: &[SourceRoute<'_>],
    markers: &FoundManifests,
    group_key: &str,
    from_ms: i64,
    to_ms: i64,
) -> Vec<Gap> {
    let newest_unreadable = |names: &dyn Fn(&ManifestName) -> bool| {
        markers
            .unreadable
            .iter()
            .zip(&markers.unreadable_paths)
            .filter(|(name, _)| names(name))
            .max_by_key(|(name, _)| name.generation)
    };
    let mut gaps = Vec::new();
    for (order, route) in routes.iter().enumerate() {
        if route.tier != Tier::Missing {
            continue;
        }
        let source = route.source;
        let label = source_label(source.stem(), source.file_id());
        // A Missing source has no tstore file, so it came from a readable marker.
        let Some(newest) = markers
            .found
            .iter()
            .filter(|f| f.checked.manifest().source.same_source(source))
            .max_by_key(|f| f.checked.manifest().generation)
        else {
            continue;
        };
        let manifest = newest.checked.manifest();
        match newest_unreadable(&|name| name.names(source)) {
            // Its newest generation cannot be read: the span is unknown.
            Some((name, path)) if name.generation >= manifest.generation => {
                let (start_ms, end_ms) = estimated_span(&name.stem);
                gaps.push(Gap {
                    order: Some(order),
                    start_ms,
                    end_ms,
                    stem: source.stem().to_string(),
                    file_id: source.file_id().map(str::to_string),
                    label,
                    path: path.clone(),
                });
            }
            _ => {
                // Not in the newest marker's groups = no rows of this group.
                let Some(span) = manifest.group(group_key) else {
                    continue;
                };
                gaps.push(Gap {
                    order: Some(order),
                    stem: source.stem().to_string(),
                    file_id: source.file_id().map(str::to_string),
                    start_ms: span.ptime_min_ms,
                    end_ms: span.ptime_max_ms.saturating_add(1),
                    label,
                    path: newest.dir.display_path().join(manifest.file_name()),
                });
            }
        }
    }
    // Sources known only by unreadable markers (not in `routes`).
    let mut seen: Vec<(&str, Option<&str>)> = Vec::new();
    for name in &markers.unreadable {
        let key = (name.stem.as_str(), name.file_id.as_deref());
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        if routes.iter().any(|route| name.names(route.source)) {
            continue;
        }
        let Some((newest, path)) =
            newest_unreadable(&|other| other.stem == name.stem && other.file_id == name.file_id)
        else {
            continue;
        };
        let (start_ms, end_ms) = estimated_span(&newest.stem);
        gaps.push(Gap {
            order: None,
            start_ms,
            end_ms,
            stem: name.stem.clone(),
            file_id: name.file_id.clone(),
            label: source_label(&name.stem, name.file_id.as_deref()),
            path: path.clone(),
        });
    }
    // A gap that cannot reach the asked range changes nothing.
    gaps.retain(|gap| gap.start_ms <= to_ms && from_ms < gap.end_ms);
    gaps
}

/// [`TsQueryError::Archive`] if a result row should have been a gap's value.
pub(crate) fn check_gaps(gaps: &[Gap], merged: &Merged) -> Result<(), TsQueryError> {
    for gap in gaps {
        if let Some((ptime_ms, _)) = merged
            .range(gap.start_ms..gap.end_ms)
            .find(|(ptime_ms, (order, _))| gap.hides(**ptime_ms, *order))
        {
            return Err(gap.error(*ptime_ms));
        }
    }
    Ok(())
}

impl Gap {
    /// The error for a row at `ptime_ms` this gap should have replaced.
    pub(crate) fn error(&self, ptime_ms: i64) -> TsQueryError {
        TsQueryError::Archive {
            path: self.path.clone(),
            message: format!(
                "2 段目の元 {} を読めず、その範囲の値を確かめられません（ptime {ptime_ms} に前に書かれた元の値があります）",
                self.label
            ),
        }
    }
}

/// Width of the estimated span before the name date's UTC midnight: tstore's
/// reader accepts `ptime` from 24 hours before the file's day
/// (`banto-tstore`'s `findable.rs`), plus the largest time-zone offset (14
/// hours - the writer picks the file's date by the local clock). Same as
/// ChronoGazer's `archive::correct::ESTIMATE_BEFORE_MS` (#1447).
const ESTIMATE_BEFORE_MS: i64 = (24 + 14) * 3_600_000;

/// Width after the UTC midnight: the reader's 48 hours plus the 14 hours
/// (same reason; ChronoGazer's `ESTIMATE_AFTER_MS`).
const ESTIMATE_AFTER_MS: i64 = (48 + 14) * 3_600_000;

/// The `ptime` span a source named `<stem>` (`YYYYMMDD-NNN`, date D) may
/// hold, half-open: `[D's UTC midnight - 38h, D's UTC midnight + 62h)`. Too
/// wide only makes more reads an error; too narrow could pass an old value
/// off as the newest. A name whose date cannot be read: every `ptime`.
fn estimated_span(stem: &str) -> (i64, i64) {
    let Some((date, _)) =
        banto_tarchive::source::parse_source_file_name(&format!("{stem}.sqlite3"))
    else {
        return (i64::MIN, i64::MAX);
    };
    let midnight = LocalDate::new(
        i32::from(date.year),
        u32::from(date.month),
        u32::from(date.day),
    )
    .to_days_since_epoch()
    .saturating_mul(86_400_000);
    (
        midnight.saturating_sub(ESTIMATE_BEFORE_MS),
        midnight.saturating_add(ESTIMATE_AFTER_MS),
    )
}

/// One archived source's rows for `group_key` in `[from_ms, to_ms]`, at most
/// `max_rows` (more is [`TsQueryError::TooManyRows`]).
pub(crate) async fn read_archived(
    marker: &FoundManifest,
    group_key: &str,
    tag_keys: &[String],
    from_ms: i64,
    to_ms: i64,
    max_rows: usize,
) -> Result<(Vec<RawRow>, Vec<Option<String>>), TsQueryError> {
    let manifest = marker.checked.manifest();
    let none = || (Vec::new(), vec![None; tag_keys.len()]);
    // A group with no rows in this source is not in `groups` at all.
    let Some(span) = manifest.group(group_key) else {
        return Ok(none());
    };
    let start = from_ms.max(span.ptime_min_ms);
    let last = to_ms.min(span.ptime_max_ms);
    if start > last {
        return Ok(none());
    }
    let end = last.saturating_add(1);
    let archive_error = |path: PathBuf, message: String| TsQueryError::Archive { path, message };
    let Some(entry) = manifest
        .files
        .iter()
        .find(|e| e.kind == ArtifactKind::Raw && e.group_key == group_key)
        .cloned()
    else {
        return Err(archive_error(
            marker.dir.display_path().join(manifest.file_name()),
            format!("グループ {group_key} の生の値の項目が印にありません"),
        ));
    };
    let path = marker.dir.display_path().join(&entry.path);
    let dir = Arc::clone(&marker.dir);
    let source = manifest.source.clone();
    let tags = tag_keys.to_vec();
    let budget = max_rows.saturating_mul(tag_keys.len().max(1));
    let read = tokio::task::spawn_blocking(move || {
        read_raw_tags(
            &*dir,
            &source,
            &entry,
            &[(start, end)],
            &tags,
            budget,
            &|| false,
        )
    })
    .await
    .map_err(|err| TsQueryError::Storage(err.to_string()))?
    .map_err(|err| archive_error(path.clone(), err.to_string()))?;
    match read {
        RawRead::Rows { group, rows } => Ok((
            rows.into_iter()
                .map(|row| RawRow {
                    ptime_ms: row.ptime_ms,
                    values: row.values,
                })
                .collect(),
            units_of(tag_keys, &group.columns),
        )),
        RawRead::OverBudget => Err(TsQueryError::TooManyRows {
            count: max_rows.saturating_add(1),
            max: max_rows,
        }),
        // Never asked to stop.
        RawRead::Stopped => Err(archive_error(path, "読み込みが止まりました".to_string())),
    }
}

/// Every marker under `<root>/archive/<YYYY>/<MM>` whose name's date is in
/// `[from_date, to_date]` (module doc "Sources"). No folder is created.
fn find_manifests(
    root: &dyn ArchiveDir,
    from_date: LocalDate,
    to_date: LocalDate,
) -> Result<FoundManifests, TsQueryError> {
    let archive_error = |path: PathBuf, err: &dyn std::fmt::Display| TsQueryError::Archive {
        path,
        message: err.to_string(),
    };
    let open = |dir: &dyn ArchiveDir, name: &str| {
        dir.open_dir(name)
            .map_err(|err| archive_error(dir.display_path().join(name), &err))
    };
    let list = |dir: &dyn ArchiveDir| {
        dir.list_names()
            .map_err(|err| archive_error(dir.display_path(), &err))
    };
    let digits = |name: &str, len: usize| {
        (name.len() == len && name.bytes().all(|b| b.is_ascii_digit()))
            .then(|| name.parse::<u32>().ok())
            .flatten()
    };
    let month_of = |date: LocalDate| (date.year, date.month);

    let mut found = FoundManifests::default();
    let Some(archive) = open(root, ARCHIVE_DIR)? else {
        return Ok(found);
    };
    for year_name in list(&*archive)? {
        let Some(year) = digits(&year_name, 4).map(|y| y as i32) else {
            continue;
        };
        if year < from_date.year || year > to_date.year {
            continue;
        }
        let Some(year_dir) = open(&*archive, &year_name)? else {
            continue;
        };
        for month_name in list(&*year_dir)? {
            let Some(month) = digits(&month_name, 2) else {
                continue;
            };
            if (year, month) < month_of(from_date) || (year, month) > month_of(to_date) {
                continue;
            }
            let Some(month_dir) = open(&*year_dir, &month_name)? else {
                continue;
            };
            read_month(&month_dir, from_date, to_date, &mut found)?;
        }
    }
    Ok(found)
}

/// The markers of one `<YYYY>/<MM>` folder in the date window (the same
/// readable / unreadable split as ChronoGazer's close pass).
fn read_month(
    dir: &Arc<dyn ArchiveDir>,
    from_date: LocalDate,
    to_date: LocalDate,
    found: &mut FoundManifests,
) -> Result<(), TsQueryError> {
    let names = dir.list_names().map_err(|err| TsQueryError::Archive {
        path: dir.display_path(),
        message: err.to_string(),
    })?;
    let probe = DirProbe::new(&**dir);
    for name in &names {
        // A temporary name (`.tmp` at the end) is not a manifest name.
        if !naming::is_manifest_file_name(name) {
            continue;
        }
        let Some(parsed) = naming::parse_manifest_file_name(name) else {
            continue;
        };
        let in_window = parsed
            .stem
            .get(..8)
            .and_then(LocalDate::parse_yyyymmdd)
            .is_some_and(|date| from_date <= date && date <= to_date);
        if !in_window {
            continue;
        }
        let manifest = match read_manifest(&**dir, name) {
            Ok(manifest) => manifest,
            Err(_) => {
                found.unreadable.push(parsed);
                found.unreadable_paths.push(dir.display_path().join(name));
                continue;
            }
        };
        match CheckedManifest::check(manifest, &probe, None) {
            Ok(checked) => found.found.push(FoundManifest {
                checked,
                dir: Arc::clone(dir),
            }),
            Err(CheckError::Manifest(_)) => {
                found.unreadable.push(parsed);
                found.unreadable_paths.push(dir.display_path().join(name));
            }
            // Could not look at the artifacts: do not guess "invalid".
            Err(err @ CheckError::Io { .. }) => {
                return Err(TsQueryError::Archive {
                    path: dir.display_path().join(name),
                    message: err.to_string(),
                })
            }
        }
    }
    Ok(())
}
