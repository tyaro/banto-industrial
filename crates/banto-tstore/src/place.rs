//! 書き手の置き場（#623 PR4）: データファイルを置くフォルダを、**パス**で受けるか、
//! **握ったフォルダ**（[`ManagedDir`]）で受けるか。
//!
//! # なぜ握ったフォルダで受けるか
//!
//! LocalSystem のサービス（ChronoGazer の `run-service`）は、利用者が触れるかもしれない木の
//! 中に日付ファイルを書く。パスのまま開くと、利用者が植えたリンク（ジャンクション・
//! シンボリックリンク・ハードリンク）を辿って木の外へ書きうる。[`DataPlace::Managed`] では:
//!
//! - **列挙**は握ったハンドルの [`ManagedDir::list`]（ファイルで reparse point でないものだけを、
//!   パスでの列挙と同じ名前の規則 [`parse_data_file_info`] で選ぶ）。
//! - **開く**ファイルは本体・`-wal`・`-shm` を [`ManagedDir::pin_sqlite`]（`expected` があれば
//!   [`ManagedDir::pin_sqlite_checked`]）で、無ければ空で作って**削除なしの共有で握り**、握った
//!   まま [`PinnedSqlite::connect`]（握っているときは接続ごとに PERSIST_WAL）で pool を開く。
//!   握りは pool と一緒に [`WritableFile`] に持ち、**pool を閉じ終えた後に**離す
//!   （[`WritableFile::close`]。日付の切り替え・設定の不一致での付け替え・`close`）。握っている
//!   間、その 3 つの名前は他者から変更・削除・リンクへの置き換えができない。
//! - **保持期間の削除**は握ったハンドル基準の [`ManagedDir::remove`]（開いた後のハンドルで
//!   reparse point・フォルダでないことを確かめ直してから消す）。本体に加えて、PERSIST_WAL の
//!   ため閉じた後も残る `-wal`・`-shm` と、在れば `-journal` も消す（[`prune_managed_files_with`]）。
//!   消す代わりに移す形（[`PruneAction::Evacuate`]、#1306 ⑤b）は、`-wal` を本体へ書き戻した
//!   本体 1 つだけを、移した時刻を入れた名前（[`evacuated_name`]）で握った子のフォルダへ
//!   [`ManagedDir::move_no_replace`]（開いた後のハンドルで確かめ、宛先は握ったハンドル基準、
//!   置き換えない）で 1 回の改名で移す。順と途中で止まったときの形は
//!   `DataPlace::evacuate_data_file`（[`PruneAction::Evacuate`] の doc）。
//!
//! # 開き方の違い
//!
//! パスの版（[`DataPlace::Path`]）は今までどおり `schema::connect_writable`（`create_if_missing`・
//! WAL・外部キー）。握った版は [`PinnedSqlite::connect_options`]（同じ 3 つに
//! `journal_size_limit` = 64 MiB を足したもの。PERSIST_WAL で閉じるとき `-wal` を 0 バイトに
//! 切り詰めるため）。ファイルの中身（スキーマ・WAL）は同じで、読み手（`TsReader`・
//! banto-tsquery の読み取り専用の open）はどちらで書いたファイルも同じに読む。
//!
//! # 読み手（#623 PR7）
//!
//! WAL の SQLite は読み取り専用の接続でも `-shm` を書き込みで開き、切り詰めることがある。
//! パスのまま開くと、利用者が `-shm` などを木の外のファイルへのリンクにしていれば、その先へ
//! 書きうる。[`DataPlace::open_readonly`] の Managed は、書き手と同じく本体・`-wal`・`-shm` を
//! 握ってから開く（本体は作らない。[`ManagedDir::pin_existing_sqlite`]）。握った名前は開いた
//! 後のハンドルでリンク数 1・reparse point でないことを確かめているので、ハードリンクや
//! シンボリックリンクにされていれば開かずに断る。握りは [`ReadOnlyFile`] が pool と一緒に持ち、
//! pool を閉じ終えた後に離す。
//!
//! **書き手との重なり**: 握りは読み取りの権利・読み書きの共有（削除なし）なので、書き手が
//! 握って書いている当日のファイルも重ねて握れ、書き手の書き込みも妨げない。読み手・書き手の
//! 接続には PERSIST_WAL を立てるので、どちらが最後に閉じても握った `-wal`・`-shm` を消しに
//! 行かない。
//!
//! **保持期間の削除との重なり（既知の制限）**: 読み手が握っている間（と SQLite が開いている
//! 間）は、その日付の付随・本体を消せない（削除の権利で開けない）。削除は「削除の途中の
//! 失敗」のとおり `Err` で止まり、本体は残る。ChronoGazer の掃除は失敗をログに出してその日の
//! 掃除を済んだことにし、次の掃除（次の日付の変わり目・再起動）でやり直す。読み手は履歴の
//! 読み出しの間（時間の上限つき）しか開かないので、重なるのはまれ。逆に、削除が付随を消した
//! 後・本体を消す前に読み手が握ると、読み手は `-wal`・`-shm` を空で作り直し、削除は本体で
//! 共有違反になって止まる（本体と付随は揃って残る）。
//!
//! # 守れないこと
//!
//! - **握っていない名前**: `-journal`（WAL では使わない。在ればリンクでないかを握る時点で
//!   確かめるだけ）と SQLite の一時ファイル。
//! - **読み手の握り**: 読み手は開いている間だけ握る（[`ReadOnlyFile`]）。Path の読み手
//!   （デスクトップ・Hub・`data.dir` が外のとき）はパスのまま。
//! - **握る前・閉じた後**: 開いていない日付のファイルは握らない（保持期間の削除は消す直前に
//!   開いたハンドルで確かめ直す）。
//! - **書き手を `close` せずに drop したとき**: pool は閉じ終えを待たずに捨てられ、握りも
//!   続けて離れる（`Inner` のフィールドの順。pool が後片付けで接続を閉じるまでの間は、
//!   接続自身のハンドルが名前を守る）。
//! - 残りは [`banto_safe_root::root`] の「守れないこと」と [`PinnedSqlite`] の doc と同じ。
//!
//! # 削除の途中の失敗
//!
//! 1 つの日付ファイルは「`-wal` → `-shm` → `-journal` → 本体」の順に消す。**本体を最後に
//! 消す**ので、付随のファイルのどれかが消せなければ（共有違反・リンクに置き換えられていた
//! など）その時点で `Err` を返し、本体は残る（次の削除でやり直す。本体は列挙の手がかり
//! なので、本体だけ消えて付随が取り残されることはない）。付随を先に消すので、本体の削除が
//! 失敗すると本体だけが残る（`-wal` に未反映の行があれば失われるが、消す対象の日付なので
//! 中身ごと消える予定のもの。PERSIST_WAL で閉じた後の `-wal` は反映済みで 0 バイト）。読み手が
//! 開いている日付は、SQLite が削除なしの共有で開くので消せずに `Err` になる。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use banto_safe_root::root::{EntryKind, ManagedDir};
use banto_safe_root::sqlite::{PinnedSqlite, JOURNAL_SUFFIX, SHM_SUFFIX, WAL_SUFFIX};
use banto_safe_root::DirAccess;
use sqlx::SqlitePool;

use crate::date::LocalDate;
use crate::error::TstoreError;
use crate::files::{
    list_data_files, parse_data_file_info, plan_prune_candidates, DataFileInfo, PruneReport,
};
use crate::schema;

/// 保持期間を過ぎて判定が真になった日付のファイルの片付け方（[`DataPlace::prune_files_checked_as`]、
/// #1306 ⑤b）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PruneAction {
    /// 付随ごと消す（今までどおり）。
    Delete,
    /// 消す代わりに、置き場の子のフォルダ `dir`（名前 1 要素。無ければ作る。Managed は親の記述子を
    /// 継承）へ、移した時刻 `at_ms`（epoch ms）を入れた名前 [`evacuated_name`]
    /// （`<元の名前>.evacuated-<at_ms>`）で**置き換えずに**移す（同じドライブの中の改名。Managed は
    /// 握ったハンドル基準の [`ManagedDir::move_no_replace`]）。
    ///
    /// 移す前に `-wal` の行を本体へ書き戻し（`PRAGMA wal_checkpoint(TRUNCATE)`）、**本体 1 つだけを
    /// 1 回の改名で**移す（長さ 0 の `-wal`・`-shm`・`-journal` は移す前に消す）。退避した本体は
    /// それだけで整合した SQLite で、名前の末尾を外して元の置き場へ戻せば読める。移した時刻は名前に
    /// あるので、退避と時刻が改名 1 回で結び付く（別の印のファイルを置かない。同じ元を再び退避
    /// すれば別の名前になる）。途中で止まったときの形は `DataPlace::evacuate_data_file`。
    ///
    /// 宛先に同じ名前があれば・書き戻しが読み手のせいで busy なら・書き戻せない中身が `-wal` に
    /// 残れば、移さずにログ（標準エラー出力）へ
    /// 出して `kept` に入れ、元は残す（ほかの候補は続ける）。退避の中の掃除は呼ぶ側が持つ。
    Evacuate { dir: String, at_ms: i64 },
}

/// 退避した名前の、元の名前と時刻の区切り（[`evacuated_name`]）。
pub const EVACUATED_INFIX: &str = ".evacuated-";

/// 日付のファイル `name` を `at_ms`（epoch ms。負は 0 に丸める）に退避したときの名前
/// `<name>.evacuated-<at_ms>`（[`PruneAction::Evacuate`]）。
pub fn evacuated_name(name: &str, at_ms: i64) -> String {
    format!("{name}{EVACUATED_INFIX}{}", at_ms.max(0))
}

/// 退避した名前（[`evacuated_name`]）から、元の日付のファイルの名前と退避した時刻を読む。元の名前が
/// 日付のファイルの名前でない・時刻が 10 進の数字だけでなければ `None`（付随の `-wal` などの名前も
/// `None`）。
pub fn parse_evacuated_name(entry: &str) -> Option<(&str, i64)> {
    let (base, ms) = entry.rsplit_once(EVACUATED_INFIX)?;
    if ms.is_empty() || !ms.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    parse_data_file_info(Path::new(""), base)?;
    Some((base, ms.parse().ok()?))
}

/// 試験で、退避の書き戻しの後・改名の前に止める（`DataPlace::evacuate_data_file`）。
#[cfg(test)]
pub(crate) mod test_hook {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    static STOP_AFTER_CHECKPOINT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    /// 置き場 `dir` の退避を、書き戻した後・改名の前に `Err` で止める（`on = false` で戻す）。
    pub(crate) fn stop_after_checkpoint(dir: &Path, on: bool) {
        let mut dirs = STOP_AFTER_CHECKPOINT.lock().unwrap();
        dirs.retain(|d| d != dir);
        if on {
            dirs.push(dir.to_path_buf());
        }
    }

    static BUSY_CHECKPOINT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    /// 置き場 `dir` の退避の書き戻しを、読み手のせいで busy になったことにする（`on = false` で戻す）。
    pub(crate) fn busy_checkpoint(dir: &Path, on: bool) {
        let mut dirs = BUSY_CHECKPOINT.lock().unwrap();
        dirs.retain(|d| d != dir);
        if on {
            dirs.push(dir.to_path_buf());
        }
    }

    pub(super) fn is_busy_checkpoint(dir: &Path) -> bool {
        BUSY_CHECKPOINT.lock().unwrap().iter().any(|d| d == dir)
    }

    pub(super) fn stops_after_checkpoint(dir: &Path) -> bool {
        STOP_AFTER_CHECKPOINT
            .lock()
            .unwrap()
            .iter()
            .any(|d| d == dir)
    }
}

/// 退避のフォルダ（[`PruneAction::Evacuate`]）。
enum EvacuationDir {
    Path(PathBuf),
    Managed(ManagedDir),
}

impl EvacuationDir {
    fn path(&self) -> &Path {
        match self {
            EvacuationDir::Path(path) => path,
            EvacuationDir::Managed(dir) => dir.final_path(),
        }
    }

    fn exists(&self, name: &str) -> std::io::Result<bool> {
        match self {
            EvacuationDir::Path(path) => match std::fs::symlink_metadata(path.join(name)) {
                Ok(_) => Ok(true),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(err) => Err(err),
            },
            EvacuationDir::Managed(dir) => dir
                .exists(name)
                .map_err(|err| std::io::Error::other(err.to_string())),
        }
    }
}

/// 書き手の置き場（モジュールの doc）。`TsWriter::open`（`&Path`）は [`DataPlace::Path`]。
#[derive(Clone, Debug)]
pub enum DataPlace {
    /// パスで開く（デスクトップ・Hub・テスト。今までの挙動）。
    Path(PathBuf),
    /// 握ったフォルダの中で、名前 1 要素ずつ辿らずに扱う（サービス）。
    Managed {
        dir: Arc<ManagedDir>,
        /// 握るファイルとこのフォルダの記述子の形（運用モードの形）。`Some` なら
        /// [`ManagedDir::pin_sqlite_checked`] で握る。`None` は確かめずに握る。
        expected: Option<DirAccess>,
    },
}

impl DataPlace {
    /// 表示用のパス（Managed は握ったハンドルの本当のパス）。開き直すのには使わない。
    pub fn path(&self) -> &Path {
        match self {
            DataPlace::Path(path) => path,
            DataPlace::Managed { dir, .. } => dir.final_path(),
        }
    }

    /// 書き手を開く前の準備。Path はフォルダを作る（今までどおり）。Managed は既に在る
    /// （握れている）ので何もしない。
    pub(crate) fn prepare(&self) -> Result<(), TstoreError> {
        match self {
            // Tiny, one-shot blocking call (directory creation, not the hot
            // append path) - not worth pulling in tokio's `fs` feature for
            // (same reasoning as `files.rs`'s module doc for why that module
            // stays fully synchronous).
            DataPlace::Path(path) => Ok(std::fs::create_dir_all(path)?),
            DataPlace::Managed { .. } => Ok(()),
        }
    }

    /// 認識できるデータファイルを `(date, seq)` の昇順で（[`list_data_files`] と同じ規則）。
    /// Managed は握ったハンドルの一覧から、ファイルで reparse point でないものだけを選ぶ
    /// （`path` は握ったハンドルの本当のパス + 名前）。
    pub fn list_data_files(&self) -> Result<Vec<DataFileInfo>, TstoreError> {
        match self {
            DataPlace::Path(path) => list_data_files(path),
            DataPlace::Managed { dir, .. } => list_managed(dir),
        }
    }

    /// `date` の最も大きい連番のファイル（[`crate::files`] の `latest_file_for_date` と同じ）。
    pub(crate) fn latest_file_for_date(
        &self,
        date: LocalDate,
    ) -> Result<Option<DataFileInfo>, TstoreError> {
        match self {
            DataPlace::Path(path) => crate::files::latest_file_for_date(path, date),
            DataPlace::Managed { dir, .. } => Ok(list_managed(dir)?
                .into_iter()
                .filter(|f| f.date == date)
                .max_by_key(|f| f.seq)),
        }
    }

    /// 保持期間の予行（何も消さない。[`crate::files::plan_prune`] と同じ判定に、`pinned` の
    /// 日付は消さないを足したもの）。
    pub fn plan_prune(
        &self,
        retention_days: u32,
        today: LocalDate,
        pinned: &[LocalDate],
    ) -> Result<PruneReport, TstoreError> {
        match self {
            DataPlace::Path(path) => {
                crate::files::plan_prune_excluding(path, retention_days, today, pinned)
            }
            DataPlace::Managed { dir, .. } => Ok(plan_prune_candidates(
                list_managed(dir)?,
                retention_days,
                today,
                pinned,
            )),
        }
    }

    /// 保持期間を過ぎたファイルを消す（`pinned` の日付は消さない）。Path は今までどおり本体
    /// だけを `std::fs::remove_file` で。Managed は [`prune_managed_files_with`]（付随のファイル
    /// も消す。失敗の扱いはモジュールの doc）。
    pub fn prune_files(
        &self,
        retention_days: u32,
        today: LocalDate,
        pinned: &[LocalDate],
    ) -> Result<PruneReport, TstoreError> {
        self.prune_files_until(retention_days, today, pinned, &|| false)
    }

    /// [`Self::prune_files`] の、途中で止められる版。`stop` を日付ファイル 1 つごとの前に呼び、
    /// 真なら残りを消さずに、それまでに消した分を `deleted`、消さなかった分を `kept` に入れて
    /// 返す（残りは次の削除で消える）。付随と本体の組の途中と、対象の一覧を作る間は見ない。
    pub fn prune_files_until(
        &self,
        retention_days: u32,
        today: LocalDate,
        pinned: &[LocalDate],
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Result<PruneReport, TstoreError> {
        match self {
            DataPlace::Path(path) => {
                crate::files::prune_files_excluding(path, retention_days, today, pinned, stop)
            }
            DataPlace::Managed { dir, .. } => {
                prune_managed_files_until(dir, retention_days, today, pinned, &|_| {}, stop)
            }
        }
    }

    /// 保持期間を過ぎた候補（`pinned` の日付は除く。[`Self::plan_prune`] と同じ判定）を
    /// `(date, seq)` の昇順に 1 つずつ `may_delete` に渡し、**真を返したものだけ**を消す
    /// （#1306 段 3 の ②。ChronoGazer は「2 段目に書き出して十分にたった日だけ消す」をここで
    /// 判定する。判定の中身は呼ぶ側が持ち、この crate は 2 段目を知らない）。偽のものは
    /// `kept` に入る。
    ///
    /// 消すときは Path も Managed も「`-wal` → `-shm` → `-journal` → 本体」の順に消す（付随は
    /// 無ければ飛ばす。Managed の順と失敗の扱いはモジュール doc の「削除の途中の失敗」。Path も
    /// 同じにして、判定のために開き直した後に残りうる付随を取り残さない）。`may_delete` が開いた
    /// 接続は、返る前に閉じておくこと（Windows では開いたままだと消せない）。
    ///
    /// 書き手が居るときは [`crate::TsWriter::prune_files_checked`] から書き手のロックの下で
    /// 呼ばれ、判定と削除の間に書き手が日付を切り替えない。`may_delete` の間もロックを持つので、
    /// 判定は軽く（元の版の読み直し程度に）すること。
    pub async fn prune_files_checked<F, Fut>(
        &self,
        retention_days: u32,
        today: LocalDate,
        pinned: &[LocalDate],
        may_delete: F,
    ) -> Result<PruneReport, TstoreError>
    where
        F: FnMut(DataFileInfo) -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        self.prune_files_checked_as(
            retention_days,
            today,
            pinned,
            &PruneAction::Delete,
            may_delete,
        )
        .await
    }

    /// [`Self::prune_files_checked`] の、真になった候補を `action` で片付ける版（#1306 ⑤b）。
    /// [`PruneAction::Delete`] は同じ。[`PruneAction::Evacuate`] は消す代わりに子のフォルダへ
    /// 置き換えずに移す（[`PruneAction`] の doc）。`report.deleted` は置き場から無くなった
    /// （消した・移した）元。退避に同じ名前があるもの・`-wal` を書き戻せなかったものは移さずに
    /// `kept` に入れて続ける。移す途中の失敗（読み手が開いている・I/O）はその時点で `Err` を返し、
    /// 元の本体は置き場に残る（それまでに片付けた日付はそのまま。削除と同じ）。
    pub async fn prune_files_checked_as<F, Fut>(
        &self,
        retention_days: u32,
        today: LocalDate,
        pinned: &[LocalDate],
        action: &PruneAction,
        mut may_delete: F,
    ) -> Result<PruneReport, TstoreError>
    where
        F: FnMut(DataFileInfo) -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        let mut report = PruneReport::default();
        let mut evacuation: Option<EvacuationDir> = None;
        for file in self.list_data_files()? {
            if !crate::files::is_past_retention(&file, retention_days, today, pinned)
                || !may_delete(file.clone()).await
            {
                report.kept.push(file.path);
                continue;
            }
            let name = file
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .expect("一覧から選んだ名前は UTF-8")
                .to_string();
            match action {
                PruneAction::Delete => self.remove_data_file(&name, &file.path)?,
                PruneAction::Evacuate { dir, at_ms } => {
                    if evacuation.is_none() {
                        evacuation = Some(self.ensure_evacuation_dir(dir)?);
                    }
                    let dest = evacuation.as_ref().expect("上で作った");
                    if !self.evacuate_data_file(&name, dest, *at_ms).await? {
                        report.kept.push(file.path);
                        continue;
                    }
                }
            }
            report.deleted.push(file.path);
        }
        Ok(report)
    }

    /// 退避のフォルダ（置き場の子）を、無ければ作って開く。
    fn ensure_evacuation_dir(&self, name: &str) -> Result<EvacuationDir, TstoreError> {
        let invalid = || {
            TstoreError::Storage(format!(
                "退避のフォルダの名前が 1 要素の普通の名前ではありません: {name}"
            ))
        };
        if name.is_empty() || name.contains(['/', '\\']) || name == "." || name == ".." {
            return Err(invalid());
        }
        match self {
            DataPlace::Path(dir) => {
                let path = dir.join(name);
                std::fs::create_dir_all(&path)?;
                Ok(EvacuationDir::Path(path))
            }
            DataPlace::Managed { dir, .. } => {
                let child = dir.ensure_child_dir(name, None).map_err(|error| {
                    TstoreError::Storage(format!(
                        "退避のフォルダを開けません（{}）: {error}",
                        dir.final_path().join(name).display()
                    ))
                })?;
                Ok(EvacuationDir::Managed(child))
            }
        }
    }

    /// 日付のファイル 1 つを退避のフォルダへ、移した時刻を入れた名前（[`evacuated_name`]）で
    /// 置き換えずに移す（[`PruneAction::Evacuate`]、#1306 ⑤b のオーナーのレビュー）。
    ///
    /// 移すのは**書き戻した本体 1 つだけ**で、1 回の改名で済ませる。どこで止まっても、置き場の元は
    /// 本体（と長さ 0 か書き戻し前の `-wal`）のまま整合して読め、次の巡回が確かめ直してやり直す。
    ///
    /// 1. 宛先に同じ名前が無いことを確かめる（あれば何も変えずにログへ出して `Ok(false)`）。
    /// 2. 書き込みで開いて `PRAGMA wal_checkpoint(TRUNCATE)` で `-wal` の行を本体へ書き戻し、閉じる
    ///    （[`Self::checkpoint_into_body`]）。行は変わらないので、版（`data_version`）のトリガは
    ///    進まない（呼ぶ側の確かめは書き戻しの前に済み、止まった後の確かめ直しも同じ版を見る）。
    ///    読み手が読みの取引を張っていて書き戻しが busy で終わらなければ、移さずにログへ出して
    ///    `Ok(false)`（`Err` にせず、巡回はほかの候補と退避の掃除を続ける）。
    /// 3. `-wal` に中身が残っていれば（書き戻せなかった）、移さずにログへ出して `Ok(false)`。
    /// 4. 長さ 0 の `-wal` と `-shm`・`-journal` を消す（無ければ飛ばす）。本体は書き戻し済みなので、
    ///    ここで止まっても本体だけで整合する。
    /// 5. 本体を移す。
    ///
    /// 開けない・消せない・移せない（読み手が開いている・I/O）は `Err` で、本体は置き場に残る。
    /// 書き戻しの busy だけは一時的な読み手の都合なので `Err` でなく `Ok(false)`。
    /// 移したら `Ok(true)`。
    async fn evacuate_data_file(
        &self,
        name: &str,
        dest: &EvacuationDir,
        at_ms: i64,
    ) -> Result<bool, TstoreError> {
        let to_name = evacuated_name(name, at_ms);
        let failed = |what: &str, error: &dyn std::fmt::Display| {
            TstoreError::Storage(format!(
                "保持期間の退避に失敗しました（{} → {}）: {error}",
                self.path().join(what).display(),
                dest.path().join(&to_name).display(),
            ))
        };
        let taken = || {
            eprintln!(
                "banto: 保持期間を過ぎた時系列データファイルを退避へ移せません。退避のフォルダに同じ名前 {} があるので、上書きせずに元を残します（{}）",
                dest.path().join(&to_name).display(),
                self.path().join(name).display(),
            );
        };
        if dest
            .exists(&to_name)
            .map_err(|error| failed(name, &error))?
        {
            taken();
            return Ok(false);
        }
        if !self
            .checkpoint_into_body(name)
            .await
            .map_err(|error| failed(name, &error))?
        {
            eprintln!(
                "banto: 保持期間を過ぎた時系列データファイル {} の -wal を、読み手が開いていて本体へ書き戻し切れない（busy）ので、退避へ移さずに元を残します。次の巡回でやり直します",
                self.path().join(name).display(),
            );
            return Ok(false);
        }
        #[cfg(test)]
        if test_hook::stops_after_checkpoint(self.path()) {
            return Err(failed(name, &"試験: 書き戻した後・移す前に止めた"));
        }
        let wal = format!("{name}{WAL_SUFFIX}");
        let wal_len = self.side_len(&wal).map_err(|error| failed(&wal, &error))?;
        if wal_len.unwrap_or(0) > 0 {
            eprintln!(
                "banto: 保持期間を過ぎた時系列データファイル {} の -wal に本体へ書き戻せない中身（{} バイト）が残っているので、退避へ移さずに元を残します",
                self.path().join(name).display(),
                wal_len.unwrap_or(0),
            );
            return Ok(false);
        }
        for suffix in [WAL_SUFFIX, SHM_SUFFIX, JOURNAL_SUFFIX] {
            let side = format!("{name}{suffix}");
            self.remove_side(&side)
                .map_err(|error| failed(&side, &error))?;
        }
        let moved = match (self, dest) {
            (DataPlace::Path(dir), EvacuationDir::Path(to)) => {
                match std::fs::symlink_metadata(dir.join(name)) {
                    Ok(_) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                        return Err(failed(name, &"保持期間の退避の対象が消えました"));
                    }
                    Err(err) => return Err(failed(name, &err)),
                }
                // パスの置き場は確かめと改名の間の競合を守らない（`std::fs::rename` は Windows で
                // 置き換える）。宛先は時刻入りの名前なので、ここで重なることはまずない。
                if dest
                    .exists(&to_name)
                    .map_err(|error| failed(name, &error))?
                {
                    taken();
                    return Ok(false);
                }
                std::fs::rename(dir.join(name), to.join(&to_name))
                    .map_err(|err| failed(name, &err))?;
                true
            }
            (DataPlace::Managed { dir, .. }, EvacuationDir::Managed(to)) => dir
                .move_no_replace(name, to, &to_name)
                .map_err(|err| failed(name, &err))?,
            _ => unreachable!("退避のフォルダは同じ置き場から作る"),
        };
        if !moved {
            return Err(failed(name, &"保持期間の退避の対象が消えました"));
        }
        Ok(true)
    }

    /// 在る日付のファイル `name` を書き込みで開き（作らない）、`-wal` の行を本体へ書き戻して
    /// （`PRAGMA wal_checkpoint(TRUNCATE)`）閉じる（[`Self::evacuate_data_file`]）。書き戻しが
    /// 終わらなかった（busy）なら `Ok(false)`、書き戻せたら `Ok(true)`（開けない・I/O は `Err`）。
    /// Path は今の書き手と同じ WAL の開き方、Managed は本体を作らずに握って
    /// （[`ManagedDir::pin_existing_sqlite`]）書き手と同じ接続の形で開く。
    async fn checkpoint_into_body(&self, name: &str) -> Result<bool, TstoreError> {
        let file = match self {
            DataPlace::Path(dir) => {
                let options = sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(dir.join(name))
                    .create_if_missing(false)
                    .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
                    .foreign_keys(true);
                WritableFile {
                    pool: sqlx::sqlite::SqlitePoolOptions::new()
                        .max_connections(1)
                        .connect_with(options)
                        .await?,
                    pin: None,
                }
            }
            DataPlace::Managed { dir, expected } => {
                let shown = || dir.final_path().join(name);
                let pin = dir
                    .pin_existing_sqlite(name, expected.as_ref())
                    .map_err(|error| {
                        TstoreError::Storage(format!(
                            "データファイルを握れません（{}）: {error}",
                            shown().display()
                        ))
                    })?
                    .ok_or_else(|| {
                        TstoreError::Storage(format!(
                            "ファイルが見つかりません: {}",
                            shown().display()
                        ))
                    })?;
                let pool = pin.connect().await?;
                WritableFile {
                    pool,
                    pin: Some(pin),
                }
            }
        };
        let result: Result<(i64, i64, i64), sqlx::Error> =
            sqlx::query_as("PRAGMA wal_checkpoint(TRUNCATE)")
                .fetch_one(&file.pool)
                .await;
        file.close().await;
        let (busy, _log, _checkpointed) = result?;
        #[cfg(test)]
        let busy = if test_hook::is_busy_checkpoint(self.path()) {
            1
        } else {
            busy
        };
        Ok(busy == 0)
    }

    /// 付随のファイル `side` の長さ（無ければ `None`）。Managed は握ったハンドル基準に開いて読む。
    fn side_len(&self, side: &str) -> std::io::Result<Option<u64>> {
        match self {
            DataPlace::Path(dir) => match std::fs::symlink_metadata(dir.join(side)) {
                Ok(meta) => Ok(Some(meta.len())),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(err) => Err(err),
            },
            DataPlace::Managed { dir, .. } => match dir
                .open_read(side)
                .map_err(|err| std::io::Error::other(err.to_string()))?
            {
                Some(file) => Ok(Some(file.metadata()?.len())),
                None => Ok(None),
            },
        }
    }

    /// 付随のファイル `side` を消す（無ければ何もしない）。
    fn remove_side(&self, side: &str) -> std::io::Result<()> {
        match self {
            DataPlace::Path(dir) => match std::fs::remove_file(dir.join(side)) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err),
            },
            DataPlace::Managed { dir, .. } => dir
                .remove(side)
                .map(|_| ())
                .map_err(|err| std::io::Error::other(err.to_string())),
        }
    }

    /// 日付のファイル 1 つを付随ごと消す（[`Self::prune_files_checked`]）。
    fn remove_data_file(&self, name: &str, path: &Path) -> Result<(), TstoreError> {
        match self {
            DataPlace::Path(dir) => {
                for suffix in [WAL_SUFFIX, SHM_SUFFIX, JOURNAL_SUFFIX] {
                    match std::fs::remove_file(dir.join(format!("{name}{suffix}"))) {
                        Ok(()) => {}
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                        Err(err) => return Err(err.into()),
                    }
                }
                Ok(std::fs::remove_file(dir.join(name))?)
            }
            DataPlace::Managed { dir, .. } => remove_managed_data_file(dir, name, path, &|_| {}),
        }
    }

    /// 書き込みで開く（無ければ作る）。Managed は 3 つの名前を握ってから開く。
    pub(crate) async fn open_writable(&self, name: &str) -> Result<WritableFile, TstoreError> {
        match self {
            DataPlace::Path(path) => Ok(WritableFile {
                pool: schema::connect_writable(&path.join(name)).await?,
                pin: None,
            }),
            DataPlace::Managed { dir, expected } => {
                let pin = match expected {
                    Some(expected) => dir.pin_sqlite_checked(name, expected),
                    None => dir.pin_sqlite(name),
                }
                .map_err(|error| {
                    TstoreError::Storage(format!(
                        "データファイルを握れません（{}）: {error}",
                        dir.final_path().join(name).display()
                    ))
                })?;
                // 失敗したら pool は無く、握りはここで離れる。
                let pool = pin.connect().await?;
                Ok(WritableFile {
                    pool,
                    pin: Some(pin),
                })
            }
        }
    }
}

impl DataPlace {
    /// 読み取り専用で開く（#623 PR7。[`crate::reader::TsReader::open_in`]・banto-tsquery の読み手）。
    /// `name` は [`DataPlace::list_data_files`] が返した名前（ファイル名の 1 要素）。
    ///
    /// Path は今までどおり `schema::connect_readonly`（無ければ `Err`、作らない）。Managed は
    /// [`ManagedDir::pin_existing_sqlite`] で本体を**作らずに**握り（無ければ `Err`）、`-wal`・
    /// `-shm` は無ければ空で作って握ってから、[`PinnedSqlite::read_only_options`] で開く
    /// （握っているときは接続ごとに PERSIST_WAL）。本体・`-wal`・`-shm` のどれかがリンク
    /// （ハードリンクを含む）・reparse point・フォルダなら、開かずに `Err`（`expected` があれば
    /// 記述子も確かめる）。書き手が握っている当日のファイルも重ねて握れる（握りの共有は
    /// 読み書きで、どちらも削除の権利を求めない）。
    pub async fn open_readonly(&self, name: &str) -> Result<ReadOnlyFile, TstoreError> {
        match self {
            DataPlace::Path(path) => Ok(ReadOnlyFile {
                pool: schema::connect_readonly(&path.join(name)).await?,
                pin: None,
            }),
            DataPlace::Managed { dir, expected } => {
                let shown = || dir.final_path().join(name);
                let pin = dir
                    .pin_existing_sqlite(name, expected.as_ref())
                    .map_err(|error| {
                        TstoreError::Storage(format!(
                            "データファイルを握れません（{}）: {error}",
                            shown().display()
                        ))
                    })?
                    .ok_or_else(|| {
                        TstoreError::Storage(format!(
                            "ファイルが見つかりません: {}",
                            shown().display()
                        ))
                    })?;
                // 失敗したら pool は無く、握りはここで離れる。
                let pool = pin.connect_with(pin.read_only_options()).await?;
                Ok(ReadOnlyFile {
                    pool,
                    pin: Some(pin),
                })
            }
        }
    }
}

/// 読み取り専用で開いたデータファイル（[`DataPlace::open_readonly`]）: pool と、Managed なら
/// その握り。握りは pool を閉じ終えるまで生かす（[`ReadOnlyFile::close`]。`close` せずに drop
/// すると、フィールドの順で pool が先に捨てられ（閉じ終えを待たない）、握りが続けて離れる。
/// 捨てた pool は新しい接続を開かず、残りの接続は自身のハンドルが名前を守る）。
#[derive(Debug)]
pub struct ReadOnlyFile {
    pool: SqlitePool,
    pin: Option<PinnedSqlite>,
}

impl ReadOnlyFile {
    /// 読み取り専用の pool。
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// pool を閉じ終えてから握りを離す。
    pub async fn close(self) {
        self.pool.close().await;
        drop(self.pin);
    }
}

impl From<PathBuf> for DataPlace {
    fn from(path: PathBuf) -> Self {
        DataPlace::Path(path)
    }
}

/// 開いた書き込み先: pool と、Managed ならその握り（[`PinnedSqlite`]）。握りは pool を
/// 閉じ終えるまで生かす（[`WritableFile::close`]）。
pub(crate) struct WritableFile {
    pub(crate) pool: SqlitePool,
    pub(crate) pin: Option<PinnedSqlite>,
}

impl WritableFile {
    /// pool を閉じ終えてから握りを離す。
    pub(crate) async fn close(self) {
        self.pool.close().await;
        drop(self.pin);
    }
}

fn list_managed(dir: &ManagedDir) -> Result<Vec<DataFileInfo>, TstoreError> {
    let mut files: Vec<DataFileInfo> = dir
        .list()
        .map_err(|error| {
            TstoreError::Storage(format!(
                "データフォルダを列挙できません（{}）: {error}",
                dir.final_path().display()
            ))
        })?
        .into_iter()
        .filter(|entry| entry.kind == EntryKind::File && entry.reparse_tag.is_none())
        .filter_map(|entry| parse_data_file_info(dir.final_path(), &entry.name))
        .collect();
    files.sort_by_key(|f| (f.date, f.seq));
    Ok(files)
}

/// 握ったフォルダの保持期間の削除（[`DataPlace::prune_files`] の Managed）。`before_remove` は
/// 各日付ファイルの**本体**を消す直前に名前で呼ぶ（テストで、一覧の後に名前を差し替える
/// ため。本番は何もしない関数を渡す）。
///
/// 1 件ごとに `-wal` → `-shm` → `-journal` → 本体の順に [`ManagedDir::remove`] で消す（付随は
/// 無ければ飛ばす）。どれかが消せない（共有違反・開いた後の属性で断った・I/O の失敗）か、
/// 本体が一覧の後に消えていたら、その時点で `Err`（それまでに消した日付はそのまま。本体を
/// 最後に消す理由はモジュールの doc の「削除の途中の失敗」）。
#[doc(hidden)]
pub fn prune_managed_files_with(
    dir: &ManagedDir,
    retention_days: u32,
    today: LocalDate,
    pinned: &[LocalDate],
    before_remove: &dyn Fn(&str),
) -> Result<PruneReport, TstoreError> {
    prune_managed_files_until(dir, retention_days, today, pinned, before_remove, &|| false)
}

/// [`prune_managed_files_with`] の、日付ファイルの間で止められる版
/// （[`DataPlace::prune_files_until`]）。
fn prune_managed_files_until(
    dir: &ManagedDir,
    retention_days: u32,
    today: LocalDate,
    pinned: &[LocalDate],
    before_remove: &dyn Fn(&str),
    stop: &(dyn Fn() -> bool + Sync),
) -> Result<PruneReport, TstoreError> {
    let plan = plan_prune_candidates(list_managed(dir)?, retention_days, today, pinned);
    crate::files::remove_planned(plan, stop, |path| {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .expect("一覧から選んだ名前は UTF-8");
        remove_managed_data_file(dir, name, path, before_remove)
    })
}

/// 握ったフォルダの日付のファイル 1 つを「`-wal` → `-shm` → `-journal` → 本体」の順に消す
/// （モジュール doc の「削除の途中の失敗」）。`before_remove` は本体を消す直前に呼ぶ。
fn remove_managed_data_file(
    dir: &ManagedDir,
    name: &str,
    path: &Path,
    before_remove: &dyn Fn(&str),
) -> Result<(), TstoreError> {
    let remove = |name: &str| {
        dir.remove(name).map_err(|error| {
            TstoreError::Storage(format!(
                "保持期間の削除に失敗しました（{}）: {error}",
                dir.final_path().join(name).display()
            ))
        })
    };
    for suffix in [WAL_SUFFIX, SHM_SUFFIX, JOURNAL_SUFFIX] {
        remove(&format!("{name}{suffix}"))?;
    }
    before_remove(name);
    if !remove(name)? {
        return Err(TstoreError::Storage(format!(
            "保持期間の削除対象が消えました: {}",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
