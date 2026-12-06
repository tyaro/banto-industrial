//! 2 段目の置き場のフォルダの抽象（#1306 段 3 ①b-1。設計書 §12 の 3）。
//!
//! この crate のファイルの操作（成果物の一時のファイルの作成・改名・印の読み書き・大きさと
//! ハッシュの確かめ・集計の読み込み・年月のフォルダの作成）は、どれも [`ArchiveDir`] を通す。
//! パスで触ってよい置き場（デスクトップ版）は [`PathDir`]（`std::fs`）。サービス版は、置き場を
//! **パスを辿らずに握ったハンドル**（`banto-safe-root` の `ManagedDir`、#623）でしか触れないので、
//! その実装を呼ぶ側（chronogazer-core、①b-2）が同じトレイトで足す。この crate は
//! `banto-safe-root` に依存しない（`lib.rs` 冒頭の「意図的に依存しないもの」と同じ考え方）。
//!
//! ## 約束（握ったフォルダでも同じに実装できる形）
//!
//! - **名前は 1 要素だけ**: 区切り（`/`・`\`）・`:`・空・`.`/`..`・末尾の `.` と空白・NUL・
//!   制御文字・ワイルドカードと Win32 で使えない文字を含む名前は断る（[`is_plain_name`]。
//!   `banto-safe-root` の `is_plain_child_name` と同じ規則のうち、予約デバイス名以外）。
//!   [`PathDir`] も同じに断り、握った版と振る舞いを合わせる。
//! - **改名は置き換えない**（[`ArchiveDir::rename_no_replace`]）。握ったフォルダに置き換える改名が
//!   無いため。置き換えが要る所（同じ世代のやり直しで、印の無い残りの成果物を置き換える）は、
//!   呼ぶ側が**先に消してから**置き換えない改名をする（[`crate::publish::publish_generation`]）。
//! - **新しいファイルの作成は、既にあれば作らない**（[`ArchiveDir::create_new`] が `Ok(None)`）。
//!   一時のファイルの作り直しは、呼ぶ側が消してから作る。
//! - フォルダの項目の確定（unix の `fsync`）は [`ArchiveDir::sync`]。

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// 2 段目の置き場のフォルダ 1 つ（モジュール冒頭の約束）。`name` はどれも 1 要素の名前。
///
/// 書き手（[`crate::GroupWriter`] など）は `spawn_blocking` へ渡せるよう [`Arc`] で持つので、
/// `Send + Sync`。
pub trait ArchiveDir: Send + Sync + fmt::Debug {
    /// 新しいファイルを作って読み書きで開く。既に（どの種類でも）あれば何も変えずに `Ok(None)`。
    fn create_new(&self, name: &str) -> io::Result<Option<File>>;

    /// ファイルを読み取りで開く。無ければ `Ok(None)`。
    fn open_read(&self, name: &str) -> io::Result<Option<File>>;

    /// 普通のファイルとしてあればその大きさ、無ければ（フォルダなどファイルでない物も）
    /// `Ok(None)`。分からないときは `Err`。既定は [`ArchiveDir::open_read`] で開いた後の大きさ
    /// （握ったフォルダはフォルダを開くのを断ることがあるので、その実装は上書きしてよい）。
    fn file_size(&self, name: &str) -> io::Result<Option<u64>> {
        match self.open_read(name)? {
            Some(file) => {
                let meta = file.metadata()?;
                Ok(meta.is_file().then_some(meta.len()))
            }
            None => Ok(None),
        }
    }

    /// 名前の項目が（ファイル・フォルダ・リンクのどれでも）あるか。
    fn exists(&self, name: &str) -> io::Result<bool>;

    /// ファイルを消す。無ければ `Ok(false)`。
    fn remove(&self, name: &str) -> io::Result<bool>;

    /// 同じフォルダの中で `from` を `to` へ改名する。**置き換えない**: `to` が既にあれば何も
    /// 変えずに `ErrorKind::AlreadyExists` の `Err`。`from` が無ければ `Ok(false)`。
    fn rename_no_replace(&self, from: &str, to: &str) -> io::Result<bool>;

    /// 中の項目の名前（`.`・`..` を除く。順は決めない）。ファイルだけでなくフォルダの名前も
    /// 返す（印の最終の名前を持つフォルダも「読めない印」として世代を数えるため。
    /// [`crate::next_generation`]）。名前が UTF-8 でない項目は返さない。
    fn list_names(&self) -> io::Result<Vec<String>>;

    /// 子のフォルダを開く。無ければ `Ok(None)`、同じ名前がフォルダでなければ `Err`。
    fn open_dir(&self, name: &str) -> io::Result<Option<Arc<dyn ArchiveDir>>>;

    /// 子のフォルダを開く。無ければ作る（作った項目の確定は呼ぶ側が [`ArchiveDir::sync`] で
    /// する）。同じ名前がフォルダでなければ `Err`。
    fn ensure_dir(&self, name: &str) -> io::Result<Arc<dyn ArchiveDir>>;

    /// このフォルダの項目（作成・改名の結果）をディスクへ確定する。
    fn sync(&self) -> io::Result<()>;

    /// 文言用のパス（判断には使わない）。
    fn display_path(&self) -> PathBuf;
}

/// あるフォルダの中のファイル 1 つ（集計の読み込みで、年月のフォルダをまたいでファイルを
/// 指すため）。
#[derive(Debug, Clone)]
pub struct ArchiveFile {
    pub dir: Arc<dyn ArchiveDir>,
    pub name: String,
}

impl ArchiveFile {
    pub fn new(dir: Arc<dyn ArchiveDir>, name: impl Into<String>) -> Self {
        Self {
            dir,
            name: name.into(),
        }
    }

    /// 文言用のパス。
    pub fn display_path(&self) -> PathBuf {
        self.dir.display_path().join(&self.name)
    }
}

/// 名前 1 要素として使ってよいか（モジュール冒頭の約束。純関数）。
pub fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && !name.ends_with('.')
        && !name.ends_with(' ')
        && !name.chars().any(|c| {
            matches!(
                c,
                '\\' | '/' | ':' | '\0' | '*' | '?' | '<' | '>' | '|' | '"'
            ) || c.is_control()
        })
}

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

/// パスで触ってよい置き場の [`ArchiveDir`]（`std::fs`。デスクトップ版と試験）。
///
/// リンクを辿る・確かめと操作の間の競合は残る（`banto-safe-root` の Plain と同じ位置づけ）。
/// [`ArchiveDir::rename_no_replace`] は `to` の有無を見てから `std::fs::rename` するので、その間に
/// 別の主体が `to` を作れば置き換わりうる（同じ元の書き出しを同時に走らせない約束の下では
/// 起きない）。
#[derive(Debug, Clone)]
pub struct PathDir {
    path: PathBuf,
}

impl PathDir {
    /// `path` のフォルダ（もうあること。確かめない）。
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// [`PathDir::new`] を [`Arc`] に包んだもの（書き手に渡す形）。
    pub fn shared(path: impl Into<PathBuf>) -> Arc<dyn ArchiveDir> {
        Arc::new(Self::new(path))
    }

    /// パス `path` のファイルを、親のフォルダの [`PathDir`] と名前の組にする。親か名前が無い・
    /// 名前が UTF-8 でなければ `None`。
    pub fn file(path: &Path) -> Option<ArchiveFile> {
        let parent = path.parent()?;
        let name = path.file_name()?.to_str()?;
        Some(ArchiveFile::new(Self::shared(parent), name))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn join(&self, name: &str) -> io::Result<PathBuf> {
        check_name(name)?;
        Ok(self.path.join(name))
    }

    fn child_dir(&self, path: PathBuf) -> io::Result<Arc<dyn ArchiveDir>> {
        if fs::metadata(&path)?.is_dir() {
            Ok(Arc::new(Self { path }))
        } else {
            Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} はフォルダではありません", path.display()),
            ))
        }
    }
}

impl ArchiveDir for PathDir {
    fn create_new(&self, name: &str) -> io::Result<Option<File>> {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(self.join(name)?)
        {
            Ok(file) => Ok(Some(file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(None),
            Err(err) => Err(err),
        }
    }

    fn open_read(&self, name: &str) -> io::Result<Option<File>> {
        match File::open(self.join(name)?) {
            Ok(file) => Ok(Some(file)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    fn file_size(&self, name: &str) -> io::Result<Option<u64>> {
        match fs::metadata(self.join(name)?) {
            Ok(meta) if meta.is_file() => Ok(Some(meta.len())),
            Ok(_) => Ok(None),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    fn exists(&self, name: &str) -> io::Result<bool> {
        match fs::symlink_metadata(self.join(name)?) {
            Ok(_) => Ok(true),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err),
        }
    }

    fn remove(&self, name: &str) -> io::Result<bool> {
        match fs::remove_file(self.join(name)?) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err),
        }
    }

    fn rename_no_replace(&self, from: &str, to: &str) -> io::Result<bool> {
        let from = self.join(from)?;
        let to = self.join(to)?;
        match fs::symlink_metadata(&from) {
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(err),
        }
        match fs::symlink_metadata(&to) {
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} がもうあります（置き換えません）", to.display()),
                ))
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        fs::rename(&from, &to)?;
        Ok(true)
    }

    fn list_names(&self) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.path)? {
            if let Ok(name) = entry?.file_name().into_string() {
                names.push(name);
            }
        }
        Ok(names)
    }

    fn open_dir(&self, name: &str) -> io::Result<Option<Arc<dyn ArchiveDir>>> {
        match self.child_dir(self.join(name)?) {
            Ok(dir) => Ok(Some(dir)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    fn ensure_dir(&self, name: &str) -> io::Result<Arc<dyn ArchiveDir>> {
        let path = self.join(name)?;
        match fs::create_dir(&path) {
            Ok(()) => Ok(Arc::new(Self { path })),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => self.child_dir(path),
            Err(err) => Err(err),
        }
    }

    /// unix は `fsync` でフォルダを確定する。Windows では std でフォルダを開いて fsync できず、
    /// 何もしない。これは**確定の保証ではない**。tstore のファイルの削除（3 段目）は時間の
    /// 隔たりに頼らず、成果物の永続を確かめられないときは元を残すこと（設計書 §8）。
    fn sync(&self) -> io::Result<()> {
        #[cfg(unix)]
        {
            File::open(&self.path)?.sync_all()
        }
        #[cfg(not(unix))]
        {
            Ok(())
        }
    }

    fn display_path(&self) -> PathBuf {
        self.path.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_with_more_than_one_element_are_refused() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("sub")).unwrap();
        let dir = PathDir::new(root.path());
        for bad in [
            "", ".", "..", "sub/x", "sub\\x", "../x", "a:b", "x.", "x ", "a*", "a\0b",
        ] {
            assert!(!is_plain_name(bad), "{bad:?}");
            assert_eq!(
                dir.create_new(bad).unwrap_err().kind(),
                io::ErrorKind::InvalidInput,
                "{bad:?}"
            );
            assert!(dir.open_read(bad).is_err(), "{bad:?}");
            assert!(dir.remove(bad).is_err(), "{bad:?}");
            assert!(dir.exists(bad).is_err(), "{bad:?}");
            assert!(dir.ensure_dir(bad).is_err(), "{bad:?}");
            assert!(dir.rename_no_replace("a", bad).is_err(), "{bad:?}");
            assert!(dir.rename_no_replace(bad, "a").is_err(), "{bad:?}");
        }
        assert!(!root.path().join("sub").join("x").exists());
        assert!(is_plain_name("20261205-001.aa.g0001.manifest.json.tmp"));
    }

    #[test]
    fn rename_no_replace_leaves_an_existing_target_alone() {
        let root = tempfile::tempdir().unwrap();
        let dir = PathDir::new(root.path());
        fs::write(root.path().join("from"), b"new").unwrap();
        fs::write(root.path().join("to"), b"old").unwrap();
        let err = dir.rename_no_replace("from", "to").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(root.path().join("to")).unwrap(), b"old");
        assert_eq!(fs::read(root.path().join("from")).unwrap(), b"new");
        // 相手がフォルダでも置き換えない。
        fs::create_dir(root.path().join("d")).unwrap();
        assert!(dir.rename_no_replace("from", "d").is_err());
        assert!(root.path().join("from").is_file());
        // 元が無ければ Ok(false)、あれば改名する。
        assert!(!dir.rename_no_replace("none", "x").unwrap());
        assert!(dir.rename_no_replace("from", "x").unwrap());
        assert_eq!(fs::read(root.path().join("x")).unwrap(), b"new");
    }

    #[test]
    fn create_new_does_not_touch_an_existing_file() {
        let root = tempfile::tempdir().unwrap();
        let dir = PathDir::new(root.path());
        fs::write(root.path().join("a"), b"keep").unwrap();
        assert!(dir.create_new("a").unwrap().is_none());
        assert_eq!(fs::read(root.path().join("a")).unwrap(), b"keep");
        assert!(dir.create_new("b").unwrap().is_some());
        assert_eq!(dir.file_size("b").unwrap(), Some(0));
    }

    #[test]
    fn child_dirs_are_opened_created_and_refused_when_a_file_is_in_the_way() {
        let root = tempfile::tempdir().unwrap();
        let dir = PathDir::new(root.path());
        assert!(dir.open_dir("y").unwrap().is_none());
        let y = dir.ensure_dir("y").unwrap();
        assert_eq!(y.display_path(), root.path().join("y"));
        assert!(dir.open_dir("y").unwrap().is_some());
        assert_eq!(
            dir.ensure_dir("y").unwrap().display_path(),
            y.display_path()
        );
        fs::write(root.path().join("f"), b"x").unwrap();
        assert!(dir.ensure_dir("f").is_err());
        assert!(dir.open_dir("f").is_err());
        let mut names = dir.list_names().unwrap();
        names.sort();
        assert_eq!(names, ["f", "y"]);
    }
}
