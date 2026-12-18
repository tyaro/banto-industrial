//! 時刻の重なる組の補正の集計を、締める巡回から作る（#1306 段 3 ③b-1・③b-2。設計書
//! `docs/historian/historian-archive-design.md` の §7「時刻の重なり」・§12 の 3）。
//!
//! 部品（組の決め方・突き合わせ・補正の集計の書き出し・補正の印と有効の判定・公開）は
//! `banto-tarchive` の `correction`・`correction_manifest`・`publish` にあり、ここはそれを締める巡回
//! （[`super::close_pass`]）につなぐだけ。巡回で全部のファイルを締めた**後**に 1 回、補正の巡回を
//! 行う（見送った日付だけのやり直しでは行わない。ほかの日付の元を見ていないので組を正しく
//! 決められないため）。
//!
//! # 元の一覧
//!
//! * その巡回で締め終わった tstore のファイル（今の版と一致する有効な元ごとの印があるもの。
//!   [`ClosedSource`]）。範囲は印のグループの `ptime` の範囲（[`GroupSpan`]）。
//! * tstore のファイルが無くなって印だけがある元（有効な印の `groups` の範囲だけ使う）。有効な印が
//!   無い元は落とさない（落とすと、その元を含めない組で補正を公開しうる）:
//!   * **最新の範囲が確かめられない**元（その元の一番大きい世代の印を読めない。読めない印しか
//!     無い元も、古い世代の印は読めるが最新の世代を読めない元も）は、読めない最新の世代で範囲が
//!     伸びたりグループが増えたりしうるので、古い印の範囲は使わず、名前の日付 D から**見積もりの
//!     範囲** `[D の UTC の 0 時 − 38 時間, D の UTC の 0 時 + 62 時間)`（[`ESTIMATE_BEFORE_MS`]・
//!     [`ESTIMATE_AFTER_MS`]。tstore の読む側が許す 24 時間・48 時間に時差の最大 14 時間を足す）を
//!     作る。グループは分からないので**どの鍵の組にも**掛かるものとして扱い（「組ごとの扱い」の
//!     0. の a）、巡回ごとに 1 回その印の名前を失敗（`PassReport::failed`）に載せる。
//!   * 最新の世代の印は読めたが成果物が欠けた・大きさが違う元は「元はあるが読めない」として
//!     組を決め（範囲は最新の世代の印の `groups`。読めたので信頼できる）、その元を含む組は失敗に
//!     する（「組ごとの扱い」の 0. の b）。
//!
//!   探すのは、
//!   締め終わった元のグループの範囲の前後 [`ARCHIVED_MARGIN_MS`] に掛かる年月のフォルダだけ
//!   （tstore は書き先の日付を書く時の時計で選び、読む側は日の 0 時 − 24 時間〜+48 時間の `ptime`
//!   を許す〔`banto-tstore` の `findable.rs`〕ので、重なりうる元の日付はその範囲に入る。時差の分の
//!   余裕も含めて 3 日）。一覧にある tstore のファイルと同じ名前の印は、そのファイルを開いて
//!   id が違うと分かったとき（同じ名前で作り直された）だけ、消えた元として扱う。
//! * 締めていない元（印が無い・版が合わない・書き手が開いている・今日のファイル・失敗した）は
//!   今回の組に入れない（次の巡回で締めてから）。その元が重なっていれば、後で補正の印が
//!   「新しく加わった元」で無効になり、作り直す。
//!
//! # 組ごとの扱い
//!
//! 締め終わった tstore の元を 1 つ以上含む組（`plan_corrections`）だけを扱う:
//!
//! 0. 補正の印を読む前に:
//!    * a. 組の元のそのグループの範囲の和（閉区間 `[最小, 最大]`）が、最新の範囲が確かめられない
//!      消えた元の見積もりの範囲（半開区間 `[始め, 終わり)`）のどれかと交われば（`最小 < 終わり`
//!      かつ `始め ≦ 最大`）、補正を作らず見送る（`PassReport::corrections_skipped`。その元を
//!      含めない補正を公開しうるため。失敗の一覧にはその元の名前を巡回ごとに 1 回だけ載せ、組ごと
//!      には重ねない）。1. より前に見るのは、最新の範囲が分からない以上、既存の補正の印が有効か
//!      （その元を記録すべきか）も確かめられないため。そのため、その元の印が読めるようになるまで
//!      毎巡回見送りが出る。交わらない組は今までどおり。
//!    * b. 組に「元はあるが読めない」消えた元があれば、補正を作らず巡回の失敗（7.）にする（2 段目の
//!      成果物が印と合わない旨。ほかの組は続け、1 時間後にやり直す）。1. より前に見るのは、その元を
//!      記録した古い補正の印が有効に見えても、置き場の不変条件が崩れているので知らせるため。
//! 1. 組の元のフォルダの補正の印を読む。名前の元（組の中で一番後から書かれた元）のフォルダに、
//!    一覧がそろい、`correction_validity` で有効で、組の元をちょうど全部記録している印があれば
//!    何もしない（年月のフォルダの確定だけやり直す。①a と同じ）。
//! 2. 組に tstore の無い元（印だけの元）と tstore のある元が両方あるのは「確定した日への
//!    書き込み」（時計の異常のしるし。tstore の消えた確定した元と範囲が重なる新しい元がある）
//!    なので、1. で何もしなかったときは、補正を作った・作らなかったにかかわらず、それと分かる
//!    文言でログに出す（出来事 §10 はまだ無いのでログだけ。1. の有効な印があるときは毎巡回は
//!    出さない）。組はそのまま作る（4.）。
//! 3. 版の数を持たない古い元（印の版が中身のハッシュ）を含む組は、tstore の有無にかかわらず
//!    作らない（スナップショットの中身のハッシュを読み直して確かめる口が要るため。ログだけ。
//!    オーナー決定 2026-12-07）。
//! 4. 作るとき: 組の元を 1 つずつ読む。
//!    * tstore のある元: 開き直して `begin_snapshot` し、スナップショットの版が元ごとの印の版と
//!      同じかを確かめ（違えば今回は作らない。次の巡回で締め直してから）、補正の 1 時間の桶
//!      （`CorrectionPlan::covered` に `HOUR_MS`）に入る行だけを読む（`after_ptime` を桶の
//!      始まりの直前から始め、桶の終わりを越えたら止める。桶の外の行は持たない）。補正の印の
//!      元の版はスナップショットの版。
//!    * tstore の無い元: 元ごとの有効な印の `files` から、そのグループの生の値の項目を 1 つ探し、
//!      印のフォルダで `read_raw_rows`（`spawn_blocking`）で同じ桶の行を読む（大きさ・SHA-256・
//!      メタデータを確かめてから読む）。補正の印の元の版は印の版、範囲は印のグループの範囲。
//!      項目が無い・読めない（大きさ・ハッシュ・メタデータの不一致・I/O）ときは巡回の失敗（7.）。
//!      2 段目の成果物が印と合わないのは置き場の不変条件が崩れたしるしで、「作らないのが正しい
//!      結果」（5.）とは違うので、見送りにせず失敗の一覧に出して気づけるようにする（一時の I/O は
//!      やり直しで直る。大きさ・ハッシュの不一致は直らないので、壊れたか差し替わったと分かる
//!      文言にする）。
//!
//!    `write_correction`（`spawn_blocking`）→ `publish_correction` → 年月のフォルダの確定。世代は
//!    名前の元のフォルダの印（読めない印の名前も）から `next_correction_generation`。
//! 5. 周期・型・単位の混ざる組（`MixedPeriod`・`MixedDataType`・`MixedUnit`）は作らないのが
//!    正しい結果（読む側が生の値から集計し直す）なので、ログに組の元と理由を 1 行出し、失敗に
//!    しない。巡回ごとに 1 組 1 行（組は巡回で 1 度だけ扱う）。
//! 6. 前の補正の印（組の元を記録している同じグループの印のうち、書いた時刻の一番新しいもの）が
//!    あって作り直したときは、組の元に「前の印に記録された版と今の版が違う元」「前の印に無い
//!    新しく加わった元」があれば、確定した日への書き込みとしてログに出す。
//! 7. その他の誤りは巡回の失敗（`PassReport::failed`。①a と同じく 1 時間後に巡回をやり直す）。
//!
//! # 止め方
//!
//! 組の間・行の塊の読み込みの間・2 段目の生の値の読み込み（ハッシュの照合を含む）の途中・公開の直前で
//! 止める合図を見て、公開の前なら一時のファイルを
//! 消して抜ける。**公開を始めたら最後まで終える**（①a と同じ）。
//!
//! # メモリ
//!
//! `write_correction` の口が 1 組の全部の元の行を受けるので、1 組の補正の 1 時間の桶の行を
//! まとめて持ち、`write_correction` がさらに複製する。重なりが短ければ数時間分だが、**大きな
//! 巻き戻り**（何日分も同じ時間帯を書き直した）では組の範囲が長くなる。そこで 1 組の全部の元の
//! 「読んだ行数 × そのグループの列の数」の合計（値の数）に [`CORRECTION_VALUE_BUDGET`] の予算を
//! 設け、行の塊ごとに数えて超えたらその組の読み込みを打ち切り、補正を書かず公開もせずに
//! `Skipped` として次の組へ進む（巡回の失敗にしない。読む側は生の値から集計し直す）。
//! 予算は tstore のある元と tstore の無い元で共有する: tstore の無い元は残りの予算を
//! `read_raw_rows` に渡し（Arrow のバッチごとに数え、超えたら `RawRead::OverBudget`）、返った
//! 「行数 × 列の数」を残りから引く。読み終えた後、書く前にも、突き合わせの後の大きさ（異なる時刻の数 × `tag_key` で合わせた
//! 列の数）を同じ予算で確かめ、超えたら同じく `Skipped` にする。
//! ストリーミングで書く形は後の段。
//!
//! # 入れていないもの
//!
//! グループをまたぐ重なり（#1437）・`find_prev_value` が補正の桶をまたぐとき・保持の削除（②）と
//! 古い世代の掃除（④）での補正の印の扱いは後の段。

use std::sync::Arc;

use banto_tarchive::naming::{self, CorrectionName, ManifestName};
use banto_tarchive::{
    correction_validity, next_correction_generation, plan_corrections, publish_correction,
    read_correction, valid_manifest, write_correction, ArchiveDir, CheckError, CheckedCorrection,
    CheckedManifest, CorrectionError, CorrectionInput, CorrectionManifest, CorrectionPlan,
    CurrentVersion, DirProbe, FilesState, GroupSpan, Incomplete, KnownSource, Manifest, RawGroup,
    RawRow, SourceRef, SourceSpans, SourceVersion, TstoreFile, HOUR_MS,
};
use banto_tarchive::{read_raw_rows, ArtifactEntry, ArtifactKind, RawRead, RawReadError};
use banto_tstore::{Clock, DataPlace, LocalDate, TsReader, TsSnapshot};
use tokio::sync::watch;

use super::store_events::{digest, source_target, StoreLog};
use super::{
    blocking, ensure_marker_dir, open_marker_dir, raw_groups, read_markers_where,
    resync_marker_dirs, source_of, stop_requested, to_raw_rows, PassReport, ARCHIVE_DIR,
    ROWS_PER_CHUNK,
};

/// 消えた元を探す年月のフォルダの、締め終わった元の範囲の前後の余裕（モジュール冒頭）。
pub const ARCHIVED_MARGIN_MS: i64 = 3 * 86_400_000;

/// 巡回で締め終わった tstore の元（今の版と一致する有効な元ごとの印）。
#[derive(Debug, Clone)]
pub(super) struct ClosedSource {
    /// tstore のファイル名。
    name: String,
    /// 有効な元ごとの印（範囲と版）。
    pub(super) manifest: Manifest,
    /// 印の版を今の版とした tstore のファイル（補正の印の有効の判定に渡す）。
    file: TstoreFile,
}

impl ClosedSource {
    pub(super) fn new(name: &str, manifest: Manifest) -> Self {
        let (data_version, content_hash) = match &manifest.source_version {
            SourceVersion::DataVersion(version) => (Some(*version), None),
            SourceVersion::ContentHash(hash) => (None, Some(hash.clone())),
        };
        let file = TstoreFile {
            source: manifest.source.clone(),
            data_version,
            content_hash,
        };
        Self {
            name: name.to_string(),
            manifest,
            file,
        }
    }
}

/// 組の元 1 つ（tstore が残っている元か、印だけの元）。
#[derive(Clone, Copy)]
struct Known<'a> {
    manifest: &'a Manifest,
    /// tstore のファイルが残っていれば `Some`。
    closed: Option<&'a ClosedSource>,
    /// 印だけの元で、使える（一覧のそろった有効な）印が無ければその理由（[`GoneSource::broken`]）。
    broken: Option<&'a str>,
}

/// tstore が消えて印だけがある元（モジュール冒頭の「元の一覧」）。
struct GoneSource {
    /// 有効な印。有効な印が無ければ、読めた最新の世代の印（範囲だけに使う）。
    manifest: Manifest,
    /// 有効な印が無い（最新の世代の印は読めたが、成果物が欠けた・大きさが違う）ときの理由。
    /// 最新の世代の印を読めない元はここでなく [`UnknownSource`]。この元を含む組は補正を公開せず
    /// 巡回の失敗にする（[`correct_group`]）。
    broken: Option<String>,
}

/// [`archived_sources`] の結果。
#[derive(Default)]
struct ArchivedSources {
    gone: Vec<GoneSource>,
    /// 最新の範囲が確かめられない消えた元（モジュール冒頭の「元の一覧」）。
    unknown: Vec<UnknownSource>,
}

/// 見積もりの範囲の、名前の日付の UTC の 0 時から前への幅。tstore の読む側が許す 24 時間
/// （`banto-tstore` の `findable.rs`: 日の 0 時 − 24 時間 ≦ `ptime` < 日の 0 時 + 48 時間）に、
/// 時差の最大 14 時間を足す（tstore は書き先の日付をローカルの時計で選ぶので、念のため時差の分も
/// 広げる。広げすぎは見送りが増えるだけで、狭すぎると重なる組の補正を公開しうる）。
pub const ESTIMATE_BEFORE_MS: i64 = (24 + 14) * HOUR_MS;

/// 見積もりの範囲の、名前の日付の UTC の 0 時から後ろへの幅（[`ESTIMATE_BEFORE_MS`] と同じ理由で、
/// 読む側の 48 時間に時差の最大 14 時間を足す）。
pub const ESTIMATE_AFTER_MS: i64 = (48 + 14) * HOUR_MS;

/// 最新の範囲が確かめられない（その元の一番大きい世代の印を読めない）消えた元。グループも
/// 範囲も分からないので、名前の日付から見積もった範囲 `[start_ms, end_ms)`（[`estimated_span`]）に
/// 掛かる**どの鍵の組にも**掛かるものとして扱う（モジュール冒頭の「組ごとの扱い」の 0.）。
struct UnknownSource {
    /// 読めない最新の世代の印のファイル名。
    name: String,
    /// 巡回の失敗に載せる理由。
    reason: String,
    start_ms: i64,
    end_ms: i64,
}

impl UnknownSource {
    fn new(name: &ManifestName, why: &str) -> Self {
        let file_name = format!(
            "{}.{}.g{:04}{}",
            name.stem,
            name.file_id.as_deref().unwrap_or(naming::NO_ID),
            name.generation,
            naming::MANIFEST_SUFFIX
        );
        let (start_ms, end_ms) = estimated_span(&name.stem);
        let reason = format!(
            "2 段目の印を読めません: tstore の消えた元 {} の最新の印 {file_name} を読めません（{why}）。最新の範囲が分からないので、見積もりの範囲（{}）に掛かる組の補正を公開しません",
            name.stem,
            describe_span(start_ms, end_ms)
        );
        Self {
            name: file_name,
            reason,
            start_ms,
            end_ms,
        }
    }

    /// 組の範囲（閉区間 `[min, max]`）と見積もりの範囲（半開区間 `[start, end)`）が交わるか。
    fn overlaps(&self, (min, max): (i64, i64)) -> bool {
        min < self.end_ms && self.start_ms <= max
    }
}

/// 元の名前（`stem` = `YYYYMMDD-NNN`）の日付 D から見積もった `ptime` の範囲（半開区間）:
/// `[D の UTC の 0 時 − ESTIMATE_BEFORE_MS, D の UTC の 0 時 + ESTIMATE_AFTER_MS)`。名前の日付を
/// 読めなければ全部の時刻（`[i64::MIN, i64::MAX)`）。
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

/// 見積もりの範囲の説明（ログ・理由）。
fn describe_span(start_ms: i64, end_ms: i64) -> String {
    if (start_ms, end_ms) == (i64::MIN, i64::MAX) {
        "名前の日付を読めないので全部の時刻".to_string()
    } else {
        format!("ptime が {start_ms} 以上 {end_ms} 未満〔UTC の epoch ms〕")
    }
}

/// 組の元のそのグループの範囲の和（閉区間 `[最小, 最大]`）。
fn plan_span(plan: &CorrectionPlan<'_>, members: &[Known<'_>]) -> Option<(i64, i64)> {
    members
        .iter()
        .flat_map(|k| &k.manifest.groups)
        .filter(|g| g.key == plan.group_key)
        .map(|g| (g.ptime_min_ms, g.ptime_max_ms))
        .reduce(|(lo, hi), (min, max)| (lo.min(min), hi.max(max)))
}

impl<'a> Known<'a> {
    fn source(&self) -> &'a SourceRef {
        &self.manifest.source
    }

    fn version(&self) -> CurrentVersion<'a> {
        match self.closed {
            Some(closed) => CurrentVersion::Tstore(&closed.file),
            None => CurrentVersion::Archived(&self.manifest.source_version),
        }
    }
}

/// 1 組の結果。
enum GroupOutcome {
    UpToDate,
    /// 補正の集計を公開した（補正の印のファイル名、作り直しの説明）。
    Written {
        file_name: String,
        rewrite: Option<Rewrite>,
    },
    /// 作らなかった（理由。失敗ではない）。
    Skipped(String),
    Stopped,
}

/// 前の補正の印からの作り直しの中身（モジュール冒頭の 6）。
struct Rewrite {
    previous: String,
    changed: Vec<SourceRef>,
    added: Vec<SourceRef>,
}

impl Rewrite {
    /// ログの「版の変わった元」「新しく加わった元」（あるものだけ）。
    fn details(&self) -> String {
        let labels = |sources: &[SourceRef]| {
            sources
                .iter()
                .map(source_label)
                .collect::<Vec<_>>()
                .join("・")
        };
        let mut out = String::new();
        if !self.changed.is_empty() {
            out.push_str(&format!("、版の変わった元: {}", labels(&self.changed)));
        }
        if !self.added.is_empty() {
            out.push_str(&format!("、新しく加わった元: {}", labels(&self.added)));
        }
        out
    }

    /// 確定した日への書き込みの形か。
    fn is_late_write(&self) -> bool {
        !self.changed.is_empty() || !self.added.is_empty()
    }

    fn affected(&self, source: &SourceRef) -> bool {
        self.changed
            .iter()
            .chain(&self.added)
            .any(|s| s.same_source(source))
    }
}

/// 元の説明（ファイル名と id の頭 8 文字。同じ名前で作り直された元を見分ける）。
fn source_label(source: &SourceRef) -> String {
    match source.file_id() {
        Some(id) => format!("{}#{}", source.file_name(), id.get(..8).unwrap_or(id)),
        None => source.file_name().to_string(),
    }
}

/// 組の説明（ログと `PassReport` の名前）。
fn describe(plan: &CorrectionPlan<'_>) -> String {
    let names: Vec<String> = plan.sources.iter().map(|s| source_label(s)).collect();
    format!("{}（グループ {}）", names.join("・"), plan.group_key)
}

/// 1 組の補正の読み込みの予算（値の数。組の全部の元の「読んだ行数 × そのグループの列の数」の
/// 合計）。1 値 8 バイトで約 128 MB、`write_correction` の複製を含めても数百 MB に収まる見込み。
/// 読み込みの途中の数えに加え、書く前に突き合わせの後の大きさ（異なる時刻の数 × `tag_key` で
/// 合わせた列の数。[`merged_cells`]）も同じ予算で確かめる。
pub const CORRECTION_VALUE_BUDGET: usize = 16_000_000;

/// `write_correction` の突き合わせの後の大きさ: 全部の元の行の異なる `ptime_ms` の数 ×
/// 全部の元の列を `tag_key` で合わせた数（`saturating_mul`）。
fn merged_cells<'a>(inputs: impl IntoIterator<Item = (&'a RawGroup, &'a [RawRow])>) -> usize {
    let mut times = std::collections::BTreeSet::new();
    let mut tags = std::collections::HashSet::new();
    for (group, rows) in inputs {
        tags.extend(group.columns.iter().map(|c| c.tag_key.as_str()));
        times.extend(rows.iter().map(|r| r.ptime_ms));
    }
    times.len().saturating_mul(tags.len())
}

/// 補正の巡回（モジュール冒頭）。`value_budget` は 1 組あたりの読み込みの予算
/// （[`CORRECTION_VALUE_BUDGET`]。試験は小さな値を渡す）。`closed` はこの巡回で締め終わった元、`listed` は巡回で見た
/// 全部の tstore のファイル名。
#[allow(clippy::too_many_arguments)] // 巡回の文脈（置き場・時計・止める合図・予算）を束ねるだけ
pub(super) async fn correction_pass(
    place: &DataPlace,
    data_root: &Arc<dyn ArchiveDir>,
    log: StoreLog<'_>,
    closed: &[ClosedSource],
    listed: &[String],
    stop: &watch::Receiver<bool>,
    value_budget: usize,
    report: &mut PassReport,
) {
    let clock = log.clock;
    if closed.is_empty() {
        return;
    }
    let archived = {
        let data_root = Arc::clone(data_root);
        let windows = month_windows(closed);
        let present: Vec<SourceRef> = closed.iter().map(|c| c.manifest.source.clone()).collect();
        let listed = listed.to_vec();
        match blocking(move || archived_sources(&*data_root, &windows, &present, &listed)).await {
            Ok(Ok(archived)) => archived,
            Ok(Err(err)) | Err(err) => {
                eprintln!(
                    "banto: 補正の集計の元の一覧（tstore の消えた元の印）を読めません（後でやり直します）: {err}"
                );
                log.failed("correction_list", "補正の元一覧", serde_json::Value::Null)
                    .await;
                report.failed.push((ARCHIVE_DIR.to_string(), err));
                return;
            }
        }
    };
    // 最新の範囲が確かめられない消えた元は、巡回ごとに 1 回だけ失敗に載せる（見積もりの範囲に
    // 掛かる組は下で見送り、組ごとには重ねて載せない。ほかの組は続ける）。
    for unknown in &archived.unknown {
        eprintln!("banto: {}", unknown.reason);
        // 読めない印の名前は正しい形式とは限らないので、そのまま公開しない。
        log.failed(
            "correction_source",
            "補正の元の印",
            serde_json::json!({"marker_hash":digest(&unknown.name)}),
        )
        .await;
        report
            .failed
            .push((unknown.name.clone(), unknown.reason.clone()));
    }
    let known: Vec<Known<'_>> = closed
        .iter()
        .map(|c| Known {
            manifest: &c.manifest,
            closed: Some(c),
            broken: None,
        })
        .chain(archived.gone.iter().map(|gone| Known {
            manifest: &gone.manifest,
            closed: None,
            broken: gone.broken.as_deref(),
        }))
        .collect();
    let spans: Vec<SourceSpans<'_>> = known
        .iter()
        .map(|k| SourceSpans {
            source: k.source(),
            groups: &k.manifest.groups,
        })
        .collect();
    for plan in plan_corrections(&spans) {
        // 締め終わった tstore の元を含まない組（印だけの元どうし）は扱わない。
        let members: Vec<Known<'_>> = plan
            .sources
            .iter()
            .filter_map(|s| known.iter().find(|k| k.source().same_source(s)).copied())
            .collect();
        if !members.iter().any(|k| k.closed.is_some()) {
            continue;
        }
        if stop_requested(stop) {
            report.stopped = true;
            return;
        }
        let label = describe(&plan);
        let late_write = late_write_note(&members);
        // 0. の a. 最新の範囲が確かめられない消えた元の見積もりの範囲に掛かる組は見送る（モジュール
        //    冒頭。有効な補正の印の判定〔1.〕より前）。
        let unsure: Vec<&UnknownSource> = match plan_span(&plan, &members) {
            Some(span) => archived
                .unknown
                .iter()
                .filter(|u| u.overlaps(span))
                .collect(),
            None => archived.unknown.iter().collect(),
        };
        let outcome = if unsure.is_empty() {
            correct_group(
                place,
                data_root,
                clock,
                &plan,
                &members,
                &known,
                stop,
                value_budget,
            )
            .await
        } else {
            let names: Vec<String> = unsure
                .iter()
                .map(|u| {
                    format!(
                        "{} の見積もりの範囲（{}）",
                        u.name,
                        describe_span(u.start_ms, u.end_ms)
                    )
                })
                .collect();
            Ok(GroupOutcome::Skipped(format!(
                "最新の印を読めない tstore の消えた元 {} と重なりうるので、補正を公開しません",
                names.join("・")
            )))
        };
        // 2. 印だけの元と tstore のある元の組は確定した日への書き込み（有効な印があれば出さない）。
        if let Some(note) = &late_write {
            if !matches!(outcome, Ok(GroupOutcome::UpToDate | GroupOutcome::Stopped)) {
                eprintln!("banto: 確定した日への書き込みがありました（時計の異常のしるし）。{label}: {note}");
                for member in members.iter().filter(|m| m.closed.is_some()) {
                    log.rewritten(member.manifest).await;
                }
            }
        }
        match outcome {
            Ok(GroupOutcome::UpToDate) => report.corrections_up_to_date += 1,
            Ok(GroupOutcome::Written { file_name, rewrite }) => {
                // 印だけの元との重なりは上で記録した。通常の初回の重なりは後書きに含めない。
                if let Some(change) = rewrite.as_ref().filter(|_| late_write.is_none()) {
                    for member in members.iter().filter(|m| change.affected(m.source())) {
                        log.rewritten(member.manifest).await;
                    }
                }
                match &rewrite {
                    Some(rewrite) if rewrite.is_late_write() => eprintln!(
                        "banto: 確定した日への書き込みがありました（時計の異常のしるし）。{label} の補正の集計を作り直しました（{file_name}。前の補正の印 {} から{}）",
                        rewrite.previous,
                        rewrite.details(),
                    ),
                    Some(rewrite) => eprintln!(
                        "banto: {label} の補正の集計を作り直しました（{file_name}。前の補正の印 {} が無効になったため）",
                        rewrite.previous,
                    ),
                    None => eprintln!(
                        "banto: 時刻の重なる {label} の補正の集計を作りました（{file_name}）"
                    ),
                }
                report.corrections.push(file_name);
            }
            Ok(GroupOutcome::Skipped(reason)) => {
                eprintln!("banto: {label} の補正の集計を作りませんでした: {reason}");
                report.corrections_skipped.push((label, reason));
            }
            Ok(GroupOutcome::Stopped) => {
                report.stopped = true;
                return;
            }
            Err(err) => {
                eprintln!("banto: {label} の補正の集計に失敗しました（後でやり直します）: {err}");
                let mut sources: Vec<_> =
                    members.iter().map(|m| source_target(m.manifest)).collect();
                sources.sort_by_cached_key(|source| source.to_string());
                log.failed(
                    "correction",
                    "補正の集計",
                    serde_json::json!({
                        "sources": sources, "group_hash": digest(plan.group_key),
                    }),
                )
                .await;
                report.failed.push((label, err));
            }
        }
    }
}

/// 組に tstore の無い元と tstore のある元が両方あれば、確定した日への書き込みの説明
/// （モジュール冒頭の「組ごとの扱い」の 2.）。
fn late_write_note(members: &[Known<'_>]) -> Option<String> {
    let labels = |gone: bool| -> Vec<String> {
        members
            .iter()
            .filter(|k| k.closed.is_none() == gone)
            .map(|k| source_label(k.source()))
            .collect()
    };
    let (gone, newer) = (labels(true), labels(false));
    (!gone.is_empty() && !newer.is_empty()).then(|| {
        format!(
            "tstore の消えた確定した元 [{}] と時刻の重なる新しい元 [{}] があります",
            gone.join("・"),
            newer.join("・"),
        )
    })
}

/// 年と月（比べるための組）。
type YearMonth = (i32, u32);

/// 締め終わった元のグループの範囲の前後 [`ARCHIVED_MARGIN_MS`] に掛かる年月（UTC の日付。両端を含む）。
fn month_windows(closed: &[ClosedSource]) -> Vec<(YearMonth, YearMonth)> {
    let month = |ms: i64| {
        let date = LocalDate::from_epoch_ms(ms, 0);
        (date.year, date.month)
    };
    closed
        .iter()
        .flat_map(|c| &c.manifest.groups)
        .map(|g| {
            (
                month(g.ptime_min_ms.saturating_sub(ARCHIVED_MARGIN_MS)),
                month(g.ptime_max_ms.saturating_add(ARCHIVED_MARGIN_MS)),
            )
        })
        .collect()
}

/// tstore が消えて印だけがある元（モジュール冒頭の「元の一覧」）。`present` は締め
/// 終わった元、`listed` は一覧にある全部の tstore のファイル名。
fn archived_sources(
    data_root: &dyn ArchiveDir,
    windows: &[(YearMonth, YearMonth)],
    present: &[SourceRef],
    listed: &[String],
) -> Result<ArchivedSources, String> {
    let open_error = |dir: &dyn ArchiveDir, name: &str, err: std::io::Error| {
        format!(
            "{} を開けません: {err}",
            dir.display_path().join(name).display()
        )
    };
    let list_error = |dir: &dyn ArchiveDir, err: std::io::Error| {
        format!("{} を読めません: {err}", dir.display_path().display())
    };
    let Some(archive) = data_root
        .open_dir(ARCHIVE_DIR)
        .map_err(|err| open_error(data_root, ARCHIVE_DIR, err))?
    else {
        return Ok(ArchivedSources::default());
    };
    let digits = |name: &str, len: usize| {
        (name.len() == len && name.bytes().all(|b| b.is_ascii_digit()))
            .then(|| name.parse::<u32>().ok())
            .flatten()
    };
    let in_window = |ym: YearMonth| windows.iter().any(|&(lo, hi)| lo <= ym && ym <= hi);
    let mut found = ArchivedSources::default();
    for year_name in archive
        .list_names()
        .map_err(|err| list_error(&*archive, err))?
    {
        let Some(year) = digits(&year_name, 4) else {
            continue;
        };
        let year = year as i32;
        if !windows.iter().any(|&(lo, hi)| lo.0 <= year && year <= hi.0) {
            continue;
        }
        let Some(year_dir) = archive
            .open_dir(&year_name)
            .map_err(|err| open_error(&*archive, &year_name, err))?
        else {
            continue;
        };
        for month_name in year_dir
            .list_names()
            .map_err(|err| list_error(&*year_dir, err))?
        {
            let Some(month) = digits(&month_name, 2) else {
                continue;
            };
            if !in_window((year, month)) {
                continue;
            }
            let Some(month_dir) = year_dir
                .open_dir(&month_name)
                .map_err(|err| open_error(&*year_dir, &month_name, err))?
            else {
                continue;
            };
            let (checked, unreadable) = read_markers_where(&*month_dir, &|_| true)?;
            gone_sources(&checked, &unreadable, present, listed, &mut found);
        }
    }
    Ok(found)
}

/// tstore のファイル（名前の日付・連番 `stem`、id `file_id`）が消えたか。一覧に同じ名前のファイルが
/// あるときは、開いて id が違うと分かったとき（同じ名前で作り直された）だけ消えたとみなす。
fn tstore_gone(
    stem: &str,
    file_id: Option<&str>,
    present: &[SourceRef],
    listed: &[String],
) -> bool {
    let listed_stem = |name: &str| name.rsplit_once('.').map_or(name, |(stem, _)| stem) == stem;
    if !listed.iter().any(|name| listed_stem(name)) {
        return true;
    }
    let mut same_name = present.iter().filter(|p| p.stem() == stem).peekable();
    same_name.peek().is_some() && same_name.all(|p| p.file_id() != file_id)
}

/// 1 つのフォルダの印のうち、tstore が消えた元を `found` に足す（[`archived_sources`]）。
///
/// * 有効な印（`valid_manifest`）があればそれ。
/// * **最新の範囲が確かめられない**元（その元の一番大きい世代の印が読めない。読めない印しか
///   無い元も、古い世代の印は読めるが最新の世代を読めない元も）は `unknown` に足し、名前の
///   日付から見積もった範囲（[`estimated_span`]）を付ける。古い世代の `groups` は使わない: 読めない
///   最新の世代で範囲が伸びたりグループが増えたりしていると、古い範囲だけでは重なる組を
///   見落とし、その元を含めない補正を公開しうるため。
/// * 最新の世代の印は読めたが有効でない（成果物が欠けた・大きさが違う）元も落とさず、`broken` に
///   理由を付けて足す。範囲は最新の世代の印の `groups`（読めたので信頼できる）。落とすと、その
///   元と重なっていた組がその元を含めずに決まり（失敗に気づかず終わるか、その元を含めない補正を
///   公開しうる）、2 段目の成果物の読み込み（[`read_archived_rows`]）の大きさ・ハッシュの確かめにも
///   届かない。
fn gone_sources(
    checked: &[CheckedManifest],
    unreadable: &[ManifestName],
    present: &[SourceRef],
    listed: &[String],
    found: &mut ArchivedSources,
) {
    let mut sources: Vec<&SourceRef> = Vec::new();
    for c in checked {
        let source = &c.manifest().source;
        if !sources.iter().any(|s| s.same_source(source)) {
            sources.push(source);
        }
    }
    for source in sources {
        if !tstore_gone(source.stem(), source.file_id(), present, listed) {
            continue;
        }
        if let Some(valid) = valid_manifest(source, None, checked, unreadable) {
            found.gone.push(GoneSource {
                manifest: valid.manifest().clone(),
                broken: None,
            });
            continue;
        }
        let newest = checked
            .iter()
            .filter(|c| c.manifest().source.same_source(source))
            .max_by_key(|c| c.manifest().generation)
            .expect("読めた印のある元");
        let manifest = newest.manifest();
        let newest_unreadable = unreadable
            .iter()
            .filter(|name| name.names(source))
            .max_by_key(|name| name.generation);
        if let Some(name) = newest_unreadable.filter(|name| name.generation >= manifest.generation)
        {
            // 最新の世代の印を読めない（`valid_manifest` が使わないのと同じ見方）。
            found.unknown.push(UnknownSource::new(
                name,
                &format!(
                    "古い世代の印 {} は読めますが、最新の世代の印を読めません",
                    manifest.file_name()
                ),
            ));
            continue;
        }
        let label = source_label(source);
        let reason = match newest.files() {
            FilesState::Incomplete(incomplete) => {
                let detail = match incomplete {
                    Incomplete::Missing { path } => format!("{path} がありません"),
                    Incomplete::SizeMismatch {
                        path,
                        expected,
                        actual,
                    } => format!("{path} の大きさが {actual} バイト（印は {expected} バイト）"),
                    Incomplete::HashMismatch { path } => format!("{path} のハッシュが違います"),
                };
                format!(
                    "2 段目の成果物が印と合いません（欠けたか大きさが違う）: tstore の消えた元 {label} の印 {} の {detail}",
                    manifest.file_name()
                )
            }
            // 最新の世代がそろって読め、それより新しい読めない印も無ければ `valid_manifest` が
            // 返すので、ここには来ない見込み。来たら落とさず失敗にする。
            FilesState::Complete => format!(
                "2 段目の印を確かめられません: tstore の消えた元 {label} の印 {} から有効な印を決められません",
                manifest.file_name()
            ),
        };
        found.gone.push(GoneSource {
            manifest: manifest.clone(),
            broken: Some(reason),
        });
    }
    // 読めない印しか無い元（同じ元に読めた印があれば上で足りる）。
    let mut names_only: Vec<&ManifestName> = Vec::new();
    for name in unreadable {
        let has_checked = checked.iter().any(|c| name.names(&c.manifest().source));
        if has_checked || !tstore_gone(&name.stem, name.file_id.as_deref(), present, listed) {
            continue;
        }
        match names_only
            .iter_mut()
            .find(|n| n.stem == name.stem && n.file_id == name.file_id)
        {
            Some(newest) if newest.generation < name.generation => *newest = name,
            Some(_) => {}
            None => names_only.push(name),
        }
    }
    for name in names_only {
        found
            .unknown
            .push(UnknownSource::new(name, "読める印がありません"));
    }
}

/// 1 つのフォルダの補正の印（読めた印は一覧を確かめたもの、読めない最終の名前の印は名前だけ）。
struct CorrectionMarkers {
    subdir: [String; 2],
    checked: Vec<CheckedCorrection>,
    unreadable: Vec<CorrectionName>,
}

/// `dir` の補正の印を全部読む（[`super::read_markers`] と同じ扱い。成果物を見られなければ失敗）。
fn read_corrections(
    dir: &dyn ArchiveDir,
) -> Result<(Vec<CheckedCorrection>, Vec<CorrectionName>), String> {
    let names = dir
        .list_names()
        .map_err(|err| format!("{} を読めません: {err}", dir.display_path().display()))?;
    let probe = DirProbe::new(dir);
    let mut checked = Vec::new();
    let mut unreadable = Vec::new();
    for file_name in &names {
        // 一時の名前（`.tmp` で終わる）は `is_correction_file_name` に当たらない。
        if !naming::is_correction_file_name(file_name) {
            continue;
        }
        let Some(parsed) = naming::parse_correction_file_name(file_name) else {
            continue;
        };
        let manifest = match read_correction(dir, file_name) {
            Ok(manifest) => manifest,
            Err(err) => {
                eprintln!(
                    "banto: 補正の印 {file_name} を読めません（読めない印として数えます）: {err}"
                );
                unreadable.push(parsed);
                continue;
            }
        };
        match CheckedCorrection::check(manifest, &probe, None) {
            Ok(manifest) => checked.push(manifest),
            Err(CheckError::Manifest(err)) => {
                eprintln!(
                    "banto: 補正の印 {file_name} を受け付けません（読めない印として数えます）: {err}"
                );
                unreadable.push(parsed);
            }
            Err(err @ CheckError::Io { .. }) => return Err(err.to_string()),
        }
    }
    Ok((checked, unreadable))
}

/// 組の元のフォルダ（同じフォルダは 1 度）の補正の印を読む。
fn load_corrections(
    data_root: &dyn ArchiveDir,
    sources: &[SourceRef],
) -> Result<Vec<CorrectionMarkers>, String> {
    let mut out: Vec<CorrectionMarkers> = Vec::new();
    for source in sources {
        let subdir = naming::archive_subdir(source);
        if out.iter().any(|m| m.subdir == subdir) {
            continue;
        }
        let (checked, unreadable) = match open_marker_dir(data_root, source)? {
            Some(dir) => read_corrections(&*dir)?,
            None => (Vec::new(), Vec::new()),
        };
        out.push(CorrectionMarkers {
            subdir,
            checked,
            unreadable,
        });
    }
    Ok(out)
}

/// 組の元のうち、補正の印に記録された版と今の版が違う元・記録に無い元（モジュール冒頭の 6）。
fn rewrite_of(previous: &CorrectionManifest, members: &[Known<'_>]) -> Rewrite {
    let mut changed = Vec::new();
    let mut added = Vec::new();
    for member in members {
        match previous.records(member.source()) {
            Some(recorded) if !member.version().is_at(&recorded.source_version) => {
                changed.push(member.source().clone());
            }
            Some(_) => {}
            None => added.push(member.source().clone()),
        }
    }
    Rewrite {
        previous: previous.file_name(),
        changed,
        added,
    }
}

/// 1 組を扱う（モジュール冒頭の「組ごとの扱い」）。
#[allow(clippy::too_many_arguments)] // 巡回の文脈（置き場・時計・止める合図・予算）を束ねるだけ
async fn correct_group(
    place: &DataPlace,
    data_root: &Arc<dyn ArchiveDir>,
    clock: &dyn Clock,
    plan: &CorrectionPlan<'_>,
    members: &[Known<'_>],
    known: &[Known<'_>],
    stop: &watch::Receiver<bool>,
    value_budget: usize,
) -> Result<GroupOutcome, String> {
    // 0. の b. 組に 2 段目の成果物が印と合わない消えた元があれば、補正を公開せず失敗にする。有効な
    //    補正の印の判定（1.）より前に見るのは、その元を記録した古い補正の印が有効に見えても、
    //    置き場の不変条件（印の一覧の成果物がそろう）が崩れているので、毎巡回知らせるため。
    if let Some(reason) = members.iter().find_map(|k| k.broken) {
        return Err(reason.to_string());
    }
    let key = plan.group_key;
    let name_source = plan.name_source();
    let markers = {
        let data_root = Arc::clone(data_root);
        let sources: Vec<SourceRef> = plan.sources.iter().map(|s| (*s).clone()).collect();
        blocking(move || load_corrections(&*data_root, &sources)).await??
    };
    let name_subdir = naming::archive_subdir(name_source);
    let name_markers = markers
        .iter()
        .find(|m| m.subdir == name_subdir)
        .expect("名前の元のフォルダも読んでいる");

    // 1. 有効で組の元をちょうど全部記録している印があれば何もしない。
    let known_for_key: Vec<KnownSource<'_>> = known
        .iter()
        .map(|k| KnownSource {
            source: k.source(),
            version: k.version(),
            span: k.manifest.group(key),
        })
        .collect();
    let up_to_date = name_markers.checked.iter().any(|c| {
        let m = c.manifest();
        c.is_complete()
            && m.group_key == key
            && m.name_source().same_source(name_source)
            && m.sources.len() == plan.sources.len()
            && plan.sources.iter().all(|s| m.records(s).is_some())
            && correction_validity(m, &known_for_key).is_ok()
    });
    if up_to_date {
        let (data_root, source) = (Arc::clone(data_root), name_source.clone());
        blocking(move || resync_marker_dirs(&*data_root, &source)).await??;
        return Ok(GroupOutcome::UpToDate);
    }

    // 2. の確定した日への書き込みのログは呼ぶ側（`correction_pass`）。
    // 3. 版の数を持たない古い元を含む組は（tstore の有無にかかわらず）作らない。
    if let Some(old) = members
        .iter()
        .find(|k| !matches!(k.manifest.source_version, SourceVersion::DataVersion(_)))
    {
        return Ok(GroupOutcome::Skipped(format!(
            "版の数を持たない古い元 {} を含むので作りません（読む側は生の値から集計し直します）",
            old.source().file_name()
        )));
    }

    let previous = markers
        .iter()
        .flat_map(|m| &m.checked)
        .map(CheckedCorrection::manifest)
        .filter(|m| m.group_key == key && plan.sources.iter().any(|s| m.records(s).is_some()))
        .max_by_key(|m| (m.written_at_ms, m.generation));
    let rewrite = previous.map(|previous| rewrite_of(previous, members));

    // 4. 組の元を開き直し、補正の 1 時間の桶の行を読む。
    let hours = plan.covered(HOUR_MS);
    let mut inputs: Vec<(SourceRef, SourceVersion, RawGroup, GroupSpan, Vec<RawRow>)> =
        Vec::with_capacity(members.len());
    let mut values_left = value_budget;
    for member in members {
        let span = member
            .manifest
            .group(key)
            .expect("組の元はそのグループの範囲を持つ")
            .clone();
        let read = match member.closed {
            Some(closed) => read_member(place, closed, key, &hours, stop, &mut values_left).await?,
            None => {
                if stop_requested(stop) {
                    return Ok(GroupOutcome::Stopped);
                }
                read_archived(
                    data_root,
                    member.manifest,
                    key,
                    &hours,
                    stop,
                    &mut values_left,
                )
                .await?
            }
        };
        match read {
            Read::Rows(group, version, rows) => {
                inputs.push((member.manifest.source.clone(), version, group, span, rows));
            }
            Read::Changed(reason) => return Ok(GroupOutcome::Skipped(reason)),
            Read::Stopped => return Ok(GroupOutcome::Stopped),
            Read::OverBudget => {
                return Ok(GroupOutcome::Skipped(format!(
                    "組の補正の読み込みが値の数の予算 {value_budget} を超えました（大きな時計の巻き戻りのしるし）。補正の集計は作りません（読む側は生の値から集計し直します）"
                )));
            }
        }
    }
    // 読み込みの予算は元ごとの「行 × 列」の合計。`write_correction` は列を `tag_key` で合わせ、
    // 異なる時刻ごとに 1 行を作るので、書く前に突き合わせの後の大きさも同じ予算で確かめる。
    let merged = merged_cells(
        inputs
            .iter()
            .map(|(_, _, group, _, rows)| (group, rows.as_slice())),
    );
    if merged > value_budget {
        return Ok(GroupOutcome::Skipped(format!(
            "突き合わせの後の値の数（異なる時刻の数 × 合わせた列の数 = {merged}）が予算 {value_budget} を超えました。補正の集計は作りません（読む側は生の値から集計し直します）"
        )));
    }
    let table_index = inputs
        .iter()
        .find(|(source, ..)| source.same_source(name_source))
        .map(|(_, _, group, ..)| group.table_index)
        .expect("名前の元も組の元");
    let generation = next_correction_generation(
        name_source,
        table_index,
        name_markers.checked.iter().map(CheckedCorrection::manifest),
        &name_markers.unreadable,
    );

    // 書く（同期のファイルの操作と圧縮は spawn_blocking）。
    let dir = {
        let (data_root, source) = (Arc::clone(data_root), name_source.clone());
        blocking(move || ensure_marker_dir(&*data_root, &source)).await??
    };
    let written_at_ms = clock.now_ms();
    let written = {
        let dir = Arc::clone(&dir);
        blocking(move || {
            let inputs: Vec<CorrectionInput<'_>> = inputs
                .iter()
                .map(|(source, version, group, span, rows)| CorrectionInput {
                    source,
                    version,
                    group,
                    span,
                    rows,
                })
                .collect();
            write_correction(&dir, &inputs, generation, written_at_ms)
        })
        .await?
    };
    let manifest = match written {
        Ok(manifest) => manifest,
        // 5. 混ざる組は作らないのが正しい結果。
        Err(
            err @ (CorrectionError::MixedPeriod { .. }
            | CorrectionError::MixedDataType { .. }
            | CorrectionError::MixedUnit { .. }),
        ) => {
            return Ok(GroupOutcome::Skipped(format!(
                "{err}（1 つの集計で表せないため。読む側は生の値から集計し直します）"
            )));
        }
        Err(err) => return Err(err.to_string()),
    };

    // 公開を始めたら止めない。始める前の最後の確かめ。
    if stop_requested(stop) {
        let _ = blocking(move || discard_correction_temps(&*dir, &manifest)).await;
        return Ok(GroupOutcome::Stopped);
    }
    let file_name = manifest.file_name();
    let published = {
        let (dir, manifest) = (Arc::clone(&dir), manifest.clone());
        blocking(move || publish_correction(&*dir, &manifest)).await?
    };
    if let Err(err) = published {
        let _ = blocking(move || discard_correction_temps(&*dir, &manifest)).await;
        return Err(err.to_string());
    }
    let (data_root, source) = (Arc::clone(data_root), name_source.clone());
    blocking(move || resync_marker_dirs(&*data_root, &source)).await??;
    Ok(GroupOutcome::Written { file_name, rewrite })
}

/// 印を置く前の補正の集計の一時のファイルを消す（読み手には見えない）。
fn discard_correction_temps(dir: &dyn ArchiveDir, manifest: &CorrectionManifest) {
    for file in &manifest.files {
        let _ = dir.remove(&naming::temp_file_name(&file.path));
    }
}

/// 組の元 1 つの読み込みの結果。
enum Read {
    /// グループ・スナップショットの版・補正の 1 時間の桶の行。
    Rows(RawGroup, SourceVersion, Vec<RawRow>),
    /// 締めた後に元が変わった（理由）。次の巡回で締め直してから作る。
    Changed(String),
    Stopped,
    /// 組の値の数が予算を超えた（読み込みを打ち切った）。
    OverBudget,
}

/// 元 `closed` を開き直し、1 つのスナップショットで版を確かめて `key` のグループの `hours` の行を読む。
async fn read_member(
    place: &DataPlace,
    closed: &ClosedSource,
    key: &str,
    hours: &[(i64, i64)],
    stop: &watch::Receiver<bool>,
    values_left: &mut usize,
) -> Result<Read, String> {
    let reader = TsReader::open_in(place, &closed.name)
        .await
        .map_err(|err| err.to_string())?;
    let result = read_open_member(&reader, closed, key, hours, stop, values_left).await;
    reader.close().await;
    result
}

async fn read_open_member(
    reader: &TsReader,
    closed: &ClosedSource,
    key: &str,
    hours: &[(i64, i64)],
    stop: &watch::Receiver<bool>,
    values_left: &mut usize,
) -> Result<Read, String> {
    let changed = || {
        Read::Changed(format!(
            "元 {} が締めた後に変わりました（次の巡回で締め直してから作ります）",
            closed.name
        ))
    };
    let source = source_of(reader, &closed.name)?;
    if !source.same_source(&closed.manifest.source) {
        return Ok(changed());
    }
    let Some(group) = raw_groups(reader)?.into_iter().find(|g| g.key == key) else {
        return Ok(changed());
    };
    let mut snapshot = reader
        .begin_snapshot()
        .await
        .map_err(|err| err.to_string())?;
    let version = snapshot.data_version().map(SourceVersion::DataVersion);
    if version.as_ref() != Some(&closed.manifest.source_version) {
        let _ = snapshot.finish().await;
        return Ok(changed());
    }
    let columns = group.columns.len().max(1);
    let read = read_bucket_rows(&mut snapshot, key, hours, stop, columns, values_left).await;
    let finished = snapshot.finish().await;
    let rows = match read? {
        BucketRead::Rows(rows) => rows,
        BucketRead::Stopped => return Ok(Read::Stopped),
        BucketRead::OverBudget => return Ok(Read::OverBudget),
    };
    finished.map_err(|err| err.to_string())?;
    let version = version.expect("上で確かめた");
    Ok(Read::Rows(group, version, rows))
}

/// tstore の無い元（印だけの元）の `key` のグループの `hours` の行を、印の生の値の Parquet から
/// 読む（モジュール冒頭の「組ごとの扱い」の 4.）。版は印の版。項目が無い・読めないときは `Err`。
async fn read_archived(
    data_root: &Arc<dyn ArchiveDir>,
    manifest: &Manifest,
    key: &str,
    hours: &[(i64, i64)],
    stop: &watch::Receiver<bool>,
    values_left: &mut usize,
) -> Result<Read, String> {
    let source = &manifest.source;
    let Some(entry) = manifest
        .files
        .iter()
        .find(|f| f.kind == ArtifactKind::Raw && f.group_key == key)
    else {
        return Err(format!(
            "2 段目の成果物が印と合いません（印に生の値の項目が無い）: tstore の消えた元 {} の印にグループ {key} の生の値の項目がありません",
            source_label(source)
        ));
    };
    let read = {
        let data_root = Arc::clone(data_root);
        let (source, entry, hours) = (source.clone(), entry.clone(), hours.to_vec());
        let budget = *values_left;
        let stop = stop.clone();
        blocking(move || read_archived_rows(&*data_root, &source, &entry, &hours, budget, &stop))
            .await??
    };
    match read {
        RawRead::Rows { group, rows } => {
            let cost = rows.len().saturating_mul(group.columns.len().max(1));
            *values_left = values_left.saturating_sub(cost);
            Ok(Read::Rows(group, manifest.source_version.clone(), rows))
        }
        RawRead::OverBudget => Ok(Read::OverBudget),
        RawRead::Stopped => Ok(Read::Stopped),
    }
}

/// 印のフォルダを開いて [`read_raw_rows`] で読む（誤りは理由の分かる文言に）。
fn read_archived_rows(
    data_root: &dyn ArchiveDir,
    source: &SourceRef,
    entry: &ArtifactEntry,
    hours: &[(i64, i64)],
    budget: usize,
    stop: &watch::Receiver<bool>,
) -> Result<RawRead, String> {
    let label = source_label(source);
    let Some(dir) = open_marker_dir(data_root, source)? else {
        return Err(format!(
            "tstore の消えた元 {label} の印のフォルダが見つかりません（生の値 {} を読めません）",
            entry.path
        ));
    };
    read_raw_rows(&*dir, source, entry, hours, budget, &|| stop_requested(stop)).map_err(|err| match err {
        RawReadError::SizeMismatch { .. } | RawReadError::HashMismatch { .. } => format!(
            "2 段目の成果物が印と合いません（壊れたか差し替わった）: tstore の消えた元 {label} の生の値: {err}"
        ),
        RawReadError::Io { .. } | RawReadError::InvalidRanges { .. } => {
            format!("tstore の消えた元 {label} の生の値を読めません: {err}")
        }
        _ => format!(
            "2 段目の成果物が印と合いません（中身が印の項目と食い違う）: tstore の消えた元 {label} の生の値: {err}"
        ),
    })
}

/// [`read_bucket_rows`] の結果。
enum BucketRead {
    Rows(Vec<RawRow>),
    Stopped,
    OverBudget,
}

/// `hours`（昇順の半開区間）に入る `key` の行を読む。止める合図でやめたら `Stopped`。行の塊ごとに
/// 「行数 × `columns`」を `values_left` から引き、足りなくなったら `OverBudget` で打ち切る。
async fn read_bucket_rows(
    snapshot: &mut TsSnapshot<'_>,
    key: &str,
    hours: &[(i64, i64)],
    stop: &watch::Receiver<bool>,
    columns: usize,
    values_left: &mut usize,
) -> Result<BucketRead, String> {
    let mut out = Vec::new();
    for &(start, end) in hours {
        // `after_ptime` は含まないので、桶の始まりの直前から。
        let mut after = start.checked_sub(1);
        loop {
            if stop_requested(stop) {
                return Ok(BucketRead::Stopped);
            }
            let rows = snapshot
                .next_rows(key, after, ROWS_PER_CHUNK)
                .await
                .map_err(|err| err.to_string())?;
            let done = rows.len() < ROWS_PER_CHUNK;
            after = rows.last().map(|row| row.ptime_ms).or(after);
            let before = rows.len();
            let kept: Vec<_> = rows.into_iter().take_while(|r| r.ptime_ms < end).collect();
            let past_end = kept.len() < before;
            let cost = kept.len().saturating_mul(columns);
            if cost > *values_left {
                return Ok(BucketRead::OverBudget);
            }
            *values_left -= cost;
            out.extend(to_raw_rows(kept));
            if done || past_end {
                break;
            }
        }
    }
    Ok(BucketRead::Rows(out))
}

#[cfg(test)]
#[path = "correct_tests.rs"]
pub(super) mod tests;
