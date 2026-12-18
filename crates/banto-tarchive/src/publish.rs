//! 世代を書き出す順序と、印の読み書き（設計書 §4.3）。フォルダの操作はどれも
//! [`ArchiveDir`] を通す（パスの置き場は [`crate::PathDir`]、握ったフォルダは呼ぶ側の実装）。
//!
//! 置き場のフォルダ（`<YYYY>/<MM>`）は先に [`ensure_archive_dir`] で作る（新しい項目は親の
//! フォルダも確定する）。1 つの世代は次の順で公開する（[`publish_steps`]）:
//!
//! 1. 成果物を**一時の名前**（[`naming::temp_file_name`]）で書き終える（書き出しの側の仕事。
//!    ディスクへの書き込みの確定〔`sync_all`〕まで済ませてから [`publish_generation`] を呼ぶ）。
//! 2. 成果物を 1 つずつ最終の名前へ**改名**する（同じフォルダの中）。全部を改名したら、
//!    フォルダの項目を確定する（unix は `fsync`。[`ArchiveDir::sync`]）。
//! 3. 印を一時の名前で書いて確定し、**最後に**最終の名前へ改名して、もう一度フォルダの項目を
//!    確定してから成功を返す。
//!
//! 印の最終の名前が現れるのは全部が済んだ後なので、途中で落ちても読み手は半端な世代を使わない
//! （印が無い成果物は使わない）。
//!
//! **書き終えた世代は二度と変えない**: 印のある世代へは書かない（[`PublishError::GenerationExists`]）。
//! 作り直しは [`next_generation`] の新しい世代として別の名前で書く。印が無いまま残った成果物
//! （途中で落ちた残り）は誰も使っていないので、同じ世代のやり直しが置き換える（改名は置き換えない
//! ので、消してから改名する。[`publish_generation`]）。やり直すときは、一時の名前から全部を
//! 書き直してから呼ぶ。
//!
//! **永続の保証の限界**: Windows の [`ArchiveDir::sync`] は何もしない。印を読み戻せたことは
//! 永続の証明ではなく、改名の後の確定だけに失敗した回も次の巡回では印が読める。そこで有効な印を
//! 見つけた巡回が [`resync_archive_dir`] で確定をやり直す（unix で確定を強めるだけ）。元（tstore）を
//! 消す判断は、印の `written_at_ms` から 24 時間以上たち、削除の巡回で読み直して有効なとき
//! （オーナー決定 2026-12-06、設計書 §8）に頼る。
//!
//! 同じ元の書き出しを同時に 2 つ走らせない（呼ぶ側の約束。締める処理は 1 つのタスク）。

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::Arc;

use crate::correction_manifest::CorrectionManifest;
use crate::dir::ArchiveDir;
use crate::manifest::{ArtifactEntry, Manifest, ManifestError};
use crate::naming;
use crate::source::{SourceDate, SourceRef};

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
    steps_for(manifest.file_name(), entries(&manifest.files))
}

fn entries(files: &[ArtifactEntry]) -> impl Iterator<Item = (&str, u64)> + Clone {
    files.iter().map(|file| (file.path.as_str(), file.size))
}

/// 印の名前 `manifest_name` と一覧 `files` の公開の手順（元の印と補正の印で共有する）。
fn steps_for<'a>(
    manifest_name: String,
    files: impl Iterator<Item = (&'a str, u64)>,
) -> Vec<PublishStep> {
    let manifest_temp = naming::temp_file_name(&manifest_name);
    files
        .map(|(path, _)| PublishStep::RenameArtifact {
            from: naming::temp_file_name(path),
            to: path.to_string(),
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
pub fn ensure_archive_dir(
    root: &dyn ArchiveDir,
    source: &SourceRef,
) -> Result<Arc<dyn ArchiveDir>, PublishError> {
    let [year, month] = naming::archive_subdir(source);
    let io_error = |name: PathBuf| {
        move |source| PublishError::Io {
            name: name.display().to_string(),
            source,
        }
    };
    let year_dir = root
        .ensure_dir(&year)
        .map_err(io_error(root.display_path().join(&year)))?;
    root.sync().map_err(io_error(year_dir.display_path()))?;
    let month_dir = year_dir
        .ensure_dir(&month)
        .map_err(io_error(year_dir.display_path().join(&month)))?;
    year_dir
        .sync()
        .map_err(io_error(month_dir.display_path()))?;
    Ok(month_dir)
}

/// 置き場の根 `root` の下の、元の `<YYYY>/<MM>` のフォルダを開く（作らない）。無ければ `Ok(None)`、
/// 同じ名前がフォルダでなければ失敗。印を読むだけのとき（[`ensure_archive_dir`] で作らない）。
pub fn open_archive_dir(
    root: &dyn ArchiveDir,
    source: &SourceRef,
) -> Result<Option<Arc<dyn ArchiveDir>>, PublishError> {
    let [year, month] = naming::archive_subdir(source);
    let io_error = |name: PathBuf| {
        move |source| PublishError::Io {
            name: name.display().to_string(),
            source,
        }
    };
    let Some(year_dir) = root
        .open_dir(&year)
        .map_err(io_error(root.display_path().join(&year)))?
    else {
        return Ok(None);
    };
    year_dir
        .open_dir(&month)
        .map_err(io_error(year_dir.display_path().join(&month)))
}

/// 印のある `<YYYY>/<MM>` のフォルダの項目の確定をやり直す（根 `root`・年・月の順に
/// [`ArchiveDir::sync`]。フォルダが無ければ何もしない）。[`publish_generation`] が印を最終の名前へ
/// 改名した後の確定だけに失敗した回は誤りを返すが、次の巡回では印も成果物も読めるので、
/// 「有効な印がある」だけでは確定が済んだ証拠にならない。有効な印を見つけた巡回が毎回これを呼び、
/// 確定に失敗したらそのファイルを失敗として扱う（呼ぶ側の仕事）。unix の `sync` は `fsync` 1 回で
/// 軽いので、毎回やってよい。
///
/// **Windows の `sync` は何もしない**ので、これは unix で確定を強めるだけで、印を読み戻せた
/// ことは永続の証明ではない。元を消す判断は印の `written_at_ms` から 24 時間以上たち、削除の巡回で
/// 読み直して有効なとき（設計書 §8）に頼る。
pub fn resync_archive_dir(root: &dyn ArchiveDir, source: &SourceRef) -> Result<(), PublishError> {
    let [year, month] = naming::archive_subdir(source);
    let io_error = |name: PathBuf| {
        move |source| PublishError::Io {
            name: name.display().to_string(),
            source,
        }
    };
    root.sync().map_err(io_error(root.display_path()))?;
    let Some(year_dir) = root
        .open_dir(&year)
        .map_err(io_error(root.display_path().join(&year)))?
    else {
        return Ok(());
    };
    year_dir.sync().map_err(io_error(year_dir.display_path()))?;
    let Some(month_dir) = year_dir
        .open_dir(&month)
        .map_err(io_error(year_dir.display_path().join(&month)))?
    else {
        return Ok(());
    };
    month_dir.sync().map_err(io_error(month_dir.display_path()))
}

/// 一時の名前で書き終えた成果物を公開し、最後に印を置く（モジュール冒頭の 2〜3）。
///
/// `dir` は成果物と印を置くフォルダ（`archive/<YYYY>/<MM>`。[`ensure_archive_dir`]）。改名の前に、
/// 一覧の全部の一時のファイルがあり大きさが印と合うことを確かめる（合わなければ何も変えない）。
/// 途中で失敗したら印は置かれず、世代は見えないまま。
///
/// 改名は置き換えない（[`ArchiveDir::rename_no_replace`]）。最終の名前に印の無い残り（途中で
/// 落ちた前のやり直しの成果物）があれば、**先に消してから**改名する。この世代の印が無いことを
/// 先に確かめているので、その残りは読み手に見えておらず（印の無い成果物は使わない）、消してから
/// 改名しても読み手の見るものは変わらない（名前に世代が入るので、ほかの世代の成果物でもない）。
/// 一時の名前の印の残りも同じく消してから作り直す。
pub fn publish_generation(dir: &dyn ArchiveDir, manifest: &Manifest) -> Result<(), PublishError> {
    let bytes = manifest.to_json()?;
    publish_entries(dir, manifest.file_name(), &bytes, entries(&manifest.files))
}

/// 補正の印の世代を公開する（[`publish_generation`] と同じ順序・同じ約束。補正の集計を一時の名前で
/// 書き終えてから呼ぶ。[`crate::write_correction`]）。`dir` は名前の元のフォルダ
/// （[`ensure_archive_dir`] に名前の元を渡す）。
pub fn publish_correction(
    dir: &dyn ArchiveDir,
    manifest: &CorrectionManifest,
) -> Result<(), PublishError> {
    let bytes = manifest.to_json()?;
    publish_entries(dir, manifest.file_name(), &bytes, entries(&manifest.files))
}

/// 出来事の日の印と、件数が 1 以上なら一時の名前で書き終えた Parquet を公開する。
/// 印の形式と中身の検査は呼ぶ側が受け持つ。操作する名前は日付と世代だけから決める。
pub fn publish_event_generation(
    dir: &dyn ArchiveDir,
    date: SourceDate,
    generation: u32,
    bytes: &[u8],
    size: Option<u64>,
) -> Result<(), PublishError> {
    let (marker, parquet) = naming::event_file_names(date, generation);
    publish_entries(
        dir,
        marker,
        bytes,
        size.map(|size| (parquet.as_str(), size)).into_iter(),
    )
}

/// 値・補正・出来事の共通の公開処理。
fn publish_entries<'a>(
    dir: &dyn ArchiveDir,
    manifest_name: String,
    bytes: &[u8],
    files: impl Iterator<Item = (&'a str, u64)> + Clone,
) -> Result<(), PublishError> {
    let io_error = |name: &str| {
        let name = name.to_string();
        move |source| PublishError::Io { name, source }
    };
    if dir
        .exists(&manifest_name)
        .map_err(io_error(&manifest_name))?
    {
        return Err(PublishError::GenerationExists {
            name: manifest_name,
        });
    }
    for (path, expected) in files.clone() {
        let name = naming::temp_file_name(path);
        match dir.file_size(&name) {
            Ok(Some(size)) if size == expected => {}
            Ok(Some(actual)) => {
                return Err(PublishError::TempSizeMismatch {
                    name,
                    expected,
                    actual,
                });
            }
            Ok(None) => return Err(PublishError::TempMissing { name }),
            Err(err) => return Err(io_error(&name)(err)),
        }
    }
    let rename = |from: &str, to: &str| -> io::Result<()> {
        if dir.rename_no_replace(from, to)? {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{from} がありません"),
            ))
        }
    };
    for step in steps_for(manifest_name, files) {
        match step {
            PublishStep::RenameArtifact { from, to } => {
                // 印の無い残り（上の説明）を消してから、置き換えない改名。
                dir.remove(&to)
                    .and_then(|_| rename(&from, &to))
                    .map_err(io_error(&to))?;
            }
            PublishStep::RenameManifest { from, to } => {
                rename(&from, &to).map_err(io_error(&to))?;
                dir.sync().map_err(io_error(&to))?;
            }
            PublishStep::WriteManifestTemp { name } => {
                // 成果物の改名を確定してから印を書く（印が先に残って成果物の改名が失われない）。
                dir.sync()
                    .map_err(io_error(&dir.display_path().display().to_string()))?;
                let write = || -> io::Result<()> {
                    dir.remove(&name)?;
                    let mut file = dir.create_new(&name)?.ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::AlreadyExists,
                            format!("{name} がもうあります"),
                        )
                    })?;
                    file.write_all(bytes)?;
                    file.sync_all()
                };
                write().map_err(io_error(&name))?;
            }
        }
    }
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

/// フォルダ `dir` の印のファイル `name` を読む。中身の約束（[`Manifest::from_json`]）に加えて、
/// ファイルの名前が中身と合うことを確かめる。一覧のファイルの確かめは
/// [`crate::verify::CheckedManifest::check`]。
pub fn read_manifest(dir: &dyn ArchiveDir, name: &str) -> Result<Manifest, ReadManifestError> {
    let bytes = read_all(dir, name)?;
    let manifest = Manifest::from_json(&bytes)?;
    let expected = manifest.file_name();
    if name != expected {
        return Err(ReadManifestError::NameMismatch {
            found: name.to_string(),
            expected,
        });
    }
    Ok(manifest)
}

/// フォルダ `dir` の補正の印 `name` を読む（[`read_manifest`] と同じく、名前が中身と合うことも
/// 確かめる）。
pub fn read_correction(
    dir: &dyn ArchiveDir,
    name: &str,
) -> Result<CorrectionManifest, ReadManifestError> {
    let bytes = read_all(dir, name)?;
    let manifest = CorrectionManifest::from_json(&bytes)?;
    let expected = manifest.file_name();
    if name != expected {
        return Err(ReadManifestError::NameMismatch {
            found: name.to_string(),
            expected,
        });
    }
    Ok(manifest)
}

fn read_all(dir: &dyn ArchiveDir, name: &str) -> Result<Vec<u8>, ReadManifestError> {
    let io_error = |source| ReadManifestError::Io {
        path: dir.display_path().join(name).display().to_string(),
        source,
    };
    let mut file = dir
        .open_read(name)
        .map_err(io_error)?
        .ok_or_else(|| io_error(io::Error::from(io::ErrorKind::NotFound)))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(io_error)?;
    Ok(bytes)
}

/// 名前の元 `name_source`・表の番号 `table_index` の組の、次の補正の世代（[`next_generation`] と
/// 同じ考え方: 読めた印・読めなかった印の名前の世代の一番大きいものの次、無ければ 1）。
pub fn next_correction_generation<'a>(
    name_source: &SourceRef,
    table_index: u32,
    manifests: impl IntoIterator<Item = &'a CorrectionManifest>,
    unreadable: &[naming::CorrectionName],
) -> u32 {
    let readable = manifests
        .into_iter()
        .filter(|m| m.name_source().same_source(name_source) && m.table_index == table_index)
        .map(|m| m.generation);
    let named = unreadable
        .iter()
        .filter(|name| name.names(name_source, table_index))
        .map(|name| name.generation);
    readable
        .chain(named)
        .max()
        .map_or(1, |latest| latest.saturating_add(1))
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
    use crate::dir::PathDir;
    use crate::manifest::testing::{manifest, source};
    use crate::manifest::SourceVersion;
    use crate::verify::{CheckedManifest, DirProbe};
    use std::fs;
    use std::path::Path;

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

    /// 故障注入: 印の最終名への改名の後、`fail_syncs` 回だけ `sync` を失敗させる。
    #[derive(Debug, Default)]
    struct Faults {
        manifest_renamed: std::sync::atomic::AtomicBool,
        fail_syncs: std::sync::atomic::AtomicUsize,
        syncs: std::sync::Mutex<Vec<PathBuf>>,
    }

    #[derive(Debug)]
    struct FaultDir {
        inner: Arc<dyn ArchiveDir>,
        faults: Arc<Faults>,
    }

    impl FaultDir {
        fn wrap(inner: Arc<dyn ArchiveDir>, faults: &Arc<Faults>) -> Arc<dyn ArchiveDir> {
            Arc::new(Self {
                inner,
                faults: Arc::clone(faults),
            })
        }
    }

    impl ArchiveDir for FaultDir {
        fn create_new(&self, name: &str) -> io::Result<Option<fs::File>> {
            self.inner.create_new(name)
        }
        fn open_read(&self, name: &str) -> io::Result<Option<fs::File>> {
            self.inner.open_read(name)
        }
        fn exists(&self, name: &str) -> io::Result<bool> {
            self.inner.exists(name)
        }
        fn remove(&self, name: &str) -> io::Result<bool> {
            self.inner.remove(name)
        }
        fn rename_no_replace(&self, from: &str, to: &str) -> io::Result<bool> {
            let done = self.inner.rename_no_replace(from, to)?;
            if done && naming::is_manifest_file_name(to) {
                self.faults
                    .manifest_renamed
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            Ok(done)
        }
        fn list_names(&self) -> io::Result<Vec<String>> {
            self.inner.list_names()
        }
        fn open_dir(&self, name: &str) -> io::Result<Option<Arc<dyn ArchiveDir>>> {
            Ok(self
                .inner
                .open_dir(name)?
                .map(|dir| FaultDir::wrap(dir, &self.faults)))
        }
        fn ensure_dir(&self, name: &str) -> io::Result<Arc<dyn ArchiveDir>> {
            Ok(FaultDir::wrap(self.inner.ensure_dir(name)?, &self.faults))
        }
        fn sync(&self) -> io::Result<()> {
            use std::sync::atomic::Ordering::SeqCst;
            self.faults
                .syncs
                .lock()
                .unwrap()
                .push(self.inner.display_path());
            if self.faults.manifest_renamed.load(SeqCst) {
                let left = self.faults.fail_syncs.load(SeqCst);
                if left > 0 {
                    self.faults.fail_syncs.store(left - 1, SeqCst);
                    return Err(io::Error::other("注入した sync の失敗"));
                }
            }
            self.inner.sync()
        }
        fn display_path(&self) -> PathBuf {
            self.inner.display_path()
        }
    }

    #[test]
    fn a_failed_sync_after_the_manifest_rename_is_retried_by_resync() {
        let root = tempfile::tempdir().unwrap();
        let faults = Arc::new(Faults::default());
        faults
            .fail_syncs
            .store(1, std::sync::atomic::Ordering::SeqCst);
        let root_dir = FaultDir::wrap(PathDir::shared(root.path()), &faults);
        let m = sample(1);
        let dir = ensure_archive_dir(&*root_dir, &m.source).unwrap();
        write_temps(&dir.display_path(), &m);

        let err = publish_generation(&*dir, &m).unwrap_err();
        assert!(matches!(err, PublishError::Io { .. }), "{err:?}");
        // 印は最終の名前で残り、読める（これだけでは確定した証拠にならない）。
        assert!(read_manifest(&*dir, &m.file_name()).is_ok());
        assert!(dir.exists(&m.file_name()).unwrap());

        let before = faults.syncs.lock().unwrap().len();
        resync_archive_dir(&*root_dir, &m.source).unwrap();
        let after = faults.syncs.lock().unwrap().clone();
        // 根・年・月の順に 3 回。
        assert_eq!(after.len() - before, 3, "{after:?}");
        assert_eq!(after.last().unwrap(), &dir.display_path());
    }

    #[test]
    fn resync_fails_when_the_sync_fails_again_and_is_a_noop_without_folders() {
        let root = tempfile::tempdir().unwrap();
        let faults = Arc::new(Faults::default());
        let root_dir = FaultDir::wrap(PathDir::shared(root.path()), &faults);
        let m = sample(1);
        // フォルダが無ければ根の確定だけ。
        resync_archive_dir(&*root_dir, &m.source).unwrap();
        assert_eq!(faults.syncs.lock().unwrap().len(), 1);
        ensure_archive_dir(&*root_dir, &m.source).unwrap();
        faults
            .manifest_renamed
            .store(true, std::sync::atomic::Ordering::SeqCst);
        faults
            .fail_syncs
            .store(1, std::sync::atomic::Ordering::SeqCst);
        assert!(resync_archive_dir(&*root_dir, &m.source).is_err());
        resync_archive_dir(&*root_dir, &m.source).unwrap();
    }

    #[test]
    fn ensure_archive_dir_fails_when_a_file_is_in_the_way() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("2026"), b"x").unwrap();
        let err = ensure_archive_dir(&PathDir::new(root.path()), &sample(1).source).unwrap_err();
        assert!(matches!(err, PublishError::Io { .. }), "{err:?}");
    }

    #[test]
    fn ensure_archive_dir_creates_year_month_and_is_idempotent() {
        let root = tempfile::tempdir().unwrap();
        let m = sample(1);
        let root_dir = PathDir::new(root.path());
        assert!(open_archive_dir(&root_dir, &m.source).unwrap().is_none());
        let dir = ensure_archive_dir(&root_dir, &m.source).unwrap();
        let path = root.path().join("2026").join("12");
        assert_eq!(dir.display_path(), path);
        assert!(path.is_dir());
        assert_eq!(
            ensure_archive_dir(&root_dir, &m.source)
                .unwrap()
                .display_path(),
            path
        );
        assert_eq!(
            open_archive_dir(&root_dir, &m.source)
                .unwrap()
                .unwrap()
                .display_path(),
            path
        );
        write_temps(&path, &m);
        publish_generation(&*dir, &m).unwrap();
        assert!(path.join(m.file_name()).is_file());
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
        publish_generation(&PathDir::new(dir.path()), &m).unwrap();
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
        let read = read_manifest(&PathDir::new(dir.path()), &m.file_name()).unwrap();
        assert_eq!(read, m);
        let pd = PathDir::new(dir.path());
        let checked = CheckedManifest::check(read, &DirProbe::new(&pd), None).unwrap();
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
            publish_generation(&PathDir::new(dir.path()), &m),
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
            publish_generation(&PathDir::new(dir.path()), &m),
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
        publish_generation(&PathDir::new(dir.path()), &m).unwrap();
        let before = fs::read(dir.path().join(&m.files[0].path)).unwrap();
        // 同じ世代をもう一度（中身の違う一時のファイルで）。
        for file in &m.files {
            let bytes = vec![b'y'; usize::try_from(file.size).unwrap()];
            fs::write(dir.path().join(naming::temp_file_name(&file.path)), bytes).unwrap();
        }
        assert!(matches!(
            publish_generation(&PathDir::new(dir.path()), &m),
            Err(PublishError::GenerationExists { .. })
        ));
        assert_eq!(fs::read(dir.path().join(&m.files[0].path)).unwrap(), before);
        // 新しい世代は別の名前で並ぶ。
        let m2 = sample(2);
        write_temps(dir.path(), &m2);
        publish_generation(&PathDir::new(dir.path()), &m2).unwrap();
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
        // 印の一時の名前の残りもある（印を書く途中で落ちた）。
        fs::write(
            dir.path().join(naming::temp_file_name(&m.file_name())),
            b"stale",
        )
        .unwrap();
        write_temps(dir.path(), &m);
        publish_generation(&PathDir::new(dir.path()), &m).unwrap();
        let pd = PathDir::new(dir.path());
        let checked = CheckedManifest::check(m.clone(), &DirProbe::new(&pd), None).unwrap();
        assert!(checked.is_complete());
        assert_eq!(
            fs::read(dir.path().join(&m.files[0].path)).unwrap(),
            vec![b'x'; 101]
        );
        assert_eq!(read_manifest(&pd, &m.file_name()).unwrap(), m);
    }

    #[test]
    fn an_invalid_manifest_is_not_published() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = sample(1);
        write_temps(dir.path(), &m);
        m.files[0].hash = String::new();
        assert!(matches!(
            publish_generation(&PathDir::new(dir.path()), &m),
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
        let pd = PathDir::new(dir.path());
        let wrong = sample(2).file_name();
        fs::write(dir.path().join(&wrong), m.to_json().unwrap()).unwrap();
        assert!(matches!(
            read_manifest(&pd, &wrong),
            Err(ReadManifestError::NameMismatch { expected, .. }) if expected == m.file_name()
        ));
        assert!(matches!(
            read_manifest(&pd, &m.file_name()),
            Err(ReadManifestError::Io { .. })
        ));
        fs::write(dir.path().join(m.file_name()), b"{").unwrap();
        assert!(matches!(
            read_manifest(&pd, &m.file_name()),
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
