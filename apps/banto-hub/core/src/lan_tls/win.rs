//! 既定サービス用の固定保管庫。ProgramData の決定と親の検査は identity_store と同じ。
//! SAN 以外のパス等は CLI 引数から受け付けない。

use super::*;
use crate::hub_tls_prepare::{win::WindowsHubTlsOps, DirHow, HubTlsOps};
use banto_hub_tls_trust::{
    root_dacl_problems,
    win::{WinTlsDir, WindowsTlsTrustOps},
    TlsDir, TlsTrustOps, PRODUCT_DIR,
};
use banto_safe_root::{
    acl::{exposure, Recurse},
    guard::{self, DirState, MachineEnvironment},
    DirAccess,
};

const DIR: &str = "lan-tls";
const CERT: &str = "hub-lan.crt";
const KEY: &str = "hub-lan.key";
const NEW_CERT: &str = "hub-lan.crt.new";
const NEW_KEY: &str = "hub-lan.key.new";

fn refused<T>(_: T) -> String {
    "LAN TLS の置き場・所有者・アクセス権を確認してください。秘密鍵が露出した場合は作り直して指紋の固定も更新してください".into()
}

fn lock() -> Result<banto_instance_lock::NamedMutexGuard, String> {
    banto_instance_lock::try_hold_named_mutex(r"Global\BantoHub.prepare-lan-tls")
        .map_err(|_| "LAN TLS の排他を取れません")?
        .ok_or_else(|| "LAN TLS の処理中です。完了後に再実行してください".into())
}

struct Files {
    dir: WinTlsDir,
    _root: WinTlsDir,
}

fn new_dir(root: &WinTlsDir) -> Result<WinTlsDir, String> {
    let access = DirAccess::service_only();
    let created = root
        .pinned()
        .create_child_dir(DIR, Some(&access))
        .map_err(refused)?
        .ok_or_else(|| refused(()))?;
    created
        .reset_acl(&access, Recurse::ObjectOnly)
        .map_err(refused)?;
    Ok(WinTlsDir::new(created))
}

impl Files {
    fn open(create: bool) -> Result<Self, String> {
        let missing = "LAN TLS の保管庫がありません。prepare-lan-tls で準備してください";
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
            None if !create => return Err(missing.into()),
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
        let dir = match ops.open_child_dir(&root, DIR).map_err(refused)? {
            Some(dir) => dir,
            None if create => new_dir(&root)?,
            None => return Err(missing.into()),
        };
        guard::check_real_path(&dir.final_path(), &root.final_path().join(DIR), &known)
            .map_err(refused)?;
        guard::dir_acl_plan(&DirState::Present(dir.info()), None, None).map_err(refused)?;
        let security = dir.security().map_err(refused)?;
        if !security.dacl.protected || !exposure(&security).is_empty() {
            return Err(refused(()));
        }
        Ok(Self { dir, _root: root })
    }

    fn read(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        let Some(mut file) = self.dir.pinned().open_child_file(name).map_err(refused)? else {
            return Ok(None);
        };
        let info = file.security();
        if info.is_dir
            || info.links != 1
            || !info.dacl.protected
            || !exposure(info).is_empty()
            || !guard::paths_match(file.final_path(), &self.dir.final_path().join(name))
        {
            return Err(refused(()));
        }
        file.read_to_end(MAX_PEM_BYTES)
            .map(Zeroizing::new)
            .map(Some)
            .map_err(|_| format!("{name} を読めません（最大 {MAX_PEM_BYTES} バイト）"))
    }

    fn check(&self, cert: &str, key: &str) -> Result<CheckedIdentity, String> {
        let missing =
            |name: &str| format!("{name} がありません。LAN TLS の証明書と鍵を準備してください");
        let cert = self.read(cert)?.ok_or_else(|| missing(cert))?;
        let key = self.read(key)?.ok_or_else(|| missing(key))?;
        validate_identity(&cert, &key, WindowsHubTlsOps.now_unix())
    }

    fn stage(&self, name: &str, data: &[u8]) -> Result<(), String> {
        self.dir
            .pinned()
            .create_child_file(name, data)
            .map_err(refused)?
            .ok_or_else(|| format!("{name} が既にあります"))?;
        Ok(())
    }

    fn publish(&self, from: &str, to: &str) -> Result<(), String> {
        self.dir.managed().remove(to).map_err(refused)?;
        if !self
            .dir
            .managed()
            .rename_no_replace(from, to)
            .map_err(refused)?
        {
            return Err(format!("{from} がありません"));
        }
        Ok(())
    }

    fn prepare(&self, options: Options) -> Result<String, String> {
        // 古い対と一時ファイルのどれかを読めないときは削除も置換もしない。
        let cert = self.read(CERT)?;
        let key = self.read(KEY)?;
        let staged_key = self.read(NEW_KEY)?;
        let staged_cert = self.read(NEW_CERT)?;
        if !options.replace
            && (cert.is_some() || key.is_some() || staged_cert.is_some() || staged_key.is_some())
        {
            return Err("LAN TLS の鍵・証明書または作りかけのファイルがあります。作り直す場合だけ --replace を指定してください".into());
        }
        let old = cert
            .as_ref()
            .and_then(|bytes| parse_single_certificate(bytes).ok())
            .map(|der| Fingerprint::of_der(der.as_ref()).colon_hex());
        let now = WindowsHubTlsOps.now_unix();
        let made = generate_identity(now, &options.sans)?;
        validate_identity(made.cert_pem.as_bytes(), made.key_pem.as_bytes(), now)?;
        // 前回の付け替え中断で、既に公開した証明書と対になる唯一の鍵なら先に戻す。
        // 未公開分は明示された --replace のときだけ破棄し、今回の SAN で作り直す。
        if let (Some(cert), Some(staged)) = (&cert, &staged_key) {
            if staged_cert.is_none() && keys_pair(cert, staged).is_ok() {
                self.publish(NEW_KEY, KEY)?;
            }
        }
        for name in [NEW_KEY, NEW_CERT] {
            self.dir.managed().remove(name).map_err(refused)?;
        }
        self.stage(NEW_KEY, made.key_pem.as_bytes())?;
        self.stage(NEW_CERT, made.cert_pem.as_bytes())?;
        self.check(NEW_CERT, NEW_KEY)?;
        // 新しい対を読み直せてから証明書→鍵の順。途中では読み手が鍵不一致を断る。
        self.publish(NEW_CERT, CERT)?;
        self.publish(NEW_KEY, KEY)?;
        let mut lines = identity_lines(&self.check(CERT, KEY)?);
        if let Some(old) = old {
            lines.insert(0, format!("以前の SHA-256 の指紋: {old}"));
        }
        lines.push("クライアントの指紋の固定を更新し、Hub を再起動してください".into());
        Ok(lines.join("\n"))
    }
}

pub(crate) fn prepare(options: Options) -> Result<(), String> {
    if !matches!(
        crate::service_operators::is_current_process_admin(),
        Ok(true)
    ) {
        return Err("LAN TLS の準備は管理者として実行してください".into());
    }
    let _lock = lock()?;
    let output = Files::open(true)?.prepare(options)?;
    println!("{output}");
    Ok(())
}

pub(super) fn load() -> Result<CheckedIdentity, String> {
    let _lock = lock()?;
    Files::open(false)?.check(CERT, KEY)
}

#[test]
fn protected_pair_rotation_and_refusals_in_temporary_storage() {
    use banto_hub_tls_trust::win::write_file_atomic_users_read;
    if !crate::service_operators::is_current_process_admin().unwrap() {
        assert!(
            std::env::var_os("CI").is_none(),
            "CI の管理者権限が必要です"
        );
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = WindowsTlsTrustOps.pin_dir(temp.path()).unwrap().unwrap();
    let dir = new_dir(&root).unwrap();
    let files = Files { dir, _root: root };
    let options = |replace| Options {
        sans: vec![SanEntry::dns("local-hub").unwrap()],
        replace,
    };
    let out = files.prepare(options(false)).unwrap();
    let first = files.check(CERT, KEY).unwrap().fingerprint.colon_hex();
    assert!(out.contains(&first));
    assert!(files.prepare(options(false)).is_err());
    let out = files.prepare(options(true)).unwrap();
    let second = files.check(CERT, KEY).unwrap().fingerprint.colon_hex();
    assert_ne!(first, second);
    assert!(out.contains(&first) && out.contains(&second));
    let made = generate_identity(WindowsHubTlsOps.now_unix(), &loopback_sans()).unwrap();
    files.stage(NEW_CERT, made.cert_pem.as_bytes()).unwrap();
    files.stage(NEW_KEY, made.key_pem.as_bytes()).unwrap();
    files.publish(NEW_CERT, CERT).unwrap();
    assert!(files.check(CERT, KEY).is_err());
    assert!(files.prepare(options(false)).is_err());
    files.prepare(options(true)).unwrap();
    files.check(CERT, KEY).unwrap();
    write_file_atomic_users_read(&files.dir, KEY, b"public").unwrap();
    assert!(files.read(KEY).is_err());
    assert!(files.prepare(options(true)).is_err());
}
