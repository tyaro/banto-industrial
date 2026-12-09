//! データのフォルダごとの二重起動の拒否（`banto-instance-lock`）。
//!
//! 排他の単位は**データのフォルダ**（同じフォルダの SQLite を 2 つのプロセスが開かない）。
//! mutex 名は `Global\BantoAlarmServer.<id>`（Hub の `Global\BantoHub.<profile-id>` と同じ
//! 形）。`<id>` はフォルダの本当のパス（`canonicalize`）と診断ファイルの名前から作る
//! （`banto_instance_lock::path_scope_id_in`。ChronoGazer の DB の範囲と同じ作り方）ので、
//! 別名のパス・大文字小文字の違いで指しても同じ id になる。診断ファイルは
//! `<data_dir>/alarm-server.lock`（所有者の PID 等。Windows では排他の実体ではない）。

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use banto_instance_lock::{InstanceLockError, InstanceLockGuard, OwnerInfo};

/// 診断ファイルの名前（`<data_dir>/alarm-server.lock`）。
pub const LOCK_FILE_NAME: &str = "alarm-server.lock";
/// 診断ファイルに書くホストの種別。P7a のサービスもこの値のまま（起動の口を分けていない。
/// 診断ファイルは PID で足りる）。
pub const HOST_KIND_CONSOLE: &str = "console";

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("データのフォルダ {data_dir} は別の警報サーバーが使っています（所有者: {owner}）")]
    AlreadyHeld { data_dir: PathBuf, owner: String },
    #[error("データのフォルダ {data_dir} の排他を取れません: {source}")]
    Io {
        data_dir: PathBuf,
        source: std::io::Error,
    },
}

/// mutex 名（`Global\BantoAlarmServer.<id>`）。
pub fn mutex_name(scope_id: &str) -> String {
    format!("Global\\BantoAlarmServer.{scope_id}")
}

/// データのフォルダ（作ってあること）の排他を取る。持っている間だけ有効。
pub fn acquire(data_dir: &Path, host_kind: &str) -> Result<InstanceLockGuard, LockError> {
    let io = |source| LockError::Io {
        data_dir: data_dir.to_path_buf(),
        source,
    };
    let (scope_id, lock_file) =
        banto_instance_lock::path_scope_id_in(data_dir, OsStr::new(LOCK_FILE_NAME)).map_err(io)?;
    banto_instance_lock::try_acquire(&mutex_name(&scope_id), &lock_file, host_kind).map_err(|err| {
        match err {
            InstanceLockError::AlreadyHeld { owner } => LockError::AlreadyHeld {
                data_dir: data_dir.to_path_buf(),
                owner: describe_owner(owner.as_ref()),
            },
            InstanceLockError::Io(source) => io(source),
        }
    })
}

fn describe_owner(owner: Option<&OwnerInfo>) -> String {
    match owner {
        Some(owner) => format!("PID {}・{}", owner.pid, owner.host_kind),
        None => "不明".to_owned(),
    }
}
