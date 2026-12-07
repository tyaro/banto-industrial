//! 成果物のファイルの識別と更新の跡（[`FileStamp`]）。保持の削除（[`super::prune`]）が、ロックの
//! 外で SHA-256 を読み直した成果物を、ロックの下で**読み直さずに**「同じファイルのまま変わって
//! いない」と確かめるために使う（オーナーのレビュー #1442、#1306 ⑤a）。
//!
//! 開いたハンドルから読む（パスを辿り直さない）ので、パスの置き場（`PathDir`）でもサービスの
//! 握ったフォルダ（`ManagedArchiveDir`）でも同じに取れる。どちらも `ArchiveDir::open_read` が
//! `std::fs::File` を返すので、banto-tarchive の口は足していない。
//!
//! - **Windows**: ボリュームの番号とファイルの番号（`GetFileInformationByHandle`）、大きさ、作成・
//!   最終書き込み・変更（`ChangeTime`。中身か属性のどの変更でも進む）の時刻（`FileBasicInfo`）。
//! - **unix**: `dev`・`ino`、大きさ、`mtime`・`ctime`（`ctime` は利用者が戻せない）。
//! - そのほか: 大きさと更新の時刻だけ。
//!
//! 差し替え（消して作る・改名で置く）はファイルの番号が変わり、その場の書き換えは更新・変更の
//! 時刻が進むので、どちらも違う跡になる。わざと時刻と番号を戻す改ざんは対象にしない（事故の
//! 差し替え・書き換え・控えからの戻しを拾うためのもの）。

use std::fs::File;
use std::io;

/// ファイル 1 つの識別と更新の跡（モジュール doc）。同じ値なら、同じファイルが変わっていない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileStamp {
    len: u64,
    /// 置き場の中の識別（Windows: ボリュームの番号・ファイルの番号、unix: `dev`・`ino`）。
    id: (u64, u64),
    /// 更新の時刻（Windows: 作成・最終書き込み・変更、unix: `mtime`・`ctime` を秒とナノ秒で）。
    times: [i64; 4],
}

/// 開いたファイル `file` の跡を読む。
pub(crate) fn stamp_of(file: &File) -> io::Result<FileStamp> {
    platform_stamp(file)
}

#[cfg(windows)]
fn platform_stamp(file: &File) -> io::Result<FileStamp> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileBasicInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
        BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO,
    };
    let handle = file.as_raw_handle();
    // SAFETY: 全フィールドが整数の構造体（ゼロは有効な値）。
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `handle` は `file` が持つ有効なハンドル、`info` は書き込み先。
    if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 全フィールドが整数の構造体（ゼロは有効な値）。
    let mut basic: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: `handle` は有効、`basic` は大きさの合う書き込み先。
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileBasicInfo,
            (&mut basic as *mut FILE_BASIC_INFO).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let wide = |high: u32, low: u32| (u64::from(high) << 32) | u64::from(low);
    Ok(FileStamp {
        len: wide(info.nFileSizeHigh, info.nFileSizeLow),
        id: (
            u64::from(info.dwVolumeSerialNumber),
            wide(info.nFileIndexHigh, info.nFileIndexLow),
        ),
        times: [basic.CreationTime, basic.LastWriteTime, basic.ChangeTime, 0],
    })
}

#[cfg(unix)]
fn platform_stamp(file: &File) -> io::Result<FileStamp> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok(FileStamp {
        len: meta.len(),
        id: (meta.dev(), meta.ino()),
        times: [
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec(),
        ],
    })
}

#[cfg(not(any(windows, unix)))]
fn platform_stamp(file: &File) -> io::Result<FileStamp> {
    let meta = file.metadata()?;
    let modified = meta
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?;
    Ok(FileStamp {
        len: meta.len(),
        id: (0, 0),
        times: [
            modified.as_secs() as i64,
            i64::from(modified.subsec_nanos()),
            0,
            0,
        ],
    })
}
