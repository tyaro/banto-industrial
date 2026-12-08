//! [`super::Mode::Plain`] の実装（`std::fs` のまま。リンクを辿る。デスクトップ・コンソール・
//! 非 Windows の挙動を変えないため）。

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use super::{
    nonce_seed, temp_name, Entry, EntryKind, ManagedDir, ManagedRefusal, ManagedSpec, RootRefusal,
    RootSpec, TEMP_TRIES,
};
use crate::error::{IoOp, Result, SafeRootError};

fn io(op: IoOp) -> impl Fn(std::io::Error) -> SafeRootError {
    move |e| SafeRootError::io(op, &e)
}

/// 名前 1 要素の確かめ（Plain でも、名前から区切り・`..` を通さない）。
fn check_name(name: &str) -> Result<()> {
    if crate::guard::is_plain_child_name(name) {
        Ok(())
    } else {
        Err(super::invalid_name())
    }
}

pub(super) fn open_root(spec: &RootSpec) -> std::result::Result<ManagedDir, RootRefusal> {
    let root_io = |op| move |e: std::io::Error| RootRefusal::Io(SafeRootError::io(op, &e));
    match std::fs::metadata(&spec.expected) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err(RootRefusal::Refused(crate::error::Refusal::NotADirectory)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if !spec.create {
                return Err(RootRefusal::Absent);
            }
            std::fs::create_dir_all(&spec.expected).map_err(root_io(IoOp::CreateDir))?;
        }
        Err(e) => return Err(root_io(IoOp::InspectDir)(e)),
    }
    // Guarded の本当のパス（`final_path_of`）と同じ DOS 形にする（`canonicalize` は Windows で
    // `\\?\C:\…` の verbatim 形を返す。`ReopenPath::path()` の形がモードで変わらないように。
    // #677 のレビュー N-3）。
    let final_path = crate::nofollow::strip_verbatim(
        &std::fs::canonicalize(&spec.expected).map_err(root_io(IoOp::InspectDir))?,
    );
    // 確かめてから作る・正規化するまでの間に、同じ名前へ普通のファイルが作られたかもしれない。
    if !is_dir(&final_path).map_err(root_io(IoOp::InspectDir))? {
        return Err(RootRefusal::Refused(crate::error::Refusal::NotADirectory));
    }
    Ok(ManagedDir::plain(spec.expected.clone(), final_path))
}

/// `path`（リンクを辿った先）がディレクトリかをもう一度読む。`metadata` と `create_dir`・
/// `canonicalize` の間に別のプロセスが同じ名前へ普通のファイルを作ると、`AlreadyExists` も
/// `canonicalize` もファイルで成功してしまうので、最後に種類を確かめる。
pub(super) fn is_dir(path: &Path) -> std::io::Result<bool> {
    std::fs::metadata(path).map(|meta| meta.is_dir())
}

pub(super) fn open_managed_one(
    parent: &ManagedDir,
    spec: &ManagedSpec,
) -> std::result::Result<ManagedDir, ManagedRefusal> {
    open_managed_child(parent, spec.name, spec.create)
}

pub(super) fn open_managed_child(
    parent: &ManagedDir,
    name: &str,
    create: bool,
) -> std::result::Result<ManagedDir, ManagedRefusal> {
    if !crate::guard::is_plain_child_name(name) {
        return Err(ManagedRefusal::Spec(super::SpecProblem::InvalidName));
    }
    let path = parent.final_path.join(name);
    let refuse_io = |op| move |e: std::io::Error| ManagedRefusal::Io(SafeRootError::io(op, &e));
    match std::fs::metadata(&path) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return Err(ManagedRefusal::Refused(
                crate::error::Refusal::NotADirectory,
            ))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if !create {
                return Err(ManagedRefusal::Absent);
            }
            match std::fs::create_dir(&path) {
                Ok(()) => {}
                // 確かめてから作るまでの間に誰かが作った（作り直しは冪等）。
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(refuse_io(IoOp::CreateDir)(e)),
            }
        }
        Err(e) => return Err(refuse_io(IoOp::InspectDir)(e)),
    }
    let final_path = crate::nofollow::strip_verbatim(
        &std::fs::canonicalize(&path).map_err(refuse_io(IoOp::InspectDir))?,
    );
    // create_dir が AlreadyExists で通った（別のプロセスが普通のファイルを作った）場合と、
    // canonicalize がファイルで成功した場合を、ここで断る。
    if !is_dir(&final_path).map_err(refuse_io(IoOp::InspectDir))? {
        return Err(ManagedRefusal::Refused(
            crate::error::Refusal::NotADirectory,
        ));
    }
    Ok(ManagedDir::plain(parent.display.join(name), final_path))
}

pub(super) fn create_new(dir: &Path, name: &str) -> Result<Option<File>> {
    check_name(name)?;
    match OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(dir.join(name))
    {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(None),
        Err(e) => Err(io(IoOp::CreateFile)(e)),
    }
}

pub(super) fn open_append(dir: &Path, name: &str, create: bool) -> Result<File> {
    check_name(name)?;
    OpenOptions::new()
        .append(true)
        .create(create)
        .open(dir.join(name))
        .map_err(io(if create {
            IoOp::CreateFile
        } else {
            IoOp::OpenFile
        }))
}

/// [`ManagedDir::pin_file`] の Plain: 確かめず、握らない。`create` なら無ければ作る。有れば
/// （作れば）`true`。
pub(super) fn pin_file(dir: &Path, name: &str, create: bool) -> Result<bool> {
    check_name(name)?;
    let path = dir.join(name);
    if create {
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(io(IoOp::CreateFile))?;
        return Ok(true);
    }
    match std::fs::metadata(&path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io(IoOp::OpenFile)(e)),
    }
}

pub(super) fn open_read(dir: &Path, name: &str) -> Result<Option<File>> {
    check_name(name)?;
    match File::open(dir.join(name)) {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io(IoOp::OpenFile)(e)),
    }
}

pub(super) fn write_atomic(dir: &Path, name: &str, contents: &[u8]) -> Result<()> {
    check_name(name)?;
    let seed = nonce_seed();
    let mut created: Option<(PathBuf, File)> = None;
    for step in 0..TEMP_TRIES {
        let temp = temp_name(name, seed.wrapping_add(step)).ok_or_else(super::invalid_name)?;
        let path = dir.join(&temp);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => {
                created = Some((path, file));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io(IoOp::CreateFile)(e)),
        }
    }
    let Some((temp_path, mut file)) = created else {
        return Err(io(IoOp::CreateFile)(std::io::Error::from(
            std::io::ErrorKind::AlreadyExists,
        )));
    };
    let written = file
        .write_all(contents)
        .and_then(|()| file.sync_all())
        .map_err(io(IoOp::WriteFile));
    drop(file);
    let result = written
        .and_then(|()| std::fs::rename(&temp_path, dir.join(name)).map_err(io(IoOp::RenameFile)));
    if result.is_err() {
        let _ = std::fs::remove_file(&temp_path);
    }
    result
}

pub(super) fn remove(dir: &Path, name: &str) -> Result<bool> {
    check_name(name)?;
    match std::fs::remove_file(dir.join(name)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io(IoOp::RemoveFile)(e)),
    }
}

/// [`ManagedDir::rename_no_replace`] の Plain。`from` が無ければ `Ok(false)`、`to` が（リンクを
/// 辿らずに見て）在れば AlreadyExists の io エラー、無ければ `std::fs::rename`。Plain は
/// リンクを辿る・確かめない位置づけで、**`to` の確かめと付け替えの間に別の主体が `to` を作る
/// 競合は残る**（その場合は置き換わりうる）。
pub(super) fn rename_no_replace(dir: &Path, from: &str, to: &str) -> Result<bool> {
    move_no_replace(dir, from, dir, to)
}

/// [`ManagedDir::move_no_replace`] の Plain（`to` の有無だけ見て `std::fs::rename`）。
pub(super) fn move_no_replace(dir: &Path, from: &str, dest: &Path, to: &str) -> Result<bool> {
    check_name(from)?;
    check_name(to)?;
    let from_path = dir.join(from);
    let to_path = dest.join(to);
    match std::fs::symlink_metadata(&from_path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(io(IoOp::RenameFile)(e)),
    }
    match std::fs::symlink_metadata(&to_path) {
        Ok(_) => {
            return Err(io(IoOp::RenameFile)(std::io::Error::from(
                std::io::ErrorKind::AlreadyExists,
            )))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(io(IoOp::RenameFile)(e)),
    }
    std::fs::rename(&from_path, &to_path).map_err(io(IoOp::RenameFile))?;
    Ok(true)
}

/// [`ManagedDir::exists`] の Plain（リンクを辿らずに見る）。
pub(super) fn exists(dir: &Path, name: &str) -> Result<bool> {
    check_name(name)?;
    match std::fs::symlink_metadata(dir.join(name)) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io(IoOp::OpenFile)(e)),
    }
}

pub(super) fn list(dir: &Path) -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for item in std::fs::read_dir(dir).map_err(io(IoOp::ListDir))? {
        let item = item.map_err(io(IoOp::ListDir))?;
        let Ok(name) = item.file_name().into_string() else {
            continue; // UTF-8 でない名前は扱わない（名前で選ぶ相手が無い）。
        };
        let meta = std::fs::symlink_metadata(item.path()).map_err(io(IoOp::ListDir))?;
        entries.push(Entry {
            name,
            kind: if meta.is_dir() {
                EntryKind::Dir
            } else {
                EntryKind::File
            },
            reparse_tag: meta.file_type().is_symlink().then_some(0),
            len: meta.len(),
        });
    }
    Ok(entries)
}
