//! 置き場と名前の規則（設計書 §4.2「名前は実装の時に決める」をここで決めた。2026-12-06）。
//!
//! ```text
//! archive/<YYYY>/<MM>/                                   … 元のファイル名の日付の年・月
//!   <YYYYMMDD-NNN>.<id>.g<世代>.<種類>.s<n>.parquet        … 成果物（元 × 世代 × 種類 × グループ）
//!   <YYYYMMDD-NNN>.<id>.g<世代>.manifest.json             … 完了の印（元 × 世代）
//!   <上のどちらか>.tmp                                     … 書いている途中の一時の名前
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

use std::path::PathBuf;

use crate::manifest::ArtifactKind;
use crate::source::SourceRef;

/// 2 段目の置き場の根のフォルダ名（データの置き場の下）。
pub const ARCHIVE_DIR: &str = "archive";
/// 完了の印のファイル名の終わり。
pub const MANIFEST_SUFFIX: &str = ".manifest.json";
/// 一時の名前の終わり（最終の名前の後ろに付ける）。
pub const TEMP_SUFFIX: &str = ".tmp";
/// id の無い古い元の、名前の中の印。16 進でない字を含むので、本物の id とぶつからない。
pub const NO_ID: &str = "noid";

/// 置き場の根（`archive/`）からの、その元の成果物と印を置くフォルダ（`<YYYY>/<MM>`）。
pub fn archive_subdir(source: &SourceRef) -> PathBuf {
    let date = source.date();
    PathBuf::from(format!("{:04}", date.year)).join(format!("{:02}", date.month))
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

/// 書いている途中の一時の名前（同じフォルダの中で最終の名前へ改名する）。
pub fn temp_file_name(final_name: &str) -> String {
    format!("{final_name}{TEMP_SUFFIX}")
}

/// 完了の印の名前か（フォルダの列挙で印だけを拾うため）。一時の名前は含まない。
pub fn is_manifest_file_name(file_name: &str) -> bool {
    file_name.ends_with(MANIFEST_SUFFIX)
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
        assert_eq!(archive_subdir(&src(None)), PathBuf::from("2026").join("12"));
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
}
