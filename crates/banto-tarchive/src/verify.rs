//! 印の妥当性: 一覧の全部のファイルがあり、大きさが合うか（設計書 §4.2 の最後の段落）。
//!
//! 一覧のどれかが欠けた印は**無効**で、読み手は使わない（グループの書き漏れを使わないため）。
//! 無効な印も「その元があった」ことの証拠にはなるので捨てない（[`crate::route`] が欠測の
//! 判断に使う）。
//!
//! ファイルを見る口は [`ArtifactProbe`] で外から渡す（試験はメモリの上の表、本番は
//! [`DirProbe`]）。ハッシュは普段は比べない（1 日分を読み直す重さになる）。比べたいとき
//! （控えの検査など）だけ [`ArtifactHasher`] を渡す。
//!
//! 「欠けている」と「読めなかった」は別: 前者は [`FilesState::Incomplete`]、後者は
//! `Err(io::Error)`。読めなかった印を無効と決めつけて作り直しや欠測に倒さない。

use std::io;

use crate::correction_manifest::CorrectionManifest;
use crate::dir::ArchiveDir;
use crate::manifest::{ArtifactEntry, Manifest, ManifestError};

/// 成果物の有無と大きさを答える口。`path` は印と同じフォルダからの相対パス。
pub trait ArtifactProbe {
    /// 普通のファイルとしてあればその大きさ、無ければ `Ok(None)`。分からないときは `Err`。
    fn size(&self, path: &str) -> io::Result<Option<u64>>;
}

/// 成果物のハッシュを計算する口（印の [`crate::manifest::ArtifactEntry::hash`] と同じ作り方で）。
pub trait ArtifactHasher {
    fn hash(&self, path: &str) -> io::Result<String>;
}

/// 印のあるフォルダ（[`ArchiveDir`]）を見る [`ArtifactProbe`]（[`ArchiveDir::file_size`]）。
#[derive(Debug, Clone, Copy)]
pub struct DirProbe<'a> {
    dir: &'a dyn ArchiveDir,
}

impl<'a> DirProbe<'a> {
    pub fn new(dir: &'a dyn ArchiveDir) -> Self {
        Self { dir }
    }

    pub fn dir(&self) -> &'a dyn ArchiveDir {
        self.dir
    }
}

impl ArtifactProbe for DirProbe<'_> {
    fn size(&self, path: &str) -> io::Result<Option<u64>> {
        self.dir.file_size(path)
    }
}

/// 一覧が欠けている理由（最初に見つけた 1 つ）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incomplete {
    Missing {
        path: String,
    },
    SizeMismatch {
        path: String,
        expected: u64,
        actual: u64,
    },
    HashMismatch {
        path: String,
    },
}

/// 一覧のファイルがそろっているか。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilesState {
    Complete,
    Incomplete(Incomplete),
}

/// 確かめを通せなかった理由（印そのものが約束に合わない・ファイルを見られなかった）。
#[derive(Debug, thiserror::Error)]
pub enum CheckError {
    #[error(transparent)]
    Manifest(#[from] ManifestError),
    #[error("成果物 {path} を確かめられません: {source}")]
    Io {
        path: String,
        #[source]
        source: io::Error,
    },
}

/// 一覧のファイルを確かめ終えた印。[`crate::route`] の判断はこの型だけを受ける
/// （確かめていない印を「有効」として渡せない）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedManifest {
    manifest: Manifest,
    files: FilesState,
}

impl CheckedManifest {
    /// 一覧の全部のファイルについて、あること・大きさが合うこと（`hasher` を渡したら
    /// ハッシュも）を確かめる。確かめた時点の姿なので、長く持ち回らない。
    pub fn check(
        manifest: Manifest,
        probe: &dyn ArtifactProbe,
        hasher: Option<&dyn ArtifactHasher>,
    ) -> Result<Self, CheckError> {
        manifest.validate()?;
        let files = check_files(&manifest.files, probe, hasher)?;
        Ok(Self { manifest, files })
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn files(&self) -> &FilesState {
        &self.files
    }

    /// 一覧がそろっているか。そろっていない印は無効。
    pub fn is_complete(&self) -> bool {
        self.files == FilesState::Complete
    }

    pub fn into_manifest(self) -> Manifest {
        self.manifest
    }
}

/// 一覧のファイルを確かめ終えた補正の印（[`CheckedManifest`] と同じ確かめ方）。
/// [`crate::route_aggregate`] はこの型だけを受ける。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedCorrection {
    manifest: CorrectionManifest,
    files: FilesState,
}

impl CheckedCorrection {
    /// 一覧の全部のファイルについて、あること・大きさが合うこと（`hasher` を渡したらハッシュも）を
    /// 確かめる。
    pub fn check(
        manifest: CorrectionManifest,
        probe: &dyn ArtifactProbe,
        hasher: Option<&dyn ArtifactHasher>,
    ) -> Result<Self, CheckError> {
        manifest.validate()?;
        let files = check_files(&manifest.files, probe, hasher)?;
        Ok(Self { manifest, files })
    }

    pub fn manifest(&self) -> &CorrectionManifest {
        &self.manifest
    }

    pub fn files(&self) -> &FilesState {
        &self.files
    }

    /// 一覧がそろっているか。そろっていない補正の印は使わない。
    pub fn is_complete(&self) -> bool {
        self.files == FilesState::Complete
    }
}

fn check_files(
    entries: &[ArtifactEntry],
    probe: &dyn ArtifactProbe,
    hasher: Option<&dyn ArtifactHasher>,
) -> Result<FilesState, CheckError> {
    let io_error = |path: &str| {
        let path = path.to_string();
        move |source| CheckError::Io { path, source }
    };
    // 大きさを全部見てからハッシュ（重い方）を見る。
    for file in entries {
        let path = file.path.clone();
        match probe.size(&file.path).map_err(io_error(&file.path))? {
            None => return Ok(FilesState::Incomplete(Incomplete::Missing { path })),
            Some(actual) if actual != file.size => {
                return Ok(FilesState::Incomplete(Incomplete::SizeMismatch {
                    path,
                    expected: file.size,
                    actual,
                }));
            }
            Some(_) => {}
        }
    }
    if let Some(hasher) = hasher {
        for file in entries {
            if hasher.hash(&file.path).map_err(io_error(&file.path))? != file.hash {
                return Ok(FilesState::Incomplete(Incomplete::HashMismatch {
                    path: file.path.clone(),
                }));
            }
        }
    }
    Ok(FilesState::Complete)
}

#[cfg(test)]
pub(crate) mod testing {
    use std::collections::BTreeMap;

    use super::*;

    /// メモリの上の「フォルダ」。名前 → 大きさ。
    #[derive(Default)]
    pub(crate) struct MapProbe(pub BTreeMap<String, u64>);

    impl MapProbe {
        /// 印の一覧のとおりにファイルがそろったフォルダ。
        pub(crate) fn holding(manifest: &Manifest) -> Self {
            Self(
                manifest
                    .files
                    .iter()
                    .map(|file| (file.path.clone(), file.size))
                    .collect(),
            )
        }
    }

    impl ArtifactProbe for MapProbe {
        fn size(&self, path: &str) -> io::Result<Option<u64>> {
            Ok(self.0.get(path).copied())
        }
    }

    /// 一覧がそろった印。
    pub(crate) fn complete(manifest: Manifest) -> CheckedManifest {
        let probe = MapProbe::holding(&manifest);
        let checked = CheckedManifest::check(manifest, &probe, None).unwrap();
        assert!(checked.is_complete());
        checked
    }

    /// 一覧の最初のファイルが欠けた印。
    pub(crate) fn incomplete(manifest: Manifest) -> CheckedManifest {
        let mut probe = MapProbe::holding(&manifest);
        probe.0.remove(&manifest.files[0].path);
        let checked = CheckedManifest::check(manifest, &probe, None).unwrap();
        assert!(!checked.is_complete());
        checked
    }
}

#[cfg(test)]
mod tests {
    use super::testing::MapProbe;
    use super::*;
    use crate::manifest::testing::{manifest, source};
    use crate::manifest::SourceVersion;

    fn sample() -> Manifest {
        let src = source("20261205-001.sqlite3", Some("aa"), 0);
        manifest(
            &src,
            1,
            SourceVersion::DataVersion(3),
            &[("a", 1, 0, 9), ("b", 2, 0, 9), ("c", 3, 0, 9)],
        )
    }

    #[test]
    fn all_files_present_with_matching_sizes_is_complete() {
        let m = sample();
        let probe = MapProbe::holding(&m);
        let checked = CheckedManifest::check(m.clone(), &probe, None).unwrap();
        assert_eq!(checked.files(), &FilesState::Complete);
        assert_eq!(checked.manifest(), &m);
    }

    #[test]
    fn one_missing_file_makes_the_whole_manifest_invalid() {
        // 3 つのうちどの 1 つが欠けても無効。
        for missing in 0..3 {
            let m = sample();
            let mut probe = MapProbe::holding(&m);
            let path = m.files[missing].path.clone();
            probe.0.remove(&path);
            let checked = CheckedManifest::check(m, &probe, None).unwrap();
            assert!(!checked.is_complete());
            assert_eq!(
                checked.files(),
                &FilesState::Incomplete(Incomplete::Missing { path })
            );
        }
    }

    #[test]
    fn a_size_mismatch_makes_it_invalid() {
        let m = sample();
        let mut probe = MapProbe::holding(&m);
        let path = m.files[1].path.clone();
        probe.0.insert(path.clone(), 1);
        let checked = CheckedManifest::check(m, &probe, None).unwrap();
        assert_eq!(
            checked.files(),
            &FilesState::Incomplete(Incomplete::SizeMismatch {
                path,
                expected: 102,
                actual: 1
            })
        );
    }

    struct FixedHasher(&'static str);
    impl ArtifactHasher for FixedHasher {
        fn hash(&self, _path: &str) -> io::Result<String> {
            Ok(self.0.to_string())
        }
    }

    #[test]
    fn hashes_are_compared_only_when_a_hasher_is_given() {
        let m = sample();
        let probe = MapProbe::holding(&m);
        // 渡さなければ比べない（印のハッシュは h1・h2・h3）。
        assert!(CheckedManifest::check(m.clone(), &probe, None)
            .unwrap()
            .is_complete());
        // どのファイルにも "h1" と答える検査: 2 つ目で食い違う。
        let checked = CheckedManifest::check(m.clone(), &probe, Some(&FixedHasher("h1"))).unwrap();
        assert_eq!(
            checked.files(),
            &FilesState::Incomplete(Incomplete::HashMismatch {
                path: m.files[1].path.clone()
            })
        );
    }

    struct FailingProbe;
    impl ArtifactProbe for FailingProbe {
        fn size(&self, _path: &str) -> io::Result<Option<u64>> {
            Err(io::Error::other("読めない"))
        }
    }

    #[test]
    fn an_unreadable_folder_is_an_error_not_an_invalid_manifest() {
        assert!(matches!(
            CheckedManifest::check(sample(), &FailingProbe, None),
            Err(CheckError::Io { .. })
        ));
    }

    #[test]
    fn a_manifest_breaking_its_own_rules_is_refused() {
        let mut m = sample();
        m.generation = 0;
        assert!(matches!(
            CheckedManifest::check(m, &MapProbe::default(), None),
            Err(CheckError::Manifest(_))
        ));
    }

    #[test]
    fn dir_probe_reports_size_absence_and_non_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.parquet"), b"12345").unwrap();
        std::fs::create_dir(dir.path().join("d.parquet")).unwrap();
        let pd = crate::dir::PathDir::new(dir.path());
        let probe = DirProbe::new(&pd);
        assert_eq!(probe.size("a.parquet").unwrap(), Some(5));
        assert_eq!(probe.size("none.parquet").unwrap(), None);
        // 同じ名前のフォルダは「ファイルがある」に数えない。
        assert_eq!(probe.size("d.parquet").unwrap(), None);
    }
}
