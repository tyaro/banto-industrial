//! 締めた日の tstore のファイルを 2 段目（Parquet・集計・完了の印）へ書き出す（#1306 段 3 の ①a。
//! 設計書 `docs/historian/historian-archive-design.md` の §4.1・§4.3・§6・§7・§12 の 3）。
//! [`run_with_events`] では値の全体巡回に続いて出来事の控えも書き出す
//! （`docs/historian/event-store-design.md` §4）。出来事の正本は書き出し後も残す。
//!
//! 部品（印・名前・世代・書き出し・読み分けの述語）は共通の crate `banto-tarchive` にあり、
//! ここでホストの置き場と時計につなぐ。出来事の列と印もここで定める。2 段目のフォルダの操作は
//! `banto_tarchive::ArchiveDir` を通す（①b-1）。置き場の根は [`archive_root`] が置き場の形で選ぶ:
//! パス（[`DataPlace::Path`]、デスクトップ版）は `PathDir`、サービスの握ったフォルダ
//! （[`DataPlace::Managed`]）は [`ManagedArchiveDir`]（①b-2。握ったハンドルの下に 1 段ずつ辿らずに
//! 開いて・作る。記述子・付け替えとの関係は [`managed_dir`] のモジュール doc）。どちらも同じ
//! 巡回・止め方・A1 の排他で動く。
//!
//! **永続の保証の限界**: Windows の `ArchiveDir::sync` は何もせず、印を読み戻せたことは永続の
//! 証明ではない。有効な印を見つけた巡回は年月のフォルダの確定をやり直す（`resync_archive_dir`。
//! 改名の後の確定だけに失敗した回を次の巡回で拾う。unix で前提を強めるだけ）。元（tstore）を消す
//! 判断（段 3 の ②）は、印の `written_at_ms` から 24 時間以上たち、削除の巡回で読み直して有効な
//! とき（オーナー決定 2026-12-06、設計書 §8）に頼る。
//!
//! # いつ・どれを締めるか
//!
//! * D 日のファイルを締めるのは**翌日の 1 時**（猶予 [`CLOSE_GRACE_MS`]、§4.1）。判定は
//!   [`closing_cutoff`]: 「今 − 1 時間」のローカル日付より前の日付のファイルだけを対象にする。
//! * 書き手が今開いている日付・未書き込みの行がある日付（`TsWriter::pinned_dates`、保持の削除が
//!   消さない日付と同じ）は締めない。この写しはロックを離すと古くなりうるが、正しさは元の版で
//!   守る（下）。
//! * 巡回は**起動時に 1 回**、その後は締める日付の境（[`closing_cutoff`]）が変わったときに 1 回
//!   （保持の掃除 [`crate::retention`] と同じく、時計は [`CHECK_INTERVAL`] ごとに見るだけ）。
//!   巡回で失敗したファイルがあれば、次の日を待たず [`RETRY_AFTER`] 後にもう一度巡回する
//!   （毎分やり直してログをあふれさせない）。
//! * 締める対象の日付なのに書き手が開いていて見送った日付（[`PassReport::deferred`]）は、
//!   翌日の 1 時を待たず [`DEFERRED_RETRY`] 後に**その日付だけ**もう一度巡回する（書き手が
//!   解放した日付を同じ日のうちに拾う。失敗のやり直しとは別に数え、両方あれば両方守る。
//!   境が変わった全体の巡回は両方を含むので、見送りの状態はその結果で置き換える）。
//!
//! # 1 ファイルの扱い（[`close_pass`]）
//!
//! 1. 元を開き直して（前から開いている pool に頼らない。§8）`file_id`・`created_at_ms`・今の
//!    版を読み、その年月のフォルダの印を読む。読めない最終の名前の印は名前だけ
//!    （[`ManifestName`]）を集める（世代の番号を使い直さないため）。一時の名前は数えない。
//! 2. 今の版で [`TstoreFile`] を作り、[`valid_manifest`] が有効な印を返せば何もしない。版の数を
//!    持たない古いファイルは、先に中身のハッシュを読み直して渡す（重いが古いファイルだけ）。
//! 3. 無ければ新しい世代（[`next_generation`]。読めない印も数える）を書く。同じ元にそろった
//!    印があるのに版が合わないときは、「確定した日へ書き込みが起きた（時計の異常のしるし）」と
//!    ログに出す（§7）。
//! 4. 書き出しは `begin_snapshot` の**1 回の読み取りのトランザクション**で版と行を読み、
//!    グループごとに `GroupWriter`（生の値・1 分・1 時間）へ流して、`publish_generation` で
//!    一時の名前 → 改名 → 最後に印、の順に公開する。
//!
//! 書き出しの後に元が書き換わっても（旧版の書き手・時計の巻き戻り）、トリガで版が進むので、
//! 次の巡回で版が合わず新しい世代を作る。書き終えた世代は変えない。
//!
//! # 重い処理とランタイム
//!
//! * **1 度に 1 ファイルだけ**書き出す。スナップショットを開いている間は WAL のチェックポイントが
//!   その読み手より先へ進めないので、複数を並べて長く持たない。
//! * 行は sqlx（非同期）で [`ROWS_PER_CHUNK`] 行ずつ読み、Parquet と集計の書き込み・ファイルの
//!   作成・公開（同期のファイルの操作と zstd の圧縮）は**塊ごとに `spawn_blocking`** へ書き手を渡して
//!   行う。1 日分で数秒かかる圧縮を非同期のワーカーで回すと、同じランタイムの収集・REST を
//!   塞ぐため。専用のスレッドと通信路を持たないのは、書き手を塊ごとに出し入れすれば足り、
//!   止める合図の確かめも同じ非同期の流れで書けるから。
//!
//! # 止め方・失敗
//!
//! * 止め方は [`crate::retention`] と同じ約束（abort しない・止める合図は `watch`・タスクは
//!   A1 の排他を持つ。[`crate::retention::spawn_holding`] を共用する）。ただし 1 ファイルの
//!   書き出しは数秒かかりうるので、**ファイルの間と行の塊の間でも合図を見て**、途中なら
//!   その世代を公開せず一時のファイルを消して抜ける（印を置く前なので、途中で止めても読み手には
//!   何も見えない）。最後の塊の後も、`publish_generation` を呼ぶ**直前**にもう一度見る。
//!   **公開（一時の名前 → 改名 → 印）を始めたら合図が来ても中断せず最後まで終える**（途中で
//!   やめると印の無い成果物や半端な改名が残るため）。sqlx の文の途中で future を落とすことはしない（保持の掃除と同じ理由）。
//! * 失敗はログ（標準エラー出力）に出すだけで、収集を止めない。失敗したファイルは次の巡回で
//!   やり直す（同じ世代の番号で、印の無い一時のファイルは置き換えられる）。
//! * 保持の削除の条件（§12 の 3 の ②）は [`prune`]（「2 段目に書き出して 24 時間たち、読み
//!   直して有効な日だけ消す」）。時刻の重なりの補正の集計（③b-1）は `correct` モジュール
//!   （全部のファイルを締めた後の補正の巡回）。古い世代の掃除（④）は `cleanup` モジュール
//!   （補正の巡回の後。そろった新しい世代ができて 30 日たった古い世代を消す）。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use banto_tarchive::naming::{self, ManifestName};
use banto_tarchive::{
    ensure_archive_dir, next_generation, open_archive_dir, publish_generation, read_manifest,
    resync_archive_dir, temp_artifact_name, valid_manifest, ArchiveDir, ArtifactKind, CheckError,
    CheckedManifest, ContentHasher, DirProbe, GroupWriter, Manifest, PathDir, RawColumn, RawGroup,
    RawParquetError, RawRow, SourceRef, SourceVersion, TstoreFile, MANIFEST_FORMAT_VERSION,
};
use banto_tstore::{Clock, DataFileInfo, DataPlace, LocalDate, TsReader};
use tokio::sync::watch;

use crate::events::EventStore;
use crate::StoreOwner;
use store_events::StoreLog;

mod cleanup;
mod correct;
mod event_export;
mod event_parquet;
mod file_stamp;
pub mod managed_dir;
pub mod prune;
mod store_events;

pub use event_export::{event_day_state, EventDayState};
pub use managed_dir::ManagedArchiveDir;

/// 締める猶予: D 日を締めるのは翌日の 1 時（§4.1。定数）。
pub const CLOSE_GRACE_MS: i64 = 3_600_000;

/// 締める日付の境が変わったかを見る間隔（[`crate::retention::CHECK_INTERVAL`] と同じ）。
pub const CHECK_INTERVAL: Duration = crate::retention::CHECK_INTERVAL;

/// 巡回で失敗したファイルがあったときに、もう一度巡回するまでの間。
pub const RETRY_AFTER: Duration = Duration::from_secs(3_600);

/// 書き手が開いていて見送った日付を、その日付だけもう一度巡回するまでの間。
pub const DEFERRED_RETRY: Duration = Duration::from_secs(300);

/// 1 回に読む行の数（`GroupWriter` が 1 つのバッチにまとめる数と同じ）。
pub const ROWS_PER_CHUNK: usize = 8_192;

/// 置き場の根の下の 2 段目のフォルダ名（`<data.dir>/archive`）。
pub const ARCHIVE_DIR: &str = naming::ARCHIVE_DIR;

/// 書き手が締めさせない日付を返す口。本番は [`pinned_for`]、試験は差し替える。
pub type PinnedDates =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Vec<LocalDate>> + Send>> + Send + Sync>;

/// 収集の書き手から締めない日付を読む [`PinnedDates`]（走っていなければ空）。
pub fn pinned_for<S: StoreOwner>(collect: S) -> PinnedDates {
    Arc::new(move || {
        let collect = collect.clone();
        Box::pin(async move { collect.pinned_data_dates().await })
    })
}

/// 締める日付の境: 「今 − [`CLOSE_GRACE_MS`]」のローカル日付。これ**より前**の日付のファイルを
/// 締める（今日のファイルと、1 時より前の昨日のファイルは締めない）。
pub fn closing_cutoff(clock: &dyn Clock) -> LocalDate {
    LocalDate::from_epoch_ms(
        clock.now_ms().saturating_sub(CLOSE_GRACE_MS),
        clock.utc_offset_ms(),
    )
}

/// `date` のファイルを今締めてよいか。
pub fn is_closable(date: LocalDate, cutoff: LocalDate, pinned: &[LocalDate]) -> bool {
    date < cutoff && !pinned.contains(&date)
}

/// 1 ファイルの結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileOutcome {
    /// 今の版と一致する有効な印がもうある。
    UpToDate,
    /// 新しい世代を書いた。`rewritten` は、同じ名前のそろった印があり、版が変わったか
    /// 別の id で作り直された（確定した日へ書き込みが起きた）とき。
    Exported { generation: u32, rewritten: bool },
    /// 止める合図で途中でやめた（公開していない）。
    Stopped,
}

/// 1 回の巡回の結果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PassReport {
    /// 新しい世代を書いたファイル（ファイル名, 世代）。
    pub exported: Vec<(String, u32)>,
    /// 有効な印があって何もしなかったファイルの数。
    pub up_to_date: usize,
    /// 失敗したファイル（ファイル名, 理由）。
    pub failed: Vec<(String, String)>,
    /// 止める合図で途中でやめた。
    pub stopped: bool,
    /// 締める対象の日付（`date < cutoff`）なのに、書き手が開いていて見送ったファイルの日付。
    pub deferred: Vec<LocalDate>,
    /// 補正の集計を作って公開した組（補正の印のファイル名。`correct` モジュール）。
    pub corrections: Vec<String>,
    /// 有効な補正の印がもうあって何もしなかった組の数。
    pub corrections_up_to_date: usize,
    /// 補正の集計を作らなかった組（組の説明, 理由）。失敗ではない（周期・型・単位の混ざり、
    /// tstore の無い元を含む、締め直しが要る、など。`correct` モジュール）。
    pub corrections_skipped: Vec<(String, String)>,
    /// 古い世代の掃除（`cleanup` モジュール）で消したファイル（`YYYY/MM/<名前>`）。
    pub old_generations_removed: Vec<String>,
    /// 古い世代の掃除で消せなかった・読めなかったもの（対象, 理由）。巡回の失敗ではない
    /// （[`PassReport::failed`] に載せず、1 時間後のやり直しも起こさない）。
    pub cleanup_warnings: Vec<(String, String)>,
}

/// 止める合図が立ったか（`Sender` が drop されたのも止める）。
fn stop_requested(stop: &watch::Receiver<bool>) -> bool {
    stop.has_changed().is_err() || *stop.borrow()
}

/// 置き場の根（tstore の置き場と同じ場所）の [`ArchiveDir`]。パスは `PathDir`、握ったフォルダは
/// [`ManagedArchiveDir`]（同じ握ったハンドルを共有する）。
pub fn archive_root(place: &DataPlace) -> Arc<dyn ArchiveDir> {
    match place {
        DataPlace::Path(path) => PathDir::shared(path.clone()),
        DataPlace::Managed { dir, .. } => ManagedArchiveDir::shared(Arc::clone(dir)),
    }
}

/// 出来事だけを 1 回締める。`place` は正本を開いたときと同じ置き場を渡す。
pub async fn close_event_pass(
    store: &EventStore,
    place: &DataPlace,
    clock: &dyn Clock,
    stop: &watch::Receiver<bool>,
) -> PassReport {
    let mut report = PassReport::default();
    event_export::close_pass(
        store,
        &archive_root(place),
        closing_cutoff(clock),
        clock,
        stop,
        &mut report,
    )
    .await;
    report
}

/// 締める巡回を 1 回行う（モジュール doc「1 ファイルの扱い」）。`place` は tstore の置き場
/// で、2 段目はその下の [`ARCHIVE_DIR`] に書く。ファイルは 1 つずつ順に扱う。
pub async fn close_pass(
    place: &DataPlace,
    clock: &dyn Clock,
    pinned: &[LocalDate],
    stop: &watch::Receiver<bool>,
) -> PassReport {
    close_pass_for(place, clock, pinned, stop, None).await
}

/// [`close_pass`] の、`only` があればその日付のファイルだけを対象にする版（見送った日付の
/// やり直し。ほかのファイルは開き直さない）。
pub async fn close_pass_for(
    place: &DataPlace,
    clock: &dyn Clock,
    pinned: &[LocalDate],
    stop: &watch::Receiver<bool>,
    only: Option<&[LocalDate]>,
) -> PassReport {
    close_pass_in(place, archive_root(place), clock, pinned, stop, only).await
}

/// [`close_pass_for`] の、置き場の根の `ArchiveDir`（`place` と同じ場所）を差し込める版
/// （試験で故障を注入する）。
async fn close_pass_in(
    place: &DataPlace,
    data_root: Arc<dyn ArchiveDir>,
    clock: &dyn Clock,
    pinned: &[LocalDate],
    stop: &watch::Receiver<bool>,
    only: Option<&[LocalDate]>,
) -> PassReport {
    close_pass_with_budget(
        place,
        data_root,
        StoreLog { clock, store: None },
        pinned,
        stop,
        only,
        correct::CORRECTION_VALUE_BUDGET,
    )
    .await
}

/// [`close_pass_in`] の、補正の 1 組の読み込みの予算 `correction_budget`（値の数）を差し込める版
/// （本番は [`correct::CORRECTION_VALUE_BUDGET`]。試験が小さな値を渡す）。
async fn close_pass_with_budget(
    place: &DataPlace,
    data_root: Arc<dyn ArchiveDir>,
    log: StoreLog<'_>,
    pinned: &[LocalDate],
    stop: &watch::Receiver<bool>,
    only: Option<&[LocalDate]>,
    correction_budget: usize,
) -> PassReport {
    let clock = log.clock;
    let mut report = PassReport::default();
    let cutoff = closing_cutoff(clock);
    let place_name = place.path().display().to_string();
    let files = {
        let place = place.clone();
        match tokio::task::spawn_blocking(move || place.list_data_files()).await {
            Ok(Ok(files)) => files,
            Ok(Err(err)) => {
                log.failed("value_list", "値の元一覧", serde_json::Value::Null)
                    .await;
                report.failed.push((place_name, err.to_string()));
                return report;
            }
            Err(err) => {
                log.failed("value_list", "値の元一覧", serde_json::Value::Null)
                    .await;
                report
                    .failed
                    .push((place_name, format!("一覧の処理が異常終了しました: {err}")));
                return report;
            }
        }
    };
    let listed: Vec<String> = files.iter().map(file_name_of).collect();
    let mut closed: Vec<correct::ClosedSource> = Vec::new();
    let targets = files
        .into_iter()
        .filter(|info| only.is_none_or(|only| only.contains(&info.date)))
        .filter(|info| info.date < cutoff);
    for info in targets {
        if !is_closable(info.date, cutoff, pinned) {
            if !report.deferred.contains(&info.date) {
                report.deferred.push(info.date);
            }
            continue;
        }
        if stop_requested(stop) {
            report.stopped = true;
            break;
        }
        let name = file_name_of(&info);
        match close_file(place, &data_root, &name, clock, stop).await {
            Ok((FileOutcome::UpToDate, done)) => {
                closed.extend(done);
                report.up_to_date += 1;
            }
            Ok((
                FileOutcome::Exported {
                    generation,
                    rewritten,
                },
                done,
            )) => {
                if rewritten {
                    if let Some(source) = &done {
                        log.rewritten(&source.manifest).await;
                    }
                    eprintln!(
                        "banto: 締めた日の時系列データファイル {name} が書き出しの後に変わっていました（確定した日への書き込み。時計の異常のしるし）。世代 {generation} として書き出し直しました"
                    );
                } else {
                    eprintln!(
                        "banto: 時系列データファイル {name} を 2 段目へ書き出しました（世代 {generation}）"
                    );
                }
                closed.extend(done);
                report.exported.push((name, generation));
            }
            Ok((FileOutcome::Stopped, _)) => {
                report.stopped = true;
                break;
            }
            Err(err) => {
                eprintln!(
                    "banto: 時系列データファイル {name} の 2 段目への書き出しに失敗しました（後でやり直します）: {err}"
                );
                // 元を開けない回もあるため、失敗の対象には元の id や世代を使わない。
                log.failed(
                    "values",
                    &format!("値（{name}）"),
                    serde_json::json!({
                        "day": info.date.to_yyyymmdd(), "source": name,
                    }),
                )
                .await;
                report.failed.push((name, err));
            }
        }
    }
    // 全部のファイルを締めた後に、時刻の重なる組の補正の集計（`correct`）。見送った日付だけの
    // やり直し（`only`）では、ほかの日付の元を見ていないので組を正しく決められず、行わない
    // （次の全体の巡回で）。
    if !report.stopped && only.is_none() {
        correct::correction_pass(
            place,
            &data_root,
            log,
            &closed,
            &listed,
            stop,
            correction_budget,
            &mut report,
        )
        .await;
    }
    // 補正の巡回の後に古い世代の掃除（`cleanup`）。全体の巡回だけ（毎日 1 回で足りる）。
    if !report.stopped && only.is_none() {
        cleanup::cleanup_pass(&data_root, clock, stop, &mut report).await;
    }
    report
}

fn file_name_of(info: &DataFileInfo) -> String {
    info.path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// 置き場の根（データの置き場、`data_root`）の下の `archive/<YYYY>/<MM>` にある、`source` の
/// 名前の頭（`YYYYMMDD-NNN`）を持つ印を読む（フォルダは作らない。無ければ印も無い）。
/// 読めた印は一覧を確かめて返し、読めない最終の名前の印は名前だけ返す。一時の名前は数えない。
fn load_manifests(
    data_root: &dyn ArchiveDir,
    source: &SourceRef,
) -> Result<(Vec<CheckedManifest>, Vec<ManifestName>), String> {
    match open_marker_dir(data_root, source)? {
        Some(dir) => read_markers(&*dir, source),
        None => Ok((Vec::new(), Vec::new())),
    }
}

/// `source` の印の置き場（`archive/<YYYY>/<MM>`）を開く（作らない。無ければ `None`）。
fn open_marker_dir(
    data_root: &dyn ArchiveDir,
    source: &SourceRef,
) -> Result<Option<Arc<dyn ArchiveDir>>, String> {
    let Some(archive) = data_root.open_dir(ARCHIVE_DIR).map_err(|err| {
        format!(
            "{} を開けません: {err}",
            data_root.display_path().join(ARCHIVE_DIR).display()
        )
    })?
    else {
        return Ok(None);
    };
    open_archive_dir(&*archive, source).map_err(|err| err.to_string())
}

/// 開いた印の置き場 `dir` から `source` の印を読む（[`load_manifests`]）。
fn read_markers(
    dir: &dyn ArchiveDir,
    source: &SourceRef,
) -> Result<(Vec<CheckedManifest>, Vec<ManifestName>), String> {
    let stem = source.stem();
    read_markers_where(dir, &|parsed| parsed.stem == stem)
}

/// 開いた印の置き場 `dir` から、名前をほどいた姿が `wanted` に当たる印を読む（[`read_markers`]）。
fn read_markers_where(
    dir: &dyn ArchiveDir,
    wanted: &dyn Fn(&ManifestName) -> bool,
) -> Result<(Vec<CheckedManifest>, Vec<ManifestName>), String> {
    let names = dir
        .list_names()
        .map_err(|err| format!("{} を読めません: {err}", dir.display_path().display()))?;
    let probe = DirProbe::new(dir);
    let mut checked = Vec::new();
    let mut unreadable = Vec::new();
    for file_name in &names {
        let file_name = file_name.as_str();
        // 一時の名前（`.tmp` で終わる）は `is_manifest_file_name` に当たらない。
        if !naming::is_manifest_file_name(file_name) {
            continue;
        }
        let Some(parsed) = naming::parse_manifest_file_name(file_name) else {
            continue;
        };
        if !wanted(&parsed) {
            continue;
        }
        let manifest = match read_manifest(dir, file_name) {
            Ok(manifest) => manifest,
            Err(err) => {
                eprintln!(
                    "banto: 完了の印 {file_name} を読めません（読めない印として数えます）: {err}"
                );
                unreadable.push(parsed);
                continue;
            }
        };
        match CheckedManifest::check(manifest, &probe, None) {
            Ok(manifest) => checked.push(manifest),
            Err(CheckError::Manifest(err)) => {
                eprintln!("banto: 完了の印 {file_name} を受け付けません（読めない印として数えます）: {err}");
                unreadable.push(parsed);
            }
            // 成果物を見られなかった: 無効と決めつけて作り直さない（後でやり直す）。
            Err(err @ CheckError::Io { .. }) => return Err(err.to_string()),
        }
    }
    Ok((checked, unreadable))
}

/// tstore の `samples_<n>` の番号。
fn table_index(table_name: &str) -> Result<u32, String> {
    table_name
        .strip_prefix("samples_")
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| format!("表の名前 {table_name} が想定外です"))
}

/// tstore のグループの写し（表の番号の昇順）。
fn raw_groups(reader: &TsReader) -> Result<Vec<RawGroup>, String> {
    let mut groups = reader
        .groups()
        .iter()
        .map(|group| {
            Ok(RawGroup {
                key: group.key.clone(),
                name: group.name.clone(),
                period_ms: group.period_ms,
                table_index: table_index(&group.table_name)?,
                columns: group
                    .columns
                    .iter()
                    .map(|column| RawColumn {
                        tstore_column: column.column_name.clone(),
                        tag_key: column.tag_key.clone(),
                        tag_name: column.tag_name.clone(),
                        data_type: column.data_type.clone(),
                        unit: column.unit.clone(),
                        decimals: column.decimals,
                    })
                    .collect(),
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    groups.sort_by_key(|group| group.table_index);
    Ok(groups)
}

fn to_raw_rows(samples: Vec<banto_tstore::Sample>) -> Vec<RawRow> {
    samples
        .into_iter()
        .map(|sample| RawRow {
            ptime_ms: sample.ptime_ms,
            values: sample.values,
        })
        .collect()
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|err| format!("書き出しの処理が異常終了しました: {err}"))
}

/// 1 ファイルを締める（モジュール doc「1 ファイルの扱い」）。
async fn close_file(
    place: &DataPlace,
    data_root: &Arc<dyn ArchiveDir>,
    name: &str,
    clock: &dyn Clock,
    stop: &watch::Receiver<bool>,
) -> Result<(FileOutcome, Option<correct::ClosedSource>), String> {
    let reader = TsReader::open_in(place, name)
        .await
        .map_err(|err| err.to_string())?;
    let result = close_open_file(&reader, data_root, name, clock, stop).await;
    reader.close().await;
    result
}

async fn close_open_file(
    reader: &TsReader,
    data_root: &Arc<dyn ArchiveDir>,
    name: &str,
    clock: &dyn Clock,
    stop: &watch::Receiver<bool>,
) -> Result<(FileOutcome, Option<correct::ClosedSource>), String> {
    let source = source_of(reader, name)?;
    let groups = raw_groups(reader)?;
    let (checked, unreadable) = {
        let (data_root, source) = (Arc::clone(data_root), source.clone());
        blocking(move || load_manifests(&*data_root, &source)).await??
    };

    // 今の版（版の数を持たない古いファイルは今の中身のハッシュ）。
    let data_version = reader.data_version().await.map_err(|err| err.to_string())?;
    let content_hash = match data_version {
        Some(_) => None,
        None => match hash_contents(reader, &groups, stop).await? {
            Some(hash) => Some(hash),
            None => return Ok((FileOutcome::Stopped, None)),
        },
    };
    let current = TstoreFile {
        source: source.clone(),
        data_version,
        content_hash,
    };
    if let Some(valid) = valid_manifest(&source, Some(&current), &checked, &unreadable) {
        let done = correct::ClosedSource::new(name, valid.manifest().clone());
        // 有効な印が読めても、改名の後のフォルダの確定に失敗した回の残りかもしれない。
        // 確定をやり直し、失敗したら UpToDate にしない（次のやり直しの対象）。
        let (data_root, source) = (Arc::clone(data_root), source.clone());
        blocking(move || resync_marker_dirs(&*data_root, &source)).await??;
        return Ok((FileOutcome::UpToDate, Some(done)));
    }
    // 同名でも id が違えば別の元として世代を振る。以前に締めた日への後書きではある。
    let rewritten = checked
        .iter()
        .any(|c| c.manifest().source.file_name() == source.file_name() && c.is_complete());
    let generation = next_generation(
        &source,
        checked.iter().map(CheckedManifest::manifest),
        &unreadable,
    );
    match export(reader, data_root, &source, generation, &groups, clock, stop).await? {
        Some(manifest) => Ok((
            FileOutcome::Exported {
                generation,
                rewritten,
            },
            Some(correct::ClosedSource::new(name, manifest)),
        )),
        None => Ok((FileOutcome::Stopped, None)),
    }
}

/// 開いた元 `reader`（名前 `name`）の [`SourceRef`]。
fn source_of(reader: &TsReader, name: &str) -> Result<SourceRef, String> {
    SourceRef::new(
        name,
        reader.file_id().map(str::to_string),
        reader.created_at_ms(),
    )
    .map_err(|err| err.to_string())
}

/// 有効な印のある年月のフォルダ（と親の `archive`・置き場の根）の項目の確定をやり直す
/// （[`resync_archive_dir`]）。`sync` は unix では `fsync` 1 回で軽いので毎回行う。
fn resync_marker_dirs(data_root: &dyn ArchiveDir, source: &SourceRef) -> Result<(), String> {
    let archive_path = data_root.display_path().join(ARCHIVE_DIR);
    data_root.sync().map_err(|err| {
        format!(
            "{} を確定できません: {err}",
            data_root.display_path().display()
        )
    })?;
    let Some(archive) = data_root
        .open_dir(ARCHIVE_DIR)
        .map_err(|err| format!("{} を開けません: {err}", archive_path.display()))?
    else {
        return Ok(());
    };
    resync_archive_dir(&*archive, source).map_err(|err| err.to_string())
}

/// 版の数を持たない古いファイルの今の中身のハッシュ（書き出しと同じ作り方）。止める合図で
/// やめたら `None`。
async fn hash_contents(
    reader: &TsReader,
    groups: &[RawGroup],
    stop: &watch::Receiver<bool>,
) -> Result<Option<String>, String> {
    let mut snapshot = reader
        .begin_snapshot()
        .await
        .map_err(|err| err.to_string())?;
    let mut hasher = ContentHasher::new();
    for group in groups {
        hasher.begin_group(group).map_err(|err| err.to_string())?;
        let mut after = None;
        loop {
            if stop_requested(stop) {
                let _ = snapshot.finish().await;
                return Ok(None);
            }
            let rows = snapshot
                .next_rows(&group.key, after, ROWS_PER_CHUNK)
                .await
                .map_err(|err| err.to_string())?;
            let done = rows.len() < ROWS_PER_CHUNK;
            after = rows.last().map(|row| row.ptime_ms).or(after);
            hasher
                .add_rows(&to_raw_rows(rows))
                .map_err(|err| err.to_string())?;
            if done {
                break;
            }
        }
    }
    snapshot.finish().await.map_err(|err| err.to_string())?;
    Ok(Some(hasher.finish()))
}

/// 書きかけのグループの一時のファイル 3 つを消す（印を置く前なので読み手には見えない）。
fn discard_temps(dir: &dyn ArchiveDir, source: &SourceRef, generation: u32, groups: &[RawGroup]) {
    for group in groups {
        for kind in [ArtifactKind::Raw, ArtifactKind::Agg1m, ArtifactKind::Agg1h] {
            let _ = dir.remove(&temp_artifact_name(
                source,
                generation,
                kind,
                group.table_index,
            ));
        }
    }
}

/// 1 つの読み取りのトランザクションで版と全部のグループの行を読み、新しい世代を書いて公開し、
/// 公開した印を返す。止める合図でやめたら `Ok(None)`（一時のファイルは消す）。合図は公開の直前にも見るが、
/// **公開を始めたら中断せず最後まで終える**。
async fn export(
    reader: &TsReader,
    data_root: &Arc<dyn ArchiveDir>,
    source: &SourceRef,
    generation: u32,
    groups: &[RawGroup],
    clock: &dyn Clock,
    stop: &watch::Receiver<bool>,
) -> Result<Option<Manifest>, String> {
    let dir = {
        let (data_root, source) = (Arc::clone(data_root), source.clone());
        blocking(move || ensure_marker_dir(&*data_root, &source)).await??
    };
    let mut snapshot = reader
        .begin_snapshot()
        .await
        .map_err(|err| err.to_string())?;
    let data_version = snapshot.data_version();
    // 版の数を持たない古いファイルは、書き出す行から中身のハッシュを作って版にする。
    let mut hasher = data_version.is_none().then(ContentHasher::new);
    let mut spans = Vec::new();
    let mut files = Vec::new();
    let result: Result<bool, String> = async {
        for group in groups {
            if let Some(hasher) = hasher.as_mut() {
                hasher.begin_group(group).map_err(|err| err.to_string())?;
            }
            let writer = {
                let (dir, source, group) = (dir.clone(), source.clone(), group.clone());
                blocking(move || GroupWriter::create(&dir, &source, generation, &group))
                    .await?
                    .map_err(|err| err.to_string())?
            };
            let mut writer = Some(writer);
            let mut after = None;
            loop {
                if stop_requested(stop) {
                    drop(writer.take());
                    return Ok(false);
                }
                let rows = snapshot
                    .next_rows(&group.key, after, ROWS_PER_CHUNK)
                    .await
                    .map_err(|err| err.to_string())?;
                let done = rows.len() < ROWS_PER_CHUNK;
                after = rows.last().map(|row| row.ptime_ms).or(after);
                let rows = to_raw_rows(rows);
                if let Some(hasher) = hasher.as_mut() {
                    hasher.add_rows(&rows).map_err(|err| err.to_string())?;
                }
                if !rows.is_empty() {
                    let mut moved = writer.take().expect("書き手は塊の間だけ外へ出す");
                    let (moved, written) = blocking(move || {
                        let written = moved.write_rows(&rows);
                        (moved, written)
                    })
                    .await?;
                    writer = Some(moved);
                    written.map_err(|err| err.to_string())?;
                }
                if done {
                    break;
                }
            }
            let writer = writer.take().expect("書き手は塊の間だけ外へ出す");
            match blocking(move || writer.finish()).await? {
                Ok(artifacts) => {
                    spans.push(artifacts.group_span(group));
                    files.extend(artifacts.entries(source, generation, group));
                }
                // 行の無いグループは載せない（成果物も作らない。§4.3）。
                Err(RawParquetError::Empty) => {}
                Err(err) => return Err(err.to_string()),
            }
        }
        Ok(true)
    }
    .await;
    // 読み終えた（または失敗・中断した）ので、すぐスナップショットを閉じる。
    let finished = snapshot.finish().await;
    match result {
        Ok(true) => {}
        Ok(false) => {
            let (dir, source, groups) = (dir.clone(), source.clone(), groups.to_vec());
            let _ = blocking(move || discard_temps(&*dir, &source, generation, &groups)).await;
            return Ok(None);
        }
        Err(err) => {
            let (dir, source, groups) = (dir.clone(), source.clone(), groups.to_vec());
            let _ = blocking(move || discard_temps(&*dir, &source, generation, &groups)).await;
            return Err(err);
        }
    }
    if let Err(err) = finished {
        let (dir, source, groups) = (dir.clone(), source.clone(), groups.to_vec());
        let _ = blocking(move || discard_temps(&*dir, &source, generation, &groups)).await;
        return Err(err.to_string());
    }
    // 公開を始めたら止めない。始める前の最後の確かめ（最後の塊の後・圧縮の間に合図が来ていた
    // 場合）。
    #[cfg(test)]
    tests::before_publish_hook();
    if stop_requested(stop) {
        let (dir, source, groups) = (dir.clone(), source.clone(), groups.to_vec());
        let _ = blocking(move || discard_temps(&*dir, &source, generation, &groups)).await;
        return Ok(None);
    }
    let source_version = match (data_version, hasher) {
        (Some(version), _) => SourceVersion::DataVersion(version),
        (None, Some(hasher)) => hasher.finish_version(),
        (None, None) => unreachable!("版の数が無ければハッシュを作っている"),
    };
    let manifest = Manifest {
        format_version: MANIFEST_FORMAT_VERSION,
        source: source.clone(),
        source_version,
        generation,
        groups: spans,
        files,
        written_at_ms: clock.now_ms(),
    };
    let published = {
        let (dir, manifest) = (dir.clone(), manifest.clone());
        blocking(move || publish_generation(&*dir, &manifest)).await?
    };
    if let Err(err) = published {
        let (source, groups) = (source.clone(), groups.to_vec());
        let _ = blocking(move || discard_temps(&*dir, &source, generation, &groups)).await;
        return Err(err.to_string());
    }
    Ok(Some(manifest))
}

/// `source` の印の置き場（`archive`・年・月のフォルダ）を作る（あれば開く）。作った項目は親を
/// 確定する。
fn ensure_marker_dir(
    data_root: &dyn ArchiveDir,
    source: &SourceRef,
) -> Result<Arc<dyn ArchiveDir>, String> {
    let archive_path = data_root.display_path().join(ARCHIVE_DIR);
    let archive = data_root
        .ensure_dir(ARCHIVE_DIR)
        .and_then(|archive| data_root.sync().map(|()| archive))
        .map_err(|err| format!("{} を作れません: {err}", archive_path.display()))?;
    ensure_archive_dir(&*archive, source).map_err(|err| err.to_string())
}

/// 巡回をやり直すか（モジュール doc「いつ・どれを締めるか」）。境が前回と違う（起動直後・
/// 日付が進んだ・時計が戻った）か、失敗のやり直しの時刻を過ぎた（時計が戻ってやり直しの
/// 時刻より `retry_after` 以上前になったときも）とき。
pub fn needs_pass(
    last_cutoff: Option<LocalDate>,
    cutoff: LocalDate,
    retry_at_ms: Option<i64>,
    now_ms: i64,
    retry_after: Duration,
) -> bool {
    let retry_ms = i64::try_from(retry_after.as_millis()).unwrap_or(i64::MAX);
    last_cutoff != Some(cutoff)
        || retry_at_ms.is_some_and(|at| now_ms >= at || now_ms < at.saturating_sub(retry_ms))
}

/// 見送りのやり直しの時刻を過ぎたか（時計が時刻より `retry` 以上前へ戻ったときも）。
fn retry_due(at_ms: Option<i64>, now_ms: i64, retry: Duration) -> bool {
    let retry_ms = i64::try_from(retry.as_millis()).unwrap_or(i64::MAX);
    at_ms.is_some_and(|at| now_ms >= at || now_ms < at.saturating_sub(retry_ms))
}

/// 起動時 + 締める日付の境が変わるたびに巡回し続ける（止め方はモジュール doc）。呼び出し側が
/// spawn する（[`crate::retention::spawn_holding`]）。
///
/// 置き場は持ち主（`StoreOwner`）から取る。締めるファイルと除外する日付が別の置き場を指さない
/// ため。差し替えるのは [`run_with`]。
pub async fn run<S: StoreOwner>(collect: S, clock: Arc<dyn Clock>, stop: watch::Receiver<bool>) {
    run_with_events(collect, None, clock, stop).await
}

/// 全体の巡回では値の後に同じ置き場の出来事を締める。見送った値だけの再巡回には含めない。
pub async fn run_with_events<S: StoreOwner>(
    collect: S,
    events: Option<Arc<EventStore>>,
    clock: Arc<dyn Clock>,
    stop: watch::Receiver<bool>,
) {
    run_with_pass_notifications(collect, events, clock, stop, None).await
}

/// 起動時を含む全体の巡回と、見送り分を締められた部分巡回の後に知らせる。
/// 失敗した元があっても他の元は使える。受け手は全体を調べるので、処理中の
/// 複数の通知は watch でまとめ、締める側では受け手を待たない。
pub async fn run_with_pass_notifications<S: StoreOwner>(
    collect: S,
    events: Option<Arc<EventStore>>,
    clock: Arc<dyn Clock>,
    stop: watch::Receiver<bool>,
    passes: Option<watch::Sender<()>>,
) {
    let place = collect.data_place();
    run_scheduled(
        place,
        pinned_for(collect),
        events,
        clock,
        Schedule {
            interval: CHECK_INTERVAL,
            retry_after: RETRY_AFTER,
            deferred_retry: DEFERRED_RETRY,
        },
        stop,
        passes,
    )
    .await
}

/// [`run`] の締めない日付の口・時計・間隔を差し替えられる版（試験用に公開）。
pub async fn run_with(
    place: DataPlace,
    pinned: PinnedDates,
    clock: Arc<dyn Clock>,
    interval: Duration,
    retry_after: Duration,
    deferred_retry: Duration,
    stop: watch::Receiver<bool>,
) {
    run_scheduled(
        place,
        pinned,
        None,
        clock,
        Schedule {
            interval,
            retry_after,
            deferred_retry,
        },
        stop,
        None,
    )
    .await
}

struct Schedule {
    interval: Duration,
    retry_after: Duration,
    deferred_retry: Duration,
}

async fn run_scheduled(
    place: DataPlace,
    pinned: PinnedDates,
    events: Option<Arc<EventStore>>,
    clock: Arc<dyn Clock>,
    Schedule {
        interval,
        retry_after,
        deferred_retry,
    }: Schedule,
    mut stop: watch::Receiver<bool>,
    passes: Option<watch::Sender<()>>,
) {
    let mut last_cutoff: Option<LocalDate> = None;
    let mut retry_at_ms: Option<i64> = None;
    let mut deferred: Vec<LocalDate> = Vec::new();
    let mut deferred_at_ms: Option<i64> = None;
    let log = StoreLog {
        clock: clock.as_ref(),
        store: events.as_deref(),
    };
    let after_ms = |d: Duration| i64::try_from(d.as_millis()).unwrap_or(i64::MAX);
    loop {
        if stop.has_changed().is_err() || *stop.borrow_and_update() {
            return;
        }
        let cutoff = closing_cutoff(clock.as_ref());
        if needs_pass(
            last_cutoff,
            cutoff,
            retry_at_ms,
            clock.now_ms(),
            retry_after,
        ) {
            let pinned_dates = pinned().await;
            let mut report = close_pass_with_budget(
                &place,
                archive_root(&place),
                log,
                &pinned_dates,
                &stop,
                None,
                correct::CORRECTION_VALUE_BUDGET,
            )
            .await;
            if report.stopped || stop_requested(&stop) {
                return;
            }
            let mut visited_until = cutoff;
            if let Some(store) = events.as_deref() {
                // 値の巡回中に時計が戻った場合も、開始時の境まで候補を調べる。
                // 見送った日を覚えておけば、次の時計確認までに元の境に戻っても拾える。
                visited_until = event_export::close_pass(
                    store,
                    &archive_root(&place),
                    cutoff,
                    clock.as_ref(),
                    &stop,
                    &mut report,
                )
                .await;
                if report.stopped {
                    return;
                }
            }
            last_cutoff = Some(visited_until);
            retry_at_ms = (!report.failed.is_empty())
                .then(|| clock.now_ms().saturating_add(after_ms(retry_after)));
            // 全体の巡回は見送りも含むので、その結果で置き換える。
            deferred = report.deferred;
            deferred_at_ms = (!deferred.is_empty())
                .then(|| clock.now_ms().saturating_add(after_ms(deferred_retry)));
            if stop_requested(&stop) {
                return;
            }
            if let Some(tx) = &passes {
                tx.send_replace(());
            }
            #[cfg(test)]
            tests::after_pass_hook();
        } else if !deferred.is_empty() && retry_due(deferred_at_ms, clock.now_ms(), deferred_retry)
        {
            // 見送った日付だけ（書き手が解放したかもしれない）。
            let pinned_dates = pinned().await;
            let report = close_pass_with_budget(
                &place,
                archive_root(&place),
                log,
                &pinned_dates,
                &stop,
                Some(&deferred),
                correct::CORRECTION_VALUE_BUDGET,
            )
            .await;
            if report.stopped {
                return;
            }
            if !report.failed.is_empty() {
                // 失敗は失敗のやり直し（全体を 1 時間後）の条件で拾う。先に予定した全体の
                // 再巡回より後ろへずらさない（早い方を残す）。
                let new_at = clock.now_ms().saturating_add(after_ms(retry_after));
                retry_at_ms = Some(retry_at_ms.map_or(new_at, |at| at.min(new_at)));
            }
            // まだ書き手が開いたままの間は、5 分ごとに全体を再計算させない。
            if stop_requested(&stop) {
                return;
            }
            if let Some(tx) = passes
                .as_ref()
                .filter(|_| !report.exported.is_empty() || report.up_to_date > 0)
            {
                tx.send_replace(());
            }
            deferred = report.deferred;
            deferred_at_ms = (!deferred.is_empty())
                .then(|| clock.now_ms().saturating_add(after_ms(deferred_retry)));
            #[cfg(test)]
            tests::after_pass_hook();
        }
        tokio::select! {
            _ = tokio::time::sleep(interval) => {}
            changed = stop.changed() => {
                if changed.is_err() {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "archive_tests.rs"]
mod tests;
