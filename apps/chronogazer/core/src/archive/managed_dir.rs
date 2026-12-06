//! サービスの握ったフォルダ（`banto_safe_root::ManagedDir`）の [`ArchiveDir`]（#1306 段 3 ①b-2。
//! 設計書 §12 の 3）。
//!
//! サービス（[`banto_tstore::DataPlace::Managed`]）のデータの置き場は、パスを辿らずに握った
//! ハンドルでしか触らない（#623）。2 段目（`archive\YYYY\MM\`）も同じ握ったハンドルの下に、
//! 1 段ずつ相対に開いて・作って置く。`banto-tarchive` は `banto-safe-root` に依存しないので、
//! トレイトの実装はここ（呼ぶ側）に置く（`banto_tarchive::dir` の冒頭の約束）。
//!
//! # 対応
//!
//! | `ArchiveDir` | `ManagedDir` |
//! | --- | --- |
//! | `create_new` | `create_new`（Guarded は記述子を親から継承・共有は読み取りだけ） |
//! | `open_read` | `open_read`（開いた後に reparse point・フォルダ・ハードリンクを断る） |
//! | `file_size` | `open_read` の後の大きさ。フォルダは `None`（下） |
//! | `exists` | `exists`（属性だけで辿らずに開く） |
//! | `remove` | `remove`（開いた後の属性で断る。印のファイルは消さない） |
//! | `rename_no_replace` | `rename_no_replace`（置き換えない。宛先があれば `AlreadyExists`） |
//! | `list_names` | `list` の名前 |
//! | `open_dir`・`ensure_dir` | `open_child_dir`・`ensure_child_dir`（ジャンクション・ファイルは断る） |
//! | `sync` | unix は `fsync`、Windows は何もしない（`PathDir` と同じ） |
//!
//! # 子のフォルダの記述子は継承（`ensure_child_dir(name, None)`）
//!
//! 運用モードのデータの置き場は、`close_tree` が書いた**継承する**保護された DACL（利用者は
//! 読み取りと実行）を持つので、継承で作った `archive`・年・月のフォルダとその中のファイルは、
//! 締めた形と同じ ACE を（継承の ACE として）持つ。tstore の新しい日のファイル・SQLite の付随の
//! ファイル（`pin_sqlite_checked` の作成）と同じ作り方で、作るのと同時に決まる（作った後に
//! 記述子を書かないので、見張り `SecurityWatch` の `FILE_NOTIFY_CHANGE_SECURITY` を起こさない）。
//! 設定モード ⇔ 運用モードの付け替え（`scan_tree`・`close_tree`・`relax_tree`）は木の全体を
//! 書き直すので、2 段目の木も他のファイルと同じに付け替わる。
//!
//! # 確かめ直し（`_checked`）は使わない
//!
//! 2 段目のファイルはパスで他者（SQLite など）に渡さず、作る・読む・改名する・消すのは
//! どれも握ったハンドルを基準に辿らずに行う。記述子の確かめ直し（`recheck`）が守るのは
//! 「パスで開き直す相手」なので、ここでは要らない。

use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use banto_safe_root::root::EntryKind;
use banto_safe_root::{ManagedDir, Refusal, SafeRootError};
use banto_tarchive::{is_plain_name, ArchiveDir};

/// 握ったフォルダ 1 つの [`ArchiveDir`]（モジュール doc）。
#[derive(Debug, Clone)]
pub struct ManagedArchiveDir {
    dir: Arc<ManagedDir>,
}

impl ManagedArchiveDir {
    pub fn new(dir: Arc<ManagedDir>) -> Self {
        Self { dir }
    }

    /// [`ManagedArchiveDir::new`] を [`Arc`] に包んだもの（書き手に渡す形）。
    pub fn shared(dir: Arc<ManagedDir>) -> Arc<dyn ArchiveDir> {
        Arc::new(Self::new(dir))
    }

    /// 握ったフォルダ。
    pub fn managed(&self) -> &ManagedDir {
        &self.dir
    }
}

/// `PathDir` と同じ名前の約束（1 要素だけ）。`ManagedDir` も自分で断るが、断る名前と
/// 誤りの種類（`InvalidInput`）を `PathDir` に合わせる。
fn check_name(name: &str) -> io::Result<()> {
    if is_plain_name(name) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("名前 {name:?} は 1 要素の名前ではありません"),
        ))
    }
}

/// [`SafeRootError`] を、種類（`kind`）を保って `io::Error` にする（文言は元のまま）。
pub fn to_io(err: SafeRootError) -> io::Error {
    let kind = match &err {
        SafeRootError::Io { kind, .. } => *kind,
        SafeRootError::Refused {
            refusal: Refusal::NotADirectory,
            ..
        } => io::ErrorKind::NotADirectory,
        SafeRootError::Refused {
            refusal: Refusal::NotAFile,
            ..
        } => io::ErrorKind::IsADirectory,
        SafeRootError::AclMismatch(_) | SafeRootError::Exposed(_) => {
            io::ErrorKind::PermissionDenied
        }
        SafeRootError::UnsupportedPlatform => io::ErrorKind::Unsupported,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, err)
}

impl ArchiveDir for ManagedArchiveDir {
    fn create_new(&self, name: &str) -> io::Result<Option<File>> {
        check_name(name)?;
        self.dir.create_new(name).map_err(to_io)
    }

    fn open_read(&self, name: &str) -> io::Result<Option<File>> {
        check_name(name)?;
        self.dir.open_read(name).map_err(to_io)
    }

    /// 握ったフォルダの `open_read` はフォルダを開くのを断る（Guarded は開いた後の属性で
    /// `NotAFile`、Windows の Plain は `std::fs` の拒否）ので、断られたら一覧で種類を見て、
    /// フォルダなら `None`（トレイトの約束）。ほかの断り（reparse point・ハードリンク）は誤り。
    fn file_size(&self, name: &str) -> io::Result<Option<u64>> {
        check_name(name)?;
        match self.dir.open_read(name) {
            Ok(Some(file)) => {
                let meta = file.metadata()?;
                Ok(meta.is_file().then_some(meta.len()))
            }
            Ok(None) => Ok(None),
            Err(err) => {
                let is_dir =
                    self.dir.list().map_err(to_io)?.iter().any(|e| {
                        e.name == name && e.kind == EntryKind::Dir && e.reparse_tag.is_none()
                    });
                if is_dir {
                    Ok(None)
                } else {
                    Err(to_io(err))
                }
            }
        }
    }

    fn exists(&self, name: &str) -> io::Result<bool> {
        check_name(name)?;
        self.dir.exists(name).map_err(to_io)
    }

    fn remove(&self, name: &str) -> io::Result<bool> {
        check_name(name)?;
        self.dir.remove(name).map_err(to_io)
    }

    fn rename_no_replace(&self, from: &str, to: &str) -> io::Result<bool> {
        check_name(from)?;
        check_name(to)?;
        self.dir.rename_no_replace(from, to).map_err(to_io)
    }

    fn list_names(&self) -> io::Result<Vec<String>> {
        Ok(self
            .dir
            .list()
            .map_err(to_io)?
            .into_iter()
            .map(|entry| entry.name)
            .collect())
    }

    fn open_dir(&self, name: &str) -> io::Result<Option<Arc<dyn ArchiveDir>>> {
        check_name(name)?;
        Ok(self
            .dir
            .open_child_dir(name)
            .map_err(to_io)?
            .map(|dir| Self::shared(Arc::new(dir))))
    }

    fn ensure_dir(&self, name: &str) -> io::Result<Arc<dyn ArchiveDir>> {
        check_name(name)?;
        let dir = self.dir.ensure_child_dir(name, None).map_err(to_io)?;
        Ok(Self::shared(Arc::new(dir)))
    }

    /// unix（握ったフォルダはいつも Plain）は `fsync`。Windows は何もしない（`PathDir::sync` と
    /// 同じ。確定の保証ではない - 設計書 §8）。
    fn sync(&self) -> io::Result<()> {
        #[cfg(unix)]
        {
            File::open(self.dir.final_path())?.sync_all()
        }
        #[cfg(not(unix))]
        {
            Ok(())
        }
    }

    fn display_path(&self) -> PathBuf {
        self.dir.path().to_path_buf()
    }
}

#[cfg(test)]
#[path = "managed_dir_tests.rs"]
pub(crate) mod tests;
