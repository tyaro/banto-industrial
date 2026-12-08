//! tstore（1 段目）の保持の削除の条件（#1306 段 3 の ②・⑤b。設計書
//! `docs/chronogazer/historian-archive-design.md` の §8・§12 の 3・4）。本番は消す代わりに退避へ
//! 移す（下の「消す代わりに退避へ移す」）。
//!
//! 保持期間を過ぎた日付のファイルでも、**2 段目に書き出してあり、その完了の印の
//! `written_at_ms` から 24 時間（[`DELETE_AFTER_MS`]）以上たち、削除の巡回で印と一覧を読み直して
//! 今の元の版と一致するときだけ**消す（オーナー決定 2026-12-06）。印が無い・一覧が欠けた・
//! 大きさやハッシュが違う・書き出しの後に元が変わって作り直しを待つ・`written_at_ms` が今より
//! 先（時計の巻き戻り）のファイルは残す。判定の芯は `banto-tarchive` の
//! [`may_delete_tstore_file`]（印が有効か）で、ここは経過時間と読み直しの段取りを足す
//! （[`judge`]）。締める巡回（[`super::close_pass`]）とは別のタスクで、順番に頼らずここで条件を
//! 確かめる（初回の書き出しと同じ巡回では、24 時間の条件で必ず残る）。
//!
//! # 2 段に分けて確かめる（書き手のロックを短く）
//!
//! 版の確かめと削除は tstore の**書き手のロックの下で続けて**行う（§8）。ただしロックの間は
//! 収集の `append` が待たされる（収集のタスクは `append` を待ってから次を読む）ので、重い
//! 確かめはロックの外で先に済ませる。
//!
//! 1. **ロックの外（[`precheck`]）**: 候補ごとに元を開き直し、`file_id`・`created_at_ms`・今の
//!    版を読む。版の数を持たない古いファイル（#1416 より前、成果物の名前が `noid`）は、ここで
//!    [`Hold::NoVersion`] として**消さずに残す**（オーナーのレビュー #1442）。印を読み、
//!    [`judge`] を通ったら、その有効な印の**成果物の SHA-256 を読み直して**印と比べる
//!    （`sha256_hex_of`。消すと戻せないので、大きさだけでなく中身まで確かめる）。読み直すときに
//!    成果物ごとの**ファイルの跡**（`super::file_stamp` の `FileStamp`。Windows はボリュームと
//!    ファイルの番号・作成・最終書き込み・変更の時刻、unix は `dev`・`ino`・`mtime`・`ctime`、
//!    どちらも大きさ。開いたハンドルから読むので握ったフォルダでも同じ）を読む前と後で取り、
//!    違えば確かめられないとして残す。**成果物は 1 回だけ開き、同じハンドルで 跡 → SHA-256 → 跡**
//!    の順に取る（ハッシュを計算したファイルと跡を控えたファイルを同じにする）。最後にパスを開き直した
//!    跡もハンドルの跡と比べる。通ったものを「承認」として控える（版・印の中身・成果物ごとの跡）。
//! 2. **ロックの下（[`Checker::check`]）**: `TsWriter::prune_files_checked`（書き手が居なければ
//!    収集のゲートの下で `DataPlace::prune_files_checked`）が候補 1 つずつに呼ぶ。元を**開き
//!    直して**（読み手の pool の `file_id` に頼らない。§8）`file_id`・版を読み、承認と同じかを
//!    見る。印と一覧（有無と大きさ）も読み直して [`judge`] をもう一度通し、有効な印の**中身が
//!    承認と同じ**（同じ世代・同じ `written_at_ms`・同じ一覧の大きさとハッシュ）で、承認の
//!    成果物を開き直した跡が**どれも控えと同じ**ときだけ真を返す。開いた接続は返る前に閉じる。
//!
//! 版を持つファイルは、版がトリガで書き込みのたびに進むので、ロックの下の版の読み直しで
//! 「外の確かめの後に書かれた」を必ず拾う。版の数を持たない古いファイルは、ロックの下で
//! `None` 同士を比べても外の確かめの後の書き換えを検知できないので、消さない。
//!
//! # 外でハッシュを確かめた成果物を削除まで保つ（#1442 のレビュー、#1306 ⑤a）
//!
//! 大きさだけの見直しでは、外の確かめの後に**同じ大きさで**差し替え・書き換えられた成果物を
//! 見逃す。ロックの下で SHA-256 を読み直すと 1 日分の Parquet を読む間ずっと収集の `append` を
//! 待たせるので、代わりにファイルの跡（`FileStamp`）を比べる: 差し替え（消して作る・改名で
//! 置く・控えから戻す）はファイルの番号が変わり、その場の書き換えは書き込み・変更の時刻が
//! 進む。ロックの下の仕事は、印を読み直して成果物を開いて跡を読むだけ（中身は読まない）。
//! 跡は開いたハンドルから読むので、パスの置き場でも握ったフォルダでも取れる（取れない置き場は
//! 無い。取れなければ確かめられないとして残す）。わざと番号と時刻を戻す改ざんは対象にしない。
//!
//! この形は**書き手が同じ世代の成果物を書き換えない**ことを前提にする（banto-tarchive の
//! `publish_generation`: 印のある世代へは書かず〔`GenerationExists`〕、作り直しは
//! `next_generation` の新しい世代として別の名前で書く。成果物の名前に世代が入る。印の無い
//! 途中の残りだけを、同じ世代のやり直しが消してから置く）。古い世代の掃除（[`super::cleanup`]）は
//! 成果物を消すだけで、消えた成果物はロックの下で開けずに残す。
//!
//! # 消す代わりに退避へ移す（#1306 ⑤b、オーナー決定 2026-12-08）
//!
//! 本番（[`prune_archived`]）は、ロックの下の確かめが真になった元を**消さずに**
//! `<data.dir>/`[`EVACUATED_DIR`] へ同じ名前のまま移す（`banto_tstore::PruneAction::Evacuate`。
//! 置き場の中の改名で、同じドライブの中。握ったフォルダは握ったハンドル基準の
//! `ManagedDir::move_no_replace`）。`-wal` は一緒に移し、`-shm`・`-journal` は消す。退避に同じ
//! 名前があれば上書きせずにログへ出して元を残す。成果物が後から壊れた・欠けたときに、退避から
//! 元へ戻して締める巡回で書き出し直す（設計書 §8、復旧の手順は `apps/chronogazer/README.md`）
//! ための、書き手のロックの下で確かめた整合した SQLite。
//!
//! 改名だけでは更新時刻が変わらないことがあるので、移した時刻は空の印のファイル
//! `<元の名前>.evacuated-at-<epoch ms>` を並べて置いて持つ（[`stamp_evacuated`]）。同じ巡回の
//! 最後に退避の掃除（[`sweep_evacuated`]）を回し、いちばん新しい印から [`EVACUATED_KEEP_MS`]
//! （30 日）を過ぎた元を付随・印ごと消す。印の時刻が今より先（時計の巻き戻り）なら消さず、印の
//! 無い本体（印を置く前に止まった）には今の印を置いて、そこから数える。消す失敗は警告だけ。
//!
//! # 残したファイルの知らせ
//!
//! 書き出しが失敗し続けると元が消えず、ディスクが埋まる方向に進む。巡回のたびに、保持期間を
//! 過ぎたのに残したファイルの件数を理由ごとにログ（標準エラー出力）へ出す（[`log_held`]）。
//! 画面には出さない（今回の範囲外）。

use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use banto_tarchive::naming::ManifestName;
use banto_tarchive::{
    may_delete_tstore_file, sha256_hex_of, valid_manifest, ArchiveDir, ArtifactHasher,
    CheckedManifest, DirProbe, Manifest, TstoreFile,
};
use banto_tstore::{
    DataFileInfo, DataPlace, LocalDate, PruneAction, PruneReport, TsReader, TstoreError,
};

use super::file_stamp::{stamp_of, FileStamp};
use super::{archive_root, blocking, file_name_of, open_marker_dir, read_markers, source_of};
use crate::collect::CollectorService;

/// 印の `written_at_ms` から元を消してよくなるまでの時間（オーナー決定 2026-12-06）。
pub const DELETE_AFTER_MS: i64 = 24 * 3_600_000;

/// 保持の削除が、消す代わりに元を移す退避のフォルダ（tstore の置き場の子。2 段目の
/// [`super::ARCHIVE_DIR`] と並ぶ。#1306 ⑤b、オーナー決定 2026-12-08）。
pub const EVACUATED_DIR: &str = "archive-evacuated";

/// 退避へ移してから退避からも消すまでの時間（30 日。オーナー決定 2026-12-08）。
pub const EVACUATED_KEEP_MS: i64 = 30 * 24 * 3_600_000;

/// 移した時刻の印の名前の区切り（`<元の名前>.evacuated-at-<epoch ms>`。中身は空）。
const EVACUATED_MARK: &str = ".evacuated-at-";

/// 本番の保持の削除の片付け方（消す代わりに [`EVACUATED_DIR`] へ移す）。
pub fn evacuate_action() -> PruneAction {
    PruneAction::Evacuate {
        dir: EVACUATED_DIR.to_string(),
    }
}

/// `name` を `at_ms` に退避へ移した印の名前。
pub fn evacuated_mark_name(name: &str, at_ms: i64) -> String {
    format!("{name}{EVACUATED_MARK}{at_ms}")
}

/// 印の名前から、元の名前と移した時刻を読む（印でなければ `None`）。
fn parse_evacuated_mark(entry: &str) -> Option<(&str, i64)> {
    let (base, ms) = entry.rsplit_once(EVACUATED_MARK)?;
    if base.is_empty() || ms.is_empty() || !ms.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((base, ms.parse().ok()?))
}

/// 保持期間を過ぎたのに残した理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Hold {
    /// 2 段目に印が無い（書き出しがまだ・失敗が続いている）。
    NotExported,
    /// 印はあるが今の元と合わない（一覧が欠けた・大きさが違う・書き出しの後に元が変わって
    /// 作り直しを待つ・新しい世代の印が読めない）。
    NotValid,
    /// 有効な印の `written_at_ms` から [`DELETE_AFTER_MS`] たっていない。
    TooRecent,
    /// 有効な印の `written_at_ms` が今より先（時計の巻き戻り）。
    WrittenInFuture,
    /// 成果物の SHA-256 が印と合わない。
    HashMismatch,
    /// 版の数を持たない古いファイル（#1416 より前、`noid`）。ロックの下で外の確かめの後の書き換えを
    /// 見つけられないので消さない。
    NoVersion,
    /// 確かめの途中で読めなかった（ログに理由。次の巡回でやり直す）。
    Unchecked,
    /// ロックの下の読み直しで、外の確かめの後に元・印・成果物（`FileStamp`）が変わっていた
    /// （次の巡回でやり直す）。
    ChangedSinceCheck,
}

impl Hold {
    fn label(self) -> &'static str {
        match self {
            Hold::NotExported => "2 段目に印が無い",
            Hold::NotValid => "印が今の元と合わない・一覧が欠けている",
            Hold::TooRecent => "書き出しから 24 時間たっていない",
            Hold::WrittenInFuture => "印の書き出しの時刻が今より先",
            Hold::HashMismatch => "成果物のハッシュが印と合わない",
            Hold::NoVersion => "版の数を持たない古いファイル（#1416 より前）なので残した",
            Hold::Unchecked => "確かめられなかった",
            Hold::ChangedSinceCheck => "確かめの後に元・印・成果物が変わった",
        }
    }
}

/// 元 `file` を消してよいか（純関数。モジュール doc）。真なら、その根拠の有効な印を返す。
pub fn judge<'a>(
    file: &TstoreFile,
    manifests: &'a [CheckedManifest],
    unreadable: &[ManifestName],
    now_ms: i64,
) -> Result<&'a CheckedManifest, Hold> {
    if !may_delete_tstore_file(file, manifests, unreadable) {
        let any = manifests
            .iter()
            .any(|checked| checked.manifest().source.same_source(&file.source))
            || unreadable.iter().any(|name| name.names(&file.source));
        return Err(if any {
            Hold::NotValid
        } else {
            Hold::NotExported
        });
    }
    let valid = valid_manifest(&file.source, Some(file), manifests, unreadable)
        .expect("may_delete_tstore_file は有効な印があるときだけ真");
    let written = valid.manifest().written_at_ms;
    if written > now_ms {
        return Err(Hold::WrittenInFuture);
    }
    if now_ms - written < DELETE_AFTER_MS {
        return Err(Hold::TooRecent);
    }
    Ok(valid)
}

/// ロックの外の確かめを通った元の控え（ロックの下でこれと同じかを見る）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Approved {
    file_id: Option<String>,
    data_version: Option<i64>,
    /// 根拠の有効な印の中身（世代・`written_at_ms`・一覧の大きさとハッシュ）。
    manifest: Manifest,
    /// SHA-256 を読み直した成果物ごとの跡（一覧の名前と `FileStamp`）。
    stamps: Vec<(String, FileStamp)>,
}

/// SHA-256 を読み直しながら、成果物ごとの跡（`FileStamp`）を控える [`ArtifactHasher`]。
///
/// 成果物は**1 回だけ開き**、その同じハンドルで 跡 → 読み出し（SHA-256）→ 跡 の順に取る
/// （別々に開くと、ハッシュを計算したファイルと跡を控えたファイルが同じ保証が無い。オーナーの
/// レビュー #1460）。最後にパスを開き直した跡を取り、ハンドルの跡と違えば誤りにする
/// （読んでいる間にパスの先が差し替わった）。重い読み出しはロックの外。
struct StampingSha256<'a> {
    dir: &'a dyn ArchiveDir,
    stamps: RefCell<Vec<(String, FileStamp)>>,
}

impl ArtifactHasher for StampingSha256<'_> {
    fn hash(&self, path: &str) -> io::Result<String> {
        let open = || {
            self.dir.open_read(path)?.ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, format!("{path} がありません"))
            })
        };
        let changed = || io::Error::other(format!("{path} がハッシュを読んでいる間に変わりました"));
        let mut file = open()?;
        let before = stamp_of(&file)?;
        let hash = sha256_hex_of(&mut file)?;
        #[cfg(test)]
        test_hook::fire(&file);
        if stamp_of(&file)? != before || stamp_of(&open()?)? != before {
            return Err(changed());
        }
        self.stamps.borrow_mut().push((path.to_string(), before));
        Ok(hash)
    }
}

/// 試験用の差し込み口: 成果物のハッシュを読み終えた直後（跡の見直しの前）に呼ぶ。
#[cfg(test)]
pub(super) mod test_hook {
    use std::fs::File;
    use std::sync::{Arc, Mutex};

    type Hook = Arc<dyn Fn(&File) + Send + Sync>;
    static HOOK: Mutex<Option<Hook>> = Mutex::new(None);

    pub(in crate::archive) fn set(hook: Option<Hook>) {
        *HOOK.lock().unwrap() = hook;
    }

    pub(super) fn fire(file: &File) {
        let hook = HOOK.lock().unwrap().clone();
        if let Some(hook) = hook {
            hook(file);
        }
    }
}

/// 1 回の削除の結果。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ArchivedPrune {
    /// 置き場から片付けた元（本体のパス）。本番（[`prune_archived`]）は消さずに退避へ移したもの。
    pub deleted: Vec<PathBuf>,
    /// 退避の掃除（[`sweep_evacuated`]）で、[`EVACUATED_KEEP_MS`] を過ぎて退避から消した元の名前。
    pub swept: Vec<String>,
    /// 保持期間を過ぎたのに残した元（名前と理由）。名前の順。
    pub held: Vec<(String, Hold)>,
}

fn unchecked(name: &str, err: impl std::fmt::Display) -> Hold {
    eprintln!(
        "banto: 保持期間を過ぎた時系列データファイル {name} の 2 段目を確かめられないので残します（次の削除でやり直します）: {err}"
    );
    Hold::Unchecked
}

/// ロックの外の確かめ（モジュール doc の 1）。
async fn precheck(
    place: &DataPlace,
    root: &Arc<dyn ArchiveDir>,
    name: &str,
    now_ms: i64,
) -> Result<Approved, Hold> {
    let reader = TsReader::open_in(place, name)
        .await
        .map_err(|err| unchecked(name, err))?;
    let result = precheck_open(&reader, root, name, now_ms).await;
    reader.close().await;
    result
}

async fn precheck_open(
    reader: &TsReader,
    root: &Arc<dyn ArchiveDir>,
    name: &str,
    now_ms: i64,
) -> Result<Approved, Hold> {
    let source = source_of(reader, name).map_err(|err| unchecked(name, err))?;
    let data_version = reader
        .data_version()
        .await
        .map_err(|err| unchecked(name, err))?;
    if data_version.is_none() || source.file_id().is_none() {
        return Err(Hold::NoVersion);
    }
    let file = TstoreFile {
        source: source.clone(),
        data_version,
        content_hash: None,
    };
    let root = Arc::clone(root);
    let verdict = blocking(move || -> Result<Result<Approved, Hold>, String> {
        let dir = open_marker_dir(&*root, &source)?;
        let (checked, unreadable) = match &dir {
            Some(dir) => read_markers(&**dir, &source)?,
            None => (Vec::new(), Vec::new()),
        };
        let valid = match judge(&file, &checked, &unreadable, now_ms) {
            Ok(valid) => valid,
            Err(hold) => return Ok(Err(hold)),
        };
        let dir = dir.expect("有効な印があれば置き場はある");
        let stamping = StampingSha256 {
            dir: &*dir,
            stamps: RefCell::new(Vec::new()),
        };
        let rehashed = CheckedManifest::check(
            valid.manifest().clone(),
            &DirProbe::new(&*dir),
            Some(&stamping),
        )
        .map_err(|err| err.to_string())?;
        if !rehashed.is_complete() {
            return Ok(Err(Hold::HashMismatch));
        }
        Ok(Ok(Approved {
            file_id: file.source.file_id().map(str::to_string),
            data_version,
            manifest: valid.manifest().clone(),
            stamps: stamping.stamps.into_inner(),
        }))
    })
    .await
    .map_err(|err| unchecked(name, err))?
    .map_err(|err| unchecked(name, err))?;
    verdict
}

/// ロックの下で候補 1 つずつに呼ぶ判定（モジュール doc の 2）。複製して渡せる。
#[derive(Clone)]
pub struct Checker {
    inner: Arc<CheckerInner>,
}

struct CheckerInner {
    place: DataPlace,
    root: Arc<dyn ArchiveDir>,
    approved: HashMap<String, Approved>,
    now_ms: i64,
    /// ロックの下で断った元。
    refused: Mutex<Vec<(String, Hold)>>,
}

impl Checker {
    /// 候補 `info` を消してよいか。外の確かめを通っていない候補は偽。
    pub fn check(&self, info: DataFileInfo) -> impl Future<Output = bool> + Send + 'static {
        let inner = Arc::clone(&self.inner);
        async move {
            let name = file_name_of(&info);
            let Some(approved) = inner.approved.get(&name) else {
                return false;
            };
            match recheck(&inner, &name, approved).await {
                Ok(()) => true,
                Err(hold) => {
                    inner
                        .refused
                        .lock()
                        .expect("refused の lock")
                        .push((name, hold));
                    false
                }
            }
        }
    }
}

async fn recheck(inner: &CheckerInner, name: &str, approved: &Approved) -> Result<(), Hold> {
    let reader = TsReader::open_in(&inner.place, name)
        .await
        .map_err(|err| unchecked(name, err))?;
    let opened = async {
        let source = source_of(&reader, name).map_err(|err| unchecked(name, err))?;
        let data_version = reader
            .data_version()
            .await
            .map_err(|err| unchecked(name, err))?;
        Ok::<_, Hold>((source, data_version))
    }
    .await;
    // 消す前に閉じる（Windows では開いたままだと消せない）。
    reader.close().await;
    let (source, data_version) = opened?;
    if source.file_id() != approved.file_id.as_deref() || data_version != approved.data_version {
        return Err(Hold::ChangedSinceCheck);
    }
    let file = TstoreFile {
        source: source.clone(),
        data_version,
        content_hash: None,
    };
    let root = Arc::clone(&inner.root);
    let (approved, now_ms) = (approved.clone(), inner.now_ms);
    blocking(move || -> Result<Result<(), Hold>, String> {
        let dir = open_marker_dir(&*root, &source)?;
        let (checked, unreadable) = match &dir {
            Some(dir) => read_markers(&**dir, &source)?,
            None => (Vec::new(), Vec::new()),
        };
        let valid = match judge(&file, &checked, &unreadable, now_ms) {
            Ok(valid) => valid,
            Err(hold) => return Ok(Err(hold)),
        };
        // 同じ世代・同じ `written_at_ms` で、一覧（大きさ・ハッシュ）も同じ印か。
        if *valid.manifest() != approved.manifest {
            return Ok(Err(Hold::ChangedSinceCheck));
        }
        let dir = dir.expect("有効な印があれば置き場はある");
        // 外で SHA-256 を読み直した成果物が、同じファイルのまま変わっていないか（読み直さない）。
        for (path, stamp) in &approved.stamps {
            let Some(opened) = dir
                .open_read(path)
                .map_err(|err| format!("{path} を開けません: {err}"))?
            else {
                return Ok(Err(Hold::ChangedSinceCheck));
            };
            let now = stamp_of(&opened).map_err(|err| format!("{path} の跡を読めません: {err}"))?;
            if now != *stamp {
                return Ok(Err(Hold::ChangedSinceCheck));
            }
        }
        Ok(Ok(()))
    })
    .await
    .map_err(|err| unchecked(name, err))?
    .map_err(|err| unchecked(name, err))?
}

/// 本番の削除を有効にするか（#1306 ⑤b で true。設計書 §12 の 4）。製品の読み出し（トレンド・日報・
/// 期間 CSV）は 2 段目も読み（#1449〜#1459）、⑤a（#1460・#1461）で SQLite を片付けた後も同じ結果に
/// なる受入・外でハッシュを確かめた成果物を削除まで保つこと・退避からの書き出し直しを試験にした。
/// false に戻すと何も片付けず、残した件数をログに出すだけ（[`hold_all`]）。
pub const ARCHIVE_PRUNE_ENABLED: bool = true;

/// 本番の削除の口（[`crate::retention::pruner_for`]）。[`ARCHIVE_PRUNE_ENABLED`] が true なら
/// [`prune_archived`]（消す代わりに退避へ移し、退避の 30 日の掃除もする）。
pub async fn prune_for_production(
    collect: &CollectorService,
    retention_days: u32,
    today: LocalDate,
    now_ms: i64,
) -> Result<ArchivedPrune, String> {
    if ARCHIVE_PRUNE_ENABLED {
        prune_archived(collect, retention_days, today, now_ms).await
    } else {
        hold_all(collect, retention_days, today).await
    }
}

/// 保持期間を過ぎた元を数えてログに 1 行出すだけで、何も消さない（書き手のロックも取らない）。
async fn hold_all(
    collect: &CollectorService,
    retention_days: u32,
    today: LocalDate,
) -> Result<ArchivedPrune, String> {
    let place = collect.data_place();
    let pinned = collect.pinned_data_dates().await;
    let count = blocking(move || place.plan_prune(retention_days, today, &pinned))
        .await?
        .map_err(|err| err.to_string())?
        .deleted
        .len();
    if count > 0 {
        eprintln!(
            "banto: 保持期間を過ぎた時系列データファイル {count} 件を、2 段目の読み出しへの配線まで消さずに残しました"
        );
    }
    Ok(ArchivedPrune::default())
}

/// 収集サービスを通して、保持期間を過ぎて 2 段目の条件を満たす元だけを、消さずに退避
/// （[`EVACUATED_DIR`]）へ移す（[`prune_for_production`] が有効のとき）。移した元には移した時刻の
/// 印を並べて置き、続けて退避の掃除（[`sweep_evacuated`]）を回す。`now_ms` は判定の今（印の
/// 経過時間・移した時刻・退避の経過時間）。
pub async fn prune_archived(
    collect: &CollectorService,
    retention_days: u32,
    today: LocalDate,
    now_ms: i64,
) -> Result<ArchivedPrune, String> {
    let place = collect.data_place();
    let pinned = collect.pinned_data_dates().await;
    let root = archive_root(&place);
    let action = evacuate_action();
    let mut result = prune_archived_with(
        &place,
        Arc::clone(&root),
        &pinned,
        retention_days,
        today,
        now_ms,
        |checker| {
            collect.prune_data_files_checked_as(retention_days, today, &action, move |info| {
                checker.check(info)
            })
        },
    )
    .await?;
    let moved: Vec<String> = result
        .deleted
        .iter()
        .filter_map(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    result.swept = blocking(move || {
        stamp_evacuated(&*root, &moved, now_ms);
        sweep_evacuated(&*root, now_ms)
    })
    .await?;
    Ok(result)
}

/// 退避へ移した元 `names` に、移した時刻 `now_ms` の印（[`evacuated_mark_name`]、空のファイル）を
/// 並べて置く。改名だけでは更新時刻が変わらないことがあるので、経過は印の名前の時刻で数える。
/// 置けなければ警告だけ（印の無い本体は次の掃除が見つけて、そのときを移した時刻として印を置く）。
pub fn stamp_evacuated(root: &dyn ArchiveDir, names: &[String], now_ms: i64) {
    if names.is_empty() {
        return;
    }
    let dir = match root.open_dir(EVACUATED_DIR) {
        Ok(Some(dir)) => dir,
        Ok(None) => {
            eprintln!(
                "banto: 退避のフォルダ {} が見つからないので、移した時刻の印を置けません（次の掃除で置きます）",
                root.display_path().join(EVACUATED_DIR).display()
            );
            return;
        }
        Err(err) => {
            eprintln!(
                "banto: 退避のフォルダ {} を開けないので、移した時刻の印を置けません（次の掃除で置きます）: {err}",
                root.display_path().join(EVACUATED_DIR).display()
            );
            return;
        }
    };
    for name in names {
        let mark = evacuated_mark_name(name, now_ms);
        if let Err(err) = dir.create_new(&mark) {
            eprintln!(
                "banto: 退避した {name} に移した時刻の印 {mark} を置けません（次の掃除で置きます）: {err}"
            );
        }
    }
    if let Err(err) = dir.sync() {
        eprintln!("banto: 退避のフォルダの印を確定できません: {err}");
    }
}

/// 退避の掃除（#1306 ⑤b、オーナー決定 2026-12-08）。退避の中の元ごとに、移した時刻の印の
/// **いちばん新しい時刻**から [`EVACUATED_KEEP_MS`]（30 日）以上たったものを、`-wal` → `-shm` →
/// `-journal` → 本体 → 印の順に消す（印を最後に消すので、途中で失敗しても次の掃除でやり直せる）。
/// 印の時刻が今より先（時計の巻き戻り）なら消さない。印の無い本体（印を置く前に止まった）には
/// 今を移した時刻として印を置き、そこから数える。消す失敗・読めない退避は警告だけで続ける。
/// 退避から消した本体の名前を返す（名前の順）。
pub fn sweep_evacuated(root: &dyn ArchiveDir, now_ms: i64) -> Vec<String> {
    use std::collections::{BTreeMap, BTreeSet};
    let warn = |what: &str, err: &dyn std::fmt::Display| {
        eprintln!(
            "banto: 退避した時系列データファイルの掃除で {what} に失敗しました（次の掃除でやり直します）: {err}"
        );
    };
    let dir = match root.open_dir(EVACUATED_DIR) {
        Ok(Some(dir)) => dir,
        Ok(None) => return Vec::new(),
        Err(err) => {
            warn("退避のフォルダを開くの", &err);
            return Vec::new();
        }
    };
    let names = match dir.list_names() {
        Ok(names) => names,
        Err(err) => {
            warn("退避のフォルダの一覧", &err);
            return Vec::new();
        }
    };
    let mut marks: BTreeMap<String, Vec<(String, i64)>> = BTreeMap::new();
    let mut bodies = BTreeSet::new();
    for name in &names {
        if let Some((base, at_ms)) = parse_evacuated_mark(name) {
            marks
                .entry(base.to_string())
                .or_default()
                .push((name.clone(), at_ms));
        } else if banto_tstore::parse_data_file_info(std::path::Path::new(""), name).is_some() {
            bodies.insert(name.clone());
        }
    }
    let mut changed = false;
    for body in bodies.iter().filter(|body| !marks.contains_key(*body)) {
        let mark = evacuated_mark_name(body, now_ms);
        match dir.create_new(&mark) {
            Ok(_) => changed = true,
            Err(err) => warn(&format!("{body} の移した時刻の印 {mark} の作成"), &err),
        }
    }
    let mut swept = Vec::new();
    let mut in_future = 0usize;
    for (base, list) in &marks {
        let newest = list.iter().map(|(_, at)| *at).max().expect("1 つ以上");
        if newest > now_ms {
            in_future += 1;
            continue;
        }
        if now_ms - newest < EVACUATED_KEEP_MS {
            continue;
        }
        let mut removed = true;
        for target in [
            format!("{base}-wal"),
            format!("{base}-shm"),
            format!("{base}-journal"),
            base.clone(),
        ] {
            if let Err(err) = dir.remove(&target) {
                warn(&format!("{target} の削除"), &err);
                removed = false;
                break;
            }
        }
        if !removed {
            continue;
        }
        changed = true;
        if bodies.contains(base) {
            swept.push(base.clone());
        }
        for (mark, _) in list {
            if let Err(err) = dir.remove(mark) {
                warn(&format!("{mark} の削除"), &err);
            }
        }
    }
    if in_future > 0 {
        eprintln!(
            "banto: 退避した時系列データファイル {in_future} 件は、移した時刻が今より先（時計の巻き戻り）なので消さずに残しました"
        );
    }
    if !swept.is_empty() {
        eprintln!(
            "banto: 退避から 30 日を過ぎた時系列データファイル {} 件を消しました",
            swept.len()
        );
    }
    if changed {
        if let Err(err) = dir.sync() {
            warn("退避のフォルダの確定", &err);
        }
    }
    swept
}

/// [`prune_archived`] の、ロックの下の削除（`prune`。[`Checker`] を受けて
/// `prune_files_checked` を呼ぶ）と置き場の根を差し込める版（試験用に公開）。`pinned` は
/// 外の確かめから外す日付の目安（正しさはロックの下の `prune_files_checked` が守る）。
pub async fn prune_archived_with<P, PF>(
    place: &DataPlace,
    root: Arc<dyn ArchiveDir>,
    pinned: &[LocalDate],
    retention_days: u32,
    today: LocalDate,
    now_ms: i64,
    prune: P,
) -> Result<ArchivedPrune, String>
where
    P: FnOnce(Checker) -> PF,
    PF: Future<Output = Result<PruneReport, TstoreError>>,
{
    let candidates = {
        let (place, pinned) = (place.clone(), pinned.to_vec());
        blocking(move || place.plan_prune(retention_days, today, &pinned))
            .await?
            .map_err(|err| err.to_string())?
            .deleted
    };
    let mut approved = HashMap::new();
    let mut held = Vec::new();
    for path in candidates {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        match precheck(place, &root, &name, now_ms).await {
            Ok(ok) => {
                approved.insert(name, ok);
            }
            Err(hold) => held.push((name, hold)),
        }
    }
    let checker = Checker {
        inner: Arc::new(CheckerInner {
            place: place.clone(),
            root,
            approved,
            now_ms,
            refused: Mutex::new(Vec::new()),
        }),
    };
    let report = prune(checker.clone())
        .await
        .map_err(|err| err.to_string())?;
    held.extend(
        checker
            .inner
            .refused
            .lock()
            .expect("refused の lock")
            .drain(..),
    );
    held.sort();
    let result = ArchivedPrune {
        deleted: report.deleted,
        held,
        swept: Vec::new(),
    };
    log_held(&result.held);
    Ok(result)
}

/// 保持期間を過ぎたのに残した件数を理由ごとにログへ出す（モジュール doc）。
fn log_held(held: &[(String, Hold)]) {
    if held.is_empty() {
        return;
    }
    let mut counts: Vec<(Hold, usize)> = Vec::new();
    for (_, hold) in held {
        match counts.iter_mut().find(|(h, _)| h == hold) {
            Some((_, n)) => *n += 1,
            None => counts.push((*hold, 1)),
        }
    }
    counts.sort();
    let detail = counts
        .iter()
        .map(|(hold, n)| format!("{} {n} 件", hold.label()))
        .collect::<Vec<_>>()
        .join("・");
    eprintln!(
        "banto: 保持期間を過ぎた時系列データファイル {} 件を、2 段目への書き出しを確かめられないため残しました（{detail}）。書き出しが続けて失敗しているとディスクが埋まります",
        held.len()
    );
}

#[cfg(test)]
#[path = "prune_tests.rs"]
mod tests;
