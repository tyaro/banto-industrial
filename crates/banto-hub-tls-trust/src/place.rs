//! 置き場の確かめ（crate doc「何を信じるか」の手順 1〜3）と、その後のファイルの開き方・読み方、
//! クライアントの入口 [`load_pinned_hub_cert`]。書き込み・作成はしない。

use std::path::{Path, PathBuf};

use banto_safe_root::acl::{exposure_beyond_users_read, Exposure};
use banto_safe_root::guard::{self, DataAclRefusal, DirState, KnownFolders, MachineEnvironment};

use crate::text::{real_path_reason, reasons_text, well_known_text};
use crate::{
    root_dacl_problems, FileOpenError, TlsDir, TlsFile, TlsTrustOps, CERT_FILE, MAX_PEM_BYTES,
    PRODUCT_DIR, ROOT_LABEL, TLS_DIR, TLS_LABEL,
};

/// 対処の種類（文言は呼ぶ側が決める。crate doc「失敗の形」）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Remedy {
    /// 一時的かもしれない（開けない・読めない・場所を取れない）。原因を取り除いてやり直す。
    Retry,
    /// まだ作られていない（ルート・`tls\`・証明書が無い）。管理者が `prepare-hub-tls` を実行する。
    Prepare,
    /// ルートが保護されていない・乗っ取りの恐れがある。管理者が所有者と ACL を直す。
    FixRoot,
    /// `tls\`（このパス）が露出・乗っ取りの恐れがある。中身を確かめて消し、作り直す。
    RecreateDir(PathBuf),
    /// 鍵・証明書が壊れている・露出している。管理者が `prepare-hub-tls --renew` で作り直す。
    Renew,
}

/// 置き場を信じられない理由の種類のうち、サービスの証明書を失効に入れるかどうかを分けるもの
/// （#1121 PR2c。docs/hub/hub-desktop-tls-design.md §7「PR2 で決めたこと」1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceFault {
    /// 露出: 信頼する相手以外への許可（null DACL・種類の分からない ACE・SID の読めない ACE を
    /// 含む）が、ルート・`tls\`・鍵・証明書のどれかにある。失効に入れる。
    Exposed,
    /// 所有者の違い（ルート・`tls\`・鍵・証明書）。所有者は自分に読み取りの許可を足せるので、
    /// 失効に入れる（2026-11-14 オーナー決定 1）。
    ForeignOwner,
    /// それ以外（無い・リンク・ハードリンク・場所の食い違い・壊れ・一時的な失敗）。失効には
    /// 入れず、使わないだけ。
    Other,
}

impl PlaceFault {
    /// 失効に入れる種類か（露出・所有者の違い）。
    pub fn revokes(self) -> bool {
        matches!(self, Self::Exposed | Self::ForeignOwner)
    }
}

/// [`Exposure`] の並びを [`PlaceFault`] に分ける（純関数）: 信頼する相手以外への許可が 1 つでも
/// あれば露出、無くて所有者が違えば所有者の違い、どちらも無ければ（ハードリンク・reparse point
/// だけ）それ以外。空なら [`PlaceFault::Other`]。
pub fn exposure_fault(found: &[Exposure]) -> PlaceFault {
    let open_to_others = found.iter().any(|found| {
        matches!(
            found,
            Exposure::NullDacl
                | Exposure::AllowsOther { .. }
                | Exposure::UnknownAce { .. }
                | Exposure::UnreadableSid { .. }
        )
    });
    if open_to_others {
        PlaceFault::Exposed
    } else if found
        .iter()
        .any(|found| matches!(found, Exposure::ForeignOwner(_)))
    {
        PlaceFault::ForeignOwner
    } else {
        PlaceFault::Other
    }
}

/// 置き場を信じられない理由（表示用の日本語の文。鍵の中身は含めない）と対処の種類。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unavailable {
    /// 何が合わなかったか。
    pub reason: String,
    /// 対処の種類。
    pub remedy: Remedy,
    /// 失効に入れる種類か（#1121 PR2c。サービスの Hub はサービスの記録に書き足す。#1121 PR4a:
    /// ChronoGazer デスクトップは利用者の記録に書き足し、chronogazer-server はプロセスの間だけ
    /// 覚える。設計 §4.4.2 の場面 8〜10）。
    pub fault: PlaceFault,
}

fn unavailable(reason: String, remedy: Remedy) -> Unavailable {
    Unavailable {
        reason,
        remedy,
        fault: PlaceFault::Other,
    }
}

fn unavailable_with(reason: String, remedy: Remedy, fault: PlaceFault) -> Unavailable {
    Unavailable {
        reason,
        remedy,
        fault,
    }
}

/// [`DataAclRefusal`] の種類（所有者の違いだけが失効に入る）。
fn refusal_fault(refusal: &DataAclRefusal) -> PlaceFault {
    match refusal {
        DataAclRefusal::ForeignOwner(_) => PlaceFault::ForeignOwner,
        DataAclRefusal::ReparsePoint | DataAclRefusal::NotADirectory => PlaceFault::Other,
    }
}

/// 確かめ終えた置き場（ルートと `tls\` を辿らずに握ったまま持つ）。
pub struct CheckedPlace<D> {
    root: D,
    root_path: PathBuf,
    root_real: PathBuf,
    known: KnownFolders,
    tls: D,
    tls_path: PathBuf,
    tls_real: PathBuf,
}

impl<D> CheckedPlace<D> {
    /// 確かめたルートのハンドル（サービスの失効の記録の置き場を、このハンドル基準で開くため。
    /// #1121 PR2b）。
    pub fn root(&self) -> &D {
        &self.root
    }

    /// ルートの期待のパス（`<ProgramData>\BantoHub`。文言用）。
    pub fn root_path(&self) -> &Path {
        &self.root_path
    }

    /// ルートの本当のパス。
    pub fn root_real(&self) -> &Path {
        &self.root_real
    }

    /// 確かめに使った既知のフォルダ。
    pub fn known(&self) -> &KnownFolders {
        &self.known
    }

    /// 確かめた `tls\` のハンドル。
    pub fn tls(&self) -> &D {
        &self.tls
    }

    /// `tls\` の期待のパス（`<ProgramData>\BantoHub\tls`。文言用）。
    pub fn tls_path(&self) -> &Path {
        &self.tls_path
    }

    /// `tls\` の本当のパス。
    pub fn tls_real(&self) -> &Path {
        &self.tls_real
    }
}

pub(crate) fn dir_refusal(label: &str, dir: &Path, refusal: &DataAclRefusal) -> String {
    let reason = match refusal {
        DataAclRefusal::ReparsePoint => {
            "ジャンクションかシンボリックリンク（reparse point）です".to_string()
        }
        DataAclRefusal::NotADirectory => "フォルダではありません".to_string(),
        DataAclRefusal::ForeignOwner(owner) => format!(
            "所有者（{owner}）が SYSTEM・Administrators ではありません（一般の利用者が先に作った恐れがあります）"
        ),
    };
    format!("{label}（{}）は{reason}", dir.display())
}

/// 確かめたルート（[`open_root`] が返す）。
pub(crate) struct CheckedRoot<D> {
    pub(crate) root: D,
    pub(crate) root_path: PathBuf,
    pub(crate) root_real: PathBuf,
    pub(crate) known: KnownFolders,
}

/// ルートと `tls\` を確かめて開く（crate doc の手順 1〜3）。書き込み・作成はしない。
pub fn open_place<O: TlsTrustOps>(ops: &O) -> Result<CheckedPlace<O::Dir>, Unavailable> {
    let root = open_root(ops)?;
    let CheckedDir {
        dir: tls,
        path: tls_path,
        real: tls_real,
    } = open_protected_dir(
        ops,
        &root,
        TLS_DIR,
        TLS_LABEL,
        "ほかの利用者が鍵・証明書を書き換えた・読んだ恐れがあります",
    )?;
    Ok(CheckedPlace {
        root: root.root,
        root_path: root.root_path,
        root_real: root.root_real,
        known: root.known,
        tls,
        tls_path,
        tls_real,
    })
}

/// crate doc の手順 1・2: ProgramData とルートを確かめて開く（無ければ [`Remedy::Prepare`]）。
/// サービスの失効の記録の読み口（`crate::service_revocation`）と共有する。
pub(crate) fn open_root<O: TlsTrustOps>(ops: &O) -> Result<CheckedRoot<O::Dir>, Unavailable> {
    // --- 1. 純粋な確かめ ------------------------------------------------------------
    let program_data = ops.machine_env().program_data().map_err(|error| {
        unavailable(
            format!("ProgramData の場所を取れませんでした: {error}"),
            Remedy::Retry,
        )
    })?;
    let root_path = program_data.join(PRODUCT_DIR);
    if !root_path.is_absolute() {
        return Err(unavailable(
            format!(
                "{ROOT_LABEL}（{}）が絶対パスではありません",
                root_path.display()
            ),
            Remedy::Retry,
        ));
    }
    let known = ops.machine_env().known_folders().map_err(|error| {
        unavailable(
            format!("既知のフォルダの場所を取れませんでした: {error}"),
            Remedy::Retry,
        )
    })?;
    if let Err(refusal) = guard::reject_well_known_root(&root_path, &known) {
        return Err(unavailable(
            well_known_text(&root_path, &refusal),
            Remedy::Retry,
        ));
    }

    // --- 2. ルート ------------------------------------------------------------------
    let root = match ops.pin_dir(&root_path) {
        Ok(Some(root)) => root,
        Ok(None) => {
            return Err(unavailable(
                format!("{ROOT_LABEL}（{}）がありません", root_path.display()),
                Remedy::Prepare,
            ))
        }
        Err(error) => {
            return Err(unavailable(
                format!(
                    "{ROOT_LABEL}（{}）を開けませんでした: {error}",
                    root_path.display()
                ),
                Remedy::Retry,
            ))
        }
    };
    let root_real = root.final_path();
    if let Err(refusal) = guard::check_real_path(&root_real, &root_path, &known) {
        return Err(unavailable(
            real_path_reason(ROOT_LABEL, &root_path, &root_real, refusal),
            Remedy::FixRoot,
        ));
    }
    if let Err(refusal) = guard::dir_acl_plan(&DirState::Present(root.info()), None, None) {
        return Err(unavailable_with(
            dir_refusal(ROOT_LABEL, &root_path, &refusal),
            Remedy::FixRoot,
            refusal_fault(&refusal),
        ));
    }
    let root_security = root.security().map_err(|error| {
        unavailable(
            format!(
                "{ROOT_LABEL}（{}）の ACL を読めませんでした: {error}",
                root_path.display()
            ),
            Remedy::Retry,
        )
    })?;
    // 読む側は実行した本人を信頼しない（crate doc「所有者に『実行した本人』を含めない」）。
    let root_open = root_dacl_problems(&root_security, None);
    if !root_open.is_empty() {
        return Err(unavailable_with(
            format!(
                "{ROOT_LABEL}（{}）は保護されていません（{}）。一般の利用者が {TLS_DIR}\\ を消して差し替えられる恐れがあります",
                root_path.display(),
                reasons_text(&root_open)
            ),
            Remedy::FixRoot,
            exposure_fault(&root_open),
        ));
    }

    Ok(CheckedRoot {
        root,
        root_path,
        root_real,
        known,
    })
}

struct CheckedDir<D> {
    dir: D,
    path: PathBuf,
    real: PathBuf,
}

/// 手順 3。確かめたルートのハンドル基準で、Users に読み取りまで許す子を開く。
fn open_protected_dir<O: TlsTrustOps>(
    ops: &O,
    root: &CheckedRoot<O::Dir>,
    name: &str,
    label: &str,
    risk: &str,
) -> Result<CheckedDir<O::Dir>, Unavailable> {
    let path = root.root_path.join(name);
    let recreate = || Remedy::RecreateDir(path.clone());
    let dir = match ops.open_child_dir(&root.root, name) {
        Ok(Some(dir)) => dir,
        Ok(None) => {
            return Err(unavailable(
                format!("{label}（{}）がありません", path.display()),
                Remedy::Prepare,
            ))
        }
        Err(error) => {
            return Err(unavailable(
                format!("{label}（{}）を開けませんでした: {error}", path.display()),
                Remedy::Retry,
            ))
        }
    };
    let real = dir.final_path();
    if let Err(refusal) = guard::check_real_path(&real, &root.root_real.join(name), &root.known) {
        return Err(unavailable(
            real_path_reason(label, &path, &real, refusal),
            recreate(),
        ));
    }
    if let Err(refusal) = guard::dir_acl_plan(&DirState::Present(dir.info()), None, None) {
        return Err(unavailable_with(
            dir_refusal(label, &path, &refusal),
            recreate(),
            refusal_fault(&refusal),
        ));
    }
    let security = dir.security().map_err(|error| {
        unavailable(
            format!(
                "{label}（{}）の ACL を読めませんでした: {error}",
                path.display()
            ),
            Remedy::Retry,
        )
    })?;
    let exposed = exposure_beyond_users_read(&security);
    if !exposed.is_empty() {
        return Err(unavailable_with(
            format!(
                "{label}（{}）は保護されていません（{}）。{risk}",
                path.display(),
                reasons_text(&exposed)
            ),
            recreate(),
            exposure_fault(&exposed),
        ));
    }

    Ok(CheckedDir { dir, path, real })
}

/// 共通認証の発行元の公開鍵一覧（`<ProgramData>\BantoHub\identity\public-keys.json`）
/// を、置き場とファイルの保護を確かめたハンドルから最大 64 KiB 読む。作成・更新はしない。
/// JSON の形式や発行元、鍵の検証は呼び出し側で行う。エラーは外部の文字列を含めず、
/// [`Remedy::Prepare`] はこの場合、発行元の鍵の準備を指す。
pub fn read_identity_public_keys<O: TlsTrustOps>(ops: &O) -> Result<Vec<u8>, Unavailable> {
    const FILE: &str = "public-keys.json";
    const MAX_BYTES: usize = 64 * 1024;
    let root = open_root(ops).map_err(|error| Unavailable {
        reason: "Hub のルートを確認できませんでした".into(),
        ..error
    })?;
    let place = open_protected_dir(
        ops,
        &root,
        "identity",
        "発行元の鍵の置き場",
        "公開鍵の一覧が書き換えられた恐れがあります",
    )
    .map_err(|error| Unavailable {
        reason: "発行元の鍵の置き場を確認できませんでした".into(),
        ..error
    })?;
    let mut file = open_file_in(
        ops,
        &place.dir,
        &place.path,
        &place.real,
        FILE,
        "公開鍵の一覧",
    )
    .map_err(|error| {
        unavailable(
            "公開鍵の一覧を安全に開けませんでした".into(),
            if error.transient {
                Remedy::Retry
            } else {
                Remedy::RecreateDir(place.path.clone())
            },
        )
    })?
    .ok_or_else(|| unavailable("公開鍵の一覧がありません".into(), Remedy::Prepare))?;
    let exposed = exposure_beyond_users_read(&file.security());
    if !exposed.is_empty() {
        return Err(unavailable_with(
            "公開鍵の一覧が保護されていません".into(),
            Remedy::RecreateDir(place.path),
            exposure_fault(&exposed),
        ));
    }
    file.read_all(MAX_BYTES).map_err(|error| match error {
        crate::ReadError::TooLarge => unavailable(
            "公開鍵の一覧が 64 KiB を超えています".into(),
            Remedy::Prepare,
        ),
        crate::ReadError::Other(_) => {
            unavailable("公開鍵の一覧を読めませんでした".into(), Remedy::Retry)
        }
    })
}

/// `tls\` の中のファイル 1 つを、`tls\` のハンドル基準で辿らずに読み取りで開き、種類と場所を
/// 確かめる（無ければ `None`。まだ読まない）。フォルダ・reparse point・本当の場所の食い違いは
/// 断る。`label` は文言の中の呼び名（「証明書」など）。
pub fn open_checked_file<O: TlsTrustOps>(
    ops: &O,
    place: &CheckedPlace<O::Dir>,
    name: &str,
    label: &str,
) -> Result<Option<O::File>, Unavailable> {
    let tls_path = place.tls_path();
    open_file_in(ops, place.tls(), tls_path, place.tls_real(), name, label).map_err(|refusal| {
        let remedy = if refusal.transient {
            Remedy::Retry
        } else {
            Remedy::RecreateDir(tls_path.to_path_buf())
        };
        unavailable(refusal.reason, remedy)
    })
}

/// [`open_file_in`] が断った理由。
pub(crate) struct FileRefusal {
    /// 何が合わなかったか（表示用）。
    pub(crate) reason: String,
    /// 一時的かもしれない（開けない・別のプロセスが書き込みに開いている）。偽なら、種類か場所が
    /// 違う（フォルダ・reparse point・本当の場所の食い違い）。
    pub(crate) transient: bool,
}

/// [`open_checked_file`] と利用者ごとの置き場（`crate::user`）が共有する中身: 確かめ済みの
/// フォルダ `dir`（期待のパス `dir_path`・本当のパス `dir_real`）のハンドル基準で、名前 1 要素の
/// ファイルを辿らずに読み取りで開き、種類と場所を確かめる（無ければ `None`。ACL は見ない）。
pub(crate) fn open_file_in<O: TlsTrustOps>(
    ops: &O,
    dir: &O::Dir,
    dir_path: &Path,
    dir_real: &Path,
    name: &str,
    label: &str,
) -> Result<Option<O::File>, FileRefusal> {
    let shown = dir_path.join(name);
    let transient = |reason: String| FileRefusal {
        reason,
        transient: true,
    };
    let file = match ops.open_child_file(dir, name) {
        Ok(Some(file)) => file,
        Ok(None) => return Ok(None),
        Err(FileOpenError::InUse) => {
            return Err(transient(format!(
                "{label}（{}）は別のプロセスで書き込みに開かれています",
                shown.display()
            )))
        }
        Err(FileOpenError::Other(error)) => {
            return Err(transient(format!(
                "{label}（{}）を開けませんでした: {error}",
                shown.display()
            )))
        }
    };
    let security = file.security();
    let problem = if security.is_dir {
        Some("フォルダです".to_string())
    } else if security.is_reparse_point {
        Some("シンボリックリンクなどの reparse point です".to_string())
    } else if !guard::paths_match(&file.final_path(), &dir_real.join(name)) {
        Some(format!(
            "本当の場所（{}）が期待と違います",
            file.final_path().display()
        ))
    } else {
        None
    };
    match problem {
        Some(problem) => Err(FileRefusal {
            reason: format!("{label}（{}）は{problem}", shown.display()),
            transient: false,
        }),
        None => Ok(Some(file)),
    }
}

/// 開いた証明書の ACL が Users の読み取りより広くないことを確かめる
/// （`exposure_beyond_users_read`）。`cert_path` は文言用。
pub fn check_cert_exposure<F: TlsFile>(cert: &F, cert_path: &Path) -> Result<(), Unavailable> {
    let cert_open = exposure_beyond_users_read(&cert.security());
    if cert_open.is_empty() {
        return Ok(());
    }
    Err(unavailable_with(
        format!(
            "証明書（{}）は保護されていません（{}）。ほかの利用者に書き換えられた恐れがあります",
            cert_path.display(),
            reasons_text(&cert_open)
        ),
        Remedy::Renew,
        exposure_fault(&cert_open),
    ))
}

/// 握ったハンドルから [`MAX_PEM_BYTES`] まで読む（超えたら断る）。`label`・`path` は文言用。
pub fn read_checked<F: TlsFile>(
    file: &mut F,
    label: &str,
    path: &Path,
) -> Result<Vec<u8>, Unavailable> {
    file.read_all(MAX_PEM_BYTES).map_err(|error| {
        unavailable(
            format!("{label}（{}）を読めませんでした: {error}", path.display()),
            Remedy::Retry,
        )
    })
}

/// 証明書の PEM から、ちょうど 1 つの証明書の DER を取り出す（純関数）。秘密鍵が入っている・
/// PEM が読めない・証明書が 1 つでないなら理由（入力の中身は含めない）。DER の中身の解析は
/// しない（呼ぶ側が続けて確かめる）。
pub fn parse_single_certificate(cert_pem: &[u8]) -> Result<Vec<u8>, String> {
    use rustls_pki_types::pem::PemObject;
    use rustls_pki_types::CertificateDer;

    if cert_pem
        .windows(b"PRIVATE KEY".len())
        .any(|window| window == b"PRIVATE KEY")
    {
        return Err("証明書のファイルに秘密鍵が入っています".to_string());
    }
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(cert_pem)
        .collect::<Result<_, _>>()
        .map_err(|_| "証明書の PEM を読めません".to_string())?;
    let [cert_der] = certs.as_slice() else {
        return Err(format!(
            "証明書の PEM に証明書がちょうど 1 つではありません（{} 個）",
            certs.len()
        ));
    };
    Ok(cert_der.as_ref().to_vec())
}

/// 確かめて読んだ、Hub の証明書（pin の根）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubCertPin {
    /// 証明書の PEM（読んだバイト列そのまま）。
    pub cert_pem: Vec<u8>,
    /// 証明書の本当のパス（ログ用。読み直しには使わない）。
    pub cert_path: PathBuf,
}

/// クライアントの入口: 置き場を確かめ（[`open_place`]）、証明書だけを辿らずに開いて
/// （[`open_checked_file`]）ACL を確かめ（[`check_cert_exposure`]）、握ったハンドルから読み
/// （[`read_checked`]）、PEM に証明書がちょうど 1 つで DER として解析できることを確かめる。
/// 鍵は開かない（crate doc「なぜ鍵を読まないか」）。書き込み・作成はしない。
pub fn load_pinned_hub_cert<O: TlsTrustOps>(ops: &O) -> Result<HubCertPin, Unavailable> {
    use x509_cert::der::Decode;

    let place = open_place(ops)?;
    let cert_path = place.tls_path().join(CERT_FILE);
    let Some(mut cert) = open_checked_file(ops, &place, CERT_FILE, "証明書")? else {
        return Err(unavailable(
            format!(
                "{TLS_LABEL}（{}）に証明書（{CERT_FILE}）がありません",
                place.tls_path().display()
            ),
            Remedy::Prepare,
        ));
    };
    check_cert_exposure(&cert, &cert_path)?;
    let real = cert.final_path();
    let cert_pem = read_checked(&mut cert, "証明書", &cert_path)?;
    drop(cert);
    let broken = |error: String| {
        unavailable(
            format!("証明書（{}）は使えません: {error}", cert_path.display()),
            Remedy::Renew,
        )
    };
    let der = parse_single_certificate(&cert_pem).map_err(broken)?;
    x509_cert::Certificate::from_der(&der)
        .map_err(|_| broken("証明書（DER）を読めません".to_string()))?;
    Ok(HubCertPin {
        cert_pem,
        cert_path: real,
    })
}
