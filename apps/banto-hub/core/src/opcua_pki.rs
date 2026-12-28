//! OPC UA の自己署名の鍵と証明書の置き場（#634。2026-10-29 オーナー決定「採用する」）。
//!
//! banto-opcua の `ServerConfig::with_pki_dir`（tyaro/banto-opcua#23）に渡す
//! フォルダを決め、**秘密鍵を作る・読む前に**そのフォルダを用意して確かめる。
//! 以前は起動のたびに一時 PKI で RSA 鍵を作っていて遅かった（数秒〜10 秒超）。
//! `with_pki_dir` は初回だけ鍵と証明書を作り、次の起動からは再利用する。
//!
//! ## 置き場（[`pki_dir`]）
//!
//! - profile のフォルダを握って起動したとき（本番）: **profile の `data\` の本当のパス**の
//!   下の `opcua\pki`。`BANTO_HUB_DATA` で tstore の置き場を profile の外へ移していても、
//!   鍵は profile の中に置く（製品のルートや、profile をまたいで共有されうる場所に置かない）。
//!   profile の保護は `crate::profile_grant`（profile の単位）と、サービスの設定モード・
//!   運用モードの切り替え（木の全体）が担う。
//! - profile を握らずに起動したとき（テストなど）: 実効のデータのフォルダの下の
//!   `opcua\pki`。
//!
//! profile は 1 プロセスだけが握る（`crate::profile_lock`）ので、置き場は profile ごとに
//! 分かれ、別のプロセスと重ならない。同じプロセスの中では、`crate::opcua` の起動タスクが
//! 前の起動タスクの終わりを待ってから次を始める（#650 の起動の直列化）ので、同じ置き場への
//! 起動が重ならない（banto-opcua#23 の「同じ `pki_dir` を同時に起動する複数のサーバーで
//! 共有しない」を満たす）。
//!
//! ## 鍵を作る前の確かめ（[`prepare`]）
//!
//! - **Windows**: 親の `opcua` と置き場 `pki` が無ければ、保護された DACL（SYSTEM・
//!   Administrators のフルと、このプロセスの利用者の「変更」。サービス（LocalSystem）なら
//!   SYSTEM・Administrators だけ）で作る（`banto_safe_root::acl::create_dir_if_absent`。
//!   作ってから絞るまでの間に広い権限で見える時間を作らない）。その後、**固定の一覧**
//!   （`pki`・`pki\own`・`pki\private` の 3 フォルダと、証明書 `own\cert.der`・秘密鍵
//!   `private\private.pem` の 2 ファイル。banto-opcua の `with_pki_dir` の置き方で、Unix と
//!   同じ一覧）を 1 つずつ辿らずに開いて記述子を読み（`inspect_file`）、**許可リスト**で
//!   確かめる（#943 のレビュー P1・総点検 P1-1）。無い物は飛ばす（初回は banto-opcua が作る）。
//!   **中を辿らない**: banto-safe-root の `close_tree` が木のすべてのフォルダに置く印の
//!   ファイル（`.banto-safe-root`。SYSTEM・Administrators だけ、所有者 Administrators で、
//!   緩めても記述子は変えない）は、管理者でない利用者には `READ_CONTROL` でも開けないので、
//!   辿ると、一度でもサービス（運用モード）を通した profile でデスクトップが毎回断られる。
//!   印のファイル・`trusted`・`rejected`（クライアントの証明書が溜まる）は開かない。
//!   許可リストは次の相手:
//!   1. SYSTEM・Administrators（と、`exposure` が同じく信頼する TrustedInstaller）。
//!   2. このプロセスのトークンの利用者（実行しているアカウント）。
//!   3. **確かめ済みの profile の利用者**: 候補は、握った profile のフォルダ自身の DACL で、
//!      普通の許可の ACE（`INHERIT_ONLY` でないもの）を持ち、SID が利用者のアカウントの形
//!      （`S-1-5-21-…`・`S-1-12-1-…`）で、広いグループ（Domain Users など）でないもの。
//!      **SID の形だけでは、利用者と独自のドメイン（ローカル）グループを区別できない**（どちらも
//!      「ドメインの SID + RID」。#943 のレビュー P1）ので、候補をそのまま入れず、次の順で絞る
//!      （`profile_allowlist`）:
//!      1. **戻す相手の記録が使えるとき**（HKLM の `Owners`、`crate::profile_owners`。キーは
//!         握った profile の id で、`crate::runtime` が [`PkiProfile`] で渡す）: 候補のうち
//!         **記録にある SID だけ**。記録を書く `grant-profile-acl` とサービスの緩める側は、書く
//!         前に `ensure_user_account` で利用者のアカウントかを確かめているので、ここでは
//!         **名前の解決（`LookupAccountSidW`）をしない**（総点検 P2-2: サービス（LocalSystem）で
//!         DC・Entra に届かないときに、正当な構成の OPC UA を断らない）。
//!      2. **記録が無い・使えないとき**（サービスを入れていない、デスクトップだけの PC など。
//!         使えない記録は `crate::profile_grant::repair_plan` と同じく信じない）: 候補のうち、
//!         置き場・`opcua` で断る理由になりうる相手（許可の ACE の相手・所有者）だけを
//!         `owner_lookup`（`LookupAccountSidW`）で照会し、`SidTypeUser` だけを入れる。
//!         グループ・削除済み・名前を解決できない・確かめられない SID は入れず、断るときは
//!         その理由（グループか、DC・Entra に届かない可能性か）と直し方を添える。
//!         デスクトップだけの PC では、置き場は実行しているアカウントが自分の「変更」つきで
//!         作る（2 で通る）ので、ふつうは照会の要る相手がおらず、名前の解決は起きない。
//!
//!      profile の DACL は `grant-profile-acl`・サービスの設定モード ⇔ 運用モードの切り替えが
//!      決める（どちらも profile のフォルダを根に、木の全体へ同じ利用者を書く）。記録がある
//!      のに記録にない利用者（管理者が手で足した ACE など）は入れない（`grant-profile-acl` で
//!      足す）。デスクトップだけで使う継承の profile では候補が空になりうる（そのときは
//!      1・2 だけ）。profile を握らずに起動したとき（テストなど）も 1・2 だけ。
//!
//!   固定の一覧の物に次のものがあれば**鍵を作らず・読まずに**起動を断る:
//!   - 許可リストにない相手への**許可**の ACE（明示・継承・`INHERIT_ONLY` を問わず、マスクも
//!     問わない。多めに断る側に倒す）。`CREATOR OWNER`（`S-1-3-0`）などの継承専用の相手も、
//!     banto-safe-root が書く DACL（`create_dir_if_absent`・`relax_tree`・`close_tree`・
//!     `service_only`）には現れないので断る。広いグループ（[`BROAD_SIDS`] と、ドメインの
//!     Domain Users・Domain Guests・Domain Computers）は、理由の文言でその名前を出す。
//!   - 許可リストにない所有者（所有者は DACL に関わらず ACL を書き換えられる）。
//!   - null DACL・種類の分からない ACE・SID の読めない ACE。
//!   - reparse point（ジャンクション・シンボリックリンク）・ハードリンク（リンク数 2 以上）。
//!
//!   拒否の ACE は断らない（読める相手を減らすだけなので）。profile のフォルダの DACL を
//!   読めないときも断る（許可リストを決められないため）。一覧の物の種類（フォルダか
//!   ファイルか）の違いは、banto-opcua が `Error::Pki` で断る。
//!
//!   **親の `opcua`**（総点検 P2-1。Unix の「所有者が自分か root、他人が書けない」とそろえる）:
//!   別の利用者が `opcua` を先に作ったり、`opcua` に持つ削除の権利で `pki` を名前の変更で
//!   退かして入れ替えたりできないことを確かめる。次のものがあれば断る:
//!   - 許可リストにない所有者。
//!   - 許可リストにない相手への許可の ACE（`INHERIT_ONLY` でない、`opcua` 自身に効く物）で、
//!     マスクに `DELETE`・`FILE_DELETE_CHILD`・`WRITE_DAC`・`WRITE_OWNER` か、汎用の
//!     `GENERIC_ALL`（展開すると `FILE_ALL_ACCESS` で上を含む）・`GENERIC_WRITE`（ファイルの
//!     展開には上を含まないが、多めに断る側に倒す）があるもの。
//!   - reparse point・null DACL・種類の分からない ACE・SID の読めない ACE（`pki` と同じ）。
//!
//!   読む・辿る・作る（`FILE_ADD_FILE`・`FILE_ADD_SUBDIRECTORY` など）だけの許可は許す。継承の
//!   既定の profile（デスクトップだけ、ProgramData の下）では、Users に「読み取りと実行」と
//!   「作成」だけの継承の ACE が付き、それを断ると起動できないため。`INHERIT_ONLY` の ACE
//!   （`CREATOR OWNER` など）も `opcua` 自身には効かないので許す（`pki` は保護された DACL で
//!   作り、既にあれば上の一覧で確かめる）。
//! - **Unix**（本番の対象外）: banto-opcua が鍵のフォルダを 0700・鍵を 0600 にする。ここでは、既にある鍵が
//!   グループ・他人に開いている（`mode & 0o077`）、置き場・`own`・`private` と
//!   証明書がグループ・他人に書ける（`mode & 0o022`）、どれかがシンボリックリンクなら断る。
//!   **所有者**も確かめる（#943 のレビュー P1）: 置き場・`own`・`private`・証明書・鍵の
//!   所有者の UID が、実行している利用者の実効 UID と違えば断る（別の利用者が持つ `0700` の
//!   フォルダ・`0600` の鍵を、root で動く Hub が使い回さない・その所有者に読ませない）。
//!   親の `opcua` は、所有者が実行している利用者か root で、グループ・他人に書けないこと。
//!   実効 UID は、既にある依存の `sysinfo` で自分のプロセスの実効 UID を読む（`libc` を
//!   足さない。読めなければ断る）。置き場がなければ 0700 で作る（既にある置き場の権限は
//!   書き換えない）。所有者は実効 UID との一致が必須なので、同じ profile を利用者
//!   （デスクトップ）と root（サービス）で行き来すると断られる（`chown` で揃える。総点検
//!   P3-1。Unix は本番の対象でないので変えない）。
//!
//! ### 親を辿らずに作る・確かめる（両方の OS。#943 のレビュー P2）
//!
//! データのフォルダから `opcua`、`opcua/pki` へと 1 段ずつ、**最後の要素のリンクを辿らずに**
//! 確かめながら作る（`create_dir_all` で辿らない）。各段がリンク（Unix はシンボリックリンク、
//! Windows は reparse point = ジャンクション・シンボリックリンクなど）か、フォルダでなければ
//! 断る。無ければ作り（Unix は 0700、Windows は `opcua`・`pki` とも上の保護された DACL）、
//! 作ったあともう一度確かめる。最後に、置き場の本当のパス（`canonicalize`。Windows では
//! `GetFinalPathNameByHandleW`）が、データのフォルダの本当のパスの下にあることを確かめる
//! （`check_inside`）。`opcua`・`pki` がリンクでないと確かめたあとでは、データのフォルダが
//! どこを指していても置き場はその本当のパスの `opcua/pki` になるので、**この確かめは常に
//! 成り立つ**（総点検 6）。確かめどうしの間にすり替えられた場合の網として残す（安い）。
//!
//! - **データのフォルダ自身とその上は確かめない**: 本番ではデータのフォルダは握った profile の
//!   `data\` の本当のパスで、profile の仕組み（`crate::profile_lock`・`crate::profile_grant`）が
//!   起動時に確かめてある、という前提に立つ。profile を握らないとき（テストなど）は、実効の
//!   データのフォルダを `create_dir_all` で作る。
//! - Windows で `pin_dir`（ハンドルを握って相対で作る）を使わないのは、それが
//!   `WRITE_DAC | WRITE_OWNER` を求めるため（設定モードの profile では、デスクトップの利用者は
//!   「変更」しか持たず開けない）。代わりに、読むだけの権利で辿らずに開く `inspect_file` で
//!   各段を確かめる。確かめから使うまでの間のすり替えは、デスクトップでは下の競合と同じく
//!   防がない（サービスは次の節で握って防ぐ）。
//!
//! ### サービスでは置き場の木を握る（#623 PR6）
//!
//! LocalSystem のサービスは、利用者が「変更」できた profile の木を扱う。置き場の確かめ
//! （[`prepare`]）はパスのまま確かめて手放すので、その後で `own`・`private` などをジャンクション
//! に替えられると、LocalSystem が `cert.der`・`private.pem` を任意の場所に書く・消す
//! （banto-opcua の片割れの削除）・利用者が仕込んだ鍵を読む。そこで profile を運用モードで
//! 握っているとき（`crate::profile_lock::ProfileDirs::checked_access` が `Some`。[`PkiProfile::pin`]）
//! だけ、`crate::opcua` の起動の前に [`pin`] で、握った `data` を親にして `opcua`・`pki`・`own`・
//! `private`・`trusted`・`rejected` を 1 段ずつ辿らずに開いて握る（`SafeRoot::open_managed_under`。
//! 無ければ運用モードの形で作る。リンク・フォルダでない・所有者が想定外なら断る）。握った
//! ハンドルは名前の変更・削除を許さないので、握っている間はどの段も退かせない・リンクに替え
//! られない。banto-opcua には握った `pki` の本当のパスを渡し、その後で [`prepare`] の ACL の
//! 確かめもそのまま行う。握った木は listener が動いている間持ち、止めたら離す（無効の間は
//! 握らない）。デスクトップ・コンソールは今まで通りパスのまま（握らない）。
//!
//! **守れないこと**: 鍵・証明書の**ファイル**（`own\cert.der`・`private\private.pem`、
//! `trusted`・`rejected` の中の証明書）は握らない。無いときに握ると空のファイルを作り、
//! banto-opcua の初回の生成（片割れの判定）が壊れるため。ファイル単位のリンク（シンボリック
//! リンク・ハードリンク）は、既にある物は [`prepare`] が断るが、確かめてから banto-opcua が
//! 開くまでの間に作られた物は防がない（フォルダを握っているので、作れるのはそのフォルダに
//! 書ける相手 - 運用モードでは SYSTEM・Administrators だけ - に限られる）。
//!
//! 断ったとき・banto-opcua の `Error::Pki` のときは、理由をログと状態の API
//! （`GET /api/opcua-status` の `failed`）に出す（`crate::opcua`）。原因を直したあと、
//! 同じ設定をもう一度保存すれば再試行になる。置き場を消せば、次の起動で保護された形で
//! 作り直し、鍵と証明書も作り直す（クライアントは新しい証明書を信頼し直す）。
//!
//! 確かめてから banto-opcua が鍵を作るまでの間に ACL を変えられる競合は防がない
//! （置き場は保護された DACL なので、変えられるのは SYSTEM・Administrators・
//! 許可された利用者だけ）。profile のフォルダは本当のパスの最後の要素を辿らずに開いて
//! 読むが、途中の要素は辿る（profile は起動時に握って確かめてある）。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use banto_safe_root::{DirAccess, ManagedDir, ManagedSet, ManagedSpec, SafeRoot};

/// 置き場の、データのフォルダからの相対（`opcua/pki`）。
const PKI_SUBDIRS: [&str; 2] = ["opcua", "pki"];

/// データのフォルダ `data_dir` の下の、OPC UA の鍵と証明書の置き場。
pub(crate) fn pki_dir(data_dir: &Path) -> PathBuf {
    PKI_SUBDIRS
        .iter()
        .fold(data_dir.to_path_buf(), |dir, name| dir.join(name))
}

/// 広いグループの SID（Windows）。許可リストの外の相手のうち、断る理由の文言で名前を出す
/// もの。profile の DACL にあっても許可リストに入れない。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const BROAD_SIDS: [(&str, &str); 20] = [
    ("S-1-1-0", "Everyone"),
    ("S-1-2-0", "LOCAL"),
    ("S-1-2-1", "CONSOLE LOGON"),
    ("S-1-5-1", "DIALUP"),
    ("S-1-5-2", "NETWORK"),
    ("S-1-5-3", "BATCH"),
    ("S-1-5-4", "INTERACTIVE"),
    ("S-1-5-6", "SERVICE"),
    ("S-1-5-7", "ANONYMOUS LOGON"),
    ("S-1-5-11", "Authenticated Users"),
    ("S-1-5-13", "TERMINAL SERVER USER"),
    ("S-1-5-14", "REMOTE INTERACTIVE LOGON"),
    ("S-1-5-32-545", "Users"),
    ("S-1-5-32-546", "Guests"),
    ("S-1-5-32-547", "Power Users"),
    ("S-1-5-32-555", "Remote Desktop Users"),
    ("S-1-5-113", "Local account"),
    (
        "S-1-5-114",
        "Local account and member of Administrators group",
    ),
    ("S-1-15-2-1", "ALL APPLICATION PACKAGES"),
    ("S-1-15-2-2", "ALL RESTRICTED APPLICATION PACKAGES"),
];

/// `sid` が広いグループなら、その名前（表示用）。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn broad_group_name(sid: &str) -> Option<&'static str> {
    if let Some((_, name)) = BROAD_SIDS.iter().find(|(broad, _)| *broad == sid) {
        return Some(name);
    }
    // ドメインの相対 ID: 513 = Domain Users、514 = Domain Guests、515 = Domain Computers。
    let rest = sid.strip_prefix("S-1-5-21-")?;
    match rest.rsplit('-').next()? {
        "513" => Some("Domain Users"),
        "514" => Some("Domain Guests"),
        "515" => Some("Domain Computers"),
        _ => None,
    }
}

/// 握った profile（モジュール doc の許可リストの 3 を決める材料）。
#[derive(Debug, Clone)]
pub struct PkiProfile {
    /// profile のフォルダの本当のパス（その DACL から利用者の候補を取る）。
    pub dir: PathBuf,
    /// profile の id（HKLM の戻す相手の記録 `Owners`、`crate::profile_owners` を読む鍵）。
    pub id: String,
    /// サービス（運用モード、`crate::profile_lock::ProfileDirs::checked_access` が `Some`）の
    /// ときだけ `Some`: 起動の前に置き場の木を握る材料（[`pin`]。#623 PR6）。デスクトップ・
    /// コンソールは `None`（今まで通りパスのまま）。
    pub pin: Option<PkiPinBase>,
}

/// 置き場の木を握る材料（#623 PR6。モジュール doc「サービスでは置き場の木を握る」）。
#[derive(Debug, Clone)]
pub struct PkiPinBase {
    /// 握った profile（所有者の確かめの相手を持つ）。
    pub profile: Arc<SafeRoot>,
    /// 握った profile の `data`（ここを親にする。2 回握らない）。
    pub data: Arc<ManagedDir>,
    /// 無いフォルダを作るときの形（運用モードの形。`ProfileDirs::checked_access`）。
    pub access: DirAccess,
}

/// 握る置き場の木（`data` の下。[`PKI_SUBDIRS`] と、async-opcua の証明書の置き場が使う
/// 4 つのフォルダ）。親から 1 段ずつ、無ければ作る。
const PKI_PIN_SPECS: [ManagedSpec; 6] = [
    pin_spec("opcua", None),
    pin_spec("pki", Some("opcua")),
    pin_spec("own", Some("pki")),
    pin_spec("private", Some("pki")),
    pin_spec("trusted", Some("pki")),
    pin_spec("rejected", Some("pki")),
];

const fn pin_spec(name: &'static str, parent: Option<&'static str>) -> ManagedSpec {
    ManagedSpec {
        key: name,
        parent,
        name,
        create: true,
    }
}

/// 握った置き場の木（#623 PR6）。OPC UA サーバーが動いている間 `crate::opcua` が持ち、
/// 止めたら drop で離す。
#[derive(Debug)]
pub(crate) struct PkiPin {
    /// 握ったフォルダの組（持っているだけで、途中の段を名前の変更で退かせない・消せない）。
    _held: ManagedSet,
    /// 置き場 `pki` の本当のパス（握ったハンドルの本当のパス）。
    dir: PathBuf,
}

impl PkiPin {
    /// 置き場 `pki` の本当のパス。banto-opcua の `with_pki_dir` にはこれを渡す。
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }
}

/// サービスの起動の前に、置き場の木 `data\opcua\pki\{own,private,trusted,rejected}` を、
/// 握った `data` から 1 段ずつ辿らずに開いて握る（無ければ `access` の形で作る）。どれかが
/// リンク（ジャンクション・シンボリックリンク）・フォルダでない・所有者が想定外なら、鍵を
/// 作らず・読まずに断る（理由はログと状態の API に出す）。同期の I/O なので、blocking 用の
/// スレッドで呼ぶ。
pub(crate) fn pin(base: &PkiPinBase) -> Result<PkiPin, String> {
    let held = base
        .profile
        .open_managed_under(&base.data, &PKI_PIN_SPECS, Some(&base.access))
        .map_err(|stop| {
            format!(
                "OPC UA の鍵と証明書の置き場（{}）を握れないため、鍵を作らず（読まず）に止めました: {stop}。リンク（ジャンクション・シンボリックリンク）やファイルに置き換わっていれば、それを消してから、同じ設定でもう一度保存すると再試行します",
                pki_dir(base.data.path()).display()
            )
        })?;
    let dir = held
        .get("pki")
        .expect("PKI_PIN_SPECS に並べた key は開いてある")
        .final_path()
        .to_path_buf();
    Ok(PkiPin { _held: held, dir })
}

/// 鍵と証明書の置き場 `dir` を用意し、許されていない利用者が鍵を読めない（書けない）
/// ことを確かめる（モジュール doc「鍵を作る前の確かめ」）。`profile` は握った profile で、
/// その DACL で許可されている利用者のうち、確かめ済みの記録にある（記録が無ければ利用者の
/// アカウントに解決できる）ものも許可リストに入る（Windows）。
/// 断るときは、ログと状態の API に出す理由（直し方つき）を返す。同期の I/O なので、
/// blocking 用のスレッドで呼ぶ。
pub(crate) fn prepare(dir: &Path, profile: Option<&PkiProfile>) -> Result<(), String> {
    imp::prepare(dir, profile).map_err(|reason| {
        format!(
            "OPC UA の鍵と証明書の置き場（{}）を使えないため、鍵を作らず（読まず）に止めました: {reason}。原因を直してから、同じ設定でもう一度保存すると再試行します（置き場を消すと、次の起動で保護された形で作り直し、鍵と証明書も作り直します）",
            dir.display()
        )
    })
}

/// 置き場と、それを使うときの確かめに要る profile（サーバーの起動と、証明書の API が共有する。
/// #1017）。
#[derive(Debug, Clone)]
pub(crate) struct PkiPlace {
    /// 置き場（[`pki_dir`] の形）。
    pub(crate) dir: PathBuf,
    /// 握った profile（[`prepare`]・[`pin`]）。
    pub(crate) profile: Option<PkiProfile>,
}

/// 確かめた置き場。サービスでは、これを持つ間だけ木を握る。
#[derive(Debug)]
pub(crate) struct OpenedPki {
    dir: PathBuf,
    pin: Option<PkiPin>,
}

impl OpenedPki {
    /// banto-opcua に渡すパス（サービスでは、握ったハンドルの本当のパス）。
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// 握った木（サービスだけ）。サーバーが動いている間 `crate::opcua` が持つ。
    pub(crate) fn into_pin(self) -> Option<PkiPin> {
        self.pin
    }
}

/// 置き場 `dir` を使う前の決まり。サービス（`profile.pin` が `Some`）では木を握り（[`pin`]）、
/// どちらでも [`prepare`] で用意して確かめる。鍵・証明書・信頼の一覧に触るものは、必ず先に
/// これを通す。サーバーが動いていて木を握っている間に重ねて呼んでもよい（握りはフォルダの
/// 改名・削除だけを断り、重ねて開くことは許す）。同期の I/O なので、blocking 用のスレッドで呼ぶ。
pub(crate) fn open(dir: &Path, profile: Option<&PkiProfile>) -> Result<OpenedPki, String> {
    let pin = match profile.and_then(|p| p.pin.as_ref()) {
        Some(base) => Some(pin(base)?),
        None => None,
    };
    let dir = pin
        .as_ref()
        .map_or_else(|| dir.to_path_buf(), |pin| pin.dir().to_path_buf());
    prepare(&dir, profile)?;
    Ok(OpenedPki { dir, pin })
}

impl PkiPlace {
    /// [`open`]。
    pub(crate) fn open(&self) -> Result<OpenedPki, String> {
        open(&self.dir, self.profile.as_ref())
    }

    /// 置き場があるか（読むだけの操作が、使ったことの無い Hub に置き場を作らないため）。
    /// リンクは辿らない（あれば [`Self::open`] が断る）。
    pub(crate) fn exists(&self) -> std::io::Result<bool> {
        match std::fs::symlink_metadata(&self.dir) {
            Ok(_) => Ok(true),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// 証明書の API の応答・ログ・監査に出す理由から、絶対パスを除く（#1017）。置き換えても
    /// 絶対パスらしいものが残れば、理由ごと出さない。
    pub(crate) fn redact(&self, reason: &str) -> String {
        let mut known = vec![(self.dir.clone(), "置き場")];
        known.extend(
            data_dir_of(&self.dir)
                .ok()
                .map(|dir| (dir.to_path_buf(), "data")),
        );
        if let Some(profile) = &self.profile {
            known.push((profile.dir.clone(), "profile"));
            if let Some(base) = &profile.pin {
                known.push((base.data.path().to_path_buf(), "data"));
            }
        }
        let mut names: Vec<(String, &str)> = known
            .iter()
            .flat_map(|(path, name)| {
                let shown = path.display().to_string();
                let short = shown.strip_prefix(r"\\?\").map(str::to_owned);
                let long = (cfg!(windows) && short.is_none()).then(|| format!(r"\\?\{shown}"));
                [Some(shown), short, long]
                    .into_iter()
                    .flatten()
                    .map(|path| (path, *name))
                    .collect::<Vec<_>>()
            })
            .collect();
        // 長いものから置き換える（親を先に置き換えると、子の名前が残る）。
        names.sort_by_key(|(path, _)| std::cmp::Reverse(path.len()));
        let mut shown = reason.to_owned();
        for (path, name) in &names {
            shown = shown.replace(path.as_str(), &format!("<{name}>"));
        }
        let absolute = if cfg!(windows) {
            shown.contains(r":\") || shown.contains(r"\\")
        } else {
            shown.match_indices('/').any(|(at, _)| {
                at == 0 || shown[..at].ends_with([' ', '（', '(', '`', '"', ':', '、'])
            })
        };
        if absolute {
            "鍵と証明書の置き場を使えません（OPC UA の設定を保存して起動し直すと、状態に理由が出ます）"
                .to_owned()
        } else {
            shown
        }
    }
}

/// 置き場 `dir`（[`pki_dir`] の形）から、データのフォルダを取る。`…/opcua/pki` で
/// 終わっていなければ断る（1 段ずつ辿って確かめる範囲を決められない）。
#[cfg_attr(not(any(windows, unix)), allow(dead_code))]
fn data_dir_of(dir: &Path) -> Result<&Path, String> {
    let mut data = dir;
    for name in PKI_SUBDIRS.iter().rev() {
        if data.file_name().and_then(|n| n.to_str()) != Some(name) {
            return Err(format!(
                "置き場のパスが `…{sep}opcua{sep}pki` の形ではありません",
                sep = std::path::MAIN_SEPARATOR
            ));
        }
        data = data
            .parent()
            .ok_or_else(|| "置き場の親のデータのフォルダがありません".to_owned())?;
    }
    Ok(data)
}

/// 置き場の本当のパス `pki_real` が、データのフォルダの本当のパス `data_real` の下（同じ
/// パスは除く）にあるかを確かめる純関数（モジュール doc「親を辿らずに作る・確かめる」）。
#[cfg_attr(not(any(windows, unix)), allow(dead_code))]
fn ensure_inside(data_real: &Path, pki_real: &Path) -> Result<(), String> {
    if pki_real != data_real && pki_real.starts_with(data_real) {
        Ok(())
    } else {
        Err(format!(
            "置き場の本当のパス（{}）が、データのフォルダの本当のパス（{}）の下にありません（リンクで profile の外を指しています）",
            pki_real.display(),
            data_real.display()
        ))
    }
}

/// データのフォルダ `data_dir` と置き場 `dir` の本当のパスを読み、[`ensure_inside`] で
/// 確かめる（Windows の `canonicalize` は `GetFinalPathNameByHandleW`）。
#[cfg_attr(not(any(windows, unix)), allow(dead_code))]
fn check_inside(data_dir: &Path, dir: &Path) -> Result<(), String> {
    let real = |path: &Path| {
        std::fs::canonicalize(path)
            .map_err(|err| format!("{} の本当のパスを読めません: {err}", path.display()))
    };
    ensure_inside(&real(data_dir)?, &real(dir)?)
}

#[cfg(windows)]
mod imp {
    use std::path::Path;

    use banto_safe_root::acl::{self, Exposure, FileSecurity, InstallUserSid, ObservedDacl};
    use banto_safe_root::DirAccess;

    use crate::profile_grant::OwnerLookup;
    use crate::profile_mode::{check_stored_owners, StoredOwners};

    /// `ACE_HEADER.AceFlags` の `INHERIT_ONLY_ACE`・`INHERITED_ACE`。
    const INHERIT_ONLY_ACE: u8 = 0x08;
    const INHERITED_ACE: u8 = 0x10;

    /// 親の `opcua` で、許可リストの外の相手に許さない権利（モジュール doc「親の `opcua`」）と、
    /// その表示の名前。
    const PARENT_FORBIDDEN: [(u32, &str); 6] = [
        (0x0001_0000, "DELETE"),
        (0x0000_0040, "FILE_DELETE_CHILD"),
        (0x0004_0000, "WRITE_DAC"),
        (0x0008_0000, "WRITE_OWNER"),
        (0x1000_0000, "GENERIC_ALL"),
        (0x4000_0000, "GENERIC_WRITE"),
    ];

    pub(super) fn prepare(dir: &Path, profile: Option<&super::PkiProfile>) -> Result<(), String> {
        let source = profile.map(|profile| ProfileSource {
            dir: &profile.dir,
            // 確かめ済みの記録を先に使う（名前の解決は要らない。モジュール doc）。
            stored: check_stored_owners(crate::profile_owners::read_owners(&profile.id)),
            location: crate::profile_owners::owners_location(&profile.id),
        });
        prepare_in(dir, source, crate::profile_grant::win::owner_lookup)
    }

    /// 握った profile の、許可リストの 3 を決める材料（[`prepare_in`]）。
    pub(super) struct ProfileSource<'a> {
        /// profile のフォルダの本当のパス。
        pub(super) dir: &'a Path,
        /// HKLM の戻す相手の記録を確かめた結果。
        pub(super) stored: StoredOwners,
        /// 記録の場所の表示（理由の文言用）。
        pub(super) location: String,
    }

    /// [`prepare`] の本体。記録（`profile.stored`）と名前の照会（`lookup`）を外から受ける
    /// （テストは HKLM を読まない）。
    pub(super) fn prepare_in(
        dir: &Path,
        profile: Option<ProfileSource<'_>>,
        lookup: impl FnMut(&InstallUserSid) -> OwnerLookup,
    ) -> Result<(), String> {
        // `./data` のような `.` の要素は `inspect_file` が断るので、先に絶対パスにする
        // （Windows では `GetFullPathNameW` で `.`・`..` も畳む）。
        let dir =
            std::path::absolute(dir).map_err(|err| format!("パスを絶対パスにできません: {err}"))?;
        let data_dir = super::data_dir_of(&dir)?;
        // データのフォルダとその上は profile の仕組みが確かめてある前提（モジュール doc）。
        std::fs::create_dir_all(data_dir).map_err(|err| {
            format!(
                "データのフォルダ（{}）を作れません: {err}",
                data_dir.display()
            )
        })?;
        // このプロセスの利用者（デスクトップ）には「変更」。LocalSystem など利用者の
        // アカウントでなければ SYSTEM・Administrators だけ。
        let me = acl::current_user_sid().ok();
        let access = me
            .clone()
            .map(DirAccess::with_install_user)
            .unwrap_or_else(DirAccess::service_only);
        // profile のフォルダの DACL の候補（許可リストの 3 はこの中から、下で絞る）。
        let candidates = match &profile {
            Some(profile) => profile_users(profile.dir)?,
            None => Vec::new(),
        };
        let create_protected = |path: &Path| {
            acl::create_dir_if_absent(path, &access)
                .map(|_| ())
                .map_err(|err| format!("保護されたフォルダを作れません: {err}"))
        };
        // `opcua` → `opcua\pki` を 1 段ずつ、辿らずに確かめながら作る（#943 のレビュー P2）。
        let opcua = dir.parent().expect("data_dir_of が確かめた");
        let opcua_security = ensure_dir_step(opcua, || create_protected(opcua))?;
        ensure_dir_step(&dir, || create_protected(&dir))?;
        super::check_inside(data_dir, &dir)?;
        // 固定の一覧だけを確かめ、中を辿らない（総点検 P1-1。モジュール doc）。
        let own = dir.join("own");
        let private = dir.join("private");
        let mut inspected = Vec::new();
        // 種類（フォルダかファイルか）の違いは banto-opcua が `Error::Pki` で断る。
        for path in [
            dir.clone(),
            own.clone(),
            private.clone(),
            own.join("cert.der"),
            private.join("private.pem"),
        ] {
            // 無ければ飛ばす（初回は banto-opcua が作る）。
            if let Some(security) = acl::inspect_file(&path)
                .map_err(|err| format!("{} の権限を読めません: {err}", path.display()))?
            {
                inspected.push((path, acl::exposure(&security)));
            }
        }
        // 許可リストの 2・3（1 は `exposure` が理由にしない）。3 の名前の照会（記録が無い
        // とき）は、断る理由になりうる相手だけにする（モジュール doc）。
        let mut allowed: Vec<String> = me.iter().map(|sid| sid.as_str().to_owned()).collect();
        let mut referenced = parent_referenced(&opcua_security);
        for (_, exposures) in &inspected {
            for sid in exposures.iter().filter_map(exposure_sid) {
                if !referenced.iter().any(|known| known == sid) {
                    referenced.push(sid.to_owned());
                }
            }
        }
        referenced.retain(|sid| !allowed.contains(sid));
        let profile_list = match &profile {
            Some(profile) => profile_allowlist(
                &candidates,
                &referenced,
                &profile.stored,
                &profile.location,
                lookup,
            ),
            None => ProfileAllowlist::default(),
        };
        for user in profile_list.users {
            if !allowed.contains(&user) {
                allowed.push(user);
            }
        }
        let mut problems = Vec::new();
        // 親の `opcua` の所有者と ACL も確かめる（総点検 P2-1）。
        for reason in parent_refusals(&opcua_security, &allowed) {
            problems.push(format!("{}: {reason}", opcua.display()));
        }
        for (path, exposures) in &inspected {
            for exposure in exposures {
                if let Some(reason) = refusal(exposure, &allowed) {
                    problems.push(format!("{}: {reason}", path.display()));
                }
            }
        }
        if problems.is_empty() {
            return Ok(());
        }
        // profile の候補にいたのに許可リストに入れなかった相手の、理由と直し方。
        for (sid, note) in &profile_list.excluded {
            if !allowed.contains(sid) {
                problems.push(format!(
                    "profile の利用者の候補 {sid} を許可リストに入れていません: {note}"
                ));
            }
        }
        Err(format!(
            "許されていない利用者が読める（書ける）状態です（{}）",
            problems.join(" / ")
        ))
    }

    /// `exposure` の相手の SID（許可の ACE の相手・所有者）。
    fn exposure_sid(exposure: &Exposure) -> Option<&str> {
        match exposure {
            Exposure::AllowsOther { sid, .. } | Exposure::ForeignOwner(sid) => Some(sid),
            _ => None,
        }
    }

    /// 親の `opcua` で、許可リストに無ければ断る理由になる相手（[`parent_refusals`] と同じ
    /// 範囲: 所有者と、`INHERIT_ONLY` でなく [`PARENT_FORBIDDEN`] の権利を含む許可の ACE）。
    fn parent_referenced(security: &FileSecurity) -> Vec<String> {
        let mut sids: Vec<String> = Vec::new();
        for exposure in acl::exposure(security) {
            let sid = match &exposure {
                Exposure::ForeignOwner(sid) => sid,
                Exposure::AllowsOther {
                    flags, mask, sid, ..
                } if flags & INHERIT_ONLY_ACE == 0 && !parent_forbidden(*mask).is_empty() => sid,
                _ => continue,
            };
            if !sids.contains(sid) {
                sids.push(sid.clone());
            }
        }
        sids
    }

    /// 許可リストの 3 を決めた結果（[`profile_allowlist`]）。
    #[derive(Debug, Default, PartialEq, Eq)]
    pub(super) struct ProfileAllowlist {
        /// 許可リストに入れる profile の利用者。
        pub(super) users: Vec<String>,
        /// 候補だったが入れなかった相手と、その理由（直し方つき）。断るときの文言に足す。
        pub(super) excluded: Vec<(String, String)>,
    }

    /// profile の DACL の候補 `candidates` から、許可リストの 3 を決める純関数（モジュール doc
    /// の許可リストの 3）。`referenced` は置き場・`opcua` で断る理由になりうる相手。
    /// - 記録が使える（`StoredOwners::Valid`）: 候補のうち記録にある SID だけ。名前の解決は
    ///   しない（DC・Entra に依存しない。総点検 P2-2）。
    /// - 記録が無い・使えない: 候補のうち `referenced` にあるものだけを `lookup` で照会し、
    ///   利用者のアカウント（`SidTypeUser`）だけを入れる。グループ・削除済み・名前を解決
    ///   できない・確かめられない SID は入れない（#943 のレビュー P1）。使えない記録は信じない
    ///   （`crate::profile_grant::repair_plan` と同じく、断る側に倒す）。
    pub(super) fn profile_allowlist(
        candidates: &[String],
        referenced: &[String],
        stored: &StoredOwners,
        location: &str,
        mut lookup: impl FnMut(&InstallUserSid) -> OwnerLookup,
    ) -> ProfileAllowlist {
        let mut list = ProfileAllowlist::default();
        let record = match stored {
            StoredOwners::Valid(owners) => {
                for candidate in candidates {
                    if owners.iter().any(|owner| owner.as_str() == candidate) {
                        list.users.push(candidate.clone());
                    } else {
                        list.excluded.push((
                            candidate.clone(),
                            format!(
                                "戻す相手の記録（{location}）にありません（記録があるときは、確かめ済みの記録にある利用者だけを入れます。グループの ACE を入れないため）。この利用者に使わせるなら grant-profile-acl でこの利用者を足し、そうでなければ置き場からこの ACE を外してください"
                            ),
                        ));
                    }
                }
                return list;
            }
            StoredOwners::Unusable(reason) => {
                format!("戻す相手の記録（{location}）が使えない（{reason}）ため、")
            }
            StoredOwners::Missing => format!("戻す相手の記録（{location}）が無いため、"),
        };
        for candidate in candidates {
            if !referenced.contains(candidate) {
                continue;
            }
            let Ok(sid) = InstallUserSid::parse(candidate) else {
                continue;
            };
            let retry = "ドメイン・Entra に届くようになってから同じ設定でもう一度保存するか、grant-profile-acl で戻す相手の記録を作ってください（記録があれば名前の解決なしで確かめます）";
            let note = match lookup(&sid) {
                OwnerLookup::User => {
                    list.users.push(candidate.clone());
                    continue;
                }
                OwnerLookup::NotAUser => format!(
                    "{record}アカウントの種類を照会したところ、利用者のアカウントではありません（グループなど）。グループの ACE は許可リストに入れません。置き場（と profile）からグループの ACE を外し、使わせる利用者ごとに grant-profile-acl を実行してください"
                ),
                OwnerLookup::Unmapped { local: true } => format!(
                    "{record}アカウントの種類を照会したところ、この PC のローカルのアカウントにありません（削除済み）。置き場からこの ACE を外してください"
                ),
                OwnerLookup::Unmapped { local: false } => format!(
                    "{record}アカウントの種類を照会しましたが、名前を解決できません（DC・Entra に届かない可能性があります）。{retry}"
                ),
                OwnerLookup::LookupFailed(why) => format!(
                    "{record}アカウントの種類を照会しましたが、確かめられません（{why}。DC・Entra に届かない可能性があります）。{retry}"
                ),
            };
            list.excluded.push((candidate.clone(), note));
        }
        list
    }

    /// `path` を辿らずに開いて確かめ（`inspect_file`）、無ければ `create` で作ってもう一度
    /// 確かめる。reparse point・フォルダでないものは断る（モジュール doc「親を辿らずに作る・
    /// 確かめる」）。
    /// 確かめた記述子を返す。
    fn ensure_dir_step(
        path: &Path,
        create: impl FnOnce() -> Result<(), String>,
    ) -> Result<FileSecurity, String> {
        let inspect = || {
            acl::inspect_file(path)
                .map_err(|err| format!("{} を確かめられません: {err}", path.display()))
        };
        let security = match inspect()? {
            Some(security) => security,
            None => {
                create().map_err(|err| format!("{} を作れません: {err}", path.display()))?;
                inspect()?
                    .ok_or_else(|| format!("{} を作ったのに見つかりません", path.display()))?
            }
        };
        if security.is_reparse_point {
            return Err(format!(
                "{} がリンク（reparse point。ジャンクション・シンボリックリンクなど）です。リンクを消して、置き場を profile の中に作り直させてください",
                path.display()
            ));
        }
        if !security.is_dir {
            return Err(format!("{} がフォルダではありません", path.display()));
        }
        Ok(security)
    }

    /// profile のフォルダ自身の DACL で許可されている利用者のアカウント（モジュール doc の
    /// 許可リストの 3）。読めなければ断る（許可リストを決められない）。名前の解決はしない
    /// （モジュール doc。総点検 P2-2）。
    fn profile_users(profile: &Path) -> Result<Vec<String>, String> {
        let fail = |reason: String| {
            format!(
                "profile のフォルダ（{}）の権限を読めず、許可する利用者を決められません: {reason}",
                profile.display()
            )
        };
        let security = acl::inspect_file(profile)
            .map_err(|err| fail(err.to_string()))?
            .ok_or_else(|| fail("見つかりません".to_owned()))?;
        if security.is_reparse_point || !security.is_dir {
            return Err(fail(
                "リンク（reparse point）か、フォルダではありません".to_owned(),
            ));
        }
        Ok(profile_user_candidates(&security.dacl))
    }

    /// profile の DACL から、許可リストの 3 を取る純関数（名前の解決はしない）: 普通の許可の ACE（条件付き・オブジェクトの許可は入れない）で、`INHERIT_ONLY`
    /// でなく、SID が利用者のアカウントの形（`S-1-5-21-…`・`S-1-12-1-…`）で、広いグループ
    /// （Domain Users など）でないもの。null DACL なら空。
    pub(super) fn profile_user_candidates(dacl: &ObservedDacl) -> Vec<String> {
        let mut users: Vec<String> = Vec::new();
        for ace in dacl.aces.iter().flatten() {
            let candidate = ace.ace_type == acl::ACCESS_ALLOWED_ACE_TYPE
                && ace.flags & INHERIT_ONLY_ACE == 0
                && InstallUserSid::parse(&ace.sid).is_ok()
                && super::broad_group_name(&ace.sid).is_none();
            if candidate && !users.contains(&ace.sid) {
                users.push(ace.sid.clone());
            }
        }
        users
    }

    /// 親の `opcua` の記述子 `security` で断る理由（モジュール doc「親の `opcua`」。純関数）。
    /// `allowed` は許可リストの 2・3。許可の ACE は、`INHERIT_ONLY` でなく、相手が許可リストの
    /// 外で、[`PARENT_FORBIDDEN`] の権利を含むものだけを断る。ほかの理由は [`refusal`] と同じ。
    pub(super) fn parent_refusals(security: &FileSecurity, allowed: &[String]) -> Vec<String> {
        acl::exposure(security)
            .iter()
            .filter_map(|exposure| match exposure {
                Exposure::AllowsOther {
                    flags, mask, sid, ..
                } => {
                    if allowed.iter().any(|user| user == sid) || flags & INHERIT_ONLY_ACE != 0 {
                        return None;
                    }
                    let rights = parent_forbidden(*mask);
                    (!rights.is_empty()).then(|| {
                        format!(
                            "{}へ、中の物を消せる・入れ替えられる許可の ACE があります（{}。mask {mask:#x}）",
                            describe(sid),
                            rights.join("・")
                        )
                    })
                }
                other => refusal(other, allowed),
            })
            .collect()
    }

    /// `mask` に含まれる [`PARENT_FORBIDDEN`] の権利の名前。
    fn parent_forbidden(mask: u32) -> Vec<&'static str> {
        PARENT_FORBIDDEN
            .iter()
            .filter(|(bit, _)| mask & bit != 0)
            .map(|(_, name)| *name)
            .collect()
    }

    /// 相手の表示（広いグループなら名前つき）。
    fn describe(sid: &str) -> String {
        match super::broad_group_name(sid) {
            Some(name) => format!("広いグループ {name}（{sid}）"),
            None => format!("許可リストにない相手（{sid}）"),
        }
    }

    /// `exposure` の理由のうち、鍵の置き場で断るもの（モジュール doc）。`allowed` は許可リストの
    /// 2・3（実行しているアカウントと profile の利用者）。1（SYSTEM・Administrators・
    /// TrustedInstaller）は `exposure` が理由にしない。
    pub(super) fn refusal(exposure: &Exposure, allowed: &[String]) -> Option<String> {
        let is_allowed = |sid: &str| allowed.iter().any(|user| user == sid);
        match exposure {
            Exposure::ReparsePoint => Some("リンク（reparse point）です".to_owned()),
            Exposure::HardLinked(links) => {
                Some(format!("ハードリンクです（名前が {links} 個あります）"))
            }
            Exposure::ForeignOwner(sid) => {
                (!is_allowed(sid)).then(|| format!("所有者が{}です", describe(sid)))
            }
            Exposure::NullDacl => Some("DACL が無く、全員に開いています".to_owned()),
            Exposure::AllowsOther {
                flags, mask, sid, ..
            } => (!is_allowed(sid)).then(|| {
                let mut kind = String::new();
                if flags & INHERITED_ACE != 0 {
                    kind.push_str("・継承");
                }
                if flags & INHERIT_ONLY_ACE != 0 {
                    kind.push_str("・継承専用");
                }
                format!(
                    "{}への許可の ACE があります（mask {mask:#x}{kind}）",
                    describe(sid)
                )
            }),
            Exposure::UnknownAce { ace_type, .. } => Some(format!(
                "種類の分からない ACE があります（種類 {ace_type}）"
            )),
            Exposure::UnreadableSid { ace_type, .. } => {
                Some(format!("SID の読めない ACE があります（種類 {ace_type}）"))
            }
        }
    }
}

#[cfg(unix)]
mod imp {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    use std::path::Path;

    /// root の UID。
    const ROOT_UID: u32 = 0;

    /// 実行している利用者の実効 UID。既にある依存の `sysinfo` で、自分のプロセスの実効 UID を
    /// 読む（Linux は `/proc/self/status` の `Uid:` の 2 つ目）。`libc` を足さないため
    /// （`Cargo.lock` を変えない）。読めなければ断る（所有者を確かめられない）。
    fn effective_uid() -> Result<u32, String> {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
        let fail = |reason: &str| format!("実行している利用者の UID を読めません（{reason}）");
        let pid = sysinfo::get_current_pid().map_err(|err| fail(&err.to_string()))?;
        let mut system = System::new().map_err(|err| fail(&err.to_string()))?;
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            false,
            ProcessRefreshKind::nothing().with_user(UpdateKind::Always),
        );
        let uid = system
            .process(pid)
            .and_then(|process| process.effective_user_id())
            .ok_or_else(|| fail("自分のプロセスの実効 UID が取れません"))?;
        Ok(**uid)
    }

    /// 所有者の UID `owner` を、実行している利用者の実効 UID `me` と比べる純関数（#943 の
    /// レビュー P1）。`root_ok` なら root（UID 0）の所有も通す（親の `opcua`）。断るときは
    /// 直し方つきの理由を返す。
    pub(super) fn owner_refusal(path: &Path, owner: u32, me: u32, root_ok: bool) -> Option<String> {
        if owner == me || (root_ok && owner == ROOT_UID) {
            return None;
        }
        Some(format!(
            "{} の所有者（UID {owner}）が、実行している利用者（UID {me}）ではありません{}。`chown {me} {}` で直すか、置き場を消して作り直させてください",
            path.display(),
            if root_ok { "・root でもありません" } else { "" },
            path.display()
        ))
    }

    /// `path` を辿らずに確かめ（`symlink_metadata`）、無ければ 0700 で作ってもう一度確かめる。
    /// シンボリックリンク・フォルダでないものは断る（モジュール doc「親を辿らずに作る・
    /// 確かめる」）。umask に左右されないよう、作ったときは確かめたあと明示的に 0700 にする。
    /// 既にあるフォルダの権限は書き換えず、広ければ呼ぶ側の確かめで断る。
    fn ensure_dir_step(path: &Path) -> Result<(), String> {
        let fail = |err: std::io::Error| format!("{} を作れません: {err}", path.display());
        let created = match std::fs::symlink_metadata(path) {
            Ok(_) => false,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::DirBuilder::new().mode(0o700).create(path) {
                    Ok(()) => true,
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => false,
                    Err(err) => return Err(fail(err)),
                }
            }
            Err(err) => return Err(format!("{} を確かめられません: {err}", path.display())),
        };
        let metadata = std::fs::symlink_metadata(path)
            .map_err(|err| format!("{} を確かめられません: {err}", path.display()))?;
        if metadata.file_type().is_symlink() {
            return Err(format!(
                "{} がシンボリックリンクです。リンクを消して、置き場を profile の中に作り直させてください",
                path.display()
            ));
        }
        if !metadata.is_dir() {
            return Err(format!("{} がフォルダではありません", path.display()));
        }
        if created {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(fail)?;
        }
        Ok(())
    }

    /// 既にある証明書・鍵が普通のファイルでないときの理由（#943 のレビュー P2）。FIFO・
    /// ソケット・デバイスは、権限が 0600 でも、依存側が読むときに起動が止まったままに
    /// なりうるため、読み込む前に断る。
    pub(super) fn kind_refusal(path: &Path, file_type: &std::fs::FileType) -> Option<String> {
        use std::os::unix::fs::FileTypeExt;
        if file_type.is_file() {
            return None;
        }
        let kind = if file_type.is_dir() {
            "ディレクトリ"
        } else if file_type.is_fifo() {
            "FIFO"
        } else if file_type.is_socket() {
            "ソケット"
        } else if file_type.is_block_device() || file_type.is_char_device() {
            "デバイス"
        } else {
            "普通のファイルではないもの"
        };
        Some(format!(
            "{} が普通のファイルではありません（{kind}）。その物を消してください。次の起動で作り直します",
            path.display()
        ))
    }

    /// 権限が広すぎるときの理由（`forbidden` のビットが立っていれば）。
    fn mode_refusal(path: &Path, mode: u32, forbidden: u32, is_dir: bool) -> Option<String> {
        if mode & forbidden == 0 {
            return None;
        }
        let fix = if is_dir { "chmod 700" } else { "chmod 600" };
        Some(format!(
            "{} の権限が広すぎます（{:o}。グループ・他人が書込み{}できます）。`{fix} {}` で絞ってください",
            path.display(),
            mode & 0o777,
            if forbidden == 0o077 { "・読取り" } else { "" },
            path.display()
        ))
    }

    pub(super) fn prepare(dir: &Path, _profile: Option<&super::PkiProfile>) -> Result<(), String> {
        let data_dir = super::data_dir_of(dir)?;
        // データのフォルダとその上は profile の仕組みが確かめてある前提（モジュール doc）。
        std::fs::create_dir_all(data_dir).map_err(|err| {
            format!(
                "データのフォルダ（{}）を作れません: {err}",
                data_dir.display()
            )
        })?;
        let me = effective_uid()?;
        // `opcua` → `opcua/pki` を 1 段ずつ、辿らずに確かめながら作る（#943 のレビュー P2）。
        let opcua = dir.parent().expect("data_dir_of が確かめた");
        ensure_dir_step(opcua)?;
        let metadata = std::fs::symlink_metadata(opcua)
            .map_err(|err| format!("{} を確かめられません: {err}", opcua.display()))?;
        if let Some(reason) = owner_refusal(opcua, metadata.uid(), me, true)
            .or_else(|| mode_refusal(opcua, metadata.permissions().mode(), 0o022, true))
        {
            return Err(reason);
        }
        ensure_dir_step(dir)?;
        super::check_inside(data_dir, dir)?;

        let key = dir.join("private").join("private.pem");
        let cert = dir.join("own").join("cert.der");
        // ディレクトリ・証明書はグループ/他人の書込み（0o022）、鍵はグループ/他人の
        // あらゆる権限（0o077）を断る。所有者はどれも実行している利用者に限る。
        for (path, forbidden, is_dir) in [
            (dir.to_path_buf(), 0o022, true),
            (dir.join("own"), 0o022, true),
            (dir.join("private"), 0o022, true),
            (cert, 0o022, false),
            (key, 0o077, false),
        ] {
            let metadata = match std::fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => return Err(format!("{} を確かめられません: {err}", path.display())),
            };
            if metadata.file_type().is_symlink() {
                return Err(format!("{} がシンボリックリンクです", path.display()));
            }
            if !is_dir {
                if let Some(reason) = kind_refusal(&path, &metadata.file_type()) {
                    return Err(reason);
                }
            }
            if let Some(reason) = owner_refusal(&path, metadata.uid(), me, false)
                .or_else(|| mode_refusal(&path, metadata.permissions().mode(), forbidden, is_dir))
            {
                return Err(reason);
            }
        }
        Ok(())
    }
}

#[cfg(not(any(windows, unix)))]
mod imp {
    pub(super) fn prepare(
        _dir: &std::path::Path,
        _profile: Option<&super::PkiProfile>,
    ) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pki_dir_is_under_the_data_dir() {
        let data = Path::new("data-root");
        assert_eq!(pki_dir(data), data.join("opcua").join("pki"));
    }

    #[test]
    fn broad_groups_are_named_and_specific_users_are_not() {
        assert_eq!(broad_group_name("S-1-5-32-545"), Some("Users"));
        assert_eq!(broad_group_name("S-1-1-0"), Some("Everyone"));
        assert_eq!(broad_group_name("S-1-5-11"), Some("Authenticated Users"));
        assert_eq!(broad_group_name("S-1-5-21-1-2-3-513"), Some("Domain Users"));
        assert_eq!(broad_group_name("S-1-5-21-1-2-3-1001"), None);
        assert_eq!(broad_group_name("S-1-5-18"), None);
        assert_eq!(broad_group_name("S-1-5-32-544"), None);
    }

    /// 新しい置き場は保護された形で作られ、断られない。2 回目もそのまま通る。
    #[test]
    fn a_fresh_pki_dir_is_created_and_accepted() {
        let root = crate::test_support::TempDir::new("opcua-pki-fresh");
        let dir = pki_dir(&root.path().join("data"));
        prepare(&dir, None).expect("fresh pki dir");
        assert!(dir.is_dir());
        prepare(&dir, None).expect("existing pki dir");
    }

    #[cfg(windows)]
    fn icacls(path: &Path, args: &[&str]) {
        let output = std::process::Command::new("icacls")
            .arg(path)
            .args(args)
            .output()
            .expect("icacls");
        assert!(output.status.success(), "icacls {args:?}: {output:?}");
    }

    /// 既にある鍵に Users への明示の許可があれば断り、理由に Users と鍵のパスが出る。
    /// ACE を外すと通る。
    #[cfg(windows)]
    #[test]
    fn an_explicit_users_ace_on_an_existing_key_is_refused() {
        let root = crate::test_support::TempDir::new("opcua-pki-users-ace");
        let dir = pki_dir(&root.path().join("data"));
        prepare(&dir, None).expect("fresh pki dir");
        let key = dir.join("private").join("private.pem");
        std::fs::create_dir_all(key.parent().unwrap()).unwrap();
        std::fs::write(&key, b"dummy").unwrap();
        icacls(&key, &["/grant", "*S-1-5-32-545:(R)"]);

        let reason = prepare(&dir, None).expect_err("Users can read the key");
        assert!(reason.contains("Users（S-1-5-32-545）"), "{reason}");
        assert!(reason.contains("private.pem"), "{reason}");
        assert!(reason.contains("鍵を作らず"), "{reason}");

        icacls(&key, &["/remove:g", "*S-1-5-32-545"]);
        prepare(&dir, None).expect("ACE removed");
    }

    /// 既にある置き場が Everyone に継承で開いていれば（子にも伝わる）断る。
    #[cfg(windows)]
    #[test]
    fn an_inheritable_everyone_ace_on_the_pki_dir_is_refused() {
        let root = crate::test_support::TempDir::new("opcua-pki-everyone");
        let dir = pki_dir(&root.path().join("data"));
        std::fs::create_dir_all(&dir).unwrap();
        icacls(&dir, &["/grant", "*S-1-1-0:(OI)(CI)(RX)"]);
        let reason = prepare(&dir, None).expect_err("Everyone can read");
        assert!(reason.contains("Everyone（S-1-1-0）"), "{reason}");
    }

    #[cfg(windows)]
    #[test]
    fn exposures_outside_the_allowlist_are_refused() {
        use banto_safe_root::acl::Exposure;
        const OTHER: &str = "S-1-5-21-1-2-3-1001";
        const ALLOWED: &str = "S-1-5-21-1-2-3-1002";
        let allowed = [ALLOWED.to_owned()];
        assert!(imp::refusal(&Exposure::ReparsePoint, &allowed).is_some());
        assert!(imp::refusal(&Exposure::HardLinked(2), &allowed).is_some());
        assert!(imp::refusal(&Exposure::NullDacl, &allowed).is_some());
        // 所有者: 許可リストの外は断り、中は通す。
        let reason =
            imp::refusal(&Exposure::ForeignOwner(OTHER.into()), &allowed).expect("foreign owner");
        assert!(
            reason.contains(&format!("許可リストにない相手（{OTHER}）")),
            "{reason}"
        );
        assert!(imp::refusal(&Exposure::ForeignOwner(ALLOWED.into()), &allowed).is_none());
        let reason = imp::refusal(&Exposure::ForeignOwner("S-1-5-32-545".into()), &allowed)
            .expect("broad owner");
        assert!(reason.contains("広いグループ Users"), "{reason}");
        // 許可の ACE: 許可リストの外は、明示・継承・継承専用を問わず断る。
        for flags in [0x00, 0x03, 0x13, 0x0b] {
            let allows = |sid: &str| Exposure::AllowsOther {
                ace_type: 0,
                flags,
                mask: 0x1200a9,
                sid: sid.into(),
            };
            assert!(
                imp::refusal(&allows(OTHER), &allowed).is_some(),
                "{flags:#x}"
            );
            assert!(
                imp::refusal(&allows(ALLOWED), &allowed).is_none(),
                "{flags:#x}"
            );
        }
        // CREATOR OWNER の継承専用の ACE（banto-safe-root は書かない）も断る。
        let reason = imp::refusal(
            &Exposure::AllowsOther {
                ace_type: 0,
                flags: 0x0b,
                mask: 0x1f01ff,
                sid: "S-1-3-0".into(),
            },
            &allowed,
        )
        .expect("creator owner");
        assert!(
            reason.contains("S-1-3-0") && reason.contains("継承専用"),
            "{reason}"
        );
    }

    /// profile の DACL から許可リストに入れる候補: 普通の許可の ACE で、継承専用でなく、
    /// 利用者のアカウントの形で、広いグループでないものだけ。
    #[cfg(windows)]
    #[test]
    fn profile_user_candidates_are_plain_allows_for_user_accounts() {
        use banto_safe_root::acl::{ObservedAce, ObservedDacl};
        let ace = |ace_type: u8, flags: u8, sid: &str| ObservedAce {
            ace_type,
            flags,
            mask: 0x1301bf,
            sid: sid.into(),
        };
        let dacl = ObservedDacl {
            protected: true,
            owner: "S-1-5-32-544".into(),
            aces: Some(vec![
                ace(0, 0x03, "S-1-5-18"),
                ace(0, 0x03, "S-1-5-32-544"),
                ace(0, 0x03, "S-1-5-21-1-2-3-1001"),
                ace(0, 0x13, "S-1-5-21-1-2-3-1001"), // 重複はまとめる
                ace(0, 0x00, "S-1-12-1-4-5-6-7"),
                ace(0, 0x0b, "S-1-5-21-1-2-3-1003"), // 継承専用
                ace(1, 0x03, "S-1-5-21-1-2-3-1004"), // 拒否
                ace(9, 0x03, "S-1-5-21-1-2-3-1005"), // 条件付きの許可
                ace(0, 0x03, "S-1-5-21-1-2-3-513"),  // Domain Users
                ace(0, 0x03, "S-1-5-32-545"),
                ace(0, 0x0b, "S-1-3-0"),
            ]),
        };
        assert_eq!(
            imp::profile_user_candidates(&dacl),
            vec![
                "S-1-5-21-1-2-3-1001".to_owned(),
                "S-1-12-1-4-5-6-7".to_owned()
            ]
        );
        let null = ObservedDacl { aces: None, ..dacl };
        assert!(imp::profile_user_candidates(&null).is_empty());
    }

    /// banto-safe-root が profile の木に書く DACL の形（作る・緩める・締める・`service_only`・
    /// 印のファイル。フォルダは `OICI` の明示、ファイルは継承のフラグ無し、置き場の中で
    /// 後から作られる物は継承）は、profile のフォルダに同じ形が付いていれば許可リストで通る。
    #[cfg(windows)]
    #[test]
    fn the_shapes_banto_safe_root_writes_are_accepted() {
        use banto_safe_root::acl::{
            self, DirAccess, FileSecurity, InstallUserSid, ObservedAce, ObservedDacl,
        };
        let users = [
            InstallUserSid::parse("S-1-5-21-1-2-3-1001").unwrap(),
            InstallUserSid::parse("S-1-12-1-4-5-6-7").unwrap(),
        ];
        let setting = DirAccess::with_install_users(users.clone());
        let operation = DirAccess::with_readers(users.clone());
        let shape = |access: &DirAccess, flags: u8, owner: &str, is_dir: bool| {
            let mut aces = vec![
                (acl::SYSTEM_SID.to_owned(), acl::FULL_ACCESS_MASK),
                (acl::ADMINISTRATORS_SID.to_owned(), acl::FULL_ACCESS_MASK),
            ];
            for user in access.install_users() {
                aces.push((user.as_str().to_owned(), access.right().mask()));
            }
            FileSecurity {
                is_dir,
                is_reparse_point: false,
                links: 1,
                dacl: ObservedDacl {
                    protected: flags & 0x10 == 0,
                    owner: owner.to_owned(),
                    aces: Some(
                        aces.into_iter()
                            .map(|(sid, mask)| ObservedAce {
                                ace_type: acl::ACCESS_ALLOWED_ACE_TYPE,
                                flags,
                                mask,
                                sid,
                            })
                            .collect(),
                    ),
                },
            }
        };
        for (name, access) in [
            ("setting", &setting),
            ("operation", &operation),
            ("service_only", &DirAccess::service_only()),
        ] {
            // profile のフォルダ（根）には同じ利用者が同じ形で付く（木の全体へ同じ組を書く）。
            let profile = shape(access, 0x03, acl::ADMINISTRATORS_SID, true);
            let allowed = imp::profile_user_candidates(&profile.dacl);
            let expected: Vec<String> = access
                .install_users()
                .iter()
                .map(|user| user.as_str().to_owned())
                .collect();
            assert_eq!(allowed, expected, "{name}");
            for (what, security) in [
                ("dir", shape(access, 0x03, acl::ADMINISTRATORS_SID, true)),
                ("file", shape(access, 0x00, acl::ADMINISTRATORS_SID, false)),
                (
                    "inherited dir",
                    shape(access, 0x13, acl::ADMINISTRATORS_SID, true),
                ),
                (
                    "inherited file",
                    shape(access, 0x10, acl::ADMINISTRATORS_SID, false),
                ),
                ("system owner", shape(access, 0x10, acl::SYSTEM_SID, false)),
                (
                    "marker",
                    shape(
                        &DirAccess::service_only(),
                        0x00,
                        acl::ADMINISTRATORS_SID,
                        false,
                    ),
                ),
            ] {
                let refused: Vec<String> = acl::exposure(&security)
                    .iter()
                    .filter_map(|exposure| imp::refusal(exposure, &allowed))
                    .collect();
                assert!(refused.is_empty(), "{name} {what}: {refused:?}");
            }
        }
        // デスクトップの利用者が作った物（所有者がその利用者）は、実行しているアカウントか
        // profile の利用者として通る。
        let mine = shape(
            &DirAccess::with_install_user(users[0].clone()),
            0x10,
            users[0].as_str(),
            false,
        );
        let allowed = [users[0].as_str().to_owned()];
        assert!(acl::exposure(&mine)
            .iter()
            .all(|exposure| imp::refusal(exposure, &allowed).is_none()));
    }

    /// テスト用の「別の利用者」: 実行しているアカウントと同じ機械の Guest（RID 501）。
    /// 実行しているアカウントがローカルの形でない・Guest が解決できない PC では `None`。
    #[cfg(windows)]
    fn local_guest() -> Option<String> {
        use banto_safe_root::acl::{self, InstallUserSid};
        let me = acl::current_user_sid().ok()?;
        let (domain, _) = me.as_str().strip_prefix("S-1-5-21-")?.rsplit_once('-')?;
        let guest = InstallUserSid::parse(&format!("S-1-5-21-{domain}-501")).ok()?;
        acl::check_user_account(&guest).ok()?;
        Some(guest.as_str().to_owned())
    }

    /// 許可リストにない利用者（実在する Guest。`icacls` は解決できない SID を書けない）への
    /// 許可の ACE が既にある鍵にあれば断る。
    #[cfg(windows)]
    #[test]
    fn an_ace_for_a_user_outside_the_allowlist_is_refused() {
        let Some(other) = local_guest() else {
            eprintln!("skip: この PC ではテスト用の別の利用者（Guest）を解決できません");
            return;
        };
        let root = crate::test_support::TempDir::new("opcua-pki-other-user");
        let dir = pki_dir(&root.path().join("data"));
        prepare(&dir, None).expect("fresh pki dir");
        let key = dir.join("private").join("private.pem");
        std::fs::create_dir_all(key.parent().unwrap()).unwrap();
        std::fs::write(&key, b"dummy").unwrap();
        icacls(&key, &["/grant", &format!("*{other}:(R)")]);

        let reason = prepare(&dir, None).expect_err("another user can read the key");
        assert!(
            reason.contains(&format!("許可リストにない相手（{other}）")),
            "{reason}"
        );
        assert!(reason.contains("private.pem"), "{reason}");

        icacls(&key, &["/remove:g", &format!("*{other}")]);
        prepare(&dir, None).expect("ACE removed");
    }

    /// profile を握った起動の確かめ（HKLM の記録は読まず、`stored` を渡す。名前の照会は本物）。
    #[cfg(windows)]
    fn prepare_on(
        dir: &Path,
        profile: &Path,
        stored: crate::profile_mode::StoredOwners,
    ) -> Result<(), String> {
        imp::prepare_in(
            dir,
            Some(imp::ProfileSource {
                dir: profile,
                stored,
                location: "テストの記録".to_owned(),
            }),
            crate::profile_grant::win::owner_lookup,
        )
    }

    /// profile のフォルダに利用者 X の許可の ACE があれば、置き場の X の ACE は通る（記録が
    /// 無ければ X が利用者のアカウントに解決できるとき、記録があれば記録に X があるとき）。
    /// profile の木を書く形（設定モード = 「変更」、運用モード = 「読み取りと実行」）を
    /// profile と置き場に付けても通る。
    #[cfg(windows)]
    #[test]
    fn a_user_allowed_on_the_profile_dir_is_accepted_on_the_pki_dir() {
        use crate::profile_mode::StoredOwners;
        use banto_safe_root::acl::{self, DirAccess, InstallUserSid};
        let Some(guest) = local_guest() else {
            eprintln!("skip: この PC ではテスト用の別の利用者（Guest）を解決できません");
            return;
        };
        let root = crate::test_support::TempDir::new("opcua-pki-profile-user");
        let profile = root.path().join("profile");
        let dir = pki_dir(&profile.join("data"));
        prepare_on(&dir, &profile, StoredOwners::Missing).expect("fresh pki dir");
        let key = dir.join("private").join("private.pem");
        std::fs::create_dir_all(key.parent().unwrap()).unwrap();
        std::fs::write(&key, b"dummy").unwrap();
        icacls(&dir, &["/grant", &format!("*{guest}:(OI)(CI)(RX)")]);

        // profile を握らない・profile に X がいないなら断る。
        let reason = prepare(&dir, None).expect_err("guest is not allowed");
        assert!(reason.contains(&guest), "{reason}");
        let reason = prepare_on(&dir, &profile, StoredOwners::Missing)
            .expect_err("guest is not on the profile");
        assert!(reason.contains(&guest), "{reason}");

        // profile に X の明示の許可があれば、記録が無いときは X を利用者のアカウントと確かめて
        // 通る。
        icacls(&profile, &["/grant", &format!("*{guest}:(OI)(CI)(RX)")]);
        prepare_on(&dir, &profile, StoredOwners::Missing).expect("guest is a user account");
        // 記録があれば、記録にある X だけが通る（名前の照会はしない）。
        let me = acl::current_user_sid().expect("current user");
        let guest_sid = InstallUserSid::parse(&guest).unwrap();
        prepare_on(
            &dir,
            &profile,
            StoredOwners::Valid(vec![me.clone(), guest_sid.clone()]),
        )
        .expect("guest is in the record");
        let reason = prepare_on(&dir, &profile, StoredOwners::Valid(vec![me.clone()]))
            .expect_err("guest is not in the record");
        assert!(
            reason.contains("戻す相手の記録（テストの記録）にありません"),
            "{reason}"
        );
        // 使えない記録は信じず、名前で確かめる。
        prepare_on(
            &dir,
            &profile,
            StoredOwners::Unusable("記録が空です".to_owned()),
        )
        .expect("an unusable record falls back to the account kind");

        // profile の木を書く形（自分と X）を profile と置き場に付けても通る。
        let users = [me, guest_sid];
        let setting = DirAccess::with_install_users(users.clone());
        let operation = DirAccess::with_readers(users);
        acl::reset_dir_acl(&profile, &setting).expect("relax profile");
        acl::reset_dir_acl(&dir, &setting).expect("relax pki");
        prepare_on(&dir, &profile, StoredOwners::Missing).expect("setting mode shape");
        acl::reset_dir_acl(&dir, &operation).expect("close pki");
        prepare_on(&dir, &profile, StoredOwners::Missing).expect("operation mode shape");
        // 後片付けのために書ける形へ戻す。
        acl::reset_dir_acl(&dir, &setting).expect("relax pki again");
    }

    /// テスト用のローカルグループ: 実行しているアカウントと同じ機械の、利用者の形の SID
    /// （`S-1-5-21-<機械>-<RID>`）を持つグループ（RID 1000〜1099 で最初に見つかった物）。
    /// 作るには管理者が要るので、無い PC では `None`。
    #[cfg(windows)]
    fn local_group() -> Option<String> {
        use crate::profile_grant::OwnerLookup;
        use banto_safe_root::acl::{self, InstallUserSid};
        let me = acl::current_user_sid().ok()?;
        let (domain, _) = me.as_str().strip_prefix("S-1-5-21-")?.rsplit_once('-')?;
        (1000..1100).find_map(|rid| {
            let sid = InstallUserSid::parse(&format!("S-1-5-21-{domain}-{rid}")).ok()?;
            (crate::profile_grant::win::owner_lookup(&sid) == OwnerLookup::NotAUser)
                .then(|| sid.as_str().to_owned())
        })
    }

    /// profile と置き場の両方に、利用者の形の SID を持つグループの許可の ACE があっても、
    /// 記録が無ければアカウントの種類で確かめ、グループは許可リストに入れずに断る（#943 の
    /// レビュー P1）。
    #[cfg(windows)]
    #[test]
    fn a_group_allowed_on_the_profile_dir_is_refused_on_the_pki_dir() {
        use crate::profile_mode::StoredOwners;
        let Some(group) = local_group() else {
            eprintln!("skip: この PC には利用者の形の SID を持つローカルグループがありません");
            return;
        };
        let root = crate::test_support::TempDir::new("opcua-pki-profile-group");
        let profile = root.path().join("profile");
        let dir = pki_dir(&profile.join("data"));
        prepare_on(&dir, &profile, StoredOwners::Missing).expect("fresh pki dir");
        icacls(&profile, &["/grant", &format!("*{group}:(OI)(CI)(RX)")]);
        icacls(&dir, &["/grant", &format!("*{group}:(OI)(CI)(RX)")]);

        let reason = prepare_on(&dir, &profile, StoredOwners::Missing)
            .expect_err("a group is not a profile user");
        assert!(
            reason.contains(&format!("許可リストにない相手（{group}）")),
            "{reason}"
        );
        assert!(
            reason.contains("利用者のアカウントではありません（グループなど）"),
            "{reason}"
        );

        icacls(&dir, &["/remove:g", &format!("*{group}")]);
        prepare_on(&dir, &profile, StoredOwners::Missing).expect("group ACE removed");
    }

    /// 許可リストの 3 の決め方（純関数）: 記録があれば記録にある候補だけで、名前は照会しない。
    #[cfg(windows)]
    #[test]
    fn a_valid_record_keeps_only_recorded_candidates_without_lookups() {
        use crate::profile_mode::StoredOwners;
        use banto_safe_root::acl::InstallUserSid;
        const USER: &str = "S-1-5-21-1-2-3-1001";
        const GROUP: &str = "S-1-5-21-1-2-3-1234";
        let candidates = [USER.to_owned(), GROUP.to_owned()];
        let stored = StoredOwners::Valid(vec![InstallUserSid::parse(USER).unwrap()]);
        let list = imp::profile_allowlist(&candidates, &candidates, &stored, "記録", |sid| {
            panic!("a valid record needs no lookup: {}", sid.as_str())
        });
        assert_eq!(list.users, vec![USER.to_owned()]);
        assert_eq!(list.excluded.len(), 1);
        assert_eq!(list.excluded[0].0, GROUP);
        assert!(list.excluded[0]
            .1
            .contains("戻す相手の記録（記録）にありません"));
    }

    /// 記録が無い・使えないときは、断る理由になりうる候補だけを照会し、利用者のアカウント
    /// だけを入れる。グループ・削除済み・名前を解決できない・確かめられないは、理由を分けて
    /// 外す。
    #[cfg(windows)]
    #[test]
    fn without_a_record_candidates_are_sorted_by_the_account_kind() {
        use crate::profile_grant::OwnerLookup;
        use crate::profile_mode::StoredOwners;
        const USER: &str = "S-1-5-21-1-2-3-1001";
        const GROUP: &str = "S-1-5-21-1-2-3-1234";
        const DELETED: &str = "S-1-5-21-1-2-3-1002";
        const DOMAIN: &str = "S-1-5-21-7-8-9-1105";
        const FAILED: &str = "S-1-12-1-4-5-6-7";
        const UNUSED: &str = "S-1-5-21-1-2-3-1003";
        let candidates: Vec<String> = [USER, GROUP, DELETED, DOMAIN, FAILED, UNUSED]
            .iter()
            .map(|sid| (*sid).to_owned())
            .collect();
        let referenced = candidates[..5].to_vec();
        for stored in [
            StoredOwners::Missing,
            StoredOwners::Unusable("記録が空です".to_owned()),
        ] {
            let mut asked = Vec::new();
            let list = imp::profile_allowlist(&candidates, &referenced, &stored, "記録", |sid| {
                asked.push(sid.as_str().to_owned());
                match sid.as_str() {
                    USER => OwnerLookup::User,
                    GROUP => OwnerLookup::NotAUser,
                    DELETED => OwnerLookup::Unmapped { local: true },
                    DOMAIN => OwnerLookup::Unmapped { local: false },
                    _ => OwnerLookup::LookupFailed("RPC に届きません".to_owned()),
                }
            });
            // 断る理由にならない候補（置き場に ACE の無い相手）は照会しない。
            assert_eq!(asked, referenced, "{stored:?}");
            assert_eq!(list.users, vec![USER.to_owned()], "{stored:?}");
            let note = |sid: &str| {
                list.excluded
                    .iter()
                    .find(|(excluded, _)| excluded == sid)
                    .map(|(_, note)| note.clone())
                    .unwrap_or_else(|| panic!("{sid} is not excluded: {list:?}"))
            };
            assert!(note(GROUP).contains("グループなど"), "{stored:?}");
            assert!(note(DELETED).contains("削除済み"), "{stored:?}");
            assert!(note(DOMAIN).contains("名前を解決できません"), "{stored:?}");
            assert!(note(FAILED).contains("RPC に届きません"), "{stored:?}");
            assert_eq!(list.excluded.len(), 4, "{stored:?}");
            let record = match &stored {
                StoredOwners::Missing => "戻す相手の記録（記録）が無いため",
                _ => "戻す相手の記録（記録）が使えない（記録が空です）ため",
            };
            assert!(note(GROUP).starts_with(record), "{stored:?}");
        }
    }

    /// 印のファイル（`close_tree` が木のすべてのフォルダに置く。SYSTEM・Administrators だけ、
    /// 所有者 Administrators）と同じく、この利用者が `READ_CONTROL` でも開けないファイルが
    /// `opcua`・`pki`・`own`・`private` にあっても、固定の一覧だけを確かめるので通る（総点検
    /// P1-1）。管理者でない利用者は所有者を Administrators に移せないので、所有者は自分のまま
    /// `OWNER RIGHTS`（`S-1-3-4`）の ACE で所有者の暗黙の権利を消し、`READ_CONTROL` を
    /// 渡さない（消せるように DELETE だけ残す）。昇格した管理者では開けてしまい意味がないので
    /// 走らせない。
    #[cfg(windows)]
    #[test]
    fn unreadable_marker_files_in_the_tree_are_not_opened() {
        const TEST: &str = "unreadable_marker_files_in_the_tree_are_not_opened";
        if banto_service_elev::is_current_process_admin().unwrap_or(false) {
            eprintln!(
                "skip {TEST}: 昇格した管理者は印の形のファイルも開けるので、確かめにならない（昇格していない利用者で走らせる）"
            );
            return;
        }
        let root = crate::test_support::TempDir::new("opcua-pki-marker");
        let dir = pki_dir(&root.path().join("data"));
        prepare(&dir, None).expect("fresh pki dir");
        std::fs::create_dir_all(dir.join("own")).unwrap();
        std::fs::create_dir_all(dir.join("private")).unwrap();
        let markers: Vec<PathBuf> = [
            dir.parent().unwrap().to_path_buf(),
            dir.clone(),
            dir.join("own"),
            dir.join("private"),
        ]
        .iter()
        .map(|folder| folder.join(".banto-safe-root"))
        .collect();
        for marker in &markers {
            std::fs::write(marker, b"").unwrap();
            icacls(
                marker,
                &[
                    "/inheritance:r",
                    "/grant:r",
                    "*S-1-5-18:(F)",
                    "*S-1-5-32-544:(F)",
                    "*S-1-3-4:(DE,RA,S)",
                ],
            );
            // 以前の再帰の確かめは、ここで断られていた。
            assert!(
                banto_safe_root::acl::inspect_file(marker).is_err(),
                "印の形のファイルを開けてしまう（確かめにならない）: {}",
                marker.display()
            );
        }
        prepare(&dir, None).expect("marker files are not opened");
        for marker in &markers {
            std::fs::remove_file(marker).unwrap();
        }
    }

    /// 親の `opcua` に、許可リストにない利用者（Guest）への削除（`D`）・子の削除（`DC`）の
    /// 許可があれば断り、外すと通る（総点検 P2-1）。継承の既定の profile の形（Users への
    /// 「読み取りと実行」と「作成」だけ）は通る。
    #[cfg(windows)]
    #[test]
    fn a_delete_right_on_opcua_for_another_user_is_refused() {
        let Some(guest) = local_guest() else {
            eprintln!("skip: この PC ではテスト用の別の利用者（Guest）を解決できません");
            return;
        };
        let root = crate::test_support::TempDir::new("opcua-pki-parent");
        let dir = pki_dir(&root.path().join("data"));
        prepare(&dir, None).expect("fresh pki dir");
        let opcua = dir.parent().unwrap();
        for right in ["(D)", "(DC)"] {
            icacls(opcua, &["/grant", &format!("*{guest}:{right}")]);
            let reason = prepare(&dir, None).expect_err(right);
            assert!(reason.contains(&guest), "{right}: {reason}");
            assert!(reason.contains("opcua"), "{right}: {reason}");
            icacls(opcua, &["/remove:g", &format!("*{guest}")]);
            prepare(&dir, None).unwrap_or_else(|err| panic!("{right} removed: {err}"));
        }
        icacls(
            opcua,
            &[
                "/grant",
                "*S-1-5-32-545:(OI)(CI)(RX)",
                "*S-1-5-32-545:(CI)(WD,AD,WEA,WA)",
            ],
        );
        prepare(&dir, None).expect("Users can only read and create in opcua");
    }

    /// 親の `opcua` の判定（純関数）: 許可リストの外への削除・入れ替えの権利と汎用の
    /// `GENERIC_ALL`・`GENERIC_WRITE` は断り、読む・作るだけ・継承専用・許可リストの中は通す。
    /// 所有者が許可リストの外なら断る。
    #[cfg(windows)]
    #[test]
    fn parent_refusals_allow_only_read_and_create_for_others() {
        use banto_safe_root::acl::{self, FileSecurity, ObservedAce, ObservedDacl};
        const OTHER: &str = "S-1-5-21-1-2-3-1001";
        const ME: &str = "S-1-5-21-1-2-3-1002";
        let allowed = [ME.to_owned()];
        let security = |owner: &str, aces: Vec<(u8, u32, &str)>| FileSecurity {
            is_dir: true,
            is_reparse_point: false,
            links: 1,
            dacl: ObservedDacl {
                protected: false,
                owner: owner.to_owned(),
                aces: Some(
                    aces.into_iter()
                        .map(|(flags, mask, sid)| ObservedAce {
                            ace_type: acl::ACCESS_ALLOWED_ACE_TYPE,
                            flags,
                            mask,
                            sid: sid.to_owned(),
                        })
                        .collect(),
                ),
            },
        };
        // 継承の既定の profile（ProgramData の下）の形。
        let inherited = security(
            ME,
            vec![
                (0x10, acl::FULL_ACCESS_MASK, acl::SYSTEM_SID),
                (0x10, acl::FULL_ACCESS_MASK, acl::ADMINISTRATORS_SID),
                (0x1b, 0x1000_0000, "S-1-3-0"),
                (0x13, acl::READ_EXECUTE_ACCESS_MASK, "S-1-5-32-545"),
                (0x12, 0x0000_0116, "S-1-5-32-545"),
                (0x13, acl::MODIFY_ACCESS_MASK, ME),
            ],
        );
        assert!(
            imp::parent_refusals(&inherited, &allowed).is_empty(),
            "{:?}",
            imp::parent_refusals(&inherited, &allowed)
        );
        for (mask, name) in [
            (0x0001_0000, "DELETE"),
            (0x0000_0040, "FILE_DELETE_CHILD"),
            (0x0004_0000, "WRITE_DAC"),
            (0x0008_0000, "WRITE_OWNER"),
            (0x1000_0000, "GENERIC_ALL"),
            (0x4000_0000, "GENERIC_WRITE"),
            (acl::MODIFY_ACCESS_MASK, "DELETE"),
        ] {
            for sid in [OTHER, "S-1-5-32-545"] {
                let reasons =
                    imp::parent_refusals(&security(ME, vec![(0x00, mask, sid)]), &allowed);
                assert_eq!(reasons.len(), 1, "{mask:#x} {sid}: {reasons:?}");
                assert!(
                    reasons[0].contains(name) && reasons[0].contains(sid),
                    "{reasons:?}"
                );
            }
            // 許可リストの中・継承専用は通す。
            assert!(
                imp::parent_refusals(&security(ME, vec![(0x00, mask, ME)]), &allowed).is_empty()
            );
            assert!(
                imp::parent_refusals(&security(ME, vec![(0x0b, mask, OTHER)]), &allowed).is_empty()
            );
        }
        let reasons = imp::parent_refusals(&security(OTHER, vec![]), &allowed);
        assert_eq!(reasons.len(), 1, "{reasons:?}");
        assert!(reasons[0].contains("所有者"), "{reasons:?}");
        assert!(
            imp::parent_refusals(&security(acl::ADMINISTRATORS_SID, vec![]), &allowed).is_empty()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_world_readable_existing_key_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let root = crate::test_support::TempDir::new("opcua-pki-unix-key");
        let dir = pki_dir(&root.path().join("data"));
        let key = dir.join("private").join("private.pem");
        std::fs::create_dir_all(key.parent().unwrap()).unwrap();
        std::fs::write(&key, b"dummy").unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).unwrap();
        let reason = prepare(&dir, None).expect_err("world readable key");
        assert!(reason.contains("private.pem"), "{reason}");
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        prepare(&dir, None).expect("restricted key");
    }

    #[cfg(unix)]
    #[test]
    fn group_writable_pki_directories_are_refused() {
        use std::os::unix::fs::PermissionsExt;
        let root = crate::test_support::TempDir::new("opcua-pki-unix-grpw");
        let dir = pki_dir(&root.path().join("data"));
        std::fs::create_dir_all(dir.join("own")).unwrap();
        std::fs::create_dir_all(dir.join("private")).unwrap();
        for sub in ["", "own", "private"] {
            let path = if sub.is_empty() {
                dir.clone()
            } else {
                dir.join(sub)
            };
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o770)).unwrap();
            let reason = prepare(&dir, None).expect_err("group writable dir");
            assert!(
                reason.contains("chmod 700") && reason.contains("770"),
                "{reason}"
            );
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        prepare(&dir, None).expect("restricted dirs");
    }

    #[cfg(unix)]
    #[test]
    fn a_group_writable_certificate_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let root = crate::test_support::TempDir::new("opcua-pki-unix-cert");
        let dir = pki_dir(&root.path().join("data"));
        prepare(&dir, None).unwrap();
        std::fs::create_dir_all(dir.join("own")).unwrap();
        let cert = dir.join("own").join("cert.der");
        std::fs::write(&cert, b"dummy").unwrap();
        std::fs::set_permissions(&cert, std::fs::Permissions::from_mode(0o664)).unwrap();
        assert!(prepare(&dir, None).is_err());
        std::fs::set_permissions(&cert, std::fs::Permissions::from_mode(0o644)).unwrap();
        prepare(&dir, None).expect("cert readable but not writable");
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_key_is_refused_before_it_is_read() {
        use std::os::unix::fs::PermissionsExt;
        let root = crate::test_support::TempDir::new("opcua-pki-unix-fifo");
        let dir = pki_dir(&root.path().join("data"));
        prepare(&dir, None).unwrap();
        let key = dir.join("private").join("private.pem");
        let made = std::process::Command::new("mkfifo").arg(&key).status();
        if !matches!(made, Ok(status) if status.success()) {
            eprintln!("mkfifo が使えないため skip");
            return;
        }
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        let reason = prepare(&dir, None).expect_err("FIFO is refused");
        assert!(reason.contains("private.pem"), "{reason}");
        assert!(reason.contains("FIFO"), "{reason}");
        std::fs::remove_file(&key).unwrap();
        prepare(&dir, None).expect("accepted once the FIFO is gone");
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_certificate_is_refused() {
        let root = crate::test_support::TempDir::new("opcua-pki-unix-cert-dir");
        let dir = pki_dir(&root.path().join("data"));
        prepare(&dir, None).unwrap();
        let cert = dir.join("own").join("cert.der");
        std::fs::create_dir_all(&cert).unwrap();
        let reason = prepare(&dir, None).expect_err("directory is refused");
        assert!(reason.contains("cert.der"), "{reason}");
        assert!(reason.contains("ディレクトリ"), "{reason}");
        std::fs::remove_dir_all(&cert).unwrap();
        prepare(&dir, None).expect("accepted once the directory is gone");
    }

    #[cfg(unix)]
    #[test]
    fn a_new_pki_dir_is_created_with_0700() {
        use std::os::unix::fs::PermissionsExt;
        let root = crate::test_support::TempDir::new("opcua-pki-unix-new");
        let dir = pki_dir(&root.path().join("data"));
        prepare(&dir, None).unwrap();
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    /// 置き場のパスからデータのフォルダを取る。`…/opcua/pki` の形でなければ断る。
    #[test]
    fn the_data_dir_is_taken_from_the_pki_dir() {
        let data = Path::new("root").join("data");
        assert_eq!(data_dir_of(&pki_dir(&data)).unwrap(), data.as_path());
        assert!(data_dir_of(&data.join("pki")).is_err());
        assert!(data_dir_of(&data.join("opcua").join("other")).is_err());
    }

    /// 置き場の本当のパスがデータのフォルダの本当のパスの下になければ（別の profile・外を
    /// 指すリンクを辿った先など）断る（#943 のレビュー P2）。
    #[test]
    fn a_pki_dir_resolved_outside_the_data_dir_is_refused() {
        let data = Path::new("root").join("profile-a").join("data");
        ensure_inside(&data, &pki_dir(&data)).expect("inside");
        let reason = ensure_inside(&data, &pki_dir(&Path::new("root").join("profile-b")))
            .expect_err("another profile");
        assert!(reason.contains("profile-b"), "{reason}");
        ensure_inside(&data, &data).expect_err("the data dir itself");
        // 名前の前方一致（`data-other`）は下ではない。
        ensure_inside(
            &data,
            &Path::new("root").join("profile-a").join("data-other"),
        )
        .expect_err("sibling with a common prefix");
    }

    #[cfg(windows)]
    fn junction(link: &Path, target: &Path) {
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .stdout(std::process::Stdio::null())
            .status()
            .expect("cmd を起動できない");
        assert!(status.success(), "mklink /J に失敗した");
    }

    /// 親の `opcua`、または置き場の `pki` がジャンクション（別の profile などを指す）なら、
    /// 辿らずに断り、その先に何も作らない（#943 のレビュー P2）。
    #[cfg(windows)]
    #[test]
    fn a_junction_on_opcua_or_pki_is_refused() {
        let root = crate::test_support::TempDir::new("opcua-pki-junction");
        let other = root.path().join("other-profile");
        std::fs::create_dir_all(&other).unwrap();

        let data = root.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        junction(&data.join("opcua"), &other);
        let reason = prepare(&pki_dir(&data), None).expect_err("opcua is a junction");
        assert!(reason.contains("reparse point"), "{reason}");
        assert!(reason.contains("opcua"), "{reason}");
        assert!(!other.join("pki").exists(), "辿った先に作った");

        let data = root.path().join("data2");
        std::fs::create_dir_all(data.join("opcua")).unwrap();
        junction(&data.join("opcua").join("pki"), &other);
        let reason = prepare(&pki_dir(&data), None).expect_err("pki is a junction");
        assert!(reason.contains("reparse point"), "{reason}");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_on_opcua_or_pki_is_refused() {
        let root = crate::test_support::TempDir::new("opcua-pki-unix-symlink");
        let other = root.path().join("other-profile");
        std::fs::create_dir_all(&other).unwrap();

        let data = root.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        std::os::unix::fs::symlink(&other, data.join("opcua")).unwrap();
        let reason = prepare(&pki_dir(&data), None).expect_err("opcua is a symlink");
        assert!(reason.contains("シンボリックリンク"), "{reason}");
        assert!(!other.join("pki").exists(), "辿った先に作った");

        let data = root.path().join("data2");
        std::fs::create_dir_all(data.join("opcua")).unwrap();
        std::os::unix::fs::symlink(&other, data.join("opcua").join("pki")).unwrap();
        let reason = prepare(&pki_dir(&data), None).expect_err("pki is a symlink");
        assert!(reason.contains("シンボリックリンク"), "{reason}");
    }

    /// 所有者の比較: 実行している利用者と違う UID は断り、理由に UID と `chown` が出る。
    /// root の所有は `opcua`（`root_ok`）だけ通す（#943 のレビュー P1）。
    #[cfg(unix)]
    #[test]
    fn a_foreign_owner_is_refused() {
        let path = Path::new("/srv/data/opcua/pki/private/private.pem");
        assert_eq!(imp::owner_refusal(path, 1000, 1000, false), None);
        let reason = imp::owner_refusal(path, 1001, 1000, false).expect("foreign owner");
        assert!(
            reason.contains("UID 1001") && reason.contains("UID 1000"),
            "{reason}"
        );
        assert!(reason.contains("chown 1000"), "{reason}");
        assert!(imp::owner_refusal(path, 0, 1000, false).is_some());
        assert_eq!(imp::owner_refusal(path, 0, 1000, true), None);
        assert!(imp::owner_refusal(path, 1001, 1000, true).is_some());
        // root で動く Hub は、別の利用者の置き場を断る。
        assert!(imp::owner_refusal(path, 1000, 0, false).is_some());
    }

    /// 実行している利用者が作った置き場は、所有者の確かめに通る（実効 UID が読める）。
    #[cfg(unix)]
    #[test]
    fn a_pki_dir_owned_by_the_current_user_is_accepted() {
        use std::os::unix::fs::MetadataExt;
        let root = crate::test_support::TempDir::new("opcua-pki-unix-owner");
        let dir = pki_dir(&root.path().join("data"));
        prepare(&dir, None).expect("own pki dir");
        let uid = std::fs::symlink_metadata(&dir).unwrap().uid();
        assert_eq!(imp::owner_refusal(&dir, uid, uid, false), None);
    }

    /// #623 PR6: サービスの置き場の木（`Mode::Guarded` で握った profile の `data` の下）を握ると、
    /// `opcua`・`pki`・`own`・`private`・`trusted`・`rejected` が作られ、握っている間は名前を
    /// 変えられない。離したら変えられる。渡すパスは握った `pki` の本当のパス。
    #[cfg(windows)]
    #[test]
    fn a_service_pin_holds_the_pki_tree_against_renames() {
        let root = crate::test_support::TempDir::new("opcua-pki-service-pin");
        let paths = crate::profile_paths::resolve_profile_paths(root.path(), "pin")
            .expect("valid profile id");
        std::fs::create_dir_all(paths.profile_dir.parent().expect("profiles")).unwrap();
        let mut spec = crate::profile_lock::plain_profile_root_spec(&paths);
        spec.mode = banto_safe_root::Mode::Guarded;
        let me = banto_safe_root::acl::current_user_sid().expect("今の利用者の SID");
        spec.owners = vec![me.clone()];
        let dirs = crate::profile_lock::open_profile_dirs(&spec, None).expect("open dirs");
        let base = PkiPinBase {
            profile: dirs.profile.clone(),
            data: dirs.data.clone(),
            access: DirAccess::with_install_user(me),
        };
        let pin = pin(&base).expect("pin");
        let pki = dirs.data.final_path().join("opcua").join("pki");
        assert_eq!(pin.dir(), pki.as_path());
        for name in ["own", "private", "trusted", "rejected"] {
            assert!(pki.join(name).is_dir(), "{name}");
        }
        for name in ["own", "private", "trusted", "rejected"] {
            std::fs::rename(pki.join(name), pki.join(format!("{name}-moved")))
                .expect_err("握っている間に名前を変えられた");
        }
        std::fs::rename(&pki, pki.with_file_name("pki-moved"))
            .expect_err("握っている間に置き場の名前を変えられた");
        drop(pin);
        std::fs::rename(pki.join("own"), pki.join("own-moved")).expect("離したら変えられる");
    }
}
