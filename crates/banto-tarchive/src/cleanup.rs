//! 古い世代の掃除（#1306 段 3 ④。設計書 §4.3「世代」・§12 の 3）。
//!
//! 作り直しは新しい世代として別の名前で書き、書き終えた世代は変えない（[`crate::naming`]）。
//! そのままでは古い世代が置き場に溜まり続けるので、**新しいそろった世代ができて 30 日たった
//! 古い世代**を消す（オーナー決定 2026-12-06。30 日は外の写し〔月 1 回〕が新しい世代に追いつく
//! 猶予）。ここは 1 つの年月のフォルダについて「何を消すか」を決める純関数だけを持ち、フォルダを
//! たどって読む・消すのは呼ぶ側（chronogazer-core の `archive/cleanup.rs`）。
//!
//! ## 規則（[`plan_generation_cleanup`]）
//!
//! - 同じ元（名前の `<stem>.<id>` が同じ）の世代 G は、**G より大きい世代 H で、印が読めて一覧が
//!   そろっている**（[`crate::CheckedManifest::is_complete`]）ものがあり、`H.written_at_ms + 30 日
//!   <= now` のとき消してよい。`written_at_ms` が now より先の H（時計の巻き戻り）は数えない。
//! - H は大きさだけで数えてよいが、**消す前に呼ぶ側が根拠の H（[`GenerationRemoval::justified_by`]）
//!   だけを SHA-256 まで照合**し、合わなければその H を数えずに計画を立て直す（同じ大きさで壊れた
//!   H を根拠に、復旧用の写しの G まで消さないため。PR #1448 のオーナーのレビュー 2026-12-07）。
//! - G の側は、印が読める・読めない（壊れている）・印が無い（成果物や一時の名前だけの残り）の
//!   どれでも同じ規則で、その世代の名前に当たるファイル（印・成果物・それらの `.tmp`）を全部消す。
//! - 補正の集計（[`crate::correction`]）も、組（名前の元 `<stem>.<id>` と表の番号 `s<n>`）ごとに
//!   同じ規則（補正の世代 `c<世代>` と補正の印）。
//! - **`noid` の元・組は対象外**で何も消さない（保持の削除〔②〕が noid の元を消さないのと同じ
//!   扱い。noid の古いファイルの版は中身のハッシュで、単調に増えない）。
//! - H の印の版が中身のハッシュ（[`crate::SourceVersion::ContentHash`]）のとき、補正の印は記録した
//!   元のどれかの版が中身のハッシュのときも、その H は数えない（版が単調でないと、tstore が
//!   残っている間に古い世代の版が今の版と一致しうるため。下の理由が成り立たない）。
//!
//! ## なぜ消してよいか
//!
//! 版の数（`data_version`）は単調に増えるので、そろった新しい世代 H がある限り、読み分け
//! （[`crate::valid_manifest`]。tstore があってもなくても）が G を選ぶことはない: tstore が
//! 残っていれば今の版は H の版以上で、G の版とは一致しない。tstore が消えた後は一番新しい世代が
//! 正なので H 以上のどれかを選ぶか欠測になる。一番新しいそろった世代と、それより新しい世代
//! （そろっていない・読めない）は H 以上なので決して消さない。補正の集計も同じ（補正の印の有効は
//! 記録した元の版で決まり、より新しいそろった補正があれば古い補正は選ばれない）。
//!
//! 補正の印が記録している元（id・版）は**元の世代を指さない**ので、元の古い世代を消しても補正の
//! 有効の判定は変わらない。
//!
//! ## 消す順
//!
//! 1 つの世代について、先に印（`.manifest.json` / `.correction.json`）を消してフォルダを確定し、
//! それから成果物と一時の名前を消す（[`GenerationRemoval`] が印と残りを分けて返す）。途中で
//! 落ちても、残りは次の掃除で「印の無い古い世代」として同じ規則で消える。印を先に消すのは、
//! 成果物だけが欠けた印（読み手から見て「そろっていない印」）を残さないため。
//!
//! 名前の規則（[`crate::naming`] 冒頭）にきっちり合わない名前（世代の桁の埋め方が違う、種類が
//! 知らない、など）とほかの元の名前には触らない。

use std::collections::BTreeMap;

use crate::correction_manifest::CorrectionManifest;
use crate::manifest::{ArtifactKind, SourceVersion};
use crate::naming::{NO_ID, TEMP_SUFFIX};
use crate::verify::{CheckedCorrection, CheckedManifest};

/// 古い世代を残す期間: そろった新しい世代の印の `written_at_ms` からこれだけたったら、それより
/// 古い世代を消す（オーナー決定 2026-12-06）。
pub const OLD_GENERATION_RETENTION_MS: i64 = 30 * 24 * 3_600_000;

/// 世代を数える単位（同じ元、または同じ補正の組）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GenerationKey {
    /// 元（補正は名前の元）の `YYYYMMDD-NNN`。
    pub stem: String,
    /// 元の id（[`NO_ID`] は `None`）。
    pub file_id: Option<String>,
    /// 補正の組の表の番号。元の世代は `None`。
    pub correction_table: Option<u32>,
}

/// 世代の名前を持つファイル 1 つをほどいた姿（[`parse_generation_file_name`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerationFileName {
    pub key: GenerationKey,
    pub generation: u32,
    /// 最終の名前の印（`.manifest.json` / `.correction.json`）か。一時の名前の印は `false`。
    pub is_marker: bool,
}

/// 世代の数字（`<prefix><4 桁以上で 0 埋め>`）を読む。名前の規則と同じ形のときだけ。
fn generation_token(token: &str, prefix: char) -> Option<u32> {
    let digits = token.strip_prefix(prefix)?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u32 = digits.parse().ok()?;
    (format!("{n:04}") == digits).then_some(n)
}

/// 表の番号（`s<n>`。0 埋めしない）を読む。
fn table_token(token: &str) -> Option<u32> {
    let digits = token.strip_prefix('s')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u32 = digits.parse().ok()?;
    (n.to_string() == digits).then_some(n)
}

fn kind_token(token: &str) -> bool {
    [ArtifactKind::Raw, ArtifactKind::Agg1m, ArtifactKind::Agg1h]
        .iter()
        .any(|kind| kind.file_token() == token)
}

/// 世代の名前を持つファイル（元の成果物・印、補正の集計・印、それらの一時の名前）をほどく。
/// 名前の規則（[`crate::naming`]）にきっちり合わない名前は `None`。
pub fn parse_generation_file_name(name: &str) -> Option<GenerationFileName> {
    let (base, temp) = match name.strip_suffix(TEMP_SUFFIX) {
        Some(base) => (base, true),
        None => (name, false),
    };
    let tokens: Vec<&str> = base.split('.').collect();
    let (stem, id) = (*tokens.first()?, *tokens.get(1)?);
    if stem.is_empty() || id.is_empty() {
        return None;
    }
    let file_id = (id != NO_ID).then(|| id.to_string());
    let (correction_table, generation, is_marker) = match tokens.as_slice() {
        // <stem>.<id>.gNNNN.manifest.json
        [_, _, g, "manifest", "json"] => (None, generation_token(g, 'g')?, true),
        // <stem>.<id>.gNNNN.<種類>.s<n>.parquet
        [_, _, g, kind, s, "parquet"] if g.starts_with('g') => {
            if !kind_token(kind) {
                return None;
            }
            table_token(s)?;
            (None, generation_token(g, 'g')?, false)
        }
        // <stem>.<id>.s<n>.cNNNN.correction.json
        [_, _, s, c, "correction", "json"] => {
            (Some(table_token(s)?), generation_token(c, 'c')?, true)
        }
        // <stem>.<id>.s<n>.cNNNN.<種類>.parquet
        [_, _, s, c, kind, "parquet"] if s.starts_with('s') => {
            if !kind_token(kind) {
                return None;
            }
            (Some(table_token(s)?), generation_token(c, 'c')?, false)
        }
        _ => return None,
    };
    Some(GenerationFileName {
        key: GenerationKey {
            stem: stem.to_string(),
            file_id,
            correction_table,
        },
        generation,
        is_marker: is_marker && !temp,
    })
}

/// 読めた印（元の印か補正の印）の要約（[`plan_generation_cleanup`] の入力）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkerSummary {
    /// 印の最終の名前。
    pub file_name: String,
    pub written_at_ms: i64,
    /// 一覧がそろっているか。
    pub complete: bool,
    /// 版が単調に増える（どれも [`SourceVersion::DataVersion`]）か。
    pub monotone_version: bool,
}

impl MarkerSummary {
    /// 一覧を確かめた元の印から。
    pub fn of_manifest(checked: &CheckedManifest) -> Self {
        let manifest = checked.manifest();
        Self {
            file_name: manifest.file_name(),
            written_at_ms: manifest.written_at_ms,
            complete: checked.is_complete(),
            monotone_version: matches!(manifest.source_version, SourceVersion::DataVersion(_)),
        }
    }

    /// 一覧を確かめた補正の印から。
    pub fn of_correction(checked: &CheckedCorrection) -> Self {
        let manifest: &CorrectionManifest = checked.manifest();
        Self {
            file_name: manifest.file_name(),
            written_at_ms: manifest.written_at_ms,
            complete: checked.is_complete(),
            monotone_version: manifest
                .sources
                .iter()
                .all(|s| matches!(s.source_version, SourceVersion::DataVersion(_))),
        }
    }
}

/// 消す世代 1 つ（同じ元・組の同じ世代のファイル）。呼ぶ側は全部の世代の `marker` を先に消して
/// フォルダを確定し、それから `files` を消す（モジュール冒頭「消す順」）。印を消せなかった世代の
/// `files` は消さない（次の掃除で）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerationRemoval {
    pub key: GenerationKey,
    pub generation: u32,
    /// その世代の最終の名前の印（あれば）。
    pub marker: Option<String>,
    /// 成果物と一時の名前（名前の昇順）。
    pub files: Vec<String>,
    /// 消すことを正当化した新しい世代 H の印の最終の名前（同じ元・組で数えてよい H の一番大きい
    /// もの）。呼ぶ側は消す前にこの H だけを中身のハッシュまで照合し直す（chronogazer-core の
    /// `archive/cleanup.rs`。PR #1448 のオーナーのレビュー 2026-12-07）。
    pub justified_by: String,
}

/// 読む価値のある印の名前: 同じ元・組に 2 つ以上の世代の名前がある（消す候補がありうる）元・組の、
/// 最終の名前の印（名前の昇順）。`noid` は含めない。世代が 1 つしか無い元の印を毎回読まないため。
pub fn markers_to_read(names: &[String]) -> Vec<String> {
    let mut generations: BTreeMap<GenerationKey, Vec<u32>> = BTreeMap::new();
    let parsed: Vec<(&String, GenerationFileName)> = names
        .iter()
        .filter_map(|name| parse_generation_file_name(name).map(|p| (name, p)))
        .filter(|(_, p)| p.key.file_id.is_some())
        .collect();
    for (_, p) in &parsed {
        let gens = generations.entry(p.key.clone()).or_default();
        if !gens.contains(&p.generation) {
            gens.push(p.generation);
        }
    }
    let mut out: Vec<String> = parsed
        .into_iter()
        .filter(|(_, p)| p.is_marker && generations.get(&p.key).is_some_and(|g| g.len() >= 2))
        .map(|(name, _)| name.clone())
        .collect();
    out.sort();
    out
}

/// 1 つの年月のフォルダの名前の一覧 `names` と、読めた印の要約 `markers`、今 `now_ms` から、
/// 消す世代を決める（モジュール冒頭の規則。純関数）。元・組と世代の昇順。
///
/// `markers` のうち `names` に無い名前・名前の規則に合わない名前・一時の名前は数えない。
pub fn plan_generation_cleanup(
    names: &[String],
    markers: &[MarkerSummary],
    now_ms: i64,
) -> Vec<GenerationRemoval> {
    // 元・組ごとの「これより小さい世代は消してよい」境（数えてよい H の一番大きいもの）と、その H の
    // 印の名前。
    let mut threshold: BTreeMap<GenerationKey, (u32, &str)> = BTreeMap::new();
    for marker in markers {
        if !marker.complete
            || !marker.monotone_version
            || marker.written_at_ms > now_ms
            || marker
                .written_at_ms
                .saturating_add(OLD_GENERATION_RETENTION_MS)
                > now_ms
            || !names.contains(&marker.file_name)
        {
            continue;
        }
        let Some(parsed) = parse_generation_file_name(&marker.file_name) else {
            continue;
        };
        if !parsed.is_marker || parsed.key.file_id.is_none() {
            continue;
        }
        let entry = threshold
            .entry(parsed.key)
            .or_insert((parsed.generation, marker.file_name.as_str()));
        if parsed.generation > entry.0 {
            *entry = (parsed.generation, marker.file_name.as_str());
        }
    }
    let mut removals: BTreeMap<(GenerationKey, u32), GenerationRemoval> = BTreeMap::new();
    for name in names {
        let Some(parsed) = parse_generation_file_name(name) else {
            continue;
        };
        if parsed.key.file_id.is_none() {
            continue;
        }
        let Some(&(h, justified_by)) = threshold.get(&parsed.key) else {
            continue;
        };
        if parsed.generation >= h {
            continue;
        }
        let removal = removals
            .entry((parsed.key.clone(), parsed.generation))
            .or_insert_with(|| GenerationRemoval {
                key: parsed.key.clone(),
                generation: parsed.generation,
                marker: None,
                files: Vec::new(),
                justified_by: justified_by.to_string(),
            });
        if parsed.is_marker {
            removal.marker = Some(name.clone());
        } else {
            removal.files.push(name.clone());
        }
    }
    removals
        .into_values()
        .map(|mut removal| {
            removal.files.sort();
            removal
        })
        .collect()
}

#[cfg(test)]
#[path = "cleanup_tests.rs"]
mod tests;
