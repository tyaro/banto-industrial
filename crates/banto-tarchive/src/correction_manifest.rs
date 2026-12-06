//! 補正の印（設計書 §7「時刻の重なり」。段 3 ③a、#1306）と、その有効の判定。
//!
//! 補正の集計（[`crate::correction`]）は、元ごとの印（[`crate::Manifest`]）とは別の**補正の印**を
//! 持つ。印は**重なりの組 1 つ × 世代 1 つ**につき 1 つの小さな JSON で、名前は
//! [`crate::naming::correction_manifest_file_name`]（名前の元・表の番号・世代）。
//!
//! ## 中身（形式の版 [`CORRECTION_FORMAT_VERSION`] = 1）
//!
//! ```json
//! {
//!   "format_version": 1, "group_key": "fast", "table_index": 1, "generation": 1,
//!   "sources": [
//!     { "source": { "file_name": "20261205-001.sqlite3", "file_id": "…", "created_at_ms": 0 },
//!       "source_version": { "data_version": 12 }, "ptime_min_ms": 0, "ptime_max_ms": 86399000 },
//!     { "source": { … "20261205-002.sqlite3" … }, … }
//!   ],
//!   "intervals": [ { "start_ms": 43200000, "end_ms": 46800000 } ],
//!   "files": [ { "path": "….c0001.agg1m.parquet", "kind": "agg_1m", … },
//!              { "path": "….c0001.agg1h.parquet", "kind": "agg_1h", … } ],
//!   "written_at_ms": 1800000000000
//! }
//! ```
//!
//! - `sources`: 組の**全部の元**の id（[`SourceRef`]）と、行を読んだときの版、そのグループの
//!   `ptime` の範囲。先に書かれた方が前（[`cmp_write_order`]）、最後が名前の元。
//! - `intervals`: 重なる区間（閉区間）。`sources` の範囲から決まる区間と**同じでなければ断る**
//!   （[`crate::plan_corrections`] で作り直して比べる。元が 1 つの組になっていない印も断る）。
//!   補正の集計が持つ桶は、これを桶の単位に広げたもの（[`CorrectionManifest::covered`]）。
//! - `files`: 1 分と 1 時間の補正の集計をちょうど 1 つずつ。
//!
//! 互換は保たない: 形式の版の違う印・知らない項目・欠けた項目は断る（元の印と同じ）。
//!
//! ## 有効の判定（[`correction_validity`]）
//!
//! 補正の印は、次のどれかに当たると**無効**（作り直すまでは、読む側がその区間を生の値から集計
//! し直す。§6）。
//!
//! 1. 記録した元のどれかが、今は無い（tstore のファイルも有効な印も無い）。
//! 2. 記録した元のどれかの今の版が、記録した版と違う（tstore のファイルが残っていればその版、
//!    消えていれば有効な印の元の版。版を確かめられない元も無効に倒す）。
//! 3. 記録に無い元が、記録した元のどれかと同じグループで範囲が重なる（その区間に新しく加わった
//!    元。組が変わる）。
//!
//! 「今の元」の一覧（[`KnownSource`]）は呼ぶ側が tstore のファイルと有効な印から作って渡す
//! （読み分けの [`crate::route_sources`] と同じ材料）。

use serde::{Deserialize, Serialize};

use crate::manifest::{ArtifactEntry, ArtifactKind, GroupSpan, ManifestError, SourceVersion};
use crate::naming;
use crate::overlap::SourceSpans;
use crate::route::TstoreFile;
use crate::source::{cmp_write_order, SourceRef};

/// 補正の印の形式の版。
pub const CORRECTION_FORMAT_VERSION: u32 = 1;

/// 時刻の閉区間（UTC の epoch ms、両端を含む）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimeInterval {
    pub start_ms: i64,
    pub end_ms: i64,
}

/// 補正の印に記録する元 1 つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CorrectionSource {
    pub source: SourceRef,
    /// 行を読んだときの元の版。
    pub source_version: SourceVersion,
    /// そのグループの `ptime` の最小（含む）。
    pub ptime_min_ms: i64,
    /// そのグループの `ptime` の最大（含む）。
    pub ptime_max_ms: i64,
}

/// 補正の印（モジュール冒頭の「中身」）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CorrectionManifest {
    /// [`CORRECTION_FORMAT_VERSION`]。
    pub format_version: u32,
    /// グループの鍵。
    pub group_key: String,
    /// 名前の元でのグループの表の番号（名前に入る）。
    pub table_index: u32,
    /// 組ごとの補正の世代（1 から）。
    pub generation: u32,
    /// 組の全部の元（先に書かれた方が前。最後が名前の元）。
    pub sources: Vec<CorrectionSource>,
    /// 重なる区間（閉区間、昇順）。
    pub intervals: Vec<TimeInterval>,
    /// 1 分と 1 時間の補正の集計。
    pub files: Vec<ArtifactEntry>,
    /// 印を書いた時刻（UTC の epoch ms）。
    pub written_at_ms: i64,
}

fn invalid<T>(message: impl Into<String>) -> Result<T, ManifestError> {
    Err(ManifestError::Invalid(message.into()))
}

impl CorrectionManifest {
    /// JSON から読む。版の違い・欠けた項目・知らない項目・中身の食い違いは断る。
    pub fn from_json(bytes: &[u8]) -> Result<Self, ManifestError> {
        let value: serde_json::Value = serde_json::from_slice(bytes)?;
        match value.get("format_version") {
            Some(found) if found.as_u64() == Some(u64::from(CORRECTION_FORMAT_VERSION)) => {}
            found => {
                return invalid(format!(
                    "補正の印の形式の版 {} は扱えません（扱えるのは {CORRECTION_FORMAT_VERSION}）",
                    found.map_or_else(|| "（なし）".to_string(), ToString::to_string)
                ));
            }
        }
        let manifest: Self = serde_json::from_value(value)?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// JSON にする（人が読める整形つき）。中身が約束に合わない印は書かせない。
    pub fn to_json(&self) -> Result<Vec<u8>, ManifestError> {
        self.validate()?;
        let mut bytes = serde_json::to_vec_pretty(self)?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    /// 名前の元（一番後から書かれた元）。
    pub fn name_source(&self) -> &SourceRef {
        &self.sources[self.sources.len() - 1].source
    }

    /// この印のファイル名（[`naming::correction_manifest_file_name`]）。
    pub fn file_name(&self) -> String {
        naming::correction_manifest_file_name(self.name_source(), self.table_index, self.generation)
    }

    /// `source` を記録しているか。
    pub fn records(&self, source: &SourceRef) -> Option<&CorrectionSource> {
        self.sources.iter().find(|s| s.source.same_source(source))
    }

    /// 補正の集計が持つ桶（[`crate::covered_buckets`]）。
    pub fn covered(&self, bucket_ms: i64) -> Vec<(i64, i64)> {
        crate::correction::covered_buckets(&self.intervals, bucket_ms)
    }

    /// `kind` の補正の集計の一覧の項目。
    pub fn file(&self, kind: ArtifactKind) -> Option<&ArtifactEntry> {
        self.files.iter().find(|f| f.kind == kind)
    }

    /// 中身の約束を確かめる。
    pub fn validate(&self) -> Result<(), ManifestError> {
        if self.format_version != CORRECTION_FORMAT_VERSION {
            return invalid(format!(
                "補正の印の形式の版 {} は扱えません",
                self.format_version
            ));
        }
        if self.generation == 0 {
            return invalid("補正の世代は 1 からです");
        }
        if self.group_key.is_empty() {
            return invalid("グループの鍵が空です");
        }
        if self.sources.len() < 2 {
            return invalid("補正の印の元は 2 つ以上です");
        }
        for (i, s) in self.sources.iter().enumerate() {
            if matches!(&s.source_version, SourceVersion::ContentHash(h) if h.is_empty()) {
                return invalid(format!(
                    "元 {} の中身のハッシュが空です",
                    s.source.file_name()
                ));
            }
            if s.ptime_min_ms > s.ptime_max_ms {
                return invalid(format!("元 {} の時刻の範囲が逆です", s.source.file_name()));
            }
            if self.sources[..i]
                .iter()
                .any(|o| o.source.same_source(&s.source))
            {
                return invalid(format!("元 {} が 2 度あります", s.source.file_name()));
            }
            if i > 0
                && cmp_write_order(&self.sources[i - 1].source, &s.source)
                    != std::cmp::Ordering::Less
            {
                return invalid("元が書かれた順に並んでいません");
            }
        }
        // 集計の桶（1 分・1 時間）の境目を `i64` で計算できない区間は、表せないので断る。
        for interval in &self.intervals {
            for bucket_ms in [crate::aggregate::MINUTE_MS, crate::aggregate::HOUR_MS] {
                if crate::correction::checked_bucket_range(interval, bucket_ms).is_none() {
                    return invalid("重なる区間が桶の境目を計算できない時刻を含みます");
                }
            }
        }
        // 区間は元の範囲から決まるものと同じで、元は 1 つの組。
        let spans: Vec<GroupSpan> = self
            .sources
            .iter()
            .map(|s| GroupSpan {
                key: self.group_key.clone(),
                table_index: 0,
                ptime_min_ms: s.ptime_min_ms,
                ptime_max_ms: s.ptime_max_ms,
            })
            .collect();
        let source_spans: Vec<SourceSpans<'_>> = self
            .sources
            .iter()
            .zip(&spans)
            .map(|(s, span)| SourceSpans {
                source: &s.source,
                groups: std::slice::from_ref(span),
            })
            .collect();
        let plans = crate::correction::plan_corrections(&source_spans);
        match plans.as_slice() {
            [plan] if plan.sources.len() == self.sources.len() => {
                if plan.intervals != self.intervals {
                    return invalid("重なる区間が元の範囲から決まる区間と合いません");
                }
            }
            _ => return invalid("元が重なりでつながった 1 つの組になっていません"),
        }
        if self.files.len() != 2 {
            return invalid("補正の集計は 1 分と 1 時間の 2 つです");
        }
        for kind in [ArtifactKind::Agg1m, ArtifactKind::Agg1h] {
            let Some(file) = self.file(kind) else {
                return invalid(format!(
                    "補正の {} のファイルがありません",
                    kind.file_token()
                ));
            };
            let expected = naming::correction_artifact_file_name(
                self.name_source(),
                self.table_index,
                self.generation,
                kind,
            );
            if file.path != expected {
                return invalid(format!(
                    "ファイルの名前 {} が規則（{expected}）と合いません",
                    file.path
                ));
            }
            if file.hash.is_empty() {
                return invalid(format!("ファイル {} のハッシュが空です", file.path));
            }
            if file.group_key != self.group_key {
                return invalid(format!("ファイル {} のグループが違います", file.path));
            }
        }
        Ok(())
    }
}

/// 元の今の版（[`KnownSource::version`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CurrentVersion<'a> {
    /// tstore のファイルが残っている（[`TstoreFile::is_at`] で比べる）。
    Tstore(&'a TstoreFile),
    /// tstore のファイルは消え、有効な印（[`crate::valid_manifest`]）の元の版が正。
    Archived(&'a SourceVersion),
    /// 版を確かめられない（どの版とも一致させない）。
    Unknown,
}

impl CurrentVersion<'_> {
    /// 記録した版 `version` のままか。
    pub fn is_at(&self, version: &SourceVersion) -> bool {
        match self {
            CurrentVersion::Tstore(file) => file.is_at(version),
            CurrentVersion::Archived(current) => *current == version,
            CurrentVersion::Unknown => false,
        }
    }
}

/// 今ある元 1 つ（tstore のファイルか、有効な印のある元）と、そのグループの範囲。
#[derive(Debug, Clone, Copy)]
pub struct KnownSource<'a> {
    pub source: &'a SourceRef,
    pub version: CurrentVersion<'a>,
    /// 判定するグループの `ptime` の範囲（そのグループの行が無ければ `None`）。鍵の違う範囲は
    /// 使わない。
    pub span: Option<&'a GroupSpan>,
}

/// 補正の印が無効な理由（モジュール冒頭の 1〜3。最初に見つけた 1 つ）。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CorrectionInvalid {
    #[error("記録した元 {file_name} がもうありません")]
    SourceGone { file_name: String },
    #[error("記録した元 {file_name} の版が変わりました")]
    VersionChanged { file_name: String },
    #[error("記録に無い元 {file_name} が重なる区間に加わりました")]
    NewSource { file_name: String },
}

/// 補正の印が今も有効か（純関数。モジュール冒頭の「有効の判定」）。`known` は今ある元の全部
/// （同じ元を 2 度渡してもよい）。一覧のファイルがそろっているかは別に確かめる
/// （[`crate::CheckedCorrection`]）。
pub fn correction_validity(
    manifest: &CorrectionManifest,
    known: &[KnownSource<'_>],
) -> Result<(), CorrectionInvalid> {
    for recorded in &manifest.sources {
        let mut current = known
            .iter()
            .filter(|k| k.source.same_source(&recorded.source))
            .peekable();
        if current.peek().is_none() {
            return Err(CorrectionInvalid::SourceGone {
                file_name: recorded.source.file_name().to_string(),
            });
        }
        if !current.all(|k| k.version.is_at(&recorded.source_version)) {
            return Err(CorrectionInvalid::VersionChanged {
                file_name: recorded.source.file_name().to_string(),
            });
        }
    }
    for k in known {
        if manifest.records(k.source).is_some() {
            continue;
        }
        let Some(span) = k.span.filter(|span| span.key == manifest.group_key) else {
            continue;
        };
        let overlaps = manifest.sources.iter().any(|recorded| {
            span.ptime_min_ms.max(recorded.ptime_min_ms)
                <= span.ptime_max_ms.min(recorded.ptime_max_ms)
        });
        if overlaps {
            return Err(CorrectionInvalid::NewSource {
                file_name: k.source.file_name().to_string(),
            });
        }
    }
    Ok(())
}
