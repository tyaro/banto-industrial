//! 待ち受けの TLS の鍵と証明書を、置き場から確かめて読む・置き場に作る（P7b-2、設計 §6
//! 「P7b で決めたこと」）。中身の確かめは [`crate::tls_identity`]。
//!
//! ## どこを読むか（[`tls_source`]）
//!
//! - 設定の `[tls]`（`cert`・`key`、絶対パス）があればそのファイル（管理者の用意した PEM）。
//! - 無ければ置き場（[`super::place_dir`]。既定は `%ProgramData%\BantoAlarmServer\`）の
//!   `tls\alarm-server.key`・`tls\alarm-server.crt`（`prepare-tls` が作る）。
//!
//! ## 確かめること（[`read_tls_files`]。置き場の P7a と同じ規則）
//!
//! - 置き場: フォルダを辿らずに開いて確かめ（[`super::check_dir`]）、中の機微な子
//!   （`tls\` の木を含む。[`super::sensitive_children`]）をすべて確かめ、`tls\` を握った置き場の
//!   ハンドル基準で辿らずに開いて**開いた同じハンドルで**確かめ、その中の鍵と証明書も同じく
//!   開いた同じハンドルで確かめてから、そのハンドルのまま読む（[`super::read_checked_bytes`]）。
//! - 管理者の PEM: それぞれのファイルのフォルダを同じく確かめ、そのハンドル基準でファイルを
//!   辿らずに開いて同じ規則で確かめてから読む（置き場の外でも同じ。SYSTEM・Administrators
//!   だけが開けるフォルダとファイルでなければ使わない）。
//! - どれかが保護されていなければ中身を読まずに [`PlaceError::UnprotectedTls`]、無ければ
//!   [`PlaceError::TlsMissing`]。PEM は [`MAX_PEM_BYTES`] まで。
//! - `--allow-unprotected-place`（開発・試験）のときは保護を確かめずに普通に読む
//!   （[`read_tls_files_plain`]）。
//!
//! ## 作る（[`prepare_in`]、`prepare-tls`）
//!
//! 1. 前回の途中で残った一時ファイル（[`KEY_TEMP`]・[`CERT_TEMP`]）を片付ける
//!    （[`recover`]）。一時の鍵と証明書（なければ今の証明書）が**対になっていれば**、前回の
//!    付け替えが途中で止まったものなので最後まで済ませ、対でなければ消す。
//! 2. 鍵か証明書が既にあれば、`--replace` が無いときは何も変えずに断る。
//! 3. 新しい身元を作り（[`crate::tls_identity::generate_identity`]）、鍵を [`KEY_TEMP`]、証明書を
//!    [`CERT_TEMP`] に**置き換えずに**作って書き出す（保護された置き場では、作るのと同時に
//!    SYSTEM・Administrators だけの保護された DACL と所有者 Administrators を付ける）。
//! 4. 付け替え: 古い証明書を消して [`CERT_TEMP`] → [`CERT_FILE`]、古い鍵を消して [`KEY_TEMP`] →
//!    [`KEY_FILE`]（辿らず・置き換えずに）。途中で落ちても、読む側は対の確かめで断り
//!    （半端な対を使わない）、次の `prepare-tls` が 1 で最後まで済ませる。
//!
//! 書いた後は呼ぶ側が、読む側と同じ確かめ（[`load_identity`]）に通してから指紋を出す。
//! 実行全体はプロセスをまたぐ名前付き mutex（[`LOCK_NAME`]）で直列にし、**書いた後の読み直しと指紋の
//! 表示まで**握り続ける（[`hold_prepare_lock`]。呼ぶ側 `prepare-tls` が取る）（Hub の
//! `prepare-hub-tls` と同じ。重なると片方が他方の一時ファイルを「前回の残り」として消しうる）。

use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use super::{
    check_children, check_dir, check_path_form, handle_problems, open_error, read_checked_bytes,
    CheckedDir, Expect, PlaceError, PlaceOps, Problem, Protection,
};
use crate::config::{CliArgs, Config, TlsFilesConfig};
use crate::tls_identity::{
    generate_identity, identity_lines, inspect_identity, keys_pair, parse_single_certificate,
    renewal_guidance, utc_text, CheckedIdentity, Fingerprint, SanEntry, TlsOrigin, Validity,
    CERT_FILE, CERT_TEMP, KEY_FILE, KEY_TEMP, MAX_PEM_BYTES, TLS_DIR,
};

/// 置き場の TLS の身元を作る管理者のコマンド（案内に出す）。
pub const PREPARE_TLS_COMMAND: &str = "banto-alarm-server prepare-tls";
/// 置き換えの形（案内に出す）。
pub const PREPARE_TLS_REPLACE: &str = "banto-alarm-server prepare-tls --replace";
/// `prepare-tls` の実行全体を直列化する名前付き mutex の名前。
pub const LOCK_NAME: &str = r"Global\BantoAlarmServer.prepare-tls";

/// 鍵と証明書をどこから読むか（モジュール doc「どこを読むか」）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TlsSource {
    /// 置き場（このフォルダの `tls\`）。
    Place(PathBuf),
    /// 設定の `[tls]` で指した管理者の PEM。
    Files(TlsFilesConfig),
}

/// 設定とコマンドラインから、鍵と証明書をどこから読むかを決める。
pub fn tls_source(
    cli: &CliArgs,
    config: &Config,
    program_data: impl FnOnce() -> Result<PathBuf, String>,
) -> Result<TlsSource, PlaceError> {
    match &config.tls {
        Some(files) => Ok(TlsSource::Files(files.clone())),
        None => super::place_dir(cli, program_data).map(TlsSource::Place),
    }
}

/// 読んだ鍵と証明書の PEM（鍵は落とすときに消し、`Debug` に出さない）。
pub struct TlsFiles {
    /// 証明書のパス。
    pub cert_path: PathBuf,
    /// 鍵のパス。
    pub key_path: PathBuf,
    /// 証明書の PEM。
    pub cert_pem: Vec<u8>,
    /// 鍵の PEM。
    pub key_pem: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for TlsFiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsFiles")
            .field("cert_path", &self.cert_path)
            .field("key_path", &self.key_path)
            .field("key_pem", &"<redacted>")
            .finish_non_exhaustive()
    }
}

fn unprotected_tls(path: PathBuf, problems: Vec<Problem>) -> PlaceError {
    PlaceError::UnprotectedTls { path, problems }
}

/// 置き場の確かめの失敗のうち、TLS の物を TLS の案内にする。
fn as_tls_error(err: PlaceError, tls_dir: &Path) -> PlaceError {
    match err {
        PlaceError::UnprotectedChild { path, problems }
            if path.starts_with(tls_dir) || path == tls_dir =>
        {
            PlaceError::UnprotectedTls { path, problems }
        }
        other => other,
    }
}

/// 確かめたフォルダの中のファイルを 1 つ、確かめてから読む（無ければ [`PlaceError::TlsMissing`]）。
fn read_one<O: PlaceOps>(
    ops: &O,
    dir: &CheckedDir<O::Dir>,
    dir_path: &Path,
    name: &str,
) -> Result<Vec<u8>, PlaceError> {
    read_checked_bytes(ops, dir, dir_path, name, MAX_PEM_BYTES, unprotected_tls)?.ok_or_else(|| {
        PlaceError::TlsMissing {
            path: dir_path.join(name),
        }
    })
}

/// 管理者の PEM 1 つ: フォルダを確かめ、そのハンドル基準でファイルを確かめて読む。
fn read_file_elsewhere<O: PlaceOps>(ops: &O, path: &Path) -> Result<Vec<u8>, PlaceError> {
    check_path_form(path)?;
    let (Some(dir_path), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
    else {
        return Err(PlaceError::BadPath {
            path: path.to_path_buf(),
            reason: "フォルダとファイル名に分けられません",
        });
    };
    let dir = check_dir(ops, dir_path).map_err(|err| match err {
        PlaceError::Unprotected { path, problems } => PlaceError::UnprotectedTls { path, problems },
        PlaceError::DirMissing { dir } => PlaceError::TlsMissing { path: dir },
        other => other,
    })?;
    read_one(ops, &dir, dir_path, name)
}

/// 鍵と証明書を確かめてから読む（モジュール doc「確かめること」）。
pub fn read_tls_files<O: PlaceOps>(ops: &O, source: &TlsSource) -> Result<TlsFiles, PlaceError> {
    match source {
        TlsSource::Place(place) => {
            check_path_form(place)?;
            let tls_path = place.join(TLS_DIR);
            let checked = check_dir(ops, place)?;
            check_children(ops, &checked, place).map_err(|err| as_tls_error(err, &tls_path))?;
            let handle = match ops.open_child(&checked.handle, TLS_DIR) {
                Ok(Some(handle)) => handle,
                Ok(None) => return Err(PlaceError::TlsMissing { path: tls_path }),
                Err(error) => return Err(open_error(&tls_path, error)),
            };
            let real = ops.dir_final_path(&handle);
            let security =
                ops.dir_security(&handle)
                    .map_err(|reason| PlaceError::Unverifiable {
                        path: tls_path.clone(),
                        reason,
                    })?;
            let expected = checked.real.join(TLS_DIR);
            let problems = handle_problems(&expected, &real, &security, Expect::Dir);
            if !problems.is_empty() {
                return Err(PlaceError::UnprotectedTls {
                    path: tls_path,
                    problems,
                });
            }
            let tls = CheckedDir { handle, real };
            let cert_pem = read_one(ops, &tls, &tls_path, CERT_FILE)?;
            let key_pem = Zeroizing::new(read_one(ops, &tls, &tls_path, KEY_FILE)?);
            Ok(TlsFiles {
                cert_path: tls_path.join(CERT_FILE),
                key_path: tls_path.join(KEY_FILE),
                cert_pem,
                key_pem,
            })
        }
        TlsSource::Files(files) => {
            let cert_pem = read_file_elsewhere(ops, &files.cert)?;
            let key_pem = Zeroizing::new(read_file_elsewhere(ops, &files.key)?);
            Ok(TlsFiles {
                cert_path: files.cert.clone(),
                key_path: files.key.clone(),
                cert_pem,
                key_pem,
            })
        }
    }
}

/// 保護を確かめずに普通に読む（`--allow-unprotected-place`、開発・試験だけ）。
pub fn read_tls_files_plain(source: &TlsSource) -> Result<TlsFiles, PlaceError> {
    let (cert_path, key_path) = match source {
        TlsSource::Place(place) => (
            place.join(TLS_DIR).join(CERT_FILE),
            place.join(TLS_DIR).join(KEY_FILE),
        ),
        TlsSource::Files(files) => (files.cert.clone(), files.key.clone()),
    };
    let read = |path: &Path| -> Result<Vec<u8>, PlaceError> {
        let bytes = std::fs::read(path).map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => PlaceError::TlsMissing {
                path: path.to_path_buf(),
            },
            _ => PlaceError::Unverifiable {
                path: path.to_path_buf(),
                reason: err.to_string(),
            },
        })?;
        if bytes.len() > MAX_PEM_BYTES {
            return Err(PlaceError::Unverifiable {
                path: path.to_path_buf(),
                reason: format!("{MAX_PEM_BYTES} バイトを超えています"),
            });
        }
        Ok(bytes)
    };
    let cert_pem = read(&cert_path)?;
    let key_pem = Zeroizing::new(read(&key_path)?);
    Ok(TlsFiles {
        cert_path,
        key_path,
        cert_pem,
        key_pem,
    })
}

/// 鍵と証明書を読んで確かめた結果。
#[derive(Debug, Clone)]
pub struct LoadedTls {
    /// 確かめた身元（rustls に渡す鍵と証明書・指紋・SAN・期限）。
    pub identity: CheckedIdentity,
    /// 証明書のパス。
    pub cert_path: PathBuf,
    /// 鍵のパス。
    pub key_path: PathBuf,
}

/// 鍵と証明書を読めない・使えない理由。
#[derive(Debug, thiserror::Error)]
pub enum TlsLoadError {
    #[error(transparent)]
    Place(#[from] PlaceError),
    #[error("TLS の証明書 {cert_path} と鍵 {key_path} を使えません: {reason}")]
    Identity {
        cert_path: PathBuf,
        key_path: PathBuf,
        reason: String,
    },
    /// 待ち受けに使う証明書が期限切れか、まだ有効でない（P7b-3。起動しない）。
    #[error(
        "TLS の証明書 {cert_path} は{}（有効期間 {} 〜 {}）。この証明書では TLS で待ち受けません",
        validity_words(*validity),
        utc_text(*not_before_unix),
        utc_text(*not_after_unix)
    )]
    OutOfValidity {
        cert_path: PathBuf,
        validity: Validity,
        not_before_unix: i64,
        not_after_unix: i64,
        /// 身元の出どころ（案内を分ける）。
        origin: TlsOrigin,
    },
}

fn validity_words(validity: Validity) -> &'static str {
    match validity {
        Validity::Expired => "期限が切れています",
        Validity::NotYetValid => "まだ有効になっていません",
        Validity::ExpiresSoon { .. } | Validity::Valid => "有効です",
    }
}

impl TlsLoadError {
    /// 利用者に出す行（理由と直し方の案内）。
    pub fn lines(&self) -> Vec<String> {
        match self {
            Self::Place(err) => err.lines(),
            Self::Identity { .. } => vec![
                self.to_string(),
                format!(
                    "置き場の鍵と証明書なら、管理者の PowerShell で `{PREPARE_TLS_REPLACE}` で作り直します\
                     （SCADA の固定を新しい指紋に更新します）。管理者の PEM なら、鍵と証明書の対・PEM に 1 つずつ・\
                     CA でない・SAN を確かめて置き直します"
                ),
            ],
            Self::OutOfValidity {
                validity: Validity::NotYetValid,
                origin,
                ..
            } => vec![
                self.to_string(),
                format!(
                    "この PC の時計を確かめます。時計が正しければ、{}",
                    renewal_guidance(*origin)
                ),
            ],
            Self::OutOfValidity { origin, .. } => {
                vec![self.to_string(), renewal_guidance(*origin)]
            }
        }
    }
}

/// 鍵と証明書を確かめて読み、中身も確かめる（P7b-3 の待ち受け〔[`listen_identity`]〕と
/// `tls-fingerprint`・`prepare-tls` の最後の確かめが使う）。期限切れは断らずに
/// [`CheckedIdentity::validity`] で返す。
pub fn load_identity(
    cli: &CliArgs,
    config: &Config,
    protection: Protection,
    now_unix: i64,
) -> Result<LoadedTls, TlsLoadError> {
    let origin = if config.tls.is_some() {
        TlsOrigin::AdminPem
    } else {
        TlsOrigin::Place
    };
    let files = match protection {
        Protection::Skipped => {
            let source = tls_source(cli, config, || {
                Err("保護を外したときは既定の置き場を使いません".to_string())
            })?;
            read_tls_files_plain(&source)?
        }
        Protection::Required => read_required(cli, config)?,
    };
    let mut identity =
        inspect_identity(&files.cert_pem, &files.key_pem, now_unix).map_err(|reason| {
            TlsLoadError::Identity {
                cert_path: files.cert_path.clone(),
                key_path: files.key_path.clone(),
                reason,
            }
        })?;
    identity.origin = origin;
    Ok(LoadedTls {
        identity,
        cert_path: files.cert_path.clone(),
        key_path: files.key_path.clone(),
    })
}

#[cfg(windows)]
fn read_required(cli: &CliArgs, config: &Config) -> Result<TlsFiles, PlaceError> {
    let source = tls_source(cli, config, super::win::program_data)?;
    read_tls_files(&super::win::WindowsPlaceOps, &source)
}

#[cfg(not(windows))]
fn read_required(_cli: &CliArgs, _config: &Config) -> Result<TlsFiles, PlaceError> {
    Err(PlaceError::UnsupportedPlatform)
}

/// TLS の待ち受け（設定の `tls_listen`、P7b-3）に使う身元を確かめて読む。`tls_listen` が
/// 無ければ `Ok(None)`（読まない）。期限切れ・まだ有効でない証明書は
/// [`TlsLoadError::OutOfValidity`] で断る（オーナー決定 2026-12-09。30 日以内に切れる物は
/// 読んで返し、起動の行と `status/detail` で知らせる）。保護の確かめは [`load_identity`] と同じ。
pub fn listen_identity(
    cli: &CliArgs,
    config: &Config,
    protection: Protection,
    now_unix: i64,
) -> Result<Option<LoadedTls>, TlsLoadError> {
    if config.tls_listen.is_none() {
        return Ok(None);
    }
    let loaded = load_identity(cli, config, protection, now_unix)?;
    require_in_validity(&loaded)?;
    Ok(Some(loaded))
}

/// 期限切れ・まだ有効でない身元を断る（[`listen_identity`]）。
pub fn require_in_validity(loaded: &LoadedTls) -> Result<(), TlsLoadError> {
    match loaded.identity.validity {
        Validity::Valid | Validity::ExpiresSoon { .. } => Ok(()),
        validity @ (Validity::Expired | Validity::NotYetValid) => {
            Err(TlsLoadError::OutOfValidity {
                cert_path: loaded.cert_path.clone(),
                validity,
                not_before_unix: loaded.identity.not_before_unix,
                not_after_unix: loaded.identity.not_after_unix,
                origin: loaded.identity.origin,
            })
        }
    }
}

/// 今の時刻（Unix 秒）。
pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

// --- 作る -----------------------------------------------------------------------------

/// `tls\` のフォルダに対する書き込みの操作（保護された置き場は `win::GuardedTlsDir`、
/// 開発・試験は [`PlainTlsDir`]、試験は偽物）。
pub trait TlsWriteDir {
    /// その名前の物があるか。
    fn exists(&self, name: &str) -> Result<bool, String>;
    /// 読む（無ければ `Ok(None)`）。保護された置き場では、開いた同じハンドルで保護を
    /// 確かめてから読む（保護されていなければ理由）。
    fn read(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String>;
    /// 新しいファイルを置き換えずに作って書き出す（既にあれば理由）。
    fn create_new(&self, name: &str, contents: &[u8]) -> Result<(), String>;
    /// 消す（無ければ `Ok(false)`）。
    fn remove(&self, name: &str) -> Result<bool, String>;
    /// 置き換えずに名前を付け替える（`to` があれば理由）。
    fn rename_no_replace(&self, from: &str, to: &str) -> Result<(), String>;
}

/// 作り方の指定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrepareRequest {
    /// 既にある鍵と証明書を置き換えるか（`--replace`）。
    pub replace: bool,
    /// 鍵と証明書が揃っていれば何も変えずに成功する（`--if-missing`、インストーラ用。`replace` と
    /// 同時にしない）。壊れている・片方だけのときは作らずに断る（`replace` 無しと同じ）。
    pub if_missing: bool,
    /// 証明書の SAN がループバックだけ（`if_missing` で、作る場合にだけ断る。揃っていれば SAN は見ない）。
    pub loopback_only: bool,
    /// 証明書の SAN。
    pub sans: Vec<SanEntry>,
    /// 今の時刻（Unix 秒）。
    pub now_unix: i64,
}

/// 作った結果（指紋は呼ぶ側が読む側の確かめで出す）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    /// 前回の途中の片付けなどの知らせ。
    pub notes: Vec<String>,
    /// 置き換えたなら、古い証明書の指紋（読めなければ `None`）。新しく作ったなら `None`。
    pub replaced: Option<Option<Fingerprint>>,
    /// `if_missing` で既に揃っていたので何も変えていない。
    pub kept: bool,
}

/// 付け替え（モジュール doc「作る」の 4）。`cert_temp` が `false` なら証明書は付け替え済み。
fn commit<D: TlsWriteDir>(dir: &D, with_cert: bool) -> Result<(), String> {
    if with_cert {
        dir.remove(CERT_FILE)?;
        dir.rename_no_replace(CERT_TEMP, CERT_FILE)?;
    }
    dir.remove(KEY_FILE)?;
    dir.rename_no_replace(KEY_TEMP, KEY_FILE)
}

/// 読む。**読めなかった（エラー）ときは `Err` で返す**（無い物と取り違えて、対の相手を
/// 消さないため）。`must_exist` が真で `exists` の後に消えていた（競合）ときも `Err`。
fn read_checked<D: TlsWriteDir>(
    dir: &D,
    name: &str,
    must_exist: bool,
) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
    match dir.read(name) {
        Ok(None) if must_exist => Err(format!("{name} が読む前に無くなりました")),
        Ok(found) => Ok(found),
        Err(err) => Err(format!("{name} を読めません: {err}")),
    }
}

/// `prepare-tls` 全体を直列にする握り（Windows は名前付き mutex、ほかは何もしない）。
/// **呼ぶ側が、書いた後の読み直しと指紋の表示まで握り続ける**（別の `prepare-tls` が間に入って、
/// 別の更新の指紋を自分の結果として出さないため）。
pub struct PrepareLock {
    #[cfg(windows)]
    _guard: banto_instance_lock::NamedMutexGuard,
}

/// [`PrepareLock`] を取る。別の `prepare-tls` が実行中なら断る（理由の行）。保護の有無に
/// かかわらず（`--allow-unprotected-place` の経路も）取る。
pub fn hold_prepare_lock() -> Result<PrepareLock, Vec<String>> {
    #[cfg(windows)]
    {
        let guard = banto_instance_lock::try_hold_named_mutex(LOCK_NAME)
            .map_err(|err| vec![format!("直列化の mutex を作れません: {err}")])?
            .ok_or_else(|| vec!["別の prepare-tls が実行中です。何も変えていません".to_string()])?;
        Ok(PrepareLock { _guard: guard })
    }
    #[cfg(not(windows))]
    {
        Ok(PrepareLock {})
    }
}

/// 前回の途中で残った一時ファイルの片付け（[`recover`]）の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recovered {
    /// 一時ファイルは無かった。
    Nothing,
    /// 前回の付け替えを最後まで済ませた（知らせの行）。
    Finished(String),
    /// 対でない一時ファイルを消した（知らせの行）。
    Cleaned(String),
}

/// 前回の途中で残った一時ファイルを片付ける（モジュール doc「作る」の 1）。
pub fn recover<D: TlsWriteDir>(dir: &D) -> Result<Recovered, String> {
    let key_temp = dir.exists(KEY_TEMP)?;
    let cert_temp = dir.exists(CERT_TEMP)?;
    if !key_temp && !cert_temp {
        return Ok(Recovered::Nothing);
    }
    // 読めなかったら**何も消さずに**中断する（古い鍵を消した後なら、一時の鍵が証明書と対に
    // なる唯一の鍵かもしれない）。消すのは「読めたが対でない」ときだけ。
    let key = if key_temp {
        read_checked(dir, KEY_TEMP, true)?
    } else {
        None
    };
    // 対にする証明書: 一時の証明書があればそれ、無ければ（付け替え済みの）今の証明書
    // （今の証明書が無いのは本当に無いので `None`）。
    let cert = if cert_temp {
        read_checked(dir, CERT_TEMP, true)?
    } else {
        read_checked(dir, CERT_FILE, false)?
    };
    if let (Some(key), Some(cert)) = (&key, &cert) {
        if keys_pair(cert, key).is_ok() {
            commit(dir, cert_temp)?;
            return Ok(Recovered::Finished(
                "前回の prepare-tls が途中で止まっていたので、その鍵と証明書への置き換えを最後まで済ませました"
                    .to_string(),
            ));
        }
    }
    for name in [KEY_TEMP, CERT_TEMP] {
        dir.remove(name)?;
    }
    Ok(Recovered::Cleaned(
        "前回の prepare-tls が途中で残した一時ファイルを片付けました".to_string(),
    ))
}

/// 鍵と証明書を作る・置き換える（モジュール doc「作る」）。断ったら理由の行（何も変えて
/// いない。片付け [`recover`] の後に断ることはある）。前回の付け替えを最後まで済ませたときは、
/// 新しく作らずにそれを結果にする（古い指紋は分からないので「置き換えた・古い指紋は不明」）。
pub fn prepare_in<D: TlsWriteDir>(
    dir: &D,
    request: &PrepareRequest,
) -> Result<Prepared, Vec<String>> {
    let fail = |message: String| vec![message];
    let mut notes = Vec::new();
    match recover(dir).map_err(|err| {
        fail(format!(
            "前回の途中で残った一時ファイルを片付けられません: {err}"
        ))
    })? {
        Recovered::Nothing => {}
        Recovered::Cleaned(note) => notes.push(note),
        Recovered::Finished(note) => {
            notes.push(note);
            return Ok(Prepared {
                notes,
                replaced: Some(None),
                kept: false,
            });
        }
    }
    let key_exists = dir.exists(KEY_FILE).map_err(fail)?;
    let cert_exists = dir.exists(CERT_FILE).map_err(fail)?;
    if request.if_missing && request.replace {
        return Err(vec![
            "--if-missing と --replace は同時に使えません。何も変えていません".to_string(),
        ]);
    }
    if request.if_missing && key_exists && cert_exists {
        // 揃っている物は触らない（期限切れでも作り直さない。作り直しは管理者の --replace）。
        // 対になっているか・中身は呼ぶ側が読む側と同じ確かめで見る。
        return Ok(Prepared {
            notes,
            replaced: None,
            kept: true,
        });
    }
    let replaced = if key_exists || cert_exists {
        if !request.replace {
            let mut refused = notes;
            refused.push(
                "TLS の鍵と証明書は既にあります。何も変えていません（今の指紋は tls-fingerprint で出します）"
                    .to_string(),
            );
            refused.push(format!(
                "作り直すなら `{PREPARE_TLS_REPLACE}` を実行し、SCADA の固定を新しい指紋に更新します"
            ));
            return Err(refused);
        }
        // 古い指紋は知らせるだけ（読めなくても置き換えは進める。何も消す判断には使わない）。
        Some(
            dir.read(CERT_FILE)
                .ok()
                .flatten()
                .and_then(|pem| parse_single_certificate(&pem).ok())
                .map(|der| Fingerprint::of_der(der.as_ref())),
        )
    } else {
        None
    };
    if request.loopback_only {
        return Err(vec![
            "証明書の SAN がループバックのほかにありません。--dns <名前> か --ip <IPv4> で指定します。何も作っていません"
                .to_string(),
        ]);
    }
    let identity = generate_identity(request.now_unix, &request.sans).map_err(fail)?;
    dir.create_new(KEY_TEMP, identity.key_pem.as_bytes())
        .map_err(|err| fail(format!("鍵を書けません: {err}")))?;
    if let Err(err) = dir.create_new(CERT_TEMP, identity.cert_pem.as_bytes()) {
        let _ = dir.remove(KEY_TEMP);
        return Err(fail(format!("証明書を書けません: {err}")));
    }
    commit(dir, true).map_err(|err| {
        vec![
            format!("鍵と証明書を付け替えられません: {err}"),
            format!(
                "もう一度 `{PREPARE_TLS_COMMAND}` を実行すると、途中の付け替えを最後まで済ませます"
            ),
        ]
    })?;
    Ok(Prepared {
        notes,
        replaced,
        kept: false,
    })
}

/// `prepare-tls` の成功の行（作った・置き換えた・指紋・SAN・期限・案内）。
pub fn prepared_lines(prepared: &Prepared, loaded: &LoadedTls) -> Vec<String> {
    let mut lines = prepared.notes.clone();
    if prepared.kept {
        lines.push(format!(
            "TLS の鍵と証明書は既にあるので何も変えていません（証明書: {}）",
            loaded.cert_path.display()
        ));
        lines.extend(identity_lines(&loaded.identity));
        return lines;
    }
    let new = loaded.identity.fingerprint.colon_hex();
    match &prepared.replaced {
        None => lines.push(format!(
            "TLS の鍵と自己署名の証明書を作りました（証明書: {}）",
            loaded.cert_path.display()
        )),
        Some(old) => {
            lines.push(format!(
                "TLS の鍵と自己署名の証明書を置き換えました（証明書: {}）",
                loaded.cert_path.display()
            ));
            lines.push(format!(
                "古い指紋: {}",
                old.map_or_else(|| "（読めませんでした）".to_string(), |fp| fp.colon_hex())
            ));
            lines.push(format!("新しい指紋: {new}"));
            lines.push(
                "SCADA の固定（指紋）を新しい指紋に更新してください。警報サーバーは再起動すると新しい証明書を使います"
                    .to_string(),
            );
        }
    }
    lines.extend(identity_lines(&loaded.identity));
    if prepared.replaced.is_none() {
        lines.push("SCADA はこの指紋で警報サーバーの証明書を固定します".to_string());
    }
    lines
}

/// `prepare-tls` の最後の確かめ: 書いた物が読む側の確かめに通り、期限内か。
pub fn require_valid(loaded: &LoadedTls) -> Result<(), String> {
    match loaded.identity.validity {
        Validity::Valid => Ok(()),
        other => Err(format!(
            "作った証明書が期限内ではありません（{other:?}）。この PC の時計を確かめます"
        )),
    }
}

/// 保護を確かめない `tls\`（`--allow-unprotected-place`、開発・試験だけ）。
#[derive(Debug, Clone)]
pub struct PlainTlsDir(pub PathBuf);

impl PlainTlsDir {
    /// `place` の中の `tls\` を（無ければ）作る。
    pub fn create_in(place: &Path) -> Result<Self, String> {
        let dir = place.join(TLS_DIR);
        std::fs::create_dir_all(&dir)
            .map_err(|err| format!("{} を作れません: {err}", dir.display()))?;
        Ok(Self(dir))
    }
}

impl TlsWriteDir for PlainTlsDir {
    fn exists(&self, name: &str) -> Result<bool, String> {
        self.0
            .join(name)
            .try_exists()
            .map_err(|err| err.to_string())
    }
    fn read(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        match std::fs::read(self.0.join(name)) {
            Ok(bytes) => Ok(Some(Zeroizing::new(bytes))),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.to_string()),
        }
    }
    fn create_new(&self, name: &str, contents: &[u8]) -> Result<(), String> {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.0.join(name))
            .map_err(|err| err.to_string())?;
        file.write_all(contents)
            .and_then(|()| file.sync_all())
            .map_err(|err| err.to_string())
    }
    fn remove(&self, name: &str) -> Result<bool, String> {
        match std::fs::remove_file(self.0.join(name)) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err.to_string()),
        }
    }
    fn rename_no_replace(&self, from: &str, to: &str) -> Result<(), String> {
        if self.exists(to)? {
            return Err(format!("{to} が既にあります"));
        }
        std::fs::rename(self.0.join(from), self.0.join(to)).map_err(|err| err.to_string())
    }
}

/// Windows の保護された置き場への書き込み（`prepare-tls`、管理者）。
#[cfg(windows)]
pub mod win {
    use std::path::{Path, PathBuf};

    use banto_safe_root::acl::{pin_dir, PinnedDir, Recurse};
    use banto_safe_root::guard::paths_match;
    use banto_safe_root::{DirAccess, ManagedDir};
    use zeroize::Zeroizing;

    use super::super::{handle_problems, Expect, PlaceError};
    use super::{prepare_in, PrepareRequest, Prepared, TlsWriteDir};
    use crate::tls_identity::{MAX_PEM_BYTES, TLS_DIR};

    /// 保護された `tls\`（握ったハンドル基準で辿らずに操作する）。
    pub struct GuardedTlsDir {
        managed: ManagedDir,
        real: PathBuf,
    }

    impl GuardedTlsDir {
        fn pinned(&self) -> Result<&PinnedDir, String> {
            self.managed
                .pinned()
                .ok_or_else(|| "フォルダを握っていません".to_string())
        }
    }

    impl TlsWriteDir for GuardedTlsDir {
        fn exists(&self, name: &str) -> Result<bool, String> {
            self.managed.exists(name).map_err(|err| err.to_string())
        }
        fn read(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
            let Some(mut file) = self
                .pinned()?
                .open_child_file(name)
                .map_err(|err| err.to_string())?
            else {
                return Ok(None);
            };
            let problems = handle_problems(
                &self.real.join(name),
                file.final_path(),
                file.security(),
                Expect::File,
            );
            if !problems.is_empty() {
                return Err(format!("{name} が保護されていません"));
            }
            file.read_to_end(MAX_PEM_BYTES)
                .map(|bytes| Some(Zeroizing::new(bytes)))
                .map_err(|err| err.to_string())
        }
        fn create_new(&self, name: &str, contents: &[u8]) -> Result<(), String> {
            match self
                .pinned()?
                .create_child_file(name, contents)
                .map_err(|err| err.to_string())?
            {
                Some(_file) => Ok(()),
                None => Err(format!("{name} が既にあります")),
            }
        }
        fn remove(&self, name: &str) -> Result<bool, String> {
            self.managed.remove(name).map_err(|err| err.to_string())
        }
        fn rename_no_replace(&self, from: &str, to: &str) -> Result<(), String> {
            match self
                .managed
                .rename_no_replace(from, to)
                .map_err(|err| err.to_string())?
            {
                true => Ok(()),
                false => Err(format!("{from} がありません")),
            }
        }
    }

    fn problem_lines(path: &Path, problems: &[super::Problem]) -> Vec<String> {
        let mut lines = vec![format!("{} が保護されていません:", path.display())];
        lines.extend(problems.iter().map(|p| format!("  - {}", p.text())));
        lines.push(format!(
            "管理者の PowerShell で `{}` を実行して置き場を整えてから、もう一度実行します",
            super::super::PREPARE_COMMAND
        ));
        lines
    }

    /// 保護された置き場 `place` の `tls\` に鍵と証明書を作る・置き換える（昇格した管理者）。
    /// 置き場は読む側と同じ確かめ（[`super::super::check_place`]）に通っていること。断ったら
    /// 理由の行。直列化の握り（[`super::hold_prepare_lock`]）と、書いた後の確かめ（読む側と
    /// 同じ）・指紋の表示は呼ぶ側が、握ったまま行う。
    pub fn prepare_tls_protected(
        place: &Path,
        request: &PrepareRequest,
    ) -> Result<Prepared, Vec<String>> {
        let fail = |message: String| vec![message];
        super::super::check_place(&super::super::win::WindowsPlaceOps, place).map_err(|err| {
            let mut lines = err.lines();
            lines.push("置き場を確かめられないので、TLS の鍵と証明書は作っていません".to_string());
            lines
        })?;
        let dir = pin_dir(place)
            .map_err(|err| fail(format!("{} を開けません: {err}", place.display())))?
            .ok_or_else(|| {
                PlaceError::DirMissing {
                    dir: place.to_path_buf(),
                }
                .lines()
            })?;
        let security = dir
            .security()
            .map_err(|err| fail(format!("{} を確かめられません: {err}", place.display())))?;
        let problems = handle_problems(place, dir.final_path(), &security, Expect::Dir);
        if !problems.is_empty() {
            return Err(problem_lines(place, &problems));
        }
        let tls_path = place.join(TLS_DIR);
        let access = DirAccess::service_only();
        let tls = match dir
            .create_child_dir(TLS_DIR, Some(&access))
            .map_err(|err| fail(format!("{} を作れません: {err}", tls_path.display())))?
        {
            Some(created) => {
                // 作った本人が所有者になる PC があるので、所有者 Administrators をこのハンドルで
                // 書き直す（`prepare-place` と同じ）。
                created
                    .reset_acl(&access, Recurse::ObjectOnly)
                    .map_err(|err| {
                        fail(format!(
                            "{} の所有者と ACL を書き直せません: {err}",
                            tls_path.display()
                        ))
                    })?;
                created
            }
            None => dir
                .open_child_dir(TLS_DIR)
                .map_err(|err| fail(format!("{} を開けません: {err}", tls_path.display())))?
                .ok_or_else(|| fail(format!("{} を開けません", tls_path.display())))?,
        };
        let real = tls.final_path().to_path_buf();
        let security = tls
            .security()
            .map_err(|err| fail(format!("{} を確かめられません: {err}", tls_path.display())))?;
        let problems = handle_problems(
            &dir.final_path().join(TLS_DIR),
            &real,
            &security,
            Expect::Dir,
        );
        if !problems.is_empty() {
            return Err(problem_lines(&tls_path, &problems));
        }
        if !paths_match(&real, &dir.final_path().join(TLS_DIR)) {
            return Err(fail(format!(
                "{} の本当の場所（{}）が期待と違います",
                tls_path.display(),
                real.display()
            )));
        }
        let guarded = GuardedTlsDir {
            managed: ManagedDir::from_pinned(tls),
            real,
        };
        prepare_in(&guarded, request)
    }
}

#[cfg(test)]
mod tests;
