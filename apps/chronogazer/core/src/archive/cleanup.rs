//! 古い世代の掃除（#1306 段 3 ④。設計書 §4.3「世代」・§12 の 3）。
//!
//! 何を消すかの規則と理由は `banto_tarchive::cleanup`（そろった新しい世代 H の印の
//! `written_at_ms` から 30 日たったら、H より古い世代のファイルを全部消す。`noid` は対象外）。
//! ここはそれを置き場につなぐだけ。
//!
//! * **いつ**: 締める巡回の全体の回（`only` の無い回）で、補正の巡回の後に 1 回。見送った日付だけの
//!   やり直しではしない（毎日 1 回で足りる）。
//! * **どこ**: 置き場の `archive/<YYYY>/<MM>` を全部たどる（日付の窓で絞らない。30 日前に新しい世代が
//!   できた古い月も拾うため）。フォルダごとに止める合図を見る。同期のファイルの操作は
//!   `spawn_blocking`。デスクトップ（`PathDir`）とサービス（`ManagedArchiveDir`）は同じ `ArchiveDir`
//!   越しに同じコードで動く。
//! * **読む印**: 2 つ以上の世代の名前がある元・組の最終の名前の印だけ
//!   （`banto_tarchive::markers_to_read`）。読めない・受け付けない印は名前だけで扱う（H にならない。
//!   消される側にはなりうる）。成果物を見られなかった（大きさを読めない）ときは、そのフォルダを
//!   飛ばす（そろっているか分からない H で消さない）。
//! * **根拠の H の照合**: 印を読む段は大きさだけで見て、計画に出た根拠の H
//!   （`GenerationRemoval::justified_by`）だけを読み直して SHA-256 まで照合する（`FileSha256`）。
//!   合わない・読めない H は数えずに計画を立て直し、警告する（同じ大きさで壊れた H を根拠に復旧用の
//!   古い世代まで消さない。PR #1448 のオーナーのレビュー 2026-12-07）。ハッシュは重いので、ほかの
//!   印は大きさだけ。照合で成果物を見られなかったら、そのフォルダを飛ばす。
//! * **消す順**: そのフォルダの消す世代の印を全部先に消し、フォルダを確定（`sync`）してから成果物と
//!   一時の名前を消す。確定は消す成果物がある巡回では**毎回**（今回は印を消していない、前の巡回で
//!   印を消した後の確定が失敗した再試行でも。PR #1448 のオーナーのレビュー 2026-12-07）。印を
//!   消せなかった世代のほかのファイルは消さない。確定に失敗したら成果物は消さない（どちらも次の
//!   巡回で）。
//! * **失敗**: 消せない（Windows で外の写しが開いている等）・フォルダの一覧や印を読めないのは
//!   警告のログと [`PassReport::cleanup_warnings`] だけで、巡回の失敗（[`PassReport::failed`]）に
//!   しない（1 時間後のやり直しを起こさず、次の日の巡回でまたやる）。

use std::collections::BTreeSet;
use std::sync::Arc;

use banto_tarchive::naming::{self, ARCHIVE_DIR};
use banto_tarchive::{
    markers_to_read, plan_generation_cleanup, read_correction, read_manifest, ArchiveDir,
    CheckError, CheckedCorrection, CheckedManifest, DirProbe, FileSha256, FilesState, Incomplete,
    MarkerSummary,
};
use banto_tstore::Clock;
use tokio::sync::watch;

use super::{blocking, stop_requested, PassReport};

/// 1 つの年月のフォルダの掃除の結果。
#[derive(Debug, Default)]
struct MonthOutcome {
    /// 消したファイル（年月のフォルダからの名前を `YYYY/MM/<名前>` で）。
    removed: Vec<String>,
    /// 警告（対象, 理由）。
    warnings: Vec<(String, String)>,
}

/// 置き場の全部の年月のフォルダの古い世代を消す（モジュール冒頭）。
pub(super) async fn cleanup_pass(
    data_root: &Arc<dyn ArchiveDir>,
    clock: &dyn Clock,
    stop: &watch::Receiver<bool>,
    report: &mut PassReport,
) {
    let months = {
        let data_root = Arc::clone(data_root);
        match blocking(move || month_dirs(&*data_root)).await {
            Ok(Ok(months)) => months,
            Ok(Err(err)) | Err(err) => {
                warn(report, ARCHIVE_DIR.to_string(), err);
                return;
            }
        }
    };
    for (label, warning) in months.warnings {
        warn(report, label, warning);
    }
    let now_ms = clock.now_ms();
    for (label, dir) in months.dirs {
        if stop_requested(stop) {
            report.stopped = true;
            return;
        }
        let work_label = label.clone();
        let outcome = match blocking(move || cleanup_month(&*dir, &work_label, now_ms)).await {
            Ok(outcome) => outcome,
            Err(err) => {
                warn(report, label, err);
                continue;
            }
        };
        if !outcome.removed.is_empty() {
            eprintln!(
                "banto: 2 段目の {label} の古い世代のファイルを {} 個消しました（新しいそろった世代ができて 30 日たったもの）",
                outcome.removed.len()
            );
        }
        report.old_generations_removed.extend(outcome.removed);
        for (target, warning) in outcome.warnings {
            warn(report, target, warning);
        }
    }
}

fn warn(report: &mut PassReport, target: String, reason: String) {
    eprintln!(
        "banto: 2 段目の古い世代の掃除で {target} を扱えません（次の巡回でやり直します）: {reason}"
    );
    report.cleanup_warnings.push((target, reason));
}

#[derive(Default)]
struct Months {
    /// （`YYYY/MM`, フォルダ）。名前の昇順。
    dirs: Vec<(String, Arc<dyn ArchiveDir>)>,
    warnings: Vec<(String, String)>,
}

/// `archive/<YYYY>/<MM>` を全部開く。根の `archive` を読めなければ `Err`、年のフォルダを読めない
/// ものはその年を飛ばして警告。
fn month_dirs(data_root: &dyn ArchiveDir) -> Result<Months, String> {
    let digits =
        |name: &str, len: usize| name.len() == len && name.bytes().all(|b| b.is_ascii_digit());
    let Some(archive) = data_root.open_dir(ARCHIVE_DIR).map_err(|err| {
        format!(
            "{} を開けません: {err}",
            data_root.display_path().join(ARCHIVE_DIR).display()
        )
    })?
    else {
        return Ok(Months::default());
    };
    let mut years = archive
        .list_names()
        .map_err(|err| format!("{} を読めません: {err}", archive.display_path().display()))?;
    years.retain(|name| digits(name, 4));
    years.sort();
    let mut out = Months::default();
    for year_name in years {
        let year_dir = match archive.open_dir(&year_name) {
            Ok(Some(dir)) => dir,
            Ok(None) => continue,
            Err(err) => {
                out.warnings.push((year_name, format!("開けません: {err}")));
                continue;
            }
        };
        let mut months = match year_dir.list_names() {
            Ok(names) => names,
            Err(err) => {
                out.warnings.push((year_name, format!("読めません: {err}")));
                continue;
            }
        };
        months.retain(|name| digits(name, 2));
        months.sort();
        for month_name in months {
            let label = format!("{year_name}/{month_name}");
            match year_dir.open_dir(&month_name) {
                Ok(Some(dir)) => out.dirs.push((label, dir)),
                Ok(None) => {}
                Err(err) => out.warnings.push((label, format!("開けません: {err}"))),
            }
        }
    }
    Ok(out)
}

/// 1 つの年月のフォルダの古い世代を消す（モジュール冒頭「読む印」「消す順」「失敗」）。
fn cleanup_month(dir: &dyn ArchiveDir, label: &str, now_ms: i64) -> MonthOutcome {
    let mut out = MonthOutcome::default();
    let names = match dir.list_names() {
        Ok(names) => names,
        Err(err) => {
            out.warnings
                .push((label.to_string(), format!("読めません: {err}")));
            return out;
        }
    };
    let mut markers = match read_summaries(dir, &markers_to_read(&names)) {
        Ok(markers) => markers,
        Err(err) => {
            out.warnings.push((label.to_string(), err));
            return out;
        }
    };
    // 根拠の H だけを中身のハッシュまで照合し、合わない H は数えずに計画を立て直す（より小さい別の
    // H が根拠になりうるので、根拠が全部照合済みになるまで。H は有限なので止まる）。
    let mut verified: BTreeSet<String> = BTreeSet::new();
    let plan = loop {
        let plan = plan_generation_cleanup(&names, &markers, now_ms);
        let pending: BTreeSet<String> = plan
            .iter()
            .map(|removal| removal.justified_by.clone())
            .filter(|name| !verified.contains(name))
            .collect();
        if pending.is_empty() {
            break plan;
        }
        for name in pending {
            match verify_with_hash(dir, &name) {
                Ok(None) => {
                    verified.insert(name);
                }
                Ok(Some(reason)) => {
                    out.warnings.push((format!("{label}/{name}"), reason));
                    for marker in markers.iter_mut().filter(|m| m.file_name == name) {
                        marker.complete = false;
                    }
                }
                Err(err) => {
                    out.warnings.push((label.to_string(), err));
                    return out;
                }
            }
        }
    };
    if plan.is_empty() {
        return out;
    }
    let path_of = |name: &str| format!("{label}/{name}");
    // 1. 印を先に消す。消せなかった世代のほかのファイルは残す。
    let mut markers_gone = vec![true; plan.len()];
    let mut any_marker_removed = false;
    for (i, removal) in plan.iter().enumerate() {
        let Some(marker) = &removal.marker else {
            continue;
        };
        match dir.remove(marker) {
            Ok(_) => {
                any_marker_removed = true;
                out.removed.push(path_of(marker));
            }
            Err(err) => {
                markers_gone[i] = false;
                out.warnings
                    .push((path_of(marker), format!("消せません: {err}")));
            }
        }
    }
    // 2. 消す成果物がある巡回では、印を今回消したかによらず先にフォルダを確定する（前の巡回で印を
    //    消した後の確定が失敗した再試行でも、印の削除が確定する前に成果物を消さない）。確定できなければ
    //    成果物は次の巡回で。
    let any_file_to_remove = plan
        .iter()
        .zip(&markers_gone)
        .any(|(removal, gone)| *gone && !removal.files.is_empty());
    if any_marker_removed || any_file_to_remove {
        if let Err(err) = dir.sync() {
            out.warnings.push((
                label.to_string(),
                format!("印の削除を確定できません（成果物は次の巡回で消します）: {err}"),
            ));
            return out;
        }
    }
    let mut any_file_removed = false;
    for (removal, gone) in plan.iter().zip(markers_gone) {
        if !gone {
            continue;
        }
        for file in &removal.files {
            match dir.remove(file) {
                Ok(_) => {
                    any_file_removed = true;
                    out.removed.push(path_of(file));
                }
                Err(err) => out
                    .warnings
                    .push((path_of(file), format!("消せません: {err}"))),
            }
        }
    }
    if any_file_removed {
        if let Err(err) = dir.sync() {
            out.warnings
                .push((label.to_string(), format!("削除を確定できません: {err}")));
        }
    }
    out
}

/// `names` の印（元の印か補正の印の最終の名前）を読んで要約にする。読めない・受け付けない印は
/// 飛ばす（ログだけ）。成果物を見られなかったら `Err`（そのフォルダを飛ばす）。
fn read_summaries(dir: &dyn ArchiveDir, names: &[String]) -> Result<Vec<MarkerSummary>, String> {
    let probe = DirProbe::new(dir);
    let mut out = Vec::new();
    for name in names {
        let summary = if naming::is_manifest_file_name(name) {
            match read_manifest(dir, name) {
                Ok(manifest) => match CheckedManifest::check(manifest, &probe, None) {
                    Ok(checked) => Some(MarkerSummary::of_manifest(&checked)),
                    Err(CheckError::Manifest(err)) => {
                        skipped(name, &err.to_string());
                        None
                    }
                    Err(err @ CheckError::Io { .. }) => return Err(err.to_string()),
                },
                Err(err) => {
                    skipped(name, &err.to_string());
                    None
                }
            }
        } else if naming::is_correction_file_name(name) {
            match read_correction(dir, name) {
                Ok(manifest) => match CheckedCorrection::check(manifest, &probe, None) {
                    Ok(checked) => Some(MarkerSummary::of_correction(&checked)),
                    Err(CheckError::Manifest(err)) => {
                        skipped(name, &err.to_string());
                        None
                    }
                    Err(err @ CheckError::Io { .. }) => return Err(err.to_string()),
                },
                Err(err) => {
                    skipped(name, &err.to_string());
                    None
                }
            }
        } else {
            None
        };
        out.extend(summary);
    }
    Ok(out)
}

/// 計画の根拠の H の印 `name` を読み直し、一覧の成果物を SHA-256 まで照合する（`FileSha256`）。
/// そろっていれば `Ok(None)`、読めない・受け付けない・合わないときは `Ok(Some(理由))`（その H を
/// 数えない）、成果物を見られなかったら `Err`（そのフォルダを飛ばす）。
fn verify_with_hash(dir: &dyn ArchiveDir, name: &str) -> Result<Option<String>, String> {
    let probe = DirProbe::new(dir);
    let hasher = FileSha256::new(dir);
    let checked = if naming::is_manifest_file_name(name) {
        read_manifest(dir, name)
            .map_err(|err| err.to_string())
            .map(|manifest| CheckedManifest::check(manifest, &probe, Some(&hasher)))
            .map(|r| r.map(|checked| checked.files().clone()))
    } else if naming::is_correction_file_name(name) {
        read_correction(dir, name)
            .map_err(|err| err.to_string())
            .map(|manifest| CheckedCorrection::check(manifest, &probe, Some(&hasher)))
            .map(|r| r.map(|checked| checked.files().clone()))
    } else {
        return Ok(Some("印の名前ではありません".to_string()));
    };
    let unusable = |reason: String| {
        format!(
            "新しい世代の印を照合し直せません（この世代を根拠に古い世代を消しません）: {reason}"
        )
    };
    match checked {
        Err(reason) => Ok(Some(unusable(reason))),
        Ok(Err(CheckError::Manifest(err))) => Ok(Some(unusable(err.to_string()))),
        Ok(Err(err @ CheckError::Io { .. })) => Err(err.to_string()),
        Ok(Ok(FilesState::Complete)) => Ok(None),
        Ok(Ok(FilesState::Incomplete(incomplete))) => {
            let detail = match incomplete {
                Incomplete::Missing { path } => format!("{path} がありません"),
                Incomplete::SizeMismatch {
                    path,
                    expected,
                    actual,
                } => format!("{path} の大きさが {actual} バイト（印は {expected} バイト）"),
                Incomplete::HashMismatch { path } => format!("{path} の SHA-256 が違います"),
            };
            Ok(Some(format!(
                "2 段目の成果物が印と合いません（壊れたか差し替わった。この世代を根拠に古い世代を消しません）: {detail}"
            )))
        }
    }
}

fn skipped(name: &str, reason: &str) {
    eprintln!(
        "banto: 古い世代の掃除で印 {name} を読めません（新しい世代としては数えません）: {reason}"
    );
}

#[cfg(test)]
#[path = "cleanup_tests.rs"]
mod tests;
