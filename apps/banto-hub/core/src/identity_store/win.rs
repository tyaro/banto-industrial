//! 置き場をハンドル基準で辿らずに開く。排他ファイルを含め、一般利用者が変更できる
//! 置き場を使わない。任意のパス・ファイル名を呼び出し側から受け取らない。

use banto_core::BantoError;
use banto_hub_tls_trust::{
    root_dacl_problems,
    win::{write_file_atomic_users_read, WinTlsDir, WindowsTlsTrustOps},
    TlsDir, TlsTrustOps, PRODUCT_DIR,
};
use banto_safe_root::{
    acl::{exposure, exposure_beyond_users_read, PinnedFile},
    guard::{self, DirState, MachineEnvironment},
};
use zeroize::Zeroizing;

use super::{
    error,
    store::{Secret, Storage, MAX_PUBLIC, MAX_SECRET},
};
use crate::hub_tls_prepare::{win::WindowsHubTlsOps, DirHow, HubTlsOps};

const DIR: &str = "identity";
const SECRET: &str = "issuer-secrets.jsonl";
const PUBLIC: &str = "public-keys.json";
const LOCK: &str = "issuer.lock";

pub(super) struct Files {
    _lock: PinnedFile,
    dir: WinTlsDir,
    _root: WinTlsDir,
}

fn refused<T>(_: T) -> BantoError {
    error("置き場の場所・所有者・アクセス権、またはファイルを確認できませんでした")
}

fn check_file(dir: &WinTlsDir, name: &str, file: &PinnedFile) -> Result<(), BantoError> {
    let info = file.security();
    if info.is_dir
        || info.is_reparse_point
        || info.links != 1
        || !guard::paths_match(file.final_path(), &dir.final_path().join(name))
        || !info.dacl.protected
    {
        return Err(refused(()));
    }
    let exposed = if name == PUBLIC {
        exposure_beyond_users_read(info)
    } else {
        exposure(info)
    };
    if !exposed.is_empty() {
        return Err(refused(()));
    }
    Ok(())
}

impl Files {
    /// 2 つ目の戻り値は、自分がいま identity を新設したか。既存の空のフォルダを
    /// 初回とは扱わない。書き手が競合した場合も「新設」は 1 人だけになる。
    pub(super) fn open(create: bool) -> Result<Option<(Self, bool)>, BantoError> {
        // DACL と所有者は変更しない。子の作成・置換の権限は親の DACL と現在の
        // トークンで OS が確かめる（WindowsTlsTrustOps の RevocationOps と同じ）。
        let ops = WindowsTlsTrustOps;
        let pd = ops.machine_env().program_data().map_err(refused)?;
        let known = ops.machine_env().known_folders().map_err(refused)?;
        let path = pd.join(PRODUCT_DIR);
        if !path.is_absolute() {
            return Err(refused(()));
        }
        guard::reject_well_known_root(&path, &known).map_err(refused)?;
        let root = match ops.pin_dir(&path).map_err(refused)? {
            Some(dir) => dir,
            None if !create => return Ok(None),
            None => {
                let parent = ops
                    .pin_dir(&pd)
                    .map_err(refused)?
                    .ok_or_else(|| refused(()))?;
                guard::check_root_parent(&parent.final_path(), &pd, &parent.info(), &known)
                    .map_err(refused)?;
                WindowsHubTlsOps
                    .create_child_dir(&parent, PRODUCT_DIR, DirHow::Inherit)
                    .map_err(refused)?
                    .ok_or_else(|| refused(()))?
            }
        };
        guard::check_real_path(&root.final_path(), &path, &known).map_err(refused)?;
        guard::dir_acl_plan(&DirState::Present(root.info()), None, None).map_err(refused)?;
        if !root_dacl_problems(&root.security().map_err(refused)?, None).is_empty() {
            return Err(refused(()));
        }
        let (dir, fresh) = match ops.open_child_dir(&root, DIR).map_err(refused)? {
            Some(dir) => (dir, false),
            None if !create => return Ok(None),
            None => (
                WindowsHubTlsOps
                    .create_child_dir(&root, DIR, DirHow::UsersRead)
                    .map_err(refused)?
                    .ok_or_else(|| refused(()))?,
                true,
            ),
        };
        guard::check_real_path(&dir.final_path(), &root.final_path().join(DIR), &known)
            .map_err(refused)?;
        guard::dir_acl_plan(&DirState::Present(dir.info()), None, None).map_err(refused)?;
        let security = dir.security().map_err(refused)?;
        if !security.dacl.protected || !exposure_beyond_users_read(&security).is_empty() {
            return Err(refused(()));
        }
        Ok(Some((Self::lock(root, dir, fresh)?, fresh)))
    }

    fn lock(root: WinTlsDir, dir: WinTlsDir, fresh: bool) -> Result<Self, BantoError> {
        if fresh {
            let lock = dir
                .pinned()
                .create_child_file(LOCK, b"")
                .map_err(refused)?
                .ok_or_else(|| refused(()))?;
            check_file(&dir, LOCK, &lock)?;
        }
        // 共有なし。サービス起動中の CLI 操作も、別のサービスからの書き換えも断る。
        let lock = dir.pinned().open_child_file_exclusive(LOCK)
            .map_err(|_| error("鍵の排他を取れません。Hub サービスや他の準備処理が動いていないか確認してください"))?
            .ok_or_else(|| error("既存の置き場に排他ファイルがありません"))?;
        check_file(&dir, LOCK, &lock)?;
        Ok(Self {
            _lock: lock,
            dir,
            _root: root,
        })
    }

    fn read(&self, name: &str, limit: usize) -> Result<Option<Vec<u8>>, BantoError> {
        let Some(mut file) = self.dir.pinned().open_child_file(name).map_err(refused)? else {
            return Ok(None);
        };
        check_file(&self.dir, name, &file)?;
        file.read_to_end(limit).map(Some).map_err(refused)
    }
}

impl Storage for Files {
    fn secret(&self) -> Result<Option<Secret>, BantoError> {
        self.read(SECRET, MAX_SECRET)
            .map(|value| value.map(Zeroizing::new))
    }

    fn public(&self) -> Result<Option<Vec<u8>>, BantoError> {
        self.read(PUBLIC, MAX_PUBLIC)
    }

    fn write_secret(&self, data: &[u8]) -> Result<(), BantoError> {
        self.dir
            .managed()
            .write_atomic_service_only(SECRET, data)
            .map_err(|_| error("発行元の秘密を保存できませんでした"))
    }

    fn write_public(&self, data: &[u8]) -> Result<(), BantoError> {
        write_file_atomic_users_read(&self.dir, PUBLIC, data)
            .map_err(|_| error("公開鍵の一覧を保存できませんでした"))
    }
}

/// 実際の ProgramData は使わない。読み取りの pin からの原子的な置換と、
/// Users の読み取りを許すフォルダで秘密にその権限を継承させないことを確かめる。
#[test]
fn protected_writes_and_exclusive_open_in_a_temporary_directory() {
    if !crate::service_operators::is_current_process_admin().unwrap() {
        assert!(
            std::env::var_os("CI").is_none(),
            "CI の管理者権限が必要です"
        );
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let ops = WindowsTlsTrustOps;
    let root = || ops.pin_dir(temp.path()).unwrap().unwrap();
    let dir = WindowsHubTlsOps
        .create_child_dir(&root(), DIR, DirHow::UsersRead)
        .unwrap()
        .unwrap();
    let files = Files::lock(root(), dir, true).unwrap();
    let reopen = || {
        let root = root();
        let dir = ops.open_child_dir(&root, DIR).unwrap().unwrap();
        Files::lock(root, dir, false)
    };
    assert!(reopen().is_err());
    drop(files);
    let files = reopen().unwrap();
    files.write_secret(b"initial").unwrap();
    files.write_secret(b"replacement").unwrap();
    files.write_public(b"public").unwrap();
    assert_eq!(files.secret().unwrap().unwrap().as_slice(), b"replacement");
    assert_eq!(files.public().unwrap().unwrap(), b"public");
    // 公開用の記述子が付いた秘密は、開けても読み込まない。
    write_file_atomic_users_read(&files.dir, SECRET, b"exposed").unwrap();
    assert!(files.secret().is_err());
}
