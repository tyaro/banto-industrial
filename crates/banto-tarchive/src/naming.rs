//! 置き場と名前の規則（設計書 §4.2「名前は実装の時に決める」をここで決めた。2026-12-06）。
//!
//! ```text
//! archive/<YYYY>/<MM>/                                   … 元のファイル名の日付の年・月
//!   <YYYYMMDD-NNN>.<id>.g<世代>.<種類>.s<n>.parquet        … 成果物（元 × 世代 × 種類 × グループ）
//!   <YYYYMMDD-NNN>.<id>.g<世代>.manifest.json             … 完了の印（元 × 世代）
//!   <YYYYMMDD-NNN>.<id>.s<n>.c<世代>.<種類>.parquet        … 補正の集計（§7。重なりの組 × 世代 × 種類）
//!   <YYYYMMDD-NNN>.<id>.s<n>.c<世代>.correction.json      … 補正の印（重なりの組 × 世代）
//!   <上のどれか>.tmp                                       … 書いている途中の一時の名前
//! ```
//!
//! - `<YYYYMMDD-NNN>` は元の tstore のファイル名から拡張子を除いたもの。
//! - `<id>` は元のファイルの id の全部（tstore は 32 桁の 16 進）。id の無い古いファイルは `noid`。
//!   同じ名前で作り直された元（§7）の成果物と印が、名前でぶつからない。
//! - `<世代>` は 1 から始まる 10 進で、4 桁に 0 で埋める（`g0001`。10000 以上は桁が増える）。
//! - `<種類>` は `raw`（生の値）・`agg1m`（1 分の集計）・`agg1h`（1 時間の集計）。
//! - `<n>` は tstore の表 `samples_<n>` の番号。グループの鍵（任意の文字列）は名前に入れず、
//!   印の `groups` で番号と結び付ける。
//!
//! 名前に世代が入るので、作り直しは前の世代のファイルに触らない（§4.3）。日付ごとのフォルダは
//! 作らない（月のフォルダの中で、名前の頭の日付で並ぶ）。
//!
//! **補正の集計と補正の印**（段 3 ③a、[`crate::correction`]）: 重なりの組（同じグループで時刻の
//! 重なる元のつながり）の中で**一番後から書かれた元**（名前の元）の `<YYYYMMDD-NNN>.<id>` と、
//! その元でのグループの表の番号 `s<n>` で組を指し、`c<世代>` は組ごとの補正の世代（`g` の世代とは
//! 別に 1 から数える）。置き場は名前の元のフォルダ（`<YYYY>/<MM>`）。名前の元・表の番号が同じなら
//! 同じ組（同じ元とつながる組は 1 つしかない）。元の印の名前（`.g<世代>.`・`.manifest.json`）とは
//! 形が違い、互いの読み取り（[`parse_manifest_file_name`]・[`parse_correction_file_name`]）に
//! 当たらない。

use crate::manifest::ArtifactKind;
use crate::source::SourceRef;

/// 2 段目の置き場の根のフォルダ名（データの置き場の下）。
pub const ARCHIVE_DIR: &str = "archive";
/// 完了の印のファイル名の終わり。
pub const MANIFEST_SUFFIX: &str = ".manifest.json";
/// 一時の名前の終わり（最終の名前の後ろに付ける）。
pub const TEMP_SUFFIX: &str = ".tmp";
/// 補正の印のファイル名の終わり。
pub const CORRECTION_SUFFIX: &str = ".correction.json";
/// id の無い古い元の、名前の中の印。16 進でない字を含むので、本物の id とぶつからない。
pub const NO_ID: &str = "noid";

/// 置き場の根（`archive/`）からの、その元の成果物と印を置くフォルダ（`<YYYY>/<MM>`）の名前を
/// 上から順に（年・月。どれも 1 要素の名前）。
pub fn archive_subdir(source: &SourceRef) -> [String; 2] {
    let date = source.date();
    [format!("{:04}", date.year), format!("{:02}", date.month)]
}

/// 出来事の印と Parquet の名前。値の読み手が拾わないよう印の末尾を分ける。
pub fn event_file_names(date: crate::SourceDate, generation: u32) -> (String, String) {
    let stem = format!("{date}.events.g{generation:04}");
    (format!("{stem}.events.json"), format!("{stem}.parquet"))
}

fn generation_prefix(source: &SourceRef, generation: u32) -> String {
    format!(
        "{}.{}.g{:04}",
        source.stem(),
        source.file_id().unwrap_or(NO_ID),
        generation
    )
}

/// 成果物のファイル名。`table_index` は tstore の表 `samples_<n>` の番号。
pub fn artifact_file_name(
    source: &SourceRef,
    generation: u32,
    kind: ArtifactKind,
    table_index: u32,
) -> String {
    format!(
        "{}.{}.s{}.parquet",
        generation_prefix(source, generation),
        kind.file_token(),
        table_index
    )
}

/// 完了の印のファイル名。
pub fn manifest_file_name(source: &SourceRef, generation: u32) -> String {
    format!(
        "{}{}",
        generation_prefix(source, generation),
        MANIFEST_SUFFIX
    )
}

fn correction_prefix(name_source: &SourceRef, table_index: u32, generation: u32) -> String {
    format!(
        "{}.{}.s{}.c{:04}",
        name_source.stem(),
        name_source.file_id().unwrap_or(NO_ID),
        table_index,
        generation
    )
}

/// 補正の集計のファイル名。`name_source` は組の中で一番後から書かれた元、`table_index` はその元での
/// グループの表の番号。`kind` は 1 分か 1 時間の集計。
pub fn correction_artifact_file_name(
    name_source: &SourceRef,
    table_index: u32,
    generation: u32,
    kind: ArtifactKind,
) -> String {
    format!(
        "{}.{}.parquet",
        correction_prefix(name_source, table_index, generation),
        kind.file_token()
    )
}

/// 補正の印のファイル名。
pub fn correction_manifest_file_name(
    name_source: &SourceRef,
    table_index: u32,
    generation: u32,
) -> String {
    format!(
        "{}{}",
        correction_prefix(name_source, table_index, generation),
        CORRECTION_SUFFIX
    )
}

/// 補正の印の名前か。一時の名前は含まない。
pub fn is_correction_file_name(file_name: &str) -> bool {
    file_name.ends_with(CORRECTION_SUFFIX)
}

/// 最終の名前の補正の印をほどいた姿（[`parse_correction_file_name`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorrectionName {
    /// 名前の元の `YYYYMMDD-NNN`。
    pub stem: String,
    /// 名前の元の id（[`NO_ID`] は `None`）。
    pub file_id: Option<String>,
    pub table_index: u32,
    pub generation: u32,
}

impl CorrectionName {
    /// 名前の元が `source` で、表の番号が `table_index` の組の印か。
    pub fn names(&self, source: &SourceRef, table_index: u32) -> bool {
        self.stem == source.stem()
            && self.file_id.as_deref() == source.file_id()
            && self.table_index == table_index
    }
}

/// 最終の名前の補正の印（`<stem>.<id|noid>.s<n>.c<NNNN>.correction.json`）をほどく。一時の名前や
/// 形の合わない名前は `None`。[`correction_manifest_file_name`] の逆。
pub fn parse_correction_file_name(name: &str) -> Option<CorrectionName> {
    let base = name.strip_suffix(CORRECTION_SUFFIX)?;
    let mut parts = base.rsplitn(4, '.');
    let number = |part: Option<&str>, prefix: char| -> Option<u32> {
        let digits = part?.strip_prefix(prefix)?;
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        digits.parse().ok()
    };
    let generation = number(parts.next(), 'c')?;
    let table_index = number(parts.next(), 's')?;
    let id = parts.next()?;
    let stem = parts.next()?;
    if id.is_empty() || stem.is_empty() {
        return None;
    }
    Some(CorrectionName {
        stem: stem.to_string(),
        file_id: (id != NO_ID).then(|| id.to_string()),
        table_index,
        generation,
    })
}

/// 書いている途中の一時の名前（同じフォルダの中で最終の名前へ改名する）。
pub fn temp_file_name(final_name: &str) -> String {
    format!("{final_name}{TEMP_SUFFIX}")
}

/// 完了の印の名前か（フォルダの列挙で印だけを拾うため）。一時の名前は含まない。
pub fn is_manifest_file_name(file_name: &str) -> bool {
    file_name.ends_with(MANIFEST_SUFFIX)
}

/// 最終の名前の印をほどいた姿（[`parse_manifest_file_name`]）。読めなかった印が、どの元の
/// 何世代目かを名前だけから言うのに使う。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestName {
    /// `YYYYMMDD-NNN`（tstore のファイル名から拡張子を除いた部分）。
    pub stem: String,
    /// 元の id。id の無い古い元（名前の中が [`NO_ID`]）は `None`。
    pub file_id: Option<String>,
    pub generation: u32,
}

impl ManifestName {
    /// `source` の印の名前か（名前の日付・連番と id が同じ。[`SourceRef::same_source`] と同じ見方）。
    pub fn names(&self, source: &SourceRef) -> bool {
        self.stem == source.stem() && self.file_id.as_deref() == source.file_id()
    }
}

/// 最終の名前の印（`<stem>.<id|noid>.g<NNNN>.manifest.json`）をほどく。一時の名前や、形の
/// 合わない名前は `None`。[`manifest_file_name`] の逆。
pub fn parse_manifest_file_name(name: &str) -> Option<ManifestName> {
    let base = name.strip_suffix(MANIFEST_SUFFIX)?;
    let mut parts = base.rsplitn(3, '.');
    let generation = parts.next()?.strip_prefix('g')?;
    let id = parts.next()?;
    let stem = parts.next()?;
    if generation.is_empty()
        || !generation.bytes().all(|b| b.is_ascii_digit())
        || id.is_empty()
        || stem.is_empty()
    {
        return None;
    }
    Some(ManifestName {
        stem: stem.to_string(),
        file_id: (id != NO_ID).then(|| id.to_string()),
        generation: generation.parse().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(id: Option<&str>) -> SourceRef {
        SourceRef::new("20261205-002.sqlite3", id.map(str::to_string), 0).unwrap()
    }

    #[test]
    fn names_carry_source_id_generation_kind_and_table() {
        let s = src(Some("0123abcd"));
        assert_eq!(
            artifact_file_name(&s, 1, ArtifactKind::Raw, 3),
            "20261205-002.0123abcd.g0001.raw.s3.parquet"
        );
        assert_eq!(
            artifact_file_name(&s, 12, ArtifactKind::Agg1m, 0),
            "20261205-002.0123abcd.g0012.agg1m.s0.parquet"
        );
        assert_eq!(
            artifact_file_name(&s, 10000, ArtifactKind::Agg1h, 1),
            "20261205-002.0123abcd.g10000.agg1h.s1.parquet"
        );
        assert_eq!(
            manifest_file_name(&s, 2),
            "20261205-002.0123abcd.g0002.manifest.json"
        );
    }

    #[test]
    fn a_source_without_id_uses_noid_and_never_collides_with_a_real_id() {
        let legacy = src(None);
        assert_eq!(
            manifest_file_name(&legacy, 1),
            "20261205-002.noid.g0001.manifest.json"
        );
        assert_ne!(
            manifest_file_name(&legacy, 1),
            manifest_file_name(&src(Some("aa")), 1)
        );
    }

    #[test]
    fn subdir_is_year_then_month_of_the_source_date() {
        assert_eq!(archive_subdir(&src(None)), ["2026", "12"]);
    }

    #[test]
    fn temp_names_are_not_manifest_names() {
        let name = manifest_file_name(&src(None), 1);
        assert!(is_manifest_file_name(&name));
        assert!(!is_manifest_file_name(&temp_file_name(&name)));
        assert!(!is_manifest_file_name(&artifact_file_name(
            &src(None),
            1,
            ArtifactKind::Raw,
            1
        )));
    }

    #[test]
    fn a_final_manifest_name_round_trips() {
        for id in [Some("aa"), None] {
            let s = src(id);
            let parsed = parse_manifest_file_name(&manifest_file_name(&s, 12)).unwrap();
            assert_eq!(parsed.generation, 12);
            assert_eq!(parsed.file_id.as_deref(), id);
            assert!(parsed.names(&s));
        }
        let other_id = parse_manifest_file_name(&manifest_file_name(&src(Some("bb")), 1)).unwrap();
        assert!(!other_id.names(&src(Some("aa"))));
        assert!(!other_id.names(&src(None)));
    }

    #[test]
    fn temp_and_garbage_names_are_not_final_manifest_names() {
        let name = manifest_file_name(&src(Some("aa")), 1);
        assert!(parse_manifest_file_name(&temp_file_name(&name)).is_none());
        for bad in [
            "",
            "x.manifest.json",
            "a.b.manifest.json",
            "20261205-001.aa.g.manifest.json",
            "20261205-001.aa.gx1.manifest.json",
            "20261205-001.aa.1.manifest.json",
            "20261205-001.aa.g0001.json",
        ] {
            assert!(parse_manifest_file_name(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn correction_names_carry_the_name_source_table_and_generation() {
        let s = src(Some("0123abcd"));
        assert_eq!(
            correction_artifact_file_name(&s, 3, 1, ArtifactKind::Agg1m),
            "20261205-002.0123abcd.s3.c0001.agg1m.parquet"
        );
        assert_eq!(
            correction_manifest_file_name(&s, 3, 12),
            "20261205-002.0123abcd.s3.c0012.correction.json"
        );
        // 元の印・成果物の名前とは形が違い、互いに当たらない。
        let correction = correction_manifest_file_name(&s, 3, 1);
        assert!(is_correction_file_name(&correction));
        assert!(!is_manifest_file_name(&correction));
        assert!(parse_manifest_file_name(&correction).is_none());
        assert!(parse_correction_file_name(&manifest_file_name(&s, 1)).is_none());
        assert!(!is_correction_file_name(&temp_file_name(&correction)));
        assert!(parse_correction_file_name(&temp_file_name(&correction)).is_none());
    }

    #[test]
    fn a_final_correction_name_round_trips() {
        for id in [Some("aa"), None] {
            let s = src(id);
            let parsed =
                parse_correction_file_name(&correction_manifest_file_name(&s, 7, 12)).unwrap();
            assert_eq!((parsed.table_index, parsed.generation), (7, 12));
            assert!(parsed.names(&s, 7));
            assert!(!parsed.names(&s, 8));
        }
        for bad in [
            "",
            "x.correction.json",
            "20261205-001.aa.s1.correction.json",
            "20261205-001.aa.s.c0001.correction.json",
            "20261205-001.aa.sx.c0001.correction.json",
            "20261205-001.aa.s1.c.correction.json",
            ".s1.c0001.correction.json",
        ] {
            assert!(parse_correction_file_name(bad).is_none(), "{bad}");
        }
    }
}
