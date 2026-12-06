//! 世代を書き出す順序と、印の読み書き（設計書 §4.3）。この crate の I/O はここと
//! [`crate::verify::DirProbe`] だけ。
//!
//! 置き場のフォルダ（`<YYYY>/<MM>`）は先に [`ensure_archive_dir`] で作る（新しい項目は親の
//! フォルダも確定する）。1 つの世代は次の順で公開する（[`publish_steps`]）:
//!
//! 1. 成果物を**一時の名前**（[`naming::temp_file_name`]）で書き終える（書き出しの側の仕事。
//!    ディスクへの書き込みの確定〔`sync_all`〕まで済ませてから [`publish_generation`] を呼ぶ）。
//! 2. 成果物を 1 つずつ最終の名前へ**改名**する（同じフォルダの中）。全部を改名したら、
//!    フォルダの項目を確定する（unix は `fsync`。`sync_dir`）。
//! 3. 印を一時の名前で書いて確定し、**最後に**最終の名前へ改名して、もう一度フォルダの項目を
//!    確定してから成功を返す。
//!
//! 印の最終の名前が現れるのは全部が済んだ後なので、途中で落ちても読み手は半端な世代を使わない
//! （印が無い成果物は使わない）。
//!
//! **書き終えた世代は二度と変えない**: 印のある世代へは書かない（[`PublishError::GenerationExists`]）。
//! 作り直しは [`next_generation`] の新しい世代として別の名前で書く。印が無いまま残った成果物
//! （途中で落ちた残り）は誰も使っていないので、同じ世代のやり直しが改名で置き換える。やり直す
//! ときは、一時の名前から全部を書き直してから呼ぶ。
//!
//! 同じ元の書き出しを同時に 2 つ走らせない（呼ぶ側の約束。締める処理は 1 つのタスク）。

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::manifest::{Manifest, ManifestError};
use crate::naming;
use crate::source::SourceRef;

/// 世代を公開する手順の 1 歩。名前はどれも同じフォルダの中のファイル名。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublishStep {
    /// 書き終えた成果物を一時の名前から最終の名前へ。
    RenameArtifact { from: String, to: String },
    /// 印を一時の名前で書き、ディスクへ確定する。
    WriteManifestTemp { name: String },
    /// 印を最終の名前へ。これが済んで初めて世代が見える。
    RenameManifest { from: String, to: String },
}

/// 印の一覧から、公開の手順を順に並べる（純関数）。成果物の改名が全部先で、印が最後。
pub fn publish_steps(manifest: &Manifest) -> Vec<PublishStep> {
    let manifest_name = manifest.file_name();
    let manifest_temp = naming::temp_file_name(&manifest_name);
    manifest
        .files
        .iter()
        .map(|file| PublishStep::RenameArtifact {
            from: naming::temp_file_name(&file.path),
            to: file.path.clone(),
        })
        .chain([
            PublishStep::WriteManifestTemp {
                name: manifest_temp.clone(),
            },
            PublishStep::RenameManifest {
                from: manifest_temp,
                to: manifest_name,
            },
        ])
        .collect()
}

/// 世代を公開できなかった理由。
#[derive(Debug, thiserror::Error)]
pub enum PublishError {
    #[error(transparent)]
    Manifest(#[from] ManifestError),
    /// この世代の印がもうある。書き終えた世代は変えない。
    #[error("世代の印 {name} はもうあります（書き終えた世代は変えません）")]
    GenerationExists { name: String },
    /// 一時の名前の成果物が無い（書き終えてから呼ぶ）。何も改名していない。
    #[error("書き終えた成果物 {name} がありません")]
    TempMissing { name: String },
    /// 一時の名前の成果物の大きさが印と違う。何も改名していない。
    #[error("成果物 {name} の大きさ {actual} が印の {expected} と違います")]
    TempSizeMismatch {
        name: String,
        expected: u64,
        actual: u64,
    },
    #[error("{name} の書き出しに失敗しました: {source}")]
    Io {
        name: String,
        #[source]
        source: io::Error,
    },
}

/// 置き場の根 `root`（もうあること）の下に、元の `<YYYY>/<MM>` のフォルダを作って返す
/// （あれば何もしない）。作った・あったのどちらでも、親のフォルダの項目を毎回確定する（unix。
/// 電源断で新しい項目が消えないように。作った後の確定に失敗してやり直したときも、ここで確かめ
/// 直す）。同じ名前がフォルダでなければ失敗。
pub fn ensure_archive_dir(root: &Path, source: &SourceRef) -> Result<PathBuf, PublishError> {
    let mut dir = root.to_path_buf();
    for part in naming::archive_subdir(source).components() {
        let parent = dir.clone();
        dir.push(part);
        let io_error = |source| PublishError::Io {
            name: dir.display().to_string(),
            source,
        };
        match fs::create_dir(&dir) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                if !fs::metadata(&dir).is_ok_and(|meta| meta.is_dir()) {
                    return Err(io_error(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "同じ名前がフォルダではない",
                    )));
                }
            }
            Err(err) => return Err(io_error(err)),
        }
        sync_dir(&parent).map_err(io_error)?;
    }
    Ok(dir)
}

/// 一時の名前で書き終えた成果物を公開し、最後に印を置く（モジュール冒頭の 2〜3）。
///
/// `dir` は成果物と印を置くフォルダ（`archive/<YYYY>/<MM>`。[`naming::archive_subdir`]）で、
/// もうあること。改名の前に、一覧の全部の一時のファイルがあり大きさが印と合うことを確かめる
/// （合わなければ何も変えない）。途中で失敗したら印は置かれず、世代は見えないまま。
pub fn publish_generation(dir: &Path, manifest: &Manifest) -> Result<(), PublishError> {
    let bytes = manifest.to_json()?;
    let io_error = |name: &str| {
        let name = name.to_string();
        move |source| PublishError::Io { name, source }
    };
    let manifest_name = manifest.file_name();
    if dir
        .join(&manifest_name)
        .try_exists()
        .map_err(io_error(&manifest_name))?
    {
        return Err(PublishError::GenerationExists {
            name: manifest_name,
        });
    }
    for file in &manifest.files {
        let name = naming::temp_file_name(&file.path);
        match fs::metadata(dir.join(&name)) {
            Ok(meta) if meta.is_file() && meta.len() == file.size => {}
            Ok(meta) if meta.is_file() => {
                return Err(PublishError::TempSizeMismatch {
                    name,
                    expected: file.size,
                    actual: meta.len(),
                });
            }
            Ok(_) => return Err(PublishError::TempMissing { name }),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(PublishError::TempMissing { name });
            }
            Err(err) => return Err(io_error(&name)(err)),
        }
    }
    for step in publish_steps(manifest) {
        match step {
            PublishStep::RenameArtifact { from, to } => {
                fs::rename(dir.join(&from), dir.join(&to)).map_err(io_error(&to))?;
            }
            PublishStep::RenameManifest { from, to } => {
                fs::rename(dir.join(&from), dir.join(&to)).map_err(io_error(&to))?;
                sync_dir(dir).map_err(io_error(&to))?;
            }
            PublishStep::WriteManifestTemp { name } => {
                // 成果物の改名を確定してから印を書く（印が先に残って成果物の改名が失われない）。
                sync_dir(dir).map_err(io_error(&dir.display().to_string()))?;
                let write = || -> io::Result<()> {
                    let mut file = fs::File::create(dir.join(&name))?;
                    file.write_all(&bytes)?;
                    file.sync_all()
                };
                write().map_err(io_error(&name))?;
            }
        }
    }
    Ok(())
}

/// フォルダの項目（改名の結果）をディスクへ確定する。
///
/// unix は `fsync` でフォルダを確定する。Windows では std でフォルダを開いて fsync できず、
/// 何もしない。これは**確定の保証ではない**。tstore のファイルの削除（3 段目）は時間の
/// 隔たりに頼らず、成果物の永続を確かめられないときは元を残すこと（設計書 §8）。
#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    fs::File::open(dir)?.sync_all()
}

/// 上の `unix` 版の対（Windows では何もしない）。
#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

/// 印のファイルを読めなかった理由。
#[derive(Debug, thiserror::Error)]
pub enum ReadManifestError {
    #[error("完了の印 {path} を読めません: {source}")]
    Io {
        path: String,
        #[source]
        source: io::Error,
    },
    #[error(transparent)]
    Manifest(#[from] ManifestError),
    /// ファイルの名前が中身（元・世代）から決まる名前と違う（別の場所から写された・手で
    /// 名前を替えられた印を、別の元や世代の印として使わない）。
    #[error("完了の印の名前 {found} が中身から決まる名前 {expected} と違います")]
    NameMismatch { found: String, expected: String },
}

/// 印のファイルを読む。中身の約束（[`Manifest::from_json`]）に加えて、ファイルの名前が中身と
/// 合うことを確かめる。一覧のファイルの確かめは [`crate::verify::CheckedManifest::check`]。
pub fn read_manifest(path: &Path) -> Result<Manifest, ReadManifestError> {
    let bytes = fs::read(path).map_err(|source| ReadManifestError::Io {
        path: path.display().to_string(),
        source,
    })?;
    let manifest = Manifest::from_json(&bytes)?;
    let expected = manifest.file_name();
    let found = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if found != expected {
        return Err(ReadManifestError::NameMismatch { found, expected });
    }
    Ok(manifest)
}

/// `source` を次に書き出すときの世代。その元の印（有効かどうかを問わない）の一番大きい世代の
/// 次で、印が 1 つも無ければ 1。一覧の欠けた印の世代も使い直さない。
/// `unreadable` は読めなかった最終の名前の印（[`naming::parse_manifest_file_name`] でほどいた
/// もの。経路の関数と同じ）。中身が読めなくても名前の世代は数え、同じ名前を選び直さない。
pub fn next_generation<'a>(
    source: &SourceRef,
    manifests: impl IntoIterator<Item = &'a Manifest>,
    unreadable: &[naming::ManifestName],
) -> u32 {
    let readable = manifests
        .into_iter()
        .filter(|manifest| manifest.source.same_source(source))
        .map(|manifest| manifest.generation);
    let named = unreadable
        .iter()
        .filter(|name| name.names(source))
        .map(|name| name.generation);
    readable
        .chain(named)
        .max()
        .map_or(1, |latest| latest.saturating_add(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::testing::{manifest, source};
    use crate::manifest::SourceVersion;
    use crate::verify::{CheckedManifest, DirProbe};

    fn sample(generation: u32) -> Manifest {
        let src = source("20261205-001.sqlite3", Some("aa"), 0);
        manifest(
            &src,
            generation,
            SourceVersion::DataVersion(3),
            &[("a", 1, 0, 9), ("b", 2, 0, 9)],
        )
    }

    /// 一覧のとおりの大きさの一時のファイルを書く。
    fn write_temps(dir: &Path, manifest: &Manifest) {
        for file in &manifest.files {
            let bytes = vec![b'x'; usize::try_from(file.size).unwrap()];
            fs::write(dir.join(naming::temp_file_name(&file.path)), bytes).unwrap();
        }
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn ensure_archive_dir_fails_when_a_file_is_in_the_way() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("2026"), b"x").unwrap();
        let err = ensure_archive_dir(root.path(), &sample(1).source).unwrap_err();
        assert!(matches!(err, PublishError::Io { .. }), "{err:?}");
    }

    #[test]
    fn ensure_archive_dir_creates_year_month_and_is_idempotent() {
        let root = tempfile::tempdir().unwrap();
        let m = sample(1);
        let dir = ensure_archive_dir(root.path(), &m.source).unwrap();
        assert_eq!(dir, root.path().join("2026").join("12"));
        assert!(dir.is_dir());
        assert_eq!(ensure_archive_dir(root.path(), &m.source).unwrap(), dir);
        write_temps(&dir, &m);
        publish_generation(&dir, &m).unwrap();
        assert!(dir.join(m.file_name()).is_file());
    }

    #[test]
    fn steps_rename_every_artifact_before_the_manifest_appears() {
        let m = sample(1);
        let steps = publish_steps(&m);
        assert_eq!(
            steps,
            [
                PublishStep::RenameArtifact {
                    from: "20261205-001.aa.g0001.raw.s1.parquet.tmp".into(),
                    to: "20261205-001.aa.g0001.raw.s1.parquet".into(),
                },
                PublishStep::RenameArtifact {
                    from: "20261205-001.aa.g0001.raw.s2.parquet.tmp".into(),
                    to: "20261205-001.aa.g0001.raw.s2.parquet".into(),
                },
                PublishStep::RenameArtifact {
                    from: "20261205-001.aa.g0001.agg1m.s1.parquet.tmp".into(),
                    to: "20261205-001.aa.g0001.agg1m.s1.parquet".into(),
                },
                PublishStep::RenameArtifact {
                    from: "20261205-001.aa.g0001.agg1m.s2.parquet.tmp".into(),
                    to: "20261205-001.aa.g0001.agg1m.s2.parquet".into(),
                },
                PublishStep::RenameArtifact {
                    from: "20261205-001.aa.g0001.agg1h.s1.parquet.tmp".into(),
                    to: "20261205-001.aa.g0001.agg1h.s1.parquet".into(),
                },
                PublishStep::RenameArtifact {
                    from: "20261205-001.aa.g0001.agg1h.s2.parquet.tmp".into(),
                    to: "20261205-001.aa.g0001.agg1h.s2.parquet".into(),
                },
                PublishStep::WriteManifestTemp {
                    name: "20261205-001.aa.g0001.manifest.json.tmp".into(),
                },
                PublishStep::RenameManifest {
                    from: "20261205-001.aa.g0001.manifest.json.tmp".into(),
                    to: "20261205-001.aa.g0001.manifest.json".into(),
                },
            ]
        );
        // 成果物の無い印でも、印は一時の名前 → 改名で置く。
        let src = source("20261205-001.sqlite3", None, 0);
        let empty = manifest(&src, 1, SourceVersion::ContentHash("h".into()), &[]);
        assert!(matches!(
            publish_steps(&empty).as_slice(),
            [
                PublishStep::WriteManifestTemp { .. },
                PublishStep::RenameManifest { .. }
            ]
        ));
    }

    #[test]
    fn publishing_leaves_final_names_only_and_a_readable_complete_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let m = sample(1);
        write_temps(dir.path(), &m);
        publish_generation(dir.path(), &m).unwrap();
        assert_eq!(
            names_in(dir.path()),
            [
                "20261205-001.aa.g0001.agg1h.s1.parquet",
                "20261205-001.aa.g0001.agg1h.s2.parquet",
                "20261205-001.aa.g0001.agg1m.s1.parquet",
                "20261205-001.aa.g0001.agg1m.s2.parquet",
                "20261205-001.aa.g0001.manifest.json",
                "20261205-001.aa.g0001.raw.s1.parquet",
                "20261205-001.aa.g0001.raw.s2.parquet",
            ]
        );
        let read = read_manifest(&dir.path().join(m.file_name())).unwrap();
        assert_eq!(read, m);
        let checked = CheckedManifest::check(read, &DirProbe::new(dir.path()), None).unwrap();
        assert!(checked.is_complete());
    }

    #[test]
    fn a_missing_or_short_temp_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let m = sample(1);
        write_temps(dir.path(), &m);
        let second = naming::temp_file_name(&m.files[1].path);
        fs::remove_file(dir.path().join(&second)).unwrap();
        assert!(matches!(
            publish_generation(dir.path(), &m),
            Err(PublishError::TempMissing { name }) if name == second
        ));
        // 1 つ目も改名されていない・印も無い（残りの 5 つの一時のファイルだけ）。
        assert_eq!(names_in(dir.path()).len(), 5);
        assert!(names_in(dir.path())
            .iter()
            .all(|name| name.ends_with(".tmp")));
        assert!(
            names_in(dir.path()).contains(&"20261205-001.aa.g0001.raw.s1.parquet.tmp".to_string())
        );
        fs::write(dir.path().join(&second), b"short").unwrap();
        assert!(matches!(
            publish_generation(dir.path(), &m),
            Err(PublishError::TempSizeMismatch {
                expected: 102,
                actual: 5,
                ..
            })
        ));
        assert_eq!(names_in(dir.path()).len(), 6);
        assert!(names_in(dir.path())
            .iter()
            .all(|name| name.ends_with(".tmp")));
    }

    #[test]
    fn a_published_generation_is_never_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let m = sample(1);
        write_temps(dir.path(), &m);
        publish_generation(dir.path(), &m).unwrap();
        let before = fs::read(dir.path().join(&m.files[0].path)).unwrap();
        // 同じ世代をもう一度（中身の違う一時のファイルで）。
        for file in &m.files {
            let bytes = vec![b'y'; usize::try_from(file.size).unwrap()];
            fs::write(dir.path().join(naming::temp_file_name(&file.path)), bytes).unwrap();
        }
        assert!(matches!(
            publish_generation(dir.path(), &m),
            Err(PublishError::GenerationExists { .. })
        ));
        assert_eq!(fs::read(dir.path().join(&m.files[0].path)).unwrap(), before);
        // 新しい世代は別の名前で並ぶ。
        let m2 = sample(2);
        write_temps(dir.path(), &m2);
        publish_generation(dir.path(), &m2).unwrap();
        assert!(dir.path().join(m.file_name()).exists());
        assert!(dir.path().join(m2.file_name()).exists());
        assert_eq!(fs::read(dir.path().join(&m.files[0].path)).unwrap(), before);
    }

    #[test]
    fn leftovers_without_a_manifest_are_replaced_by_a_retry() {
        let dir = tempfile::tempdir().unwrap();
        let m = sample(1);
        // 途中で落ちた残り: 1 つ目だけ最終の名前になっていて、印は無い。
        fs::write(dir.path().join(&m.files[0].path), b"stale").unwrap();
        write_temps(dir.path(), &m);
        publish_generation(dir.path(), &m).unwrap();
        let checked = CheckedManifest::check(m.clone(), &DirProbe::new(dir.path()), None).unwrap();
        assert!(checked.is_complete());
        assert_eq!(
            fs::read(dir.path().join(&m.files[0].path)).unwrap(),
            vec![b'x'; 101]
        );
    }

    #[test]
    fn an_invalid_manifest_is_not_published() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = sample(1);
        write_temps(dir.path(), &m);
        m.files[0].hash = String::new();
        assert!(matches!(
            publish_generation(dir.path(), &m),
            Err(PublishError::Manifest(_))
        ));
        assert!(names_in(dir.path())
            .iter()
            .all(|name| name.ends_with(".tmp")));
    }

    #[test]
    fn reading_refuses_a_renamed_manifest_and_reports_a_missing_one() {
        let dir = tempfile::tempdir().unwrap();
        let m = sample(1);
        // 世代 1 の印を、世代 2 の名前で置く。
        let wrong = dir.path().join(sample(2).file_name());
        fs::write(&wrong, m.to_json().unwrap()).unwrap();
        assert!(matches!(
            read_manifest(&wrong),
            Err(ReadManifestError::NameMismatch { expected, .. }) if expected == m.file_name()
        ));
        assert!(matches!(
            read_manifest(&dir.path().join(m.file_name())),
            Err(ReadManifestError::Io { .. })
        ));
        fs::write(dir.path().join(m.file_name()), b"{").unwrap();
        assert!(matches!(
            read_manifest(&dir.path().join(m.file_name())),
            Err(ReadManifestError::Manifest(ManifestError::Json(_)))
        ));
    }

    #[test]
    fn next_generation_counts_only_the_same_source_and_never_reuses_a_number() {
        let src = source("20261205-001.sqlite3", Some("aa"), 0);
        let recreated = source("20261205-001.sqlite3", Some("bb"), 0);
        let at =
            |s: &SourceRef, generation| manifest(s, generation, SourceVersion::DataVersion(0), &[]);
        assert_eq!(next_generation(&src, [], &[]), 1);
        let manifests = [at(&src, 1), at(&src, 3), at(&recreated, 7)];
        assert_eq!(next_generation(&src, &manifests, &[]), 4);
        // 同じ名前でも id が違えば別の元: 世代は元ごとに数える。
        assert_eq!(next_generation(&recreated, &manifests, &[]), 8);
        let other = source("20261205-002.sqlite3", Some("aa"), 0);
        assert_eq!(next_generation(&other, &manifests, &[]), 1);
    }

    #[test]
    fn next_generation_counts_an_unreadable_marker_by_its_name() {
        let src = source("20261205-001.sqlite3", Some("aa"), 0);
        let recreated = source("20261205-001.sqlite3", Some("bb"), 0);
        let at =
            |s: &SourceRef, generation| manifest(s, generation, SourceVersion::DataVersion(0), &[]);
        let name = |s: &SourceRef, generation| {
            naming::parse_manifest_file_name(&at(s, generation).file_name()).unwrap()
        };
        // 世代 1 は読めて、世代 2 は壊れている: 3 になる。
        let readable = [at(&src, 1)];
        assert_eq!(next_generation(&src, &readable, &[name(&src, 2)]), 3);
        // 別の id の壊れた印は数えない。
        assert_eq!(next_generation(&src, &readable, &[name(&recreated, 9)]), 2);
    }
}
