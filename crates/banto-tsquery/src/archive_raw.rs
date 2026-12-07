//! [`crate::TsQuery::read_range`]'s second-tier path (#1306 読み出し ①,
//! docs/chronogazer/historian-archive-design.md §6 / §12): used only when the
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
//! ## Overlapping sources
//!
//! Sources normally never overlap in time, but they can (clock changes, a
//! file re-created under the same name - §7). For one `ptime`, the row of the
//! source written later (`route_sources`' order, `cmp_write_order`) is used
//! **as a whole** - its NULLs are not filled from an earlier source (same
//! promise as `banto_tarchive::merge_rows`). The result is ascending by
//! `ptime`; for non-overlapping sources it is exactly the plain concatenation.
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
//! changed in between (replaced) is an `IncompatibleFile` error.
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
    CheckedManifest, DirProbe, RawRead, SourceRef, Tier, TstoreFile,
};
use banto_tstore::{candidate_date_range, DataPlace, LocalDate, TsReader, TstoreError};

use crate::error::TsQueryError;
use crate::files::candidate_files;
use crate::plan::file_name;
use crate::raw::{read_file, DEFAULT_MAX_RAW_ROWS};
use crate::types::{RawRange, RawRow};

/// A readable marker and the `<YYYY>/<MM>` folder it was found in (its
/// artifacts are read from the same folder).
struct FoundManifest {
    checked: CheckedManifest,
    dir: Arc<dyn ArchiveDir>,
}

/// Every marker in the date window: readable ones, and final-named ones that
/// could not be read/accepted (by name only).
#[derive(Default)]
struct FoundManifests {
    found: Vec<FoundManifest>,
    unreadable: Vec<ManifestName>,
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

    let sources = list_tstore_files(place, from_ms, to_ms).await?;
    let (from_date, to_date) = candidate_date_range(from_ms, to_ms);
    let markers = {
        let root = Arc::clone(root);
        tokio::task::spawn_blocking(move || find_manifests(&*root, from_date, to_date))
            .await
            .map_err(|err| TsQueryError::Storage(err.to_string()))??
    };
    read_routed(
        place, &sources, &markers, group_key, tag_keys, from_ms, to_ms, max_rows,
    )
    .await
}

/// A candidate tstore file as seen when routing. It is **not** kept open: the
/// file is re-opened only when its own turn to be read comes.
struct TstoreSource {
    name: String,
    path: PathBuf,
    file: TstoreFile,
}

/// Look at every candidate tstore file one at a time (open, take its id and
/// version, close at once - also on an error), so at most one is open.
async fn list_tstore_files(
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
async fn read_tstore_source(
    place: &DataPlace,
    source: &TstoreSource,
    group_key: &str,
    tag_keys: &[String],
    from_ms: i64,
    to_ms: i64,
    max_rows: usize,
) -> Result<Vec<RawRow>, TsQueryError> {
    let incompatible = |message: String| TsQueryError::IncompatibleFile {
        path: source.path.clone(),
        message,
    };
    let reader = match TsReader::open_in(place, &source.name).await {
        Ok(reader) => reader,
        // Not expected (it was initialized when routing): no rows.
        Err(TstoreError::Uninitialized(_)) => return Ok(Vec::new()),
        Err(err) => return Err(incompatible(err.to_string())),
    };
    let result = if reader.file_id() != source.file.source.file_id() {
        Err(incompatible(
            "ファイルが読み分けの後で差し替えられました".to_string(),
        ))
    } else {
        let mut rows = Vec::new();
        read_file(
            &reader, group_key, tag_keys, from_ms, to_ms, max_rows, &mut rows,
        )
        .await
        .map(|()| rows)
    };
    reader.close().await;
    result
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
    let tstore_files: Vec<TstoreFile> = sources.iter().map(|s| s.file.clone()).collect();
    let checked: Vec<CheckedManifest> = markers.found.iter().map(|f| f.checked.clone()).collect();
    let routes = route_sources(&tstore_files, &checked, &markers.unreadable);

    let mut merged: BTreeMap<i64, Vec<Option<f64>>> = BTreeMap::new();
    for route in routes {
        let rows = match route.tier {
            Tier::Missing => continue,
            Tier::Tstore => {
                let index = tstore_files
                    .iter()
                    .position(|f| route.tstore.is_some_and(|t| std::ptr::eq(f, t)))
                    .expect("a Tstore route points at one of the passed files");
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
                let index = checked
                    .iter()
                    .position(|c| std::ptr::eq(c, manifest))
                    .expect("an Archive route points at one of the passed markers");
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
        // Later sources come later: their whole row replaces an earlier one.
        for row in rows {
            merged.insert(row.ptime_ms, row.values);
        }
        if merged.len() > max_rows {
            return Err(TsQueryError::TooManyRows {
                count: merged.len(),
                max: max_rows,
            });
        }
    }

    Ok(RawRange {
        tag_keys: tag_keys.to_vec(),
        rows: merged
            .into_iter()
            .map(|(ptime_ms, values)| RawRow { ptime_ms, values })
            .collect(),
    })
}

/// One archived source's rows for `group_key` in `[from_ms, to_ms]`, at most
/// `max_rows` (more is [`TsQueryError::TooManyRows`]).
async fn read_archived(
    marker: &FoundManifest,
    group_key: &str,
    tag_keys: &[String],
    from_ms: i64,
    to_ms: i64,
    max_rows: usize,
) -> Result<Vec<RawRow>, TsQueryError> {
    let manifest = marker.checked.manifest();
    // A group with no rows in this source is not in `groups` at all.
    let Some(span) = manifest.group(group_key) else {
        return Ok(Vec::new());
    };
    let start = from_ms.max(span.ptime_min_ms);
    let last = to_ms.min(span.ptime_max_ms);
    if start > last {
        return Ok(Vec::new());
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
        RawRead::Rows { rows, .. } => Ok(rows
            .into_iter()
            .map(|row| RawRow {
                ptime_ms: row.ptime_ms,
                values: row.values,
            })
            .collect()),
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
                continue;
            }
        };
        match CheckedManifest::check(manifest, &probe, None) {
            Ok(checked) => found.found.push(FoundManifest {
                checked,
                dir: Arc::clone(dir),
            }),
            Err(CheckError::Manifest(_)) => found.unreadable.push(parsed),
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
