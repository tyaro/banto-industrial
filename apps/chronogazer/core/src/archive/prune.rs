//! tstore（1 段目）の保持の削除の条件（#1306 段 3 の ②。設計書
//! `docs/chronogazer/historian-archive-design.md` の §8・§12 の 3）。
//!
//! 保持期間を過ぎた日付のファイルでも、**2 段目に書き出してあり、その完了の印の
//! `written_at_ms` から 24 時間（[`DELETE_AFTER_MS`]）以上たち、削除の巡回で印と一覧を読み直して
//! 今の元の版と一致するときだけ**消す（オーナー決定 2026-12-06）。印が無い・一覧が欠けた・
//! 大きさやハッシュが違う・書き出しの後に元が変わって作り直しを待つ・`written_at_ms` が今より
//! 先（時計の巻き戻り）のファイルは残す。判定の芯は `banto-tarchive` の
//! [`may_delete_tstore_file`]（印が有効か）で、ここは経過時間と読み直しの段取りを足す
//! （[`judge`]）。締める巡回（[`super::close_pass`]）とは別のタスクで、順番に頼らずここで条件を
//! 確かめる（初回の書き出しと同じ巡回では、24 時間の条件で必ず残る）。
//!
//! # 2 段に分けて確かめる（書き手のロックを短く）
//!
//! 版の確かめと削除は tstore の**書き手のロックの下で続けて**行う（§8）。ただしロックの間は
//! 収集の `append` が待たされる（収集のタスクは `append` を待ってから次を読む）ので、重い
//! 確かめはロックの外で先に済ませる。
//!
//! 1. **ロックの外（[`precheck`]）**: 候補ごとに元を開き直し、`file_id`・`created_at_ms`・今の
//!    版を読む。版の数を持たない古いファイル（#1416 より前、成果物の名前が `noid`）は、ここで
//!    [`Hold::NoVersion`] として**消さずに残す**（オーナーのレビュー #1442）。印を読み、
//!    [`judge`] を通ったら、その有効な印の**成果物の SHA-256 を読み直して**印と比べる
//!    （`FileSha256`。消すと戻せないので、大きさだけでなく中身まで確かめる）。通ったものを
//!    「承認」として控える（版・ハッシュ・世代・`written_at_ms`）。
//! 2. **ロックの下（[`Checker::check`]）**: `TsWriter::prune_files_checked`（書き手が居なければ
//!    収集のゲートの下で `DataPlace::prune_files_checked`）が候補 1 つずつに呼ぶ。元を**開き
//!    直して**（読み手の pool の `file_id` に頼らない。§8）`file_id`・版を読み、承認と同じかを
//!    見る。印と一覧（有無と大きさ）も読み直して [`judge`] をもう一度通し、同じ世代・同じ
//!    `written_at_ms` の印が有効なままのときだけ真を返す。開いた接続は返る前に閉じる。
//!
//! 版を持つファイルは、版がトリガで書き込みのたびに進むので、ロックの下の版の読み直しで
//! 「外の確かめの後に書かれた」を必ず拾う。版の数を持たない古いファイルは、ロックの下で
//! `None` 同士を比べても外の確かめの後の書き換えを検知できないので、消さない。
//!
//! # 残したファイルの知らせ
//!
//! 書き出しが失敗し続けると元が消えず、ディスクが埋まる方向に進む。巡回のたびに、保持期間を
//! 過ぎたのに残したファイルの件数を理由ごとにログ（標準エラー出力）へ出す（[`log_held`]）。
//! 画面には出さない（今回の範囲外）。

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use banto_tarchive::naming::ManifestName;
use banto_tarchive::{
    may_delete_tstore_file, valid_manifest, ArchiveDir, CheckedManifest, DirProbe, FileSha256,
    TstoreFile,
};
use banto_tstore::{DataFileInfo, DataPlace, LocalDate, PruneReport, TsReader, TstoreError};

use super::{
    archive_root, blocking, file_name_of, load_manifests, open_marker_dir, read_markers, source_of,
};
use crate::collect::CollectorService;

/// 印の `written_at_ms` から元を消してよくなるまでの時間（オーナー決定 2026-12-06）。
pub const DELETE_AFTER_MS: i64 = 24 * 3_600_000;

/// 保持期間を過ぎたのに残した理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Hold {
    /// 2 段目に印が無い（書き出しがまだ・失敗が続いている）。
    NotExported,
    /// 印はあるが今の元と合わない（一覧が欠けた・大きさが違う・書き出しの後に元が変わって
    /// 作り直しを待つ・新しい世代の印が読めない）。
    NotValid,
    /// 有効な印の `written_at_ms` から [`DELETE_AFTER_MS`] たっていない。
    TooRecent,
    /// 有効な印の `written_at_ms` が今より先（時計の巻き戻り）。
    WrittenInFuture,
    /// 成果物の SHA-256 が印と合わない。
    HashMismatch,
    /// 版の数を持たない古いファイル（#1416 より前、`noid`）。ロックの下で外の確かめの後の書き換えを
    /// 見つけられないので消さない。
    NoVersion,
    /// 確かめの途中で読めなかった（ログに理由。次の巡回でやり直す）。
    Unchecked,
    /// ロックの下の読み直しで、外の確かめの後に元か印が変わっていた（次の巡回でやり直す）。
    ChangedSinceCheck,
}

impl Hold {
    fn label(self) -> &'static str {
        match self {
            Hold::NotExported => "2 段目に印が無い",
            Hold::NotValid => "印が今の元と合わない・一覧が欠けている",
            Hold::TooRecent => "書き出しから 24 時間たっていない",
            Hold::WrittenInFuture => "印の書き出しの時刻が今より先",
            Hold::HashMismatch => "成果物のハッシュが印と合わない",
            Hold::NoVersion => "版の数を持たない古いファイル（#1416 より前）なので残した",
            Hold::Unchecked => "確かめられなかった",
            Hold::ChangedSinceCheck => "確かめの後に元か印が変わった",
        }
    }
}

/// 元 `file` を消してよいか（純関数。モジュール doc）。真なら、その根拠の有効な印を返す。
pub fn judge<'a>(
    file: &TstoreFile,
    manifests: &'a [CheckedManifest],
    unreadable: &[ManifestName],
    now_ms: i64,
) -> Result<&'a CheckedManifest, Hold> {
    if !may_delete_tstore_file(file, manifests, unreadable) {
        let any = manifests
            .iter()
            .any(|checked| checked.manifest().source.same_source(&file.source))
            || unreadable.iter().any(|name| name.names(&file.source));
        return Err(if any {
            Hold::NotValid
        } else {
            Hold::NotExported
        });
    }
    let valid = valid_manifest(&file.source, Some(file), manifests, unreadable)
        .expect("may_delete_tstore_file は有効な印があるときだけ真");
    let written = valid.manifest().written_at_ms;
    if written > now_ms {
        return Err(Hold::WrittenInFuture);
    }
    if now_ms - written < DELETE_AFTER_MS {
        return Err(Hold::TooRecent);
    }
    Ok(valid)
}

/// ロックの外の確かめを通った元の控え（ロックの下でこれと同じかを見る）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Approved {
    file_id: Option<String>,
    data_version: Option<i64>,
    generation: u32,
    written_at_ms: i64,
}

/// 1 回の削除の結果。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ArchivedPrune {
    /// 消した元（本体のパス）。
    pub deleted: Vec<PathBuf>,
    /// 保持期間を過ぎたのに残した元（名前と理由）。名前の順。
    pub held: Vec<(String, Hold)>,
}

fn unchecked(name: &str, err: impl std::fmt::Display) -> Hold {
    eprintln!(
        "banto: 保持期間を過ぎた時系列データファイル {name} の 2 段目を確かめられないので残します（次の削除でやり直します）: {err}"
    );
    Hold::Unchecked
}

/// ロックの外の確かめ（モジュール doc の 1）。
async fn precheck(
    place: &DataPlace,
    root: &Arc<dyn ArchiveDir>,
    name: &str,
    now_ms: i64,
) -> Result<Approved, Hold> {
    let reader = TsReader::open_in(place, name)
        .await
        .map_err(|err| unchecked(name, err))?;
    let result = precheck_open(&reader, root, name, now_ms).await;
    reader.close().await;
    result
}

async fn precheck_open(
    reader: &TsReader,
    root: &Arc<dyn ArchiveDir>,
    name: &str,
    now_ms: i64,
) -> Result<Approved, Hold> {
    let source = source_of(reader, name).map_err(|err| unchecked(name, err))?;
    let data_version = reader
        .data_version()
        .await
        .map_err(|err| unchecked(name, err))?;
    if data_version.is_none() || source.file_id().is_none() {
        return Err(Hold::NoVersion);
    }
    let file = TstoreFile {
        source: source.clone(),
        data_version,
        content_hash: None,
    };
    let root = Arc::clone(root);
    let verdict = blocking(move || -> Result<Result<(u32, i64), Hold>, String> {
        let dir = open_marker_dir(&*root, &source)?;
        let (checked, unreadable) = match &dir {
            Some(dir) => read_markers(&**dir, &source)?,
            None => (Vec::new(), Vec::new()),
        };
        let valid = match judge(&file, &checked, &unreadable, now_ms) {
            Ok(valid) => valid,
            Err(hold) => return Ok(Err(hold)),
        };
        let dir = dir.expect("有効な印があれば置き場はある");
        let rehashed = CheckedManifest::check(
            valid.manifest().clone(),
            &DirProbe::new(&*dir),
            Some(&FileSha256::new(&*dir)),
        )
        .map_err(|err| err.to_string())?;
        if !rehashed.is_complete() {
            return Ok(Err(Hold::HashMismatch));
        }
        Ok(Ok((
            valid.manifest().generation,
            valid.manifest().written_at_ms,
        )))
    })
    .await
    .map_err(|err| unchecked(name, err))?
    .map_err(|err| unchecked(name, err))?;
    let (generation, written_at_ms) = verdict?;
    Ok(Approved {
        file_id: reader.file_id().map(str::to_string),
        data_version,
        generation,
        written_at_ms,
    })
}

/// ロックの下で候補 1 つずつに呼ぶ判定（モジュール doc の 2）。複製して渡せる。
#[derive(Clone)]
pub struct Checker {
    inner: Arc<CheckerInner>,
}

struct CheckerInner {
    place: DataPlace,
    root: Arc<dyn ArchiveDir>,
    approved: HashMap<String, Approved>,
    now_ms: i64,
    /// ロックの下で断った元。
    refused: Mutex<Vec<(String, Hold)>>,
}

impl Checker {
    /// 候補 `info` を消してよいか。外の確かめを通っていない候補は偽。
    pub fn check(&self, info: DataFileInfo) -> impl Future<Output = bool> + Send + 'static {
        let inner = Arc::clone(&self.inner);
        async move {
            let name = file_name_of(&info);
            let Some(approved) = inner.approved.get(&name) else {
                return false;
            };
            match recheck(&inner, &name, approved).await {
                Ok(()) => true,
                Err(hold) => {
                    inner
                        .refused
                        .lock()
                        .expect("refused の lock")
                        .push((name, hold));
                    false
                }
            }
        }
    }
}

async fn recheck(inner: &CheckerInner, name: &str, approved: &Approved) -> Result<(), Hold> {
    let reader = TsReader::open_in(&inner.place, name)
        .await
        .map_err(|err| unchecked(name, err))?;
    let opened = async {
        let source = source_of(&reader, name).map_err(|err| unchecked(name, err))?;
        let data_version = reader
            .data_version()
            .await
            .map_err(|err| unchecked(name, err))?;
        Ok::<_, Hold>((source, data_version))
    }
    .await;
    // 消す前に閉じる（Windows では開いたままだと消せない）。
    reader.close().await;
    let (source, data_version) = opened?;
    if source.file_id() != approved.file_id.as_deref() || data_version != approved.data_version {
        return Err(Hold::ChangedSinceCheck);
    }
    let file = TstoreFile {
        source: source.clone(),
        data_version,
        content_hash: None,
    };
    let root = Arc::clone(&inner.root);
    let (checked, unreadable) = blocking(move || load_manifests(&*root, &source))
        .await
        .map_err(|err| unchecked(name, err))?
        .map_err(|err| unchecked(name, err))?;
    let valid = judge(&file, &checked, &unreadable, inner.now_ms)?;
    if valid.manifest().generation != approved.generation
        || valid.manifest().written_at_ms != approved.written_at_ms
    {
        return Err(Hold::ChangedSinceCheck);
    }
    Ok(())
}

/// 本番の削除を有効にするか。**2 段目の読み出しへの配線（製品の読み出しが SQLite の有無に
/// かかわらず同じ結果になる受入）まで false**（#1442 のオーナーのレビュー）。製品の読み出し
/// （トレンド・日報・期間 CSV）はまだ Parquet を読まないので、SQLite を消すとその日が画面から
/// 見えなくなる。false の間は何も消さず、残した件数をログに出すだけ（[`hold_all`]）。
pub const ARCHIVE_PRUNE_ENABLED: bool = false;

/// 本番の削除の口（[`crate::retention::pruner_for`]）。[`ARCHIVE_PRUNE_ENABLED`] が false の間は
/// 何も消さない。
pub async fn prune_for_production(
    collect: &CollectorService,
    retention_days: u32,
    today: LocalDate,
    now_ms: i64,
) -> Result<ArchivedPrune, String> {
    if ARCHIVE_PRUNE_ENABLED {
        prune_archived(collect, retention_days, today, now_ms).await
    } else {
        hold_all(collect, retention_days, today).await
    }
}

/// 保持期間を過ぎた元を数えてログに 1 行出すだけで、何も消さない（書き手のロックも取らない）。
async fn hold_all(
    collect: &CollectorService,
    retention_days: u32,
    today: LocalDate,
) -> Result<ArchivedPrune, String> {
    let place = collect.data_place();
    let pinned = collect.pinned_data_dates().await;
    let count = blocking(move || place.plan_prune(retention_days, today, &pinned))
        .await?
        .map_err(|err| err.to_string())?
        .deleted
        .len();
    if count > 0 {
        eprintln!(
            "banto: 保持期間を過ぎた時系列データファイル {count} 件を、2 段目の読み出しへの配線まで消さずに残しました"
        );
    }
    Ok(ArchivedPrune::default())
}

/// 収集サービスを通して、保持期間を過ぎて 2 段目の条件を満たす元だけを消す
/// （[`prune_for_production`] が有効のとき）。`now_ms` は判定の今（印の経過時間）。
pub async fn prune_archived(
    collect: &CollectorService,
    retention_days: u32,
    today: LocalDate,
    now_ms: i64,
) -> Result<ArchivedPrune, String> {
    let place = collect.data_place();
    let pinned = collect.pinned_data_dates().await;
    prune_archived_with(
        &place,
        archive_root(&place),
        &pinned,
        retention_days,
        today,
        now_ms,
        |checker| {
            collect.prune_data_files_checked(retention_days, today, move |info| checker.check(info))
        },
    )
    .await
}

/// [`prune_archived`] の、ロックの下の削除（`prune`。[`Checker`] を受けて
/// `prune_files_checked` を呼ぶ）と置き場の根を差し込める版（試験用に公開）。`pinned` は
/// 外の確かめから外す日付の目安（正しさはロックの下の `prune_files_checked` が守る）。
pub async fn prune_archived_with<P, PF>(
    place: &DataPlace,
    root: Arc<dyn ArchiveDir>,
    pinned: &[LocalDate],
    retention_days: u32,
    today: LocalDate,
    now_ms: i64,
    prune: P,
) -> Result<ArchivedPrune, String>
where
    P: FnOnce(Checker) -> PF,
    PF: Future<Output = Result<PruneReport, TstoreError>>,
{
    let candidates = {
        let (place, pinned) = (place.clone(), pinned.to_vec());
        blocking(move || place.plan_prune(retention_days, today, &pinned))
            .await?
            .map_err(|err| err.to_string())?
            .deleted
    };
    let mut approved = HashMap::new();
    let mut held = Vec::new();
    for path in candidates {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        match precheck(place, &root, &name, now_ms).await {
            Ok(ok) => {
                approved.insert(name, ok);
            }
            Err(hold) => held.push((name, hold)),
        }
    }
    let checker = Checker {
        inner: Arc::new(CheckerInner {
            place: place.clone(),
            root,
            approved,
            now_ms,
            refused: Mutex::new(Vec::new()),
        }),
    };
    let report = prune(checker.clone())
        .await
        .map_err(|err| err.to_string())?;
    held.extend(
        checker
            .inner
            .refused
            .lock()
            .expect("refused の lock")
            .drain(..),
    );
    held.sort();
    let result = ArchivedPrune {
        deleted: report.deleted,
        held,
    };
    log_held(&result.held);
    Ok(result)
}

/// 保持期間を過ぎたのに残した件数を理由ごとにログへ出す（モジュール doc）。
fn log_held(held: &[(String, Hold)]) {
    if held.is_empty() {
        return;
    }
    let mut counts: Vec<(Hold, usize)> = Vec::new();
    for (_, hold) in held {
        match counts.iter_mut().find(|(h, _)| h == hold) {
            Some((_, n)) => *n += 1,
            None => counts.push((*hold, 1)),
        }
    }
    counts.sort();
    let detail = counts
        .iter()
        .map(|(hold, n)| format!("{} {n} 件", hold.label()))
        .collect::<Vec<_>>()
        .join("・");
    eprintln!(
        "banto: 保持期間を過ぎた時系列データファイル {} 件を、2 段目への書き出しを確かめられないため残しました（{detail}）。書き出しが続けて失敗しているとディスクが埋まります",
        held.len()
    );
}

#[cfg(test)]
#[path = "prune_tests.rs"]
mod tests;
