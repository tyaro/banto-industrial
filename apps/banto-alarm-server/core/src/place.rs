//! 既定の置き場と、読む前の保護の確かめ（P7a、設計 §6「P7a で決めたこと」）。
//!
//! 設定ファイル `banto-alarm-server.toml` には Hub の API キー（`[hub].api_key`）が平文で入り、
//! データのフォルダの `identity.json` にはアプリの秘密、SQLite には監査と警報の履歴が入る。そこで Hub の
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
//! 4. 1 と 3 で確かめたフォルダの中の**機微な子**（下の表）も、握ったフォルダのハンドルを基準に
//!    辿らずに開き、**開いた同じハンドルで** 1・2 と同じ規則（[`handle_problems`]）で確かめる。
//!    無い子は飛ばし、1 つでも保護されていなければ断る（[`PlaceError::UnprotectedChild`]）。
//!    親のフォルダが保護されていても、前からある子の所有者・DACL・ハードリンクは別に残るため
//!    （#1493 の Codex P1・オーナー P2）。
//!
//! ## 使い終えるまで握る（[`PlaceHold`]・[`PlaceGuard`]）
//!
//! 1 と 3 で確かめたフォルダ（設定ファイルのフォルダとデータのフォルダ）のハンドルは閉じずに
//! 返し、実行ファイルは排他のファイルと DB を**使い終えるまで**持つ（コンソール・サービスは
//! 止まるまで、`join-identity` はパスワードを尋ねる前から書き終えるまで、`restore` は戻し
//! 終えるまで）。ハンドルは共有に削除を含めずに開いている（`pin_dir_read_only`）ので、持って
//! いる間は**そのフォルダと祖先**の名前の変更・削除が断られる（NTFS は開いたハンドルのある
//! 木の名前の変更を断る。試験 `a_held_place_and_its_ancestors_cannot_be_renamed_or_removed`）。
//! 確かめた後にハンドルを手放すと、一般の利用者が子を消せるフォルダの中の `--data-dir` は、
//! その間に名前を差し替えられ、保護されていないフォルダの DB に書かされうる（#1493 の Codex
//! P1）。排他のファイルと DB を開く直前には、握ったハンドルの今の本当のパスが開くパスと同じか
//! を確かめ直す（[`PlaceGuard::confirm_data_dir`]。違えば断る）。設定ファイルそのものは読んだら
//! すぐ閉じる（持ち続けると管理者が編集できない。中身は読み終えている）。
//!
//! ## 機微な子（[`sensitive_children`]）
//!
//! | 子 | 種類 | 開く物 |
//! | --- | --- | --- |
//! | `alarm-server.db` | ファイル | `store::open`（API キーの hash・監査・履歴） |
//! | `alarm-server.db-wal`・`-shm` | ファイル | SQLite（WAL） |
//! | `alarm-server.db-journal` | ファイル | SQLite（ロールバックの journal。WAL でない開き方で残った物） |
//! | `identity.json` | ファイル | 共通認証のアプリ資格（DB の控えには含めない） |
//! | `alarm-server.lock` | ファイル | 二重起動の診断ファイル（`lock`、パスで書く） |
//! | `backups\`（中のすべて） | 木 | `restore`（`backups\alarm-server.db\` の予約・`pre-restore-*` の控え）・`backup`（同じフォルダの控え）・`set-aside-db`（`backups\set-aside-<時刻>\` へ退避した DB。[`crate::update`]） |
//! | `logs\`（中のすべて） | 木 | サービスのログ（`logs\banto-alarm-server-service.log`） |
//! | `tls\`（中のすべて） | 木 | 待ち受けの TLS の鍵 `alarm-server.key` と証明書 `alarm-server.crt`（P7b-2、[`tls`]） |
//!
//! 確かめは属性と記述子だけを読む開き方（[`PlaceOps::open_child`]、共有は読み書き）なので、
//! 動いているサービスの DB・ログと両立する。木は [`MAX_TREE_DEPTH`] 段まで。
//!
//! **SQLite の `-wal`・`-shm`・`-journal`**: 開く前に在る物は上で確かめる。開いた後に SQLite が
//! 作る物は、確かめた（SYSTEM・Administrators だけの、継承する ACE の）フォルダの中にパスで
//! 作られるので継承の ACL で守られ、作れるのも SYSTEM・Administrators だけ（一般の利用者は
//! 先回りして名前を置けない）。次の起動でまた確かめる。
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
//! Administrators を書き直す（一般の利用者が先に作った置き場は乗っ取らずに断る）。中の
//! 設定ファイルと機微な子（上の表。木は中のすべて）にも、**同じ規則**（[`win::fix_refusal`]）で
//! 同じ形（ファイル用・フォルダ用）を書く（管理者がメモ帳で編集すると所有者がその管理者になり、
//! 起動の確かめで断られるため。サイドカーの `prepare-sink-config` と同じ）。書く前に全部を
//! 開いて確かめ、リンク・ハードリンク・種類の違う物・所有者が SYSTEM・Administrators・
//! TrustedInstaller・昇格した本人以外の物が 1 つでもあれば、**何も書かずに**断る。使用中
//! （警報サーバーが動いている）も断る。書いた後はハンドルを閉じ、読む側と同じ確かめ
//! （[`check_place`]）に通ってから「整えました」と言う。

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

/// 置き場の中の、バックアップ・復元の子のフォルダ（banto の `BackupService` が
/// `backups\alarm-server.db\` に復元の予約と `pre-restore-*` の控えを置く）。
pub const BACKUPS_DIR: &str = "backups";

/// 機微な子の木（[`ChildKind::Tree`]）を確かめる・直す深さの上限（これより深い物があれば断る）。
pub const MAX_TREE_DEPTH: usize = 4;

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
    /// フォルダのハンドルを基準に、名前 1 要素の子を辿らずに、**属性と記述子を読むためだけに**
    /// 開く（無ければ `Ok(None)`）。種類を問わず（ファイルでもフォルダでもリンクでも）そのものを
    /// 開き、返すのはフォルダと同じ型（[`PlaceOps::dir_final_path`]・[`PlaceOps::dir_security`]・
    /// フォルダなら中の子をさらに開ける）。中身は読まない。共有は読み書き（削除なし）なので、
    /// 動いている SQLite・ログの書き手と両立する（機微な子の確かめ。モジュール doc）。
    fn open_child(&self, dir: &Self::Dir, name: &str) -> Result<Option<Self::Dir>, OpenError>;
    /// フォルダの中の子の名前（`.`・`..` を除く。並びは名前の順）。
    fn child_names(&self, dir: &Self::Dir) -> Result<Vec<String>, String>;
    /// 握ったハンドルの**今の**本当のパスを問い合わせ直す（[`PlaceOps::dir_final_path`] は開いた
    /// 時点の値でもよい）。[`PlaceHold::confirm`] が使う直前に確かめ直すため。
    fn dir_current_path(&self, dir: &Self::Dir) -> Result<PathBuf, String>;
}

/// 開いたハンドルに期待する種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expect {
    /// フォルダ。
    Dir,
    /// ファイル。
    File,
    /// どちらでもよい（機微な子の木の中）。
    Any,
}

/// 開いたハンドルの本当のパスと記述子が、保護された置き場・子の形か（純関数）。設定ファイル・
/// 置き場・機微な子・サービスのログの**共通の規則**: 本当のパスが期待と同じ、種類が期待どおり、
/// [`exposure`] が空（所有者が SYSTEM・Administrators・TrustedInstaller、それ以外への許可が
/// 無い、null DACL でない、reparse point でない、ファイルならハードリンクでない）。
pub fn handle_problems(
    expected: &Path,
    real: &Path,
    security: &FileSecurity,
    expect: Expect,
) -> Vec<Problem> {
    let mut problems = Vec::new();
    if !paths_match(real, expected) {
        problems.push(Problem::RealPathDiffers(real.to_path_buf()));
    }
    match expect {
        Expect::Dir if !security.is_dir => problems.push(Problem::NotADirectory),
        Expect::File if security.is_dir => problems.push(Problem::IsADirectory),
        _ => {}
    }
    problems.extend(exposure(security).into_iter().map(Problem::Exposure));
    problems
}

/// 機微な子の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildKind {
    /// ファイル 1 つ。
    File,
    /// フォルダと、中のすべて（[`MAX_TREE_DEPTH`] まで）。
    Tree,
}

/// 置き場として確かめるフォルダ（設定ファイルのフォルダ・データのフォルダ）の中の、警報
/// サーバーが開く機微な子（モジュール doc「機微な子」の表）。無い子は飛ばす。
pub fn sensitive_children() -> Vec<(String, ChildKind)> {
    let db = crate::store::DB_FILE_NAME;
    vec![
        (db.to_string(), ChildKind::File),
        (format!("{db}-wal"), ChildKind::File),
        (format!("{db}-shm"), ChildKind::File),
        (format!("{db}-journal"), ChildKind::File),
        (crate::lock::LOCK_FILE_NAME.to_string(), ChildKind::File),
        (crate::join::FILE.to_string(), ChildKind::File),
        (BACKUPS_DIR.to_string(), ChildKind::Tree),
        (LOGS_DIR.to_string(), ChildKind::Tree),
        (crate::tls_identity::TLS_DIR.to_string(), ChildKind::Tree),
    ]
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
    #[error("置き場の中の {path} が保護されていません")]
    UnprotectedChild {
        path: PathBuf,
        problems: Vec<Problem>,
    },
    #[error("TLS の {path} が保護されていません")]
    UnprotectedTls {
        path: PathBuf,
        problems: Vec<Problem>,
    },
    #[error("TLS の {path} がありません")]
    TlsMissing { path: PathBuf },
    #[error("確かめたフォルダ {path} が今は {real} にあります（名前が差し替えられました）")]
    Moved { path: PathBuf, real: PathBuf },
    #[error("{path} は確かめて握ったフォルダではありません")]
    NotHeld { path: PathBuf },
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
            Self::UnprotectedChild { problems, .. } => {
                lines.extend(problems.iter().map(|p| format!("  - {}", p.text())));
                lines.push(format!(
                    "置き場の中の DB・ログ・バックアップ・TLS の鍵も SYSTEM と Administrators だけが開ける形でなければ\
                     起動しません。既定の置き場なら、警報サーバーを止めてから管理者の PowerShell で \
                     `{PREPARE_COMMAND}` を実行して整えます（リンク・ハードリンク・一般の利用者が所有する物は\
                     直さずに断るので、中を確かめて取り除きます）"
                ));
                if problems.iter().any(Problem::may_have_leaked) {
                    lines.push(
                        "ほかの利用者が DB・ログ・バックアップなどを読み書きできた可能性があります。\
                         履歴・監査を確認してください。identity.json なら Hub でアプリの秘密を作り直し、\
                         `join-identity` で参加し直してください（TLS の鍵なら `prepare-tls --replace` で作り直し、SCADA の固定を新しい\
                         指紋に更新します）"
                            .to_string(),
                    );
                }
            }
            Self::UnprotectedTls { problems, .. } => {
                lines.extend(problems.iter().map(|p| format!("  - {}", p.text())));
                lines.push(format!(
                    "TLS の鍵と証明書は、ファイルとそのフォルダが SYSTEM と Administrators だけが開ける形で\
                     なければ使いません。置き場の tls なら管理者の PowerShell で `{PREPARE_COMMAND}` を実行して\
                     整えます（管理者の PEM ならそのフォルダとファイルの ACL を直します）"
                ));
                if problems.iter().any(Problem::may_have_leaked) {
                    lines.push(format!(
                        "ほかの利用者が秘密鍵を読めた可能性があります。`{}` で作り直すか管理者の PEM を\
                         作り直し、SCADA の固定を新しい指紋に更新してください",
                        tls::PREPARE_TLS_REPLACE
                    ));
                }
            }
            Self::TlsMissing { .. } => lines.push(format!(
                "置き場の TLS の鍵と証明書は、管理者の PowerShell で `{}` で作ります（設定の [tls] で\
                 指したなら、そのファイルを置きます）",
                tls::PREPARE_TLS_COMMAND
            )),
            Self::DirMissing { .. } | Self::FileMissing { .. } => lines.push(format!(
                "既定の置き場は管理者の PowerShell で `banto-alarm-server install`（サービスの登録と一緒）か \
                 `{PREPARE_COMMAND}` で作ります"
            )),
            Self::Moved { .. } | Self::NotHeld { .. } => lines.push(
                "確かめた後にフォルダが差し替えられたか、確かめていないフォルダを開こうとしました。DB には                 触れていません。置き場は一般の利用者が名前を変えられない場所（既定の置き場）に置きます"
                    .to_string(),
            ),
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

/// 確かめた置き場の握り（モジュール doc「使い終えるまで握る」）。設定ファイルのフォルダと
/// データのフォルダを、確かめたときの**共有の削除なしの**ハンドルのまま持つ。持っている間は
/// そのフォルダと祖先の名前の変更・削除が断られる（Windows。試験
/// `a_held_place_and_its_ancestors_cannot_be_renamed_or_removed`）。drop で手放す。
pub struct PlaceHold<D> {
    /// （確かめたパス、確かめたフォルダ）。
    dirs: Vec<(PathBuf, CheckedDir<D>)>,
}

impl<D> std::fmt::Debug for PlaceHold<D> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaceHold")
            .field("held", &self.held_paths())
            .finish()
    }
}

impl<D> PlaceHold<D> {
    /// 握っているフォルダのパス（確かめたときのパス）。
    pub fn held_paths(&self) -> Vec<&Path> {
        self.dirs.iter().map(|(path, _)| path.as_path()).collect()
    }

    /// `path` を開く直前に、それが握ったフォルダで、握ったハンドルの**今の**本当のパスが
    /// 確かめたときと同じ場所かを確かめ直す（違えば断る）。
    pub fn confirm<O: PlaceOps<Dir = D>>(&self, ops: &O, path: &Path) -> Result<(), PlaceError> {
        let Some((_, dir)) = self.dirs.iter().find(|(held, _)| paths_match(held, path)) else {
            return Err(PlaceError::NotHeld {
                path: path.to_path_buf(),
            });
        };
        let now = ops
            .dir_current_path(&dir.handle)
            .map_err(|reason| PlaceError::Unverifiable {
                path: path.to_path_buf(),
                reason,
            })?;
        if !paths_match(&now, &dir.real) || !paths_match(&now, path) {
            return Err(PlaceError::Moved {
                path: path.to_path_buf(),
                real: now,
            });
        }
        Ok(())
    }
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
    let security = ops
        .dir_security(&handle)
        .map_err(|reason| PlaceError::Unverifiable {
            path: dir.to_path_buf(),
            reason,
        })?;
    let problems = handle_problems(dir, &real, &security, Expect::Dir);
    if !problems.is_empty() {
        return Err(PlaceError::Unprotected {
            path: dir.to_path_buf(),
            problems,
        });
    }
    Ok(CheckedDir { handle, real })
}

/// 確かめたフォルダの中のファイルを辿らずに開き、開いた同じハンドルで確かめてから読む
/// （「確かめること」の 2。設定ファイルと TLS の PEM）。無ければ `Ok(None)`。保護されて
/// いなければ `unprotected` で包んで断る（中身は読まない）。
fn read_checked_bytes<O: PlaceOps>(
    ops: &O,
    dir: &CheckedDir<O::Dir>,
    dir_path: &Path,
    name: &str,
    max_len: usize,
    unprotected: fn(PathBuf, Vec<Problem>) -> PlaceError,
) -> Result<Option<Vec<u8>>, PlaceError> {
    let path = dir_path.join(name);
    let mut file = match ops.open_child_file(&dir.handle, name) {
        Ok(Some(file)) => file,
        Ok(None) => return Ok(None),
        Err(OpenError::InUse) => return Err(PlaceError::FileInUse { path }),
        Err(error) => return Err(open_error(&path, error)),
    };
    let real = ops.file_final_path(&file);
    let security = ops.file_security(&file);
    let problems = handle_problems(&dir.real.join(name), &real, &security, Expect::File);
    if !problems.is_empty() {
        return Err(unprotected(path, problems));
    }
    // 確かめたハンドルのまま読み、読んだらすぐ閉じる（持ち続けると管理者が編集できない）。
    let read = ops.read(&mut file, max_len);
    drop(file);
    read.map(Some)
        .map_err(|reason| PlaceError::Unverifiable { path, reason })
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
    let Some(bytes) = read_checked_bytes(
        ops,
        dir,
        dir_path,
        name,
        MAX_CONFIG_BYTES,
        |path, problems| PlaceError::Unprotected { path, problems },
    )?
    else {
        return Ok(None);
    };
    let text = String::from_utf8(bytes).map_err(|_| ConfigError::Parse {
        path,
        message: "UTF-8 ではありません".to_string(),
    })?;
    Ok(Some(text))
}

/// 確かめたフォルダの中の機微な子を確かめる（モジュール doc「機微な子」）。中身は読まない。
fn check_children<O: PlaceOps>(
    ops: &O,
    dir: &CheckedDir<O::Dir>,
    dir_path: &Path,
) -> Result<(), PlaceError> {
    for (name, kind) in sensitive_children() {
        let expect = match kind {
            ChildKind::File => Expect::File,
            ChildKind::Tree => Expect::Dir,
        };
        check_child(ops, &dir.handle, &dir.real, dir_path, &name, expect, 0)?;
    }
    Ok(())
}

/// 子 1 つを開いたハンドルで確かめ、フォルダなら中も確かめる（無ければ何もしない）。
fn check_child<O: PlaceOps>(
    ops: &O,
    parent: &O::Dir,
    parent_real: &Path,
    parent_path: &Path,
    name: &str,
    expect: Expect,
    depth: usize,
) -> Result<(), PlaceError> {
    let path = parent_path.join(name);
    let handle = match ops.open_child(parent, name) {
        Ok(Some(handle)) => handle,
        Ok(None) => return Ok(()),
        Err(error) => return Err(open_error(&path, error)),
    };
    let real = ops.dir_final_path(&handle);
    let security = ops
        .dir_security(&handle)
        .map_err(|reason| PlaceError::Unverifiable {
            path: path.clone(),
            reason,
        })?;
    let expected = parent_real.join(name);
    let problems = handle_problems(&expected, &real, &security, expect);
    if !problems.is_empty() {
        return Err(PlaceError::UnprotectedChild { path, problems });
    }
    if security.is_dir {
        if depth >= MAX_TREE_DEPTH {
            return Err(PlaceError::Unverifiable {
                path,
                reason: format!("フォルダが {MAX_TREE_DEPTH} 段より深く入れ子になっています"),
            });
        }
        let names = ops
            .child_names(&handle)
            .map_err(|reason| PlaceError::Unverifiable {
                path: path.clone(),
                reason,
            })?;
        for child in names {
            check_child(
                ops,
                &handle,
                &expected,
                &path,
                &child,
                Expect::Any,
                depth + 1,
            )?;
        }
    }
    Ok(())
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

/// 設定ファイルの場所（フォルダ・名前・無ければ断るか・既定のデータのフォルダ）。
type ConfigLocation = (PathBuf, String, bool, Option<PathBuf>);

/// コマンドラインの指定から設定ファイルの場所を決める（モジュール doc「どこを読むか」）。
fn config_location(
    cli: &CliArgs,
    program_data: impl FnOnce() -> Result<PathBuf, String>,
) -> Result<ConfigLocation, PlaceError> {
    Ok(match (&cli.config, &cli.data_dir) {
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
    })
}

/// 置き場のフォルダ（設定ファイルのフォルダ。`--config` ならその親、`--data-dir` ならその
/// フォルダ、どちらも無ければ既定の置き場）。TLS の `tls\` はここに置く（[`tls`]）。
pub fn place_dir(
    cli: &CliArgs,
    program_data: impl FnOnce() -> Result<PathBuf, String>,
) -> Result<PathBuf, PlaceError> {
    config_location(cli, program_data).map(|(dir, ..)| dir)
}

/// 保護を確かめてから設定を読む（モジュール doc「どこを読むか」「確かめること」）。
/// `program_data` は既定の置き場を使うときだけ要る。確かめたフォルダは握ったまま返す
/// （[`PlaceHold`]。呼ぶ側は DB を使い終えるまで持つ）。
pub fn load_protected<O: PlaceOps>(
    ops: &O,
    cli: &CliArgs,
    program_data: impl FnOnce() -> Result<PathBuf, String>,
) -> Result<(Config, PlaceHold<O::Dir>), PlaceError> {
    let (config_dir, config_name, required, default_data_dir) = config_location(cli, program_data)?;
    let dir = check_dir(ops, &config_dir)?;
    check_children(ops, &dir, &config_dir)?;
    let text = read_checked_file(ops, &dir, &config_dir, &config_name)?;
    let mut hold = PlaceHold {
        dirs: vec![(config_dir.clone(), dir)],
    };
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
        let data = check_dir(ops, &config.data_dir)?;
        check_children(ops, &data, &config.data_dir)?;
        hold.dirs.push((config.data_dir.clone(), data));
    }
    Ok((config, hold))
}

/// 置き場のフォルダと、中の設定ファイル・機微な子をすべて確かめる（中身は読まない）。サービスが
/// ログを開く前と、`prepare-place` が整えた後の確かめ（「保護された」と報告する前）に使う。
pub fn check_place<O: PlaceOps>(ops: &O, dir: &Path) -> Result<(), PlaceError> {
    let checked = check_dir(ops, dir)?;
    check_children(ops, &checked, dir)?;
    check_child(
        ops,
        &checked.handle,
        &checked.real,
        dir,
        CONFIG_FILE_NAME,
        Expect::File,
        0,
    )
    .map_err(|err| match err {
        // 設定ファイルは「置き場の中の子」ではなく設定ファイルとして案内する。
        PlaceError::UnprotectedChild { path, problems } => {
            PlaceError::Unprotected { path, problems }
        }
        other => other,
    })
}

/// 確かめた置き場の握り（[`load`] が設定と一緒に返す）。実行ファイルは、排他のファイルと DB を
/// 使い終えるまで（コンソール・サービスは止まるまで、`join-identity` は書き終えるまで、
/// `restore` は戻し終えるまで）これを持ち、開く直前に [`PlaceGuard::confirm_data_dir`] を呼ぶ。
#[must_use = "DB を使い終えるまで持つ（手放すとフォルダの名前を差し替えられる）"]
pub struct PlaceGuard {
    data_dir: PathBuf,
    hold: Hold,
}

enum Hold {
    /// 確かめていない（[`Protection::Skipped`]）。
    Skipped,
    #[cfg(windows)]
    Held(PlaceHold<banto_safe_root::acl::PinnedDir>),
}

impl PlaceGuard {
    /// データのフォルダを開く直前の確かめ直し（[`PlaceHold::confirm`]）。確かめを外したとき
    /// （[`Protection::Skipped`]）は何もしない。
    pub fn confirm_data_dir(&self) -> Result<(), PlaceError> {
        match &self.hold {
            Hold::Skipped => Ok(()),
            #[cfg(windows)]
            Hold::Held(hold) => hold.confirm(&win::WindowsPlaceOps, &self.data_dir),
        }
    }

    /// 握っているフォルダのパス（確かめを外したときは空）。
    pub fn held_paths(&self) -> Vec<&Path> {
        match &self.hold {
            Hold::Skipped => Vec::new(),
            #[cfg(windows)]
            Hold::Held(hold) => hold.held_paths(),
        }
    }
}

/// 実行ファイルの入口: `protection` に従って設定を読む（[`Protection::Skipped`] は
/// [`Config::load`]）。
pub fn load(cli: &CliArgs, protection: Protection) -> Result<(Config, PlaceGuard), PlaceError> {
    match protection {
        Protection::Skipped => {
            let config = Config::load(cli)?;
            let guard = PlaceGuard {
                data_dir: config.data_dir.clone(),
                hold: Hold::Skipped,
            };
            Ok((config, guard))
        }
        Protection::Required => load_required(cli),
    }
}

#[cfg(windows)]
fn load_required(cli: &CliArgs) -> Result<(Config, PlaceGuard), PlaceError> {
    let (config, hold) = load_protected(&win::WindowsPlaceOps, cli, win::program_data)?;
    let guard = PlaceGuard {
        data_dir: config.data_dir.clone(),
        hold: Hold::Held(hold),
    };
    Ok((config, guard))
}

#[cfg(not(windows))]
fn load_required(_cli: &CliArgs) -> Result<(Config, PlaceGuard), PlaceError> {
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

    use super::{
        exposure_text, sensitive_children, ChildKind, OpenError, PlaceOps, CONFIG_FILE_NAME,
        MAX_TREE_DEPTH, PRODUCT_DIR,
    };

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

    /// フォルダの中の子の名前（`.`・`..` を除き、名前の順）。握ったフォルダの本当のパスで
    /// 列挙する（名前だけを使い、開くのは握ったハンドルを基準に辿らずに）。
    fn list_names(dir: &PinnedDir) -> Result<Vec<String>, String> {
        let mut names = Vec::new();
        let entries = std::fs::read_dir(dir.final_path())
            .map_err(|err| format!("中を一覧にできません: {err}"))?;
        for entry in entries {
            let entry = entry.map_err(|err| format!("中を一覧にできません: {err}"))?;
            let name = entry.file_name();
            let name = name
                .to_str()
                .ok_or_else(|| format!("名前を読めない子があります（{name:?}）"))?;
            names.push(name.to_string());
        }
        names.sort();
        Ok(names)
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

        // 読み取り専用の pin（`READ_CONTROL | FILE_READ_ATTRIBUTES | FILE_LIST_DIRECTORY`、
        // 共有は読み書き・削除なし、`FILE_OPEN_REPARSE_POINT`）は種類を問わずそのものを開く。
        fn open_child(&self, dir: &PinnedDir, name: &str) -> Result<Option<PinnedDir>, OpenError> {
            dir.open_child_dir_read_only(name).map_err(open_error)
        }

        fn child_names(&self, dir: &PinnedDir) -> Result<Vec<String>, String> {
            list_names(dir)
        }

        fn dir_current_path(&self, dir: &PinnedDir) -> Result<PathBuf, String> {
            dir.current_final_path().map_err(|err| err.to_string())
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

    /// 置き場・中の子に期待する種類（[`fix_refusal`] の入力）。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum FixKind {
        /// フォルダ（置き場・木の根）。
        Dir,
        /// ファイル（設定ファイル・DB など）。
        File,
        /// どちらでもよい（木の中）。
        Any,
    }

    /// [`prepare_place`] がこの物の所有者と DACL を書き直してよいか（純関数）。断るなら理由。
    /// 設定ファイル・置き場・機微な子に**同じ規則**: リンク（reparse point）・ハードリンク・
    /// 種類の違う物、今の所有者が SYSTEM・Administrators・TrustedInstaller・昇格した本人以外の
    /// 物は、何も変えずに断る（一般の利用者が作った物を乗っ取って「保護された」と言わない）。
    pub fn fix_refusal(
        kind: FixKind,
        security: &FileSecurity,
        current_user: Option<&str>,
    ) -> Option<String> {
        if security.is_reparse_point {
            return Some("ジャンクション・シンボリックリンクなど（reparse point）です".to_string());
        }
        match kind {
            FixKind::Dir if !security.is_dir => {
                return Some("フォルダではありません".to_string());
            }
            FixKind::File if security.is_dir => {
                return Some("ファイルではなくフォルダです".to_string());
            }
            _ => {}
        }
        if !security.is_dir && security.links > 1 {
            return Some(exposure_text(&banto_safe_root::acl::Exposure::HardLinked(
                security.links,
            )));
        }
        let owner = security.dacl.owner.as_str();
        if !owner_may_be_taken_over(owner, current_user) {
            return Some(format!(
                "所有者（{owner}）が SYSTEM・Administrators・あなたではありません（一般の利用者が作った\
                 可能性があります）"
            ));
        }
        None
    }

    /// 書き直す子 1 つ（全部を確かめ終えるまでハンドルを持ち続け、その間はほかの誰も消す・
    /// 名前を変える・書き込みに開くことができない）。
    enum Target {
        Dir(PinnedDir, PathBuf),
        File(PinnedFile, PathBuf),
    }

    /// 書き直す前の確かめの結果。
    #[derive(Default)]
    struct Plan {
        targets: Vec<Target>,
        refusals: Vec<String>,
    }

    fn sharing_hint(err: &SafeRootError) -> &'static str {
        match err {
            SafeRootError::Io {
                os_error: Some(ERROR_SHARING_VIOLATION),
                ..
            } => "（使用中です。警報サーバーのサービスを止めてから、もう一度実行します）",
            _ => "",
        }
    }

    /// `parent` の中のファイル `name` を、記述子を書くために開いて確かめ、計画に足す（無ければ
    /// 何もしない）。
    fn plan_file(
        parent: &PinnedDir,
        path: &Path,
        name: &str,
        kind: FixKind,
        me: Option<&str>,
        plan: &mut Plan,
    ) {
        match parent.open_child_file_for_update(name) {
            Ok(None) => {}
            Ok(Some(file)) => match fix_refusal(kind, file.security(), me) {
                Some(reason) => plan.refusals.push(format!("{}: {reason}", path.display())),
                None => plan.targets.push(Target::File(file, path.to_path_buf())),
            },
            Err(err) => {
                let hint = sharing_hint(&err);
                plan.refusals
                    .push(format!("{} を開けません: {err}{hint}", path.display()));
            }
        }
    }

    /// `parent` の中の `name` を木として確かめ、計画に足す（無ければ何もしない）。フォルダなら
    /// 中のすべてを [`MAX_TREE_DEPTH`] まで、ファイルなら [`plan_file`] と同じ。
    fn plan_tree(
        parent: &PinnedDir,
        path: &Path,
        name: &str,
        kind: FixKind,
        me: Option<&str>,
        depth: usize,
        plan: &mut Plan,
    ) {
        let dir = match parent.open_child_dir(name) {
            Ok(None) => return,
            Ok(Some(dir)) => dir,
            Err(err) => {
                let hint = sharing_hint(&err);
                plan.refusals
                    .push(format!("{} を開けません: {err}{hint}", path.display()));
                return;
            }
        };
        let info = dir.info();
        if !info.is_dir && !info.is_reparse_point {
            // ファイル: 記述子を書くための開き方で開き直して確かめる。
            drop(dir);
            plan_file(parent, path, name, kind, me, plan);
            return;
        }
        let security = match dir.security() {
            Ok(security) => security,
            Err(err) => {
                plan.refusals
                    .push(format!("{} を確かめられません: {err}", path.display()));
                return;
            }
        };
        if let Some(reason) = fix_refusal(kind, &security, me) {
            plan.refusals.push(format!("{}: {reason}", path.display()));
            return;
        }
        if depth >= MAX_TREE_DEPTH {
            plan.refusals.push(format!(
                "{}: フォルダが {MAX_TREE_DEPTH} 段より深く入れ子になっています",
                path.display()
            ));
            return;
        }
        match list_names(&dir) {
            Ok(names) => {
                for child in names {
                    plan_tree(
                        &dir,
                        &path.join(&child),
                        &child,
                        FixKind::Any,
                        me,
                        depth + 1,
                        plan,
                    );
                }
            }
            Err(reason) => plan.refusals.push(format!("{}: {reason}", path.display())),
        }
        plan.targets.push(Target::Dir(dir, path.to_path_buf()));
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
        let me = banto_safe_root::acl::current_user_sid().ok();
        let me = me.as_ref().map(|sid| sid.as_str());
        let mut lines = Vec::new();
        let (dir, created) = match parent
            .create_child_dir(PRODUCT_DIR, Some(&access))
            .map_err(|err| fail(format!("{} を作れません: {err}", place.display())))?
        {
            Some(dir) => (dir, true),
            None => {
                let dir = parent
                    .open_child_dir(PRODUCT_DIR)
                    .map_err(|err| fail(format!("{} を開けません: {err}", place.display())))?
                    .ok_or_else(|| fail(format!("{} を開けません", place.display())))?;
                let security = dir.security().map_err(|err| {
                    fail(format!("{} を確かめられません: {err}", place.display()))
                })?;
                if let Some(reason) = fix_refusal(FixKind::Dir, &security, me) {
                    return Err(fail(format!(
                        "{}: {reason}。何も変えていません（中を確かめて消してから、もう一度実行します）",
                        place.display()
                    )));
                }
                (dir, false)
            }
        };

        // 中の子（設定ファイル・機微な子）を、何も書かずに全部確かめる。1 つでも直せない物が
        // あれば、置き場も子も何も変えずに断る。
        let mut plan = Plan::default();
        if !created {
            plan_file(
                &dir,
                &place.join(CONFIG_FILE_NAME),
                CONFIG_FILE_NAME,
                FixKind::File,
                me,
                &mut plan,
            );
            for (name, kind) in sensitive_children() {
                let path = place.join(&name);
                match kind {
                    ChildKind::File => plan_file(&dir, &path, &name, FixKind::File, me, &mut plan),
                    ChildKind::Tree => {
                        plan_tree(&dir, &path, &name, FixKind::Dir, me, 0, &mut plan);
                    }
                }
            }
        }
        if !plan.refusals.is_empty() {
            let mut refused = vec![format!(
                "置き場 {} の中に整え直せない物があるので、何も変えていません:",
                place.display()
            )];
            refused.extend(plan.refusals.iter().map(|line| format!("  - {line}")));
            refused.push(
                "リンク・ハードリンク・一般の利用者が所有する物は直しません。中を確かめて取り除いて\
                 から、もう一度実行します"
                    .to_string(),
            );
            return Err(refused);
        }

        // 置き場そのもの（作ったときも、所有者は作った本人になりうる - 「作成者を所有者に」の
        // PC - ので、所有者 Administrators をこのハンドルで書き直す。サイドカーの試験と同じ）。
        dir.reset_acl(&access, Recurse::ObjectOnly).map_err(|err| {
            fail(format!(
                "{} の所有者と ACL を書き直せません: {err}",
                place.display()
            ))
        })?;
        lines.push(if created {
            format!(
                "置き場 {} を SYSTEM と Administrators だけが開ける形で作りました",
                place.display()
            )
        } else {
            format!(
                "置き場 {} を SYSTEM と Administrators だけが開ける形に整えました",
                place.display()
            )
        });
        let mut children = 0usize;
        for target in &plan.targets {
            match target {
                Target::Dir(child, path) => {
                    child
                        .reset_acl(&access, Recurse::ObjectOnly)
                        .map_err(|err| {
                            fail(format!(
                                "{} の所有者と ACL を書き直せません: {err}",
                                path.display()
                            ))
                        })?;
                    children += 1;
                }
                Target::File(file, path) => {
                    file.reset_acl().map_err(|err| {
                        let detail = match &err {
                            SafeRootError::Exposed(found) => found
                                .iter()
                                .map(exposure_text)
                                .collect::<Vec<_>>()
                                .join("・"),
                            other => other.to_string(),
                        };
                        fail(format!(
                            "{} の所有者と ACL を書き直せません: {detail}",
                            path.display()
                        ))
                    })?;
                    if path.file_name().and_then(|n| n.to_str()) == Some(CONFIG_FILE_NAME)
                        && path.parent() == Some(place.as_path())
                    {
                        lines.push(format!(
                            "設定ファイル {} を SYSTEM と Administrators だけが開ける形に整えました",
                            path.display()
                        ));
                    } else {
                        children += 1;
                    }
                }
            }
        }
        if children > 0 {
            lines.push(format!(
                "置き場の中の DB・ログ・バックアップなど {children} 個を SYSTEM と Administrators だけが\
                 開ける形に整えました"
            ));
        }
        // ハンドルを閉じてから、読む側と同じ確かめを通す（通らなければ「保護された」と言わない）。
        drop(plan);
        drop(dir);
        drop(parent);
        super::check_place(&WindowsPlaceOps, &place).map_err(|err| {
            let mut refused = vec![format!(
                "置き場 {} を整えましたが、確かめに通りません（ほかのプロセスが同時に書き換えた\
                 可能性があります）:",
                place.display()
            )];
            refused.extend(err.lines());
            refused
        })?;
        Ok(lines)
    }
}

pub mod tls;

#[cfg(test)]
mod tests;
