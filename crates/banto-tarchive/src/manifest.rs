//! 完了の印（manifest）の型と JSON（設計書 §4.3）。
//!
//! 印は**元（tstore のファイル）1 つ × 世代 1 つ**につき 1 つの小さな JSON で、その元の全部の
//! グループの成果物（生の値・集計）を一覧に持つ。印が無い成果物・一覧の欠けた印は読み手が
//! 使わない（[`crate::verify`]）。
//!
//! 互換は保たない: 形式の版（[`MANIFEST_FORMAT_VERSION`]）が違う印・知らない項目のある印・
//! 項目の欠けた印は読み込みで断る（`null` を取りうる項目も、項目そのものは必須）。

use std::collections::BTreeSet;

use serde::{Deserialize, Deserializer, Serialize};

use crate::naming;
use crate::source::SourceRef;

/// 印の形式の版。項目の意味や名前の規則（[`crate::naming`]）を変えたら上げる。
pub const MANIFEST_FORMAT_VERSION: u32 = 1;

/// `Option` の項目を「`null` は可、項目の欠けは不可」にする（serde の既定は欠けを `None` にする）。
pub(crate) fn required_option<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

/// 成果物の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ArtifactKind {
    /// 生の値（横持ち）。
    #[serde(rename = "raw")]
    Raw,
    /// 1 分の集計。
    #[serde(rename = "agg_1m")]
    Agg1m,
    /// 1 時間の集計。
    #[serde(rename = "agg_1h")]
    Agg1h,
}

impl ArtifactKind {
    /// ファイル名に入れる語（[`crate::naming`]）。
    pub fn file_token(self) -> &'static str {
        match self {
            ArtifactKind::Raw => "raw",
            ArtifactKind::Agg1m => "agg1m",
            ArtifactKind::Agg1h => "agg1h",
        }
    }
}

/// 書き出したときの元の版（設計書 §4.3「元の版」）。意味を持つのは「今と同じか違うか」だけ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum SourceVersion {
    /// tstore の `tstore_meta.data_version`（`TsReader::data_version`）。生の値と同じ読み取りの
    /// トランザクションで読んだ値。
    DataVersion(i64),
    /// 版の数を持たない古いファイルのための、書き出しのときに読んだ行から作った中身のハッシュ。
    /// 作り方は [`crate::raw_parquet::ContentHasher`]。ここでは文字列として比べるだけ。
    ContentHash(String),
}

/// 1 つのグループ（tstore の表 `samples_<n>`）の、書き出した行の時刻の範囲（設計書 §5）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupSpan {
    /// グループの鍵（tstore の `GroupMeta::key`）。ファイルをまたいで同じグループを指す。
    pub key: String,
    /// tstore の表 `samples_<n>` の番号。成果物のファイル名に入る。
    pub table_index: u32,
    /// そのグループの `ptime`（UTC の epoch ms）の最小。
    pub ptime_min_ms: i64,
    /// そのグループの `ptime` の最大（この時刻の行を含む。[`crate::overlap`]）。
    pub ptime_max_ms: i64,
}

/// 書き出したファイル 1 つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactEntry {
    /// 印と同じフォルダからの相対パス。今の規則では区切りの無いファイル名で、
    /// [`naming::artifact_file_name`] の結果と一致しなければならない。
    pub path: String,
    /// バイト数。
    pub size: u64,
    /// 中身のハッシュ（ファイルのバイト列の SHA-256 の小文字の 16 進。[`crate::raw_parquet`]）。
    /// ここでは空でない文字列として運ぶ。
    pub hash: String,
    /// どのグループか（[`GroupSpan::key`]）。
    pub group_key: String,
    pub kind: ArtifactKind,
}

/// 完了の印。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// [`MANIFEST_FORMAT_VERSION`]。
    pub format_version: u32,
    /// 元の tstore のファイル（名前・id・作られた時刻）。
    pub source: SourceRef,
    /// 書き出したときの元の版。
    pub source_version: SourceVersion,
    /// 世代（1 から）。作り直しのたびに 1 ずつ増える（[`crate::publish::next_generation`]）。
    pub generation: u32,
    /// 行のあったグループと、その時刻の範囲。**行の無かったグループは載せない**。
    pub groups: Vec<GroupSpan>,
    /// 書き出したファイルの一覧。どれも `groups` のどれかに属する。
    pub files: Vec<ArtifactEntry>,
    /// 印を書いた時刻（UTC の epoch ms）。
    pub written_at_ms: i64,
}

/// 印を読めない・受け付けない理由。
#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    #[error("完了の印の JSON を読めません: {0}")]
    Json(#[from] serde_json::Error),
    /// 知らない形式の版（`found` は JSON の値の文字列の表し）。
    #[error("完了の印の形式の版 {found} は扱えません（扱えるのは {MANIFEST_FORMAT_VERSION}）")]
    UnsupportedFormatVersion { found: String },
    /// 形は読めたが、中身が約束に合わない。
    #[error("完了の印の中身が正しくありません: {0}")]
    Invalid(String),
}

fn invalid<T>(message: impl Into<String>) -> Result<T, ManifestError> {
    Err(ManifestError::Invalid(message.into()))
}

impl Manifest {
    /// JSON から読む。版を先に確かめ（知らない版は [`ManifestError::UnsupportedFormatVersion`]）、
    /// 欠けた項目・知らない項目は [`ManifestError::Json`]、中身の食い違いは
    /// [`ManifestError::Invalid`] で断る。
    pub fn from_json(bytes: &[u8]) -> Result<Self, ManifestError> {
        let value: serde_json::Value = serde_json::from_slice(bytes)?;
        match value.get("format_version") {
            None => return invalid("format_version がありません"),
            Some(found) if found.as_u64() != Some(u64::from(MANIFEST_FORMAT_VERSION)) => {
                return Err(ManifestError::UnsupportedFormatVersion {
                    found: found.to_string(),
                });
            }
            Some(_) => {}
        }
        let manifest: Manifest = serde_json::from_value(value)?;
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

    /// この印のファイル名（[`naming::manifest_file_name`]）。
    pub fn file_name(&self) -> String {
        naming::manifest_file_name(&self.source, self.generation)
    }

    /// `key` のグループの時刻の範囲。
    pub fn group(&self, key: &str) -> Option<&GroupSpan> {
        self.groups.iter().find(|group| group.key == key)
    }

    /// 中身の約束を確かめる。[`Manifest::from_json`]・[`Manifest::to_json`] と、印を受け取る
    /// 口（[`crate::verify`]・[`crate::publish`]）が呼ぶ。
    pub fn validate(&self) -> Result<(), ManifestError> {
        if self.format_version != MANIFEST_FORMAT_VERSION {
            return Err(ManifestError::UnsupportedFormatVersion {
                found: self.format_version.to_string(),
            });
        }
        if self.generation == 0 {
            return invalid("世代は 1 からです");
        }
        if matches!(&self.source_version, SourceVersion::ContentHash(hash) if hash.is_empty()) {
            return invalid("元の中身のハッシュが空です");
        }
        let mut keys = BTreeSet::new();
        let mut tables = BTreeSet::new();
        for group in &self.groups {
            if group.key.is_empty() {
                return invalid("グループの鍵が空です");
            }
            if !keys.insert(group.key.as_str()) || !tables.insert(group.table_index) {
                return invalid(format!(
                    "グループ {}（表 {}）が重なっています",
                    group.key, group.table_index
                ));
            }
            if group.ptime_min_ms > group.ptime_max_ms {
                return invalid(format!("グループ {} の時刻の範囲が逆です", group.key));
            }
        }
        let mut paths = BTreeSet::new();
        for file in &self.files {
            let Some(group) = self.group(&file.group_key) else {
                return invalid(format!(
                    "ファイル {} のグループ {} が groups にありません",
                    file.path, file.group_key
                ));
            };
            let expected = naming::artifact_file_name(
                &self.source,
                self.generation,
                file.kind,
                group.table_index,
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
            if !paths.insert(file.path.as_str()) {
                return invalid(format!("ファイル {} が一覧に 2 度あります", file.path));
            }
        }
        // 行のあったグループは、生の値・1 分の集計・1 時間の集計の成果物をちょうど 1 つずつ持つ
        // （値が全部 NULL のグループも、集計は 0 行のファイルを作る。`crate::aggregate`）。
        // `groups` を残して `files` を欠いた印が「そろった」扱いになり、tstore のファイルを消して
        // よいと判断されるのを防ぐ。`groups` も `files` も空の印（行の無い元）はそのまま通る。
        for group in &self.groups {
            for kind in [ArtifactKind::Raw, ArtifactKind::Agg1m, ArtifactKind::Agg1h] {
                let count = self
                    .files
                    .iter()
                    .filter(|file| file.group_key == group.key && file.kind == kind)
                    .count();
                if count != 1 {
                    return invalid(format!(
                        "グループ {} の {} のファイルが {count} 個です（ちょうど 1 つ必要）",
                        group.key,
                        kind.file_token()
                    ));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod testing {
    //! ほかのモジュールの試験でも使う、印の組み立て。
    use super::*;

    pub(crate) fn source(name: &str, id: Option<&str>, created_at_ms: i64) -> SourceRef {
        SourceRef::new(name, id.map(str::to_string), created_at_ms).unwrap()
    }

    /// `groups` は（鍵・表の番号・最小・最大）。グループごとに生の値・1 分・1 時間のファイルを
    /// 1 つずつ持つ印。`files` は先に全部のグループの生の値（大きさ `100 + 表の番号`、ハッシュ
    /// `h<表の番号>`）、続いて 1 分（`200 +`・`m`）、1 時間（`300 +`・`hh`）の順。
    pub(crate) fn manifest(
        source: &SourceRef,
        generation: u32,
        version: SourceVersion,
        groups: &[(&str, u32, i64, i64)],
    ) -> Manifest {
        Manifest {
            format_version: MANIFEST_FORMAT_VERSION,
            source: source.clone(),
            source_version: version,
            generation,
            groups: groups
                .iter()
                .map(|&(key, table_index, min, max)| GroupSpan {
                    key: key.to_string(),
                    table_index,
                    ptime_min_ms: min,
                    ptime_max_ms: max,
                })
                .collect(),
            files: [
                (ArtifactKind::Raw, 100, "h"),
                (ArtifactKind::Agg1m, 200, "m"),
                (ArtifactKind::Agg1h, 300, "hh"),
            ]
            .into_iter()
            .flat_map(|(kind, size, hash)| {
                groups
                    .iter()
                    .map(move |&(key, table_index, _, _)| ArtifactEntry {
                        path: naming::artifact_file_name(source, generation, kind, table_index),
                        size: size + u64::from(table_index),
                        hash: format!("{hash}{table_index}"),
                        group_key: key.to_string(),
                        kind,
                    })
            })
            .collect(),
            written_at_ms: 1_800_000_000_000,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{manifest, source};
    use super::*;

    fn sample() -> Manifest {
        let src = source("20261205-001.sqlite3", Some("0123456789abcdef"), 1_000);
        manifest(
            &src,
            2,
            SourceVersion::DataVersion(42),
            &[("fast", 1, 10, 20), ("slow", 2, 15, 15)],
        )
    }

    fn json_of(m: &Manifest) -> serde_json::Value {
        serde_json::from_slice(&m.to_json().unwrap()).unwrap()
    }

    fn read(value: &serde_json::Value) -> Result<Manifest, ManifestError> {
        Manifest::from_json(&serde_json::to_vec(value).unwrap())
    }

    #[test]
    fn round_trips_through_json() {
        let m = sample();
        assert_eq!(Manifest::from_json(&m.to_json().unwrap()).unwrap(), m);
    }

    #[test]
    fn json_shape_is_pinned() {
        let value = json_of(&sample());
        assert_eq!(
            value,
            serde_json::json!({
                "format_version": 1,
                "source": {
                    "file_name": "20261205-001.sqlite3",
                    "file_id": "0123456789abcdef",
                    "created_at_ms": 1000
                },
                "source_version": { "data_version": 42 },
                "generation": 2,
                "groups": [
                    { "key": "fast", "table_index": 1, "ptime_min_ms": 10, "ptime_max_ms": 20 },
                    { "key": "slow", "table_index": 2, "ptime_min_ms": 15, "ptime_max_ms": 15 }
                ],
                "files": [
                    { "path": "20261205-001.0123456789abcdef.g0002.raw.s1.parquet",
                      "size": 101, "hash": "h1", "group_key": "fast", "kind": "raw" },
                    { "path": "20261205-001.0123456789abcdef.g0002.raw.s2.parquet",
                      "size": 102, "hash": "h2", "group_key": "slow", "kind": "raw" },
                    { "path": "20261205-001.0123456789abcdef.g0002.agg1m.s1.parquet",
                      "size": 201, "hash": "m1", "group_key": "fast", "kind": "agg_1m" },
                    { "path": "20261205-001.0123456789abcdef.g0002.agg1m.s2.parquet",
                      "size": 202, "hash": "m2", "group_key": "slow", "kind": "agg_1m" },
                    { "path": "20261205-001.0123456789abcdef.g0002.agg1h.s1.parquet",
                      "size": 301, "hash": "hh1", "group_key": "fast", "kind": "agg_1h" },
                    { "path": "20261205-001.0123456789abcdef.g0002.agg1h.s2.parquet",
                      "size": 302, "hash": "hh2", "group_key": "slow", "kind": "agg_1h" }
                ],
                "written_at_ms": 1_800_000_000_000_i64
            })
        );
    }

    #[test]
    fn a_legacy_source_round_trips_with_null_id_and_content_hash() {
        let src = source("20261205-001.sqlite3", None, 5);
        let m = manifest(
            &src,
            1,
            SourceVersion::ContentHash("abc".to_string()),
            &[("g", 1, 0, 0)],
        );
        let value = json_of(&m);
        assert_eq!(value["source"]["file_id"], serde_json::Value::Null);
        assert_eq!(
            value["source_version"],
            serde_json::json!({ "content_hash": "abc" })
        );
        assert_eq!(read(&value).unwrap(), m);
    }

    #[test]
    fn an_unknown_format_version_is_refused_before_anything_else() {
        for found in [
            serde_json::json!(2),
            serde_json::json!(0),
            serde_json::json!("1"),
        ] {
            let mut value = json_of(&sample());
            value["format_version"] = found.clone();
            // 版が違えば、ほかの項目が今の形でなくても「版が違う」と答える。
            value.as_object_mut().unwrap().remove("files");
            match read(&value) {
                Err(ManifestError::UnsupportedFormatVersion { found: got }) => {
                    assert_eq!(got, found.to_string());
                }
                other => panic!("版 {found} を断らない: {other:?}"),
            }
        }
        let mut value = json_of(&sample());
        value.as_object_mut().unwrap().remove("format_version");
        assert!(matches!(read(&value), Err(ManifestError::Invalid(_))));
    }

    #[test]
    fn every_missing_field_is_refused() {
        let full = json_of(&sample());
        for key in [
            "source",
            "source_version",
            "generation",
            "groups",
            "files",
            "written_at_ms",
        ] {
            let mut value = full.clone();
            value.as_object_mut().unwrap().remove(key);
            assert!(matches!(read(&value), Err(ManifestError::Json(_))), "{key}");
        }
        for (outer, key) in [
            ("source", "file_name"),
            // null を取りうる項目も、項目そのものは必須。
            ("source", "file_id"),
            ("source", "created_at_ms"),
        ] {
            let mut value = full.clone();
            value[outer].as_object_mut().unwrap().remove(key);
            assert!(
                matches!(read(&value), Err(ManifestError::Json(_))),
                "{outer}.{key}"
            );
        }
        for (list, key) in [
            ("groups", "key"),
            ("groups", "table_index"),
            ("groups", "ptime_min_ms"),
            ("groups", "ptime_max_ms"),
            ("files", "path"),
            ("files", "size"),
            ("files", "hash"),
            ("files", "group_key"),
            ("files", "kind"),
        ] {
            let mut value = full.clone();
            value[list][0].as_object_mut().unwrap().remove(key);
            assert!(
                matches!(read(&value), Err(ManifestError::Json(_))),
                "{list}[0].{key}"
            );
        }
    }

    #[test]
    fn unknown_fields_and_kinds_are_refused() {
        let full = json_of(&sample());
        let mut value = full.clone();
        value["extra"] = serde_json::json!(1);
        assert!(matches!(read(&value), Err(ManifestError::Json(_))));
        let mut value = full.clone();
        value["files"][0]["kind"] = serde_json::json!("agg_1d");
        assert!(matches!(read(&value), Err(ManifestError::Json(_))));
        // 元の版は、数かハッシュのどちらか 1 つ。
        let mut value = full.clone();
        value["source_version"] = serde_json::json!({ "data_version": 1, "content_hash": "x" });
        assert!(matches!(read(&value), Err(ManifestError::Json(_))));
        let mut value = full.clone();
        value["source_version"] = serde_json::json!({});
        assert!(matches!(read(&value), Err(ManifestError::Json(_))));
        // 元のファイル名・id の形も読み込みで確かめる。
        let mut value = full;
        value["source"]["file_name"] = serde_json::json!("../20261205-001.sqlite3");
        assert!(matches!(read(&value), Err(ManifestError::Json(_))));
    }

    #[test]
    fn every_group_needs_exactly_one_file_of_each_kind() {
        assert!(sample().validate().is_ok());
        // groups が 1 つで files が空 → 断る。
        let mut m = sample();
        m.groups.truncate(1);
        m.files.clear();
        assert!(matches!(m.validate(), Err(ManifestError::Invalid(_))));
        // どれか 1 つの種類が欠けたグループ（集計だけが残る・生の値だけが残る）→ 断る。
        for kind in [ArtifactKind::Raw, ArtifactKind::Agg1m, ArtifactKind::Agg1h] {
            let mut m = sample();
            let i = m
                .files
                .iter()
                .position(|f| f.group_key == "slow" && f.kind == kind)
                .unwrap();
            m.files.remove(i);
            assert!(
                matches!(m.validate(), Err(ManifestError::Invalid(_))),
                "{kind:?}"
            );
        }
        // 両方空（行の無い元）→ 通る。
        let mut m = sample();
        m.groups.clear();
        m.files.clear();
        assert!(m.validate().is_ok());
    }

    #[test]
    fn validate_refuses_inconsistent_contents() {
        type Change = Box<dyn Fn(&mut Manifest)>;
        let cases: Vec<(&str, Change)> = vec![
            ("世代 0", Box::new(|m| m.generation = 0)),
            (
                "空のハッシュの版",
                Box::new(|m| m.source_version = SourceVersion::ContentHash(String::new())),
            ),
            ("鍵の重なり", Box::new(|m| m.groups[1].key = "fast".into())),
            ("表の重なり", Box::new(|m| m.groups[1].table_index = 1)),
            ("空の鍵", Box::new(|m| m.groups[0].key = String::new())),
            ("範囲が逆", Box::new(|m| m.groups[0].ptime_min_ms = 21)),
            (
                "groups に無いグループ",
                Box::new(|m| m.files[0].group_key = "other".into()),
            ),
            (
                "規則と違う名前",
                Box::new(|m| m.files[0].path = "sub/x.parquet".into()),
            ),
            (
                // 世代を替えると、前の世代の名前のままの一覧は合わなくなる。
                "別の世代の名前",
                Box::new(|m| m.generation = 3),
            ),
            (
                "空のハッシュ",
                Box::new(|m| m.files[0].hash = String::new()),
            ),
            (
                "同じファイルが 2 度",
                Box::new(|m| m.files.push(m.files[0].clone())),
            ),
        ];
        for (name, change) in cases {
            let mut m = sample();
            change(&mut m);
            assert!(
                matches!(m.validate(), Err(ManifestError::Invalid(_))),
                "{name}"
            );
            assert!(m.to_json().is_err(), "{name}");
            // 読み込みでも同じく断る（to_json を通さずに書かれた JSON）。
            let bytes = serde_json::to_vec(&m).unwrap();
            assert!(Manifest::from_json(&bytes).is_err(), "{name}");
        }
    }

    #[test]
    fn a_source_with_no_rows_has_an_empty_but_valid_manifest() {
        let src = source("20261205-001.sqlite3", Some("aa"), 0);
        let m = manifest(&src, 1, SourceVersion::DataVersion(0), &[]);
        assert_eq!(Manifest::from_json(&m.to_json().unwrap()).unwrap(), m);
    }
}
