//! 既定の置き場と、読む前の保護の確かめ（P7a、設計 §6「P7a で決めたこと」）。
//!
//! 設定ファイル `banto-alarm-server.toml` には Hub の API キー（`[hub].api_key`）が平文で入り、
//! データのフォルダの SQLite には利用者・パスワードの hash・セッションが入る。そこで Hub の
//! サイドカー（`banto-hub-sink` の `config::place`、#630）と同じ規則で、**SYSTEM と
//! Administrators だけが開ける置き場でなければ起動しない**。
//!
//! ## どこを読むか
//!
//! - 既定（`--data-dir`・`--config` が無い。Windows サービスは常にこれ）: 置き場は
//!   `<ProgramData>\BantoAlarmServer\`（[`PRODUCT_DIR`]）。設定はその中の
//!   `banto-alarm-server.toml`（無ければ既定値）、データのフォルダも同じ置き場（設定の
//!   `data_dir` があればそちら）。ProgramData は既知のフォルダから取り、環境変数は見ない。
//! - コンソールで `--data-dir`・`--config` を指したとき: そのフォルダ・ファイルにも**同じ保護の
//!   確かめ**をかける（サイドカーが環境変数で指したファイルにも同じ確かめをかけるのと同じ）。
//!   パスは絶対パスに限る（サービスの作業フォルダは System32 なので、相対パスは指す先が
//!   変わる）。
//! - 開発・試験だけの緩め方: コンソールで `--allow-unprotected-place` を付けたときだけ、この
//!   確かめをせず [`Config::load`] で普通に読む（実行ファイルが警告を 1 行出す）。サービスの
//!   起動の引数は `run-service` に固定なので、サービスは緩められない。
//!
//! ## 確かめること（[`load_protected`]。サイドカーの `read_protected` と同じ順と規則）
//!
//! 1. 設定ファイルのフォルダを辿らずに開く（`pin_dir_read_only`）→ 本当のパスが期待と同じ
//!    場所か → 開いたハンドルの記述子を `banto_safe_root::acl::exposure` で確かめる（所有者が
//!    SYSTEM・Administrators・TrustedInstaller 以外、それ以外への許可の ACE、null DACL、
//!    reparse point）。フォルダでない・リンクなら中へは進まない。
//! 2. そのハンドルを基準に設定ファイルを辿らずに開き、本当のパスと記述子（加えてハードリンク）を
//!    確かめる。理由が 1 つでもあれば中身を読まずに断る。通ったら確かめたハンドルのまま読み、
//!    すぐ閉じる。
//! 3. データのフォルダが設定ファイルのフォルダと違えば、そのフォルダにも 1 と同じ確かめ。
//!    データのフォルダは無ければ断る（作るのは `install`・`prepare-place`。継承の ACL で
//!    作らない）。
//!
//! 理由はすべて 1 行ずつ返す（[`PlaceError::lines`]）。OS を触る操作は [`PlaceOps`] を通す
//! （Windows の実装は [`win::WindowsPlaceOps`]、試験は偽物）。非 Windows ではこの確かめが
//! できないので、保護を求めると起動しない（[`PlaceError::UnsupportedPlatform`]）。
//!
//! ## サイドカーの `place` を共有の crate に寄せなかった理由
//!
//! 判定の規則そのもの（`exposure`・`paths_match`・辿らずに開く部品）は共有の
//! `banto-safe-root` にあり、ここもそれを使う。寄せなかったのは組み立ての部分だけで、
//! サイドカーのものは旧い置き場の案内・環境変数・サイドカーの `ConfigError` と 1,000 行の
//! 試験に結びついており、移すとサイドカーの振る舞いの確かめ直しが要る（P7a の範囲を超える）。
//! 文言は [`exposure_text`] でサイドカーと揃えた（片方を直したらもう一方も）。
//!
//! ## 置き場を作る・直す（[`win::prepare_place`]、Windows・管理者）
//!
//! `install` と `prepare-place` が呼ぶ。置き場が無ければ SYSTEM・Administrators だけの保護
//! された DACL を**作るのと同時に**付けて作る。あれば、所有者が SYSTEM・Administrators・
//! TrustedInstaller・昇格した本人のどれかのときだけ、保護された DACL と所有者
//! Administrators を書き直す（一般の利用者が先に作った置き場は乗っ取らずに断る）。中に
//! 設定ファイルがあれば、そのハンドルに同じ形（ファイル用）を書く（管理者がメモ帳で編集すると
//! 所有者がその管理者になり、起動の確かめで断られるため。サイドカーの `prepare-sink-config` と
//! 同じ）。

use std::path::{Path, PathBuf};

use banto_safe_root::acl::{exposure, Exposure, FileSecurity};
use banto_safe_root::guard::paths_match;

use crate::config::{CliArgs, Config, ConfigError, CONFIG_FILE_NAME};

/// `<ProgramData>` の下の置き場のフォルダ名（サービス名と同じ）。
pub const PRODUCT_DIR: &str = "BantoAlarmServer";

/// 置き場の中のサービスのログのフォルダ。
pub const LOGS_DIR: &str = "logs";

/// サービスのログのファイル名（[`LOGS_DIR`] の中）。
pub const SERVICE_LOG_FILE_NAME: &str = "banto-alarm-server-service.log";

/// 設定ファイルの大きさの上限（これを超えるものは読まずに断る。サイドカーと同じ）。
pub const MAX_CONFIG_BYTES: usize = 64 * 1024;

/// 置き場を作る・直す管理者のコマンド（案内に出す）。
pub const PREPARE_COMMAND: &str = "banto-alarm-server prepare-place";

/// 開発・試験で保護の確かめを外すコンソールの引数（案内に出す）。
pub const ALLOW_UNPROTECTED_ARG: &str = "--allow-unprotected-place";

/// 既定の置き場（`<ProgramData>\BantoAlarmServer`）。
pub fn default_place(program_data: &Path) -> PathBuf {
    program_data.join(PRODUCT_DIR)
}

/// 保護を確かめるか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protection {
    /// 確かめる（既定。サービスは常にこれ）。
    Required,
    /// 確かめない（コンソールで [`ALLOW_UNPROTECTED_ARG`] を付けたときだけ。開発・試験）。
    Skipped,
}

/// 置き場・ファイルが保護されていない理由 1 つ（1 行になる）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// `banto_safe_root::acl::exposure` の理由。
    Exposure(Exposure),
    /// フォルダのはずがフォルダではない。
    NotADirectory,
    /// 設定ファイルのはずがフォルダ。
    IsADirectory,
    /// 開いたハンドルの本当のパスが期待と違う（途中の要素のジャンクション・短い名前）。
    RealPathDiffers(PathBuf),
}

impl Problem {
    /// 1 行の文言（純関数）。
    pub fn text(&self) -> String {
        match self {
            Self::Exposure(found) => exposure_text(found),
            Self::NotADirectory => "フォルダではありません".to_string(),
            Self::IsADirectory => "ファイルではなくフォルダです".to_string(),
            Self::RealPathDiffers(real) => format!(
                "本当の場所（{}）が期待と違います（途中のフォルダがジャンクションか短い名前の可能性があります）",
                real.display()
            ),
        }
    }

    /// ほかの利用者が中身を読めた可能性がある理由か（キーの失効・再発行を案内する）。
    pub fn may_have_leaked(&self) -> bool {
        matches!(
            self,
            Self::Exposure(Exposure::AllowsOther { .. } | Exposure::NullDacl)
        )
    }
}

/// [`Exposure`] の文言（純関数）。banto-hub-sink の `config::place::exposure_text` と文言を
/// 揃える（片方を直したらもう一方も）。
pub fn exposure_text(found: &Exposure) -> String {
    match found {
        Exposure::ReparsePoint => {
            "ジャンクション・シンボリックリンクなど（reparse point）です".to_string()
        }
        Exposure::HardLinked(links) => format!(
            "ハードリンクです（名前が {links} 個あり、ほかの場所の名前から同じ中身に届きます）"
        ),
        Exposure::ForeignOwner(owner) => format!(
            "所有者（{owner}）が SYSTEM・Administrators ではありません（管理者がメモ帳で編集した後もこうなります）"
        ),
        Exposure::NullDacl => "DACL が null です（だれでもフルアクセスできます）".to_string(),
        Exposure::AllowsOther { sid, mask, .. } => format!(
            "SYSTEM・Administrators 以外（{sid}）にアクセスを許しています（アクセス {mask:#x}）"
        ),
        Exposure::UnknownAce { ace_type, .. } => {
            format!("種類の分からない ACE（種類 {ace_type}）があります")
        }
        Exposure::UnreadableSid { ace_type, .. } => {
            format!("SID を読めない ACE（種類 {ace_type}）があります")
        }
    }
}

/// [`PlaceOps`] の開く操作の失敗。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenError {
    /// アクセスが拒否された（SYSTEM・Administrators だけの置き場を一般の利用者が開いた）。
    Denied,
    /// 共有違反（別のプロセスが書き込みに開いている）。
    InUse,
    /// それ以外（理由）。
    Other(String),
}

/// 置き場・設定ファイルを読むときに OS に対してする操作（Windows の実装は
/// [`win::WindowsPlaceOps`]。試験は偽物）。
pub trait PlaceOps {
    /// 辿らずに開いたフォルダ（持っている間は名前の変更・削除ができない）。
    type Dir;
    /// フォルダのハンドルを基準に辿らずに開いたファイル。
    type File;
    /// フォルダを辿らずに開く（無ければ `Ok(None)`）。
    fn pin_dir(&self, dir: &Path) -> Result<Option<Self::Dir>, OpenError>;
    /// 開いたハンドルの本当のパス。
    fn dir_final_path(&self, dir: &Self::Dir) -> PathBuf;
    /// 開いたハンドルから読んだ属性・所有者・DACL。
    fn dir_security(&self, dir: &Self::Dir) -> Result<FileSecurity, String>;
    /// フォルダのハンドルを基準に、名前 1 要素の子を辿らずに開く（無ければ `Ok(None)`）。
    fn open_child_file(&self, dir: &Self::Dir, name: &str)
        -> Result<Option<Self::File>, OpenError>;
    /// 開いたハンドルの本当のパス。
    fn file_final_path(&self, file: &Self::File) -> PathBuf;
    /// 開いた時点でハンドルから読んだ属性・リンク数・所有者・DACL。
    fn file_security(&self, file: &Self::File) -> FileSecurity;
    /// 開いたハンドルのまま、先頭から `max_len` バイトまで読む（超えたら理由）。
    fn read(&self, file: &mut Self::File, max_len: usize) -> Result<Vec<u8>, String>;
}

/// 置き場の確かめ・設定の読み込みの失敗。
#[derive(Debug, thiserror::Error)]
pub enum PlaceError {
    #[error("ProgramData の場所を取れません: {0}")]
    ProgramDataUnavailable(String),
    #[error("{path} は使えません: {reason}")]
    BadPath { path: PathBuf, reason: &'static str },
    #[error("フォルダ {dir} がありません")]
    DirMissing { dir: PathBuf },
    #[error("設定ファイル {path} がありません")]
    FileMissing { path: PathBuf },
    #[error("{path} を開く権限がありません")]
    AccessDenied { path: PathBuf },
    #[error("設定ファイル {path} を別のプロセスが書き込みに開いています")]
    FileInUse { path: PathBuf },
    #[error("{path} を確かめられません: {reason}")]
    Unverifiable { path: PathBuf, reason: String },
    #[error("{path} が保護されていません")]
    Unprotected {
        path: PathBuf,
        problems: Vec<Problem>,
    },
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(
        "この OS では置き場の保護を確かめられません（Windows だけ）。開発・試験なら \
         {ALLOW_UNPROTECTED_ARG} と --data-dir を付けます"
    )]
    UnsupportedPlatform,
}

impl PlaceError {
    /// 利用者に出す行（理由を 1 行ずつと、直し方の案内）。
    pub fn lines(&self) -> Vec<String> {
        let mut lines = vec![self.to_string()];
        match self {
            Self::Unprotected { problems, .. } => {
                lines.extend(problems.iter().map(|p| format!("  - {}", p.text())));
                lines.push(format!(
                    "SYSTEM と Administrators だけが開ける置き場でなければ起動しません。既定の置き場なら\
                     管理者の PowerShell で `{PREPARE_COMMAND}` を実行して整えます（中身は読んでいません）"
                ));
                if problems.iter().any(Problem::may_have_leaked) {
                    lines.push(
                        "ほかの利用者が設定ファイルを読めた可能性があります。[hub].api_key は Hub で失効させて\
                         発行し直してください"
                            .to_string(),
                    );
                }
            }
            Self::DirMissing { .. } | Self::FileMissing { .. } => lines.push(format!(
                "既定の置き場は管理者の PowerShell で `banto-alarm-server install`（サービスの登録と一緒）か \
                 `{PREPARE_COMMAND}` で作ります"
            )),
            Self::AccessDenied { .. } => lines.push(
                "置き場は SYSTEM と Administrators だけが開けます。管理者の PowerShell から実行します"
                    .to_string(),
            ),
            _ => {}
        }
        lines
    }
}

/// 確かめたフォルダ（ハンドルと本当のパス）。
struct CheckedDir<D> {
    handle: D,
    real: PathBuf,
}

fn open_error(path: &Path, error: OpenError) -> PlaceError {
    match error {
        OpenError::Denied => PlaceError::AccessDenied {
            path: path.to_path_buf(),
        },
        OpenError::InUse => PlaceError::Unverifiable {
            path: path.to_path_buf(),
            reason: "共有違反で開けませんでした".to_string(),
        },
        OpenError::Other(reason) => PlaceError::Unverifiable {
            path: path.to_path_buf(),
            reason,
        },
    }
}

/// フォルダを辿らずに開いて確かめる（モジュール doc「確かめること」の 1）。
fn check_dir<O: PlaceOps>(ops: &O, dir: &Path) -> Result<CheckedDir<O::Dir>, PlaceError> {
    let handle = match ops.pin_dir(dir) {
        Ok(Some(handle)) => handle,
        Ok(None) => {
            return Err(PlaceError::DirMissing {
                dir: dir.to_path_buf(),
            })
        }
        Err(error) => return Err(open_error(dir, error)),
    };
    let real = ops.dir_final_path(&handle);
    let mut problems = Vec::new();
    if !paths_match(&real, dir) {
        problems.push(Problem::RealPathDiffers(real.clone()));
    }
    let security = ops
        .dir_security(&handle)
        .map_err(|reason| PlaceError::Unverifiable {
            path: dir.to_path_buf(),
            reason,
        })?;
    if !security.is_dir {
        problems.push(Problem::NotADirectory);
    }
    problems.extend(exposure(&security).into_iter().map(Problem::Exposure));
    if !problems.is_empty() {
        return Err(PlaceError::Unprotected {
            path: dir.to_path_buf(),
            problems,
        });
    }
    Ok(CheckedDir { handle, real })
}

/// 確かめたフォルダの中の設定ファイルを確かめてから読む（「確かめること」の 2）。無ければ
/// `Ok(None)`。
fn read_checked_file<O: PlaceOps>(
    ops: &O,
    dir: &CheckedDir<O::Dir>,
    dir_path: &Path,
    name: &str,
) -> Result<Option<String>, PlaceError> {
    let path = dir_path.join(name);
    let mut file = match ops.open_child_file(&dir.handle, name) {
        Ok(Some(file)) => file,
        Ok(None) => return Ok(None),
        Err(OpenError::InUse) => return Err(PlaceError::FileInUse { path }),
        Err(error) => return Err(open_error(&path, error)),
    };
    let mut problems = Vec::new();
    let real = ops.file_final_path(&file);
    if !paths_match(&real, &dir.real.join(name)) {
        problems.push(Problem::RealPathDiffers(real));
    }
    let security = ops.file_security(&file);
    if security.is_dir {
        problems.push(Problem::IsADirectory);
    }
    problems.extend(exposure(&security).into_iter().map(Problem::Exposure));
    if !problems.is_empty() {
        return Err(PlaceError::Unprotected { path, problems });
    }
    // 確かめたハンドルのまま読み、読んだらすぐ閉じる（持ち続けると管理者が編集できない）。
    let read = ops.read(&mut file, MAX_CONFIG_BYTES);
    drop(file);
    let bytes = read.map_err(|reason| PlaceError::Unverifiable {
        path: path.clone(),
        reason,
    })?;
    let text = String::from_utf8(bytes).map_err(|_| ConfigError::Parse {
        path,
        message: "UTF-8 ではありません".to_string(),
    })?;
    Ok(Some(text))
}

/// 保護を確かめるパスの形（絶対パス・`.`/`..` なし）。
fn check_path_form(path: &Path) -> Result<(), PlaceError> {
    let reason = if !path.is_absolute() {
        Some("絶対パスで指定します（サービスの作業フォルダでは相対パスの指す先が変わります）")
    } else if path.components().any(|c| {
        matches!(
            c,
            std::path::Component::CurDir | std::path::Component::ParentDir
        )
    }) {
        Some("「.」や「..」の要素を含みます")
    } else {
        None
    };
    match reason {
        Some(reason) => Err(PlaceError::BadPath {
            path: path.to_path_buf(),
            reason,
        }),
        None => Ok(()),
    }
}

/// 保護を確かめてから設定を読む（モジュール doc「どこを読むか」「確かめること」）。
/// `program_data` は既定の置き場を使うときだけ要る。
pub fn load_protected<O: PlaceOps>(
    ops: &O,
    cli: &CliArgs,
    program_data: impl FnOnce() -> Result<PathBuf, String>,
) -> Result<Config, PlaceError> {
    let (config_dir, config_name, required, default_data_dir) = match (&cli.config, &cli.data_dir) {
        (Some(path), _) => {
            check_path_form(path)?;
            let (Some(dir), Some(name)) = (
                path.parent().map(Path::to_path_buf),
                path.file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_string),
            ) else {
                return Err(PlaceError::BadPath {
                    path: path.clone(),
                    reason: "フォルダとファイル名に分けられません",
                });
            };
            (dir, name, true, None)
        }
        (None, Some(dir)) => {
            check_path_form(dir)?;
            (dir.clone(), CONFIG_FILE_NAME.to_string(), false, None)
        }
        (None, None) => {
            let place = default_place(&program_data().map_err(PlaceError::ProgramDataUnavailable)?);
            (
                place.clone(),
                CONFIG_FILE_NAME.to_string(),
                false,
                Some(place),
            )
        }
    };

    let dir = check_dir(ops, &config_dir)?;
    let text = read_checked_file(ops, &dir, &config_dir, &config_name)?;
    drop(dir);
    let config_path = config_dir.join(&config_name);
    if text.is_none() && required {
        return Err(PlaceError::FileMissing { path: config_path });
    }
    let config = Config::from_file_text(
        cli,
        text.as_deref().map(|raw| (raw, config_path.as_path())),
        default_data_dir.as_deref(),
    )?;

    // 3. データのフォルダ（設定ファイルのフォルダと同じなら確かめ済み）。
    if !paths_match(&config.data_dir, &config_dir) {
        check_path_form(&config.data_dir)?;
        drop(check_dir(ops, &config.data_dir)?);
    }
    Ok(config)
}

/// 置き場のフォルダだけを確かめる（サービスがログを開く前。中身は読まない）。
pub fn check_place_dir<O: PlaceOps>(ops: &O, dir: &Path) -> Result<(), PlaceError> {
    check_dir(ops, dir).map(drop)
}

/// 実行ファイルの入口: `protection` に従って設定を読む（[`Protection::Skipped`] は
/// [`Config::load`]）。
pub fn load(cli: &CliArgs, protection: Protection) -> Result<Config, PlaceError> {
    match protection {
        Protection::Skipped => Ok(Config::load(cli)?),
        Protection::Required => load_required(cli),
    }
}

#[cfg(windows)]
fn load_required(cli: &CliArgs) -> Result<Config, PlaceError> {
    load_protected(&win::WindowsPlaceOps, cli, win::program_data)
}

#[cfg(not(windows))]
fn load_required(_cli: &CliArgs) -> Result<Config, PlaceError> {
    Err(PlaceError::UnsupportedPlatform)
}

/// Windows の実装（本番）。
#[cfg(windows)]
pub mod win {
    use std::path::{Path, PathBuf};

    use banto_safe_root::acl::{
        pin_dir, pin_dir_read_only, FileSecurity, PinnedDir, PinnedFile, Recurse,
        ADMINISTRATORS_SID, SYSTEM_SID, TRUSTED_INSTALLER_SID,
    };
    use banto_safe_root::guard::paths_match;
    use banto_safe_root::{DirAccess, SafeRootError};

    use super::{exposure_text, OpenError, PlaceOps, CONFIG_FILE_NAME, PRODUCT_DIR};

    /// 本番の操作（`banto_safe_root::acl` の部品）。読むだけなので、フォルダは読み取り専用の
    /// pin で開く。
    pub struct WindowsPlaceOps;

    /// `ERROR_SHARING_VIOLATION`。
    const ERROR_SHARING_VIOLATION: i32 = 32;

    fn open_error(error: SafeRootError) -> OpenError {
        match error {
            SafeRootError::Io {
                os_error: Some(ERROR_SHARING_VIOLATION),
                ..
            } => OpenError::InUse,
            SafeRootError::Io {
                kind: std::io::ErrorKind::PermissionDenied,
                ..
            } => OpenError::Denied,
            other => OpenError::Other(other.to_string()),
        }
    }

    impl PlaceOps for WindowsPlaceOps {
        type Dir = PinnedDir;
        type File = PinnedFile;

        fn pin_dir(&self, dir: &Path) -> Result<Option<PinnedDir>, OpenError> {
            pin_dir_read_only(dir).map_err(open_error)
        }

        fn dir_final_path(&self, dir: &PinnedDir) -> PathBuf {
            dir.final_path().to_path_buf()
        }

        fn dir_security(&self, dir: &PinnedDir) -> Result<FileSecurity, String> {
            dir.security().map_err(|err| err.to_string())
        }

        fn open_child_file(
            &self,
            dir: &PinnedDir,
            name: &str,
        ) -> Result<Option<PinnedFile>, OpenError> {
            dir.open_child_file(name).map_err(open_error)
        }

        fn file_final_path(&self, file: &PinnedFile) -> PathBuf {
            file.final_path().to_path_buf()
        }

        fn file_security(&self, file: &PinnedFile) -> FileSecurity {
            file.security().clone()
        }

        fn read(&self, file: &mut PinnedFile, max_len: usize) -> Result<Vec<u8>, String> {
            file.read_to_end(max_len).map_err(|err| err.to_string())
        }
    }

    /// 既知のフォルダの ProgramData（環境変数 `ProgramData` は読まない）。
    pub fn program_data() -> Result<PathBuf, String> {
        use banto_safe_root::guard::MachineEnvironment;
        banto_safe_root::guard::win::RegistryMachineEnvironment.program_data()
    }

    /// [`prepare_place`] が書き直してよい今の所有者か（SYSTEM・Administrators・
    /// TrustedInstaller・昇格した本人）。純関数。
    pub fn owner_may_be_taken_over(owner: &str, current_user: Option<&str>) -> bool {
        owner == SYSTEM_SID
            || owner == ADMINISTRATORS_SID
            || owner == TRUSTED_INSTALLER_SID
            || current_user == Some(owner)
    }

    /// 既定の置き場を作る・直す（モジュール doc「置き場を作る・直す」）。昇格した管理者の
    /// プロセスから呼ぶ。成功なら利用者に出す行、断ったら理由の行。
    pub fn prepare_place() -> Result<Vec<String>, Vec<String>> {
        let program_data =
            program_data().map_err(|err| vec![format!("ProgramData の場所を取れません: {err}")])?;
        prepare_place_in(&program_data)
    }

    /// [`prepare_place`] の本体（`program_data` の下の [`PRODUCT_DIR`]。試験は一時のフォルダ）。
    pub fn prepare_place_in(program_data: &Path) -> Result<Vec<String>, Vec<String>> {
        let place = program_data.join(PRODUCT_DIR);
        let fail = |message: String| vec![message];
        let parent = pin_dir(program_data)
            .map_err(|err| fail(format!("{} を開けません: {err}", program_data.display())))?
            .ok_or_else(|| fail(format!("{} がありません", program_data.display())))?;
        if !paths_match(parent.final_path(), program_data) {
            return Err(fail(format!(
                "{} の本当の場所（{}）が期待と違います。何も変えていません",
                program_data.display(),
                parent.final_path().display()
            )));
        }
        let access = DirAccess::service_only();
        let mut lines = Vec::new();
        let dir = match parent
            .create_child_dir(PRODUCT_DIR, Some(&access))
            .map_err(|err| fail(format!("{} を作れません: {err}", place.display())))?
        {
            Some(dir) => {
                // 作るのと同時に DACL は付くが、所有者は作った本人になりうる（「作成者を所有者に」の
                // PC）ので、所有者 Administrators をこのハンドルで書き直す（サイドカーの試験と同じ）。
                dir.reset_acl(&access, Recurse::ObjectOnly).map_err(|err| {
                    fail(format!(
                        "{} の所有者を書き直せません: {err}",
                        place.display()
                    ))
                })?;
                lines.push(format!(
                    "置き場 {} を SYSTEM と Administrators だけが開ける形で作りました",
                    place.display()
                ));
                dir
            }
            None => {
                let dir = parent
                    .open_child_dir(PRODUCT_DIR)
                    .map_err(|err| fail(format!("{} を開けません: {err}", place.display())))?
                    .ok_or_else(|| fail(format!("{} を開けません", place.display())))?;
                let info = dir.info();
                if info.is_reparse_point || !info.is_dir {
                    return Err(fail(format!(
                        "{} がフォルダではないかジャンクションなどです。何も変えていません",
                        place.display()
                    )));
                }
                let me = banto_safe_root::acl::current_user_sid().ok();
                if !owner_may_be_taken_over(&info.owner, me.as_ref().map(|sid| sid.as_str())) {
                    return Err(fail(format!(
                        "{} の所有者（{}）が SYSTEM・Administrators・あなたではありません。一般の利用者が\
                         先に作った可能性があるので、何も変えていません（中を確かめて消してから、もう一度\
                         実行します）",
                        place.display(),
                        info.owner
                    )));
                }
                dir.reset_acl(&access, Recurse::ObjectOnly).map_err(|err| {
                    fail(format!(
                        "{} の ACL を書き直せません: {err}",
                        place.display()
                    ))
                })?;
                lines.push(format!(
                    "置き場 {} を SYSTEM と Administrators だけが開ける形に整えました",
                    place.display()
                ));
                dir
            }
        };
        if let Some(file) = dir
            .open_child_file_for_update(CONFIG_FILE_NAME)
            .map_err(|err| fail(format!("設定ファイル {CONFIG_FILE_NAME} を開けません（ほかのプログラムが開いていれば閉じます）: {err}")))?
        {
            let security = file.security();
            if security.is_reparse_point || security.is_dir || security.links > 1 {
                return Err(fail(format!(
                    "設定ファイル {} がリンク・フォルダ・ハードリンクです。書き直していません",
                    place.join(CONFIG_FILE_NAME).display()
                )));
            }
            file.reset_acl().map_err(|err| {
                let detail = match &err {
                    SafeRootError::Exposed(found) => found
                        .iter()
                        .map(exposure_text)
                        .collect::<Vec<_>>()
                        .join("・"),
                    other => other.to_string(),
                };
                fail(format!("設定ファイルの ACL を書き直せません: {detail}"))
            })?;
            lines.push(format!(
                "設定ファイル {} を SYSTEM と Administrators だけが開ける形に整えました",
                place.join(CONFIG_FILE_NAME).display()
            ));
        }
        Ok(lines)
    }
}

#[cfg(test)]
mod tests;
