//! [`super`] の Windows の実物テスト（[`Mode::Guarded`]）。ジャンクションとハードリンクは権限
//! なしで作れるので必ず走る。ディレクトリ・ファイルのシンボリックリンクは、作れなければ手元は
//! skip、`CI`（管理者のランナー）では落とす。外（ルートの外の一時フォルダ）に何も作らない・
//! 書かない・消さないことを、外の中身を前後で比べて確かめる。

use super::*;
use crate::acl::tests::windows::{junction, me, set_reparse_to};
use std::io::{Read, Write};

const VICTIM: &[u8] = b"outside content";
/// `IO_REPARSE_TAG_MOUNT_POINT`（ジャンクション）。
const TAG_MOUNT_POINT: u32 = 0xA000_0003;
/// `IO_REPARSE_TAG_SYMLINK`。
const TAG_SYMLINK: u32 = 0xA000_000C;

fn guarded(expected: PathBuf) -> RootSpec {
    RootSpec {
        expected,
        known: KnownFolders::default(),
        owners: vec![me()],
        create_access: None,
        create: true,
        mode: Mode::Guarded,
    }
}

/// 外のフォルダの中身（名前と中身）の写し。前後で比べる。
fn snapshot(dir: &Path) -> Vec<(String, Option<Vec<u8>>)> {
    let mut items: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            let name = e.file_name().to_string_lossy().into_owned();
            let data = std::fs::read(e.path()).ok();
            (name, data)
        })
        .collect();
    items.sort();
    items
}

fn outside_with_victim() -> (tempfile::TempDir, PathBuf) {
    let outside = tempfile::tempdir().unwrap();
    let victim = outside.path().join("victim.txt");
    std::fs::write(&victim, VICTIM).unwrap();
    (outside, victim)
}

/// シンボリックリンクを作る。作れなければ手元は `false`（skip）、`CI` では落とす。
fn try_symlink(make: impl FnOnce() -> std::io::Result<()>) -> bool {
    match make() {
        Ok(()) => true,
        Err(err) if std::env::var_os("CI").is_some() => {
            panic!("CI でシンボリックリンクを作れない: {err}")
        }
        Err(err) => {
            eprintln!("skip: シンボリックリンクを作れません（権限?）: {err}");
            false
        }
    }
}

/// フォルダへのリンクの作り方（ジャンクションは必ず、ディレクトリのシンボリックリンクは
/// 作れたときだけ）。
#[derive(Clone, Copy, Debug)]
enum DirLink {
    Junction,
    Symlink,
}

impl DirLink {
    const ALL: [DirLink; 2] = [DirLink::Junction, DirLink::Symlink];

    /// 作れたら `true`（シンボリックリンクを作れない手元は `false`）。
    fn make(self, link: &Path, target: &Path) -> bool {
        match self {
            DirLink::Junction => {
                junction(link, target);
                true
            }
            DirLink::Symlink => try_symlink(|| std::os::windows::fs::symlink_dir(target, link)),
        }
    }

    fn tag(self) -> u32 {
        match self {
            DirLink::Junction => TAG_MOUNT_POINT,
            DirLink::Symlink => TAG_SYMLINK,
        }
    }
}

fn refusal_of(err: &SafeRootError) -> &Refusal {
    match err {
        SafeRootError::Refused { refusal, .. } => refusal,
        other => panic!("Refused ではない: {other:?}"),
    }
}

#[test]
fn a_guarded_root_and_managed_dirs_work_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let root = open_root(&guarded(dir.path().join("root"))).unwrap();
    assert!(root.as_dir().is_guarded());
    assert!(root.pinned().is_some());
    let set = root
        .open_managed(
            &[
                spec("logs", None, "logs"),
                spec("run", None, "run"),
                spec("backups", None, "backups"),
                spec("backups-db", Some("backups"), "db"),
            ],
            None,
        )
        .unwrap();
    assert!(dir.path().join("root").join("backups").join("db").is_dir());
    let logs = set.get("logs").unwrap();
    assert!(crate::guard::paths_match(
        logs.final_path(),
        &root.final_path().join("logs")
    ));

    let mut probe = logs.create_new("probe").unwrap().expect("作れる");
    probe.write_all(b"p").unwrap();
    drop(probe);
    assert!(logs.create_new("probe").unwrap().is_none());
    assert!(logs.remove("probe").unwrap());
    assert!(!logs.remove("probe").unwrap());
    assert!(!logs.final_path().join("probe").exists());

    let mut log = logs.open_append("a.log", true).unwrap();
    log.write_all(b"one\n").unwrap();
    drop(log);
    let mut log = logs.open_append("a.log", false).unwrap();
    log.write_all(b"two\n").unwrap();
    drop(log);
    let mut text = String::new();
    logs.open_read("a.log")
        .unwrap()
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "one\ntwo\n", "追記は末尾に付く");
    assert!(logs.open_read("none").unwrap().is_none());
    assert!(logs.open_append("none", false).is_err());

    let run = set.get("run").unwrap();
    run.write_atomic("endpoint.json", b"v1").unwrap();
    run.write_atomic("endpoint.json", b"v2").unwrap();
    assert_eq!(
        std::fs::read(run.final_path().join("endpoint.json")).unwrap(),
        b"v2"
    );
    let names: Vec<_> = run.list().unwrap().into_iter().map(|e| e.name).collect();
    assert_eq!(names, ["endpoint.json"], "一時ファイルが残った");

    std::fs::write(logs.final_path().join("old.log"), b"x").unwrap();
    std::fs::create_dir(logs.final_path().join("dir.log")).unwrap();
    let report = logs.remove_where(&|n| n.ends_with(".log")).unwrap();
    let mut removed = report.removed.clone();
    removed.sort();
    assert_eq!(removed, ["a.log", "old.log"]);
    assert!(report.refused.is_empty() && report.failed.is_empty());
    let entries = logs.list().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].kind, EntryKind::Dir);
}

fn spec(key: &'static str, parent: Option<&'static str>, name: &'static str) -> ManagedSpec {
    ManagedSpec {
        key,
        parent,
        name,
        create: true,
    }
}

/// 作るときに付ける記述子（`create_access`）は、ルートにも管理するフォルダにも作るのと同時に
/// 付く。
#[test]
fn created_dirs_carry_the_create_access() {
    let dir = tempfile::tempdir().unwrap();
    let access = DirAccess::with_install_user(me());
    let root = open_root(&RootSpec {
        create_access: Some(access.clone()),
        ..guarded(dir.path().join("root"))
    })
    .unwrap();
    root.open_managed(&[spec("data", None, "data")], Some(&access))
        .unwrap();
    for path in [
        root.final_path().to_path_buf(),
        root.final_path().join("data"),
    ] {
        let dacl = crate::acl::read_dir_dacl(&path).unwrap();
        crate::acl::check_dacl(&dacl, &access).unwrap_or_else(|e| panic!("{path:?}: {e:?}"));
    }
}

/// ルートの途中の要素がリンク（ジャンクション・ディレクトリのシンボリックリンク）: 先に
/// ルートがあれば本当のパスの食い違いで断り、無ければ親がリンクなので作る前に断る。どちらも
/// 外に何も作らない。
#[test]
fn a_link_in_the_middle_of_the_root_path_is_refused_without_touching_the_outside() {
    for link in DirLink::ALL {
        let dir = tempfile::tempdir().unwrap();
        let (outside, _victim) = outside_with_victim();
        let via = dir.path().join("via");
        if !link.make(&via, outside.path()) {
            continue;
        }
        // (a) 無いルート: 親（via）がリンクなので作らない。
        let before = snapshot(outside.path());
        let refusal = open_root(&guarded(via.join("root"))).unwrap_err();
        assert!(
            matches!(
                refusal,
                RootRefusal::Parent(RootParentRefusal::NotAPlainDirectory)
            ),
            "{link:?}: {refusal:?}"
        );
        assert_eq!(snapshot(outside.path()), before, "{link:?}: 外に作った");

        // (b) 外に同じ名前のルートが既にある: 辿った先を開くが、本当のパスが違うので断る。
        std::fs::create_dir(outside.path().join("root")).unwrap();
        let refusal = open_root(&guarded(via.join("root"))).unwrap_err();
        assert!(
            matches!(refusal, RootRefusal::RealPath(RealPathRefusal::Mismatch)),
            "{link:?}: {refusal:?}"
        );
        assert!(
            std::fs::read_dir(outside.path().join("root"))
                .unwrap()
                .next()
                .is_none(),
            "{link:?}: 外のルートに作った"
        );
    }
}

/// ルートそのものがリンク: 辿らずにリンクそのものを開き、tag つきで断る。
#[test]
fn a_root_that_is_itself_a_link_is_refused_with_its_tag() {
    for link in DirLink::ALL {
        let dir = tempfile::tempdir().unwrap();
        let (outside, _victim) = outside_with_victim();
        let root = dir.path().join("root");
        if !link.make(&root, outside.path()) {
            continue;
        }
        let before = snapshot(outside.path());
        let refusal = open_root(&guarded(root)).unwrap_err();
        assert_eq!(
            refusal,
            RootRefusal::Refused(Refusal::ReparsePoint { tag: link.tag() }),
            "{link:?}"
        );
        assert_eq!(snapshot(outside.path()), before);
    }
}

/// 管理するフォルダがリンク・ファイル: 止まり、外に何も作らない。後ろの spec も開かない。
#[test]
fn a_managed_dir_that_is_a_link_or_a_file_stops_the_whole_set() {
    for link in DirLink::ALL {
        let dir = tempfile::tempdir().unwrap();
        let (outside, _victim) = outside_with_victim();
        let root = open_root(&guarded(dir.path().join("root"))).unwrap();
        if !link.make(&root.final_path().join("logs"), outside.path()) {
            continue;
        }
        let before = snapshot(outside.path());
        let stop = root
            .open_managed(
                &[spec("logs", None, "logs"), spec("after", None, "after")],
                None,
            )
            .unwrap_err();
        assert_eq!(
            stop,
            ManagedStop {
                key: "logs",
                reason: ManagedRefusal::Refused(Refusal::ReparsePoint { tag: link.tag() }),
            },
            "{link:?}"
        );
        assert_eq!(snapshot(outside.path()), before, "{link:?}");
        assert!(
            !root.final_path().join("after").exists(),
            "後ろの spec を作った"
        );
    }
    let dir = tempfile::tempdir().unwrap();
    let root = open_root(&guarded(dir.path().join("root"))).unwrap();
    std::fs::write(root.final_path().join("data"), b"file").unwrap();
    let stop = root
        .open_managed(&[spec("data", None, "data")], None)
        .unwrap_err();
    assert_eq!(stop.reason, ManagedRefusal::Refused(Refusal::NotADirectory));
}

/// spec の並びの誤りは、何かを開く・作る前に断る（Guarded でも）。
#[test]
fn an_invalid_spec_list_creates_nothing_when_guarded() {
    let dir = tempfile::tempdir().unwrap();
    let root = open_root(&guarded(dir.path().join("root"))).unwrap();
    let stop = root
        .open_managed(&[spec("data", None, "data"), spec("x", None, "nul")], None)
        .unwrap_err();
    assert_eq!(stop.reason, ManagedRefusal::Spec(SpecProblem::InvalidName));
    assert!(std::fs::read_dir(root.final_path())
        .unwrap()
        .next()
        .is_none());
}

/// フォルダの所有者を今の利用者の SID に明示的に設定する（`SetNamedSecurityInfoW`）。管理者が
/// 作ったフォルダの所有者は Administrators になるので、「許さない所有者」の確かめ（利用者
/// 本人を許さない spec）のために、所有者を利用者本人へ移す。利用者自身の SID へは、昇格した
/// 管理者なら移せる。
pub(crate) fn set_owner_to_me(path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{LocalFree, ERROR_SUCCESS};
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSidToSidW, SetNamedSecurityInfoW, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::OWNER_SECURITY_INFORMATION;

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let sid_text: Vec<u16> = me().as_str().encode_utf16().chain(Some(0)).collect();
    let mut sid = std::ptr::null_mut();
    // SAFETY: NUL 終端の SID 文字列。`sid` は LocalAlloc され、下で LocalFree する。
    assert_ne!(
        unsafe { ConvertStringSidToSidW(sid_text.as_ptr(), &mut sid) },
        0,
        "ConvertStringSidToSidW"
    );
    // SAFETY: NUL 終端のパスと有効な SID。所有者だけを書く。
    let status = unsafe {
        SetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            sid,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    // SAFETY: ConvertStringSidToSidW が LocalAlloc した SID。
    unsafe { LocalFree(sid) };
    assert_eq!(status, ERROR_SUCCESS, "SetNamedSecurityInfoW(owner)");
}

/// 所有者が SYSTEM・Administrators・指定の利用者のどれでもなければ断る（ここでは今の利用者を
/// 許さない spec で、今の利用者が所有するフォルダを開く）。管理者（CI）が作ったフォルダの
/// 所有者は Administrators になり許されるので、そこは別に確かめたうえで、所有者を今の利用者へ
/// 明示的に移してから「許さない所有者は断る」を確かめる。
#[test]
fn a_root_owned_by_someone_not_allowed_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let spec = RootSpec {
        owners: Vec::new(),
        ..guarded(root.clone())
    };
    if crate::acl::tests::windows::is_elevated_admin() {
        // 管理者が作ったフォルダの所有者は Administrators になりうる（「作成者を所有者に」の
        // 方針しだい）。Administrators なら許す。
        match open_root(&spec) {
            Ok(opened) => drop(opened),
            Err(refusal) => {
                assert_eq!(
                    refusal,
                    RootRefusal::ForeignOwner(me().as_str().to_string()),
                    "Administrators 以外の所有者なら今の利用者のはず"
                );
            }
        }
        set_owner_to_me(&root);
    }
    let refusal = open_root(&spec).unwrap_err();
    assert_eq!(
        refusal,
        RootRefusal::ForeignOwner(me().as_str().to_string())
    );
    // 本人を許す spec なら開ける（所有者の確かめだけが断る理由だったこと）。
    open_root(&guarded(root)).unwrap();
}

/// 【要実測 → 実測】握っている間は、ルートの**祖先**の名前の変更も断られる（Fable B-4-1）。
/// 放せばできる。
#[test]
fn an_ancestor_of_a_held_root_cannot_be_renamed() {
    let dir = tempfile::tempdir().unwrap();
    let ancestor = dir.path().join("a");
    std::fs::create_dir_all(ancestor.join("mid")).unwrap();
    let root = open_root(&guarded(ancestor.join("mid").join("root"))).unwrap();
    let moved = dir.path().join("b");
    let err = std::fs::rename(&ancestor, &moved).expect_err("握っている間に祖先の名前を変えられた");
    eprintln!("note: 祖先の名前の変更の失敗: {err:?}");
    let err = std::fs::rename(ancestor.join("mid"), ancestor.join("mid2"))
        .expect_err("握っている間に親の名前を変えられた");
    eprintln!("note: 親の名前の変更の失敗: {err:?}");
    drop(root);
    std::fs::rename(&ancestor, &moved).unwrap();
}

/// ファイルの名前がリンク・ハードリンク: 追記・読み取りは開いた後のハンドルで断り、外は変わらない。
#[test]
fn file_links_are_refused_by_append_and_read() {
    let dir = tempfile::tempdir().unwrap();
    let (outside, victim) = outside_with_victim();
    let root = open_root(&guarded(dir.path().join("root"))).unwrap();
    let d = root.as_dir();

    std::fs::hard_link(&victim, d.final_path().join("hard.log")).unwrap();
    for result in [
        d.open_append("hard.log", true).map(drop),
        d.open_read("hard.log").map(drop),
    ] {
        assert_eq!(
            refusal_of(&result.unwrap_err()),
            &Refusal::HardLinked { links: 2 }
        );
    }

    junction(&d.final_path().join("j.log"), outside.path());
    assert_eq!(
        refusal_of(&d.open_append("j.log", true).unwrap_err()),
        &Refusal::ReparsePoint {
            tag: TAG_MOUNT_POINT
        }
    );
    std::fs::create_dir(d.final_path().join("dir.log")).unwrap();
    assert_eq!(
        refusal_of(&d.open_append("dir.log", true).unwrap_err()),
        &Refusal::NotAFile
    );

    if try_symlink(|| std::os::windows::fs::symlink_file(&victim, d.final_path().join("sym.log"))) {
        assert_eq!(
            refusal_of(&d.open_append("sym.log", true).unwrap_err()),
            &Refusal::ReparsePoint { tag: TAG_SYMLINK }
        );
        assert_eq!(
            refusal_of(&d.open_read("sym.log").unwrap_err()),
            &Refusal::ReparsePoint { tag: TAG_SYMLINK }
        );
        // 壊れた（先の無い）リンクでも、先にファイルを作らない。
        let dangling = outside.path().join("not-yet.log");
        std::os::windows::fs::symlink_file(&dangling, d.final_path().join("dangling.log")).unwrap();
        assert!(d.open_append("dangling.log", true).is_err());
        assert!(!dangling.exists(), "壊れたリンクの先に作った");
    }
    assert_eq!(std::fs::read(&victim).unwrap(), VICTIM);
}

/// `reopen_path`: 本体・付随の名前のリンク・ハードリンク・フォルダを断り（無いのは可）、
/// 返すパスは渡された綴りではなく本当のパス基準（大文字小文字・8.3 違いで開いて確かめる。
/// Fable B-8-2）。
#[test]
fn reopen_path_checks_companions_and_returns_final_path_based_paths() {
    let dir = tempfile::tempdir().unwrap();
    let (outside, victim) = outside_with_victim();
    let long = dir.path().join("Long Root Name");
    std::fs::create_dir(&long).unwrap();
    // 渡す綴り: 8.3 の短い名前があればそれ、無ければ大文字にした綴り。
    let spelled = crate::root::tests::short_path(&long)
        .unwrap_or_else(|| PathBuf::from(long.to_string_lossy().to_uppercase()));
    let root = open_root(&guarded(spelled.clone())).unwrap();
    assert_eq!(root.path(), spelled);
    let d = root.as_dir();
    let ok = d.reopen_path("db.sqlite3", &["-wal", "-shm"]).unwrap();
    assert_eq!(ok.path(), root.final_path().join("db.sqlite3"));
    assert!(ok.path().starts_with(root.final_path()));
    assert!(
        ok.path().to_string_lossy().contains("Long Root Name"),
        "本当の名前（長い名前・元の大文字小文字）でない: {:?}",
        ok.path()
    );

    std::fs::write(d.final_path().join("db.sqlite3"), b"db").unwrap();
    std::fs::hard_link(&victim, d.final_path().join("db.sqlite3-wal")).unwrap();
    assert_eq!(
        refusal_of(&d.reopen_path("db.sqlite3", &["-wal"]).unwrap_err()),
        &Refusal::HardLinked { links: 2 }
    );
    std::fs::remove_file(d.final_path().join("db.sqlite3-wal")).unwrap();
    junction(&d.final_path().join("db.sqlite3-shm"), outside.path());
    assert_eq!(
        refusal_of(&d.reopen_path("db.sqlite3", &["-wal", "-shm"]).unwrap_err()),
        &Refusal::ReparsePoint {
            tag: TAG_MOUNT_POINT
        }
    );
    std::fs::remove_dir(d.final_path().join("db.sqlite3-shm")).unwrap();
    std::fs::create_dir(d.final_path().join("db.sqlite3-journal")).unwrap();
    assert_eq!(
        refusal_of(&d.reopen_path("db.sqlite3", &["-journal"]).unwrap_err()),
        &Refusal::NotAFile
    );
    assert!(d.reopen_path("db.sqlite3", &["-wal", "-shm"]).is_ok());
}

/// `write_atomic` の宛先がフォルダ・ジャンクション・ディレクトリのシンボリックリンクなら断り、
/// 宛先も外も変えず、一時ファイルを残さない（Fable B-6・B-8-4）。
#[test]
fn write_atomic_refuses_a_directory_or_junction_destination() {
    let dir = tempfile::tempdir().unwrap();
    let (outside, _victim) = outside_with_victim();
    let root = open_root(&guarded(dir.path().join("root"))).unwrap();
    let d = root.as_dir();
    std::fs::create_dir(d.final_path().join("plain-dir")).unwrap();
    junction(&d.final_path().join("junction"), outside.path());
    let mut dests = vec!["plain-dir", "junction"];
    if try_symlink(|| {
        std::os::windows::fs::symlink_dir(outside.path(), d.final_path().join("dirsym"))
    }) {
        dests.push("dirsym");
    }
    let before = snapshot(outside.path());
    for dest in &dests {
        let err = d.write_atomic(dest, b"payload").unwrap_err();
        let expected = match *dest {
            "plain-dir" => Refusal::NotAFile,
            "junction" => Refusal::ReparsePoint {
                tag: TAG_MOUNT_POINT,
            },
            _ => Refusal::ReparsePoint { tag: TAG_SYMLINK },
        };
        assert_eq!(refusal_of(&err), &expected, "{dest}");
    }
    assert_eq!(snapshot(outside.path()), before, "外が変わった");
    let mut names: Vec<_> = d.list().unwrap().into_iter().map(|e| e.name).collect();
    names.sort();
    let mut expected: Vec<String> = dests.iter().map(|s| s.to_string()).collect();
    expected.sort();
    assert_eq!(names, expected, "一時ファイルが残った・宛先が変わった");
    assert!(d.final_path().join("plain-dir").is_dir());
}

/// `write_atomic` の宛先がファイルのシンボリックリンク・ハードリンク: 名前だけが置き換わり、
/// リンクの先・別名（外）の中身は変わらない。
#[test]
fn write_atomic_replaces_only_the_name_of_a_file_link() {
    let dir = tempfile::tempdir().unwrap();
    let (_outside, victim) = outside_with_victim();
    let root = open_root(&guarded(dir.path().join("root"))).unwrap();
    let d = root.as_dir();
    std::fs::hard_link(&victim, d.final_path().join("hard.json")).unwrap();
    d.write_atomic("hard.json", b"new").unwrap();
    assert_eq!(
        std::fs::read(d.final_path().join("hard.json")).unwrap(),
        b"new"
    );
    assert_eq!(
        std::fs::read(&victim).unwrap(),
        VICTIM,
        "ハードリンクの先を書いた"
    );

    if try_symlink(|| std::os::windows::fs::symlink_file(&victim, d.final_path().join("sym.json")))
    {
        d.write_atomic("sym.json", b"new").unwrap();
        let meta = std::fs::symlink_metadata(d.final_path().join("sym.json")).unwrap();
        assert!(!meta.file_type().is_symlink(), "リンクのまま");
        assert_eq!(
            std::fs::read(d.final_path().join("sym.json")).unwrap(),
            b"new"
        );
        assert_eq!(
            std::fs::read(&victim).unwrap(),
            VICTIM,
            "リンクの先を書いた"
        );
    }
}

/// 一時名の衝突（Plain と同じ確かめを Guarded で）。
#[test]
fn write_atomic_collisions_when_guarded() {
    let dir = tempfile::tempdir().unwrap();
    let root = open_root(&guarded(dir.path().join("root"))).unwrap();
    crate::root::tests::collisions_on(root.as_dir());
}

/// `remove`: 名前がジャンクション・フォルダ・ファイルのシンボリックリンクなら、開いた後の
/// 属性で断って消さない（ハードリンクは名前だけ消す）。
#[test]
fn remove_refuses_links_and_dirs_by_the_attributes_after_opening() {
    let dir = tempfile::tempdir().unwrap();
    let (outside, victim) = outside_with_victim();
    let root = open_root(&guarded(dir.path().join("root"))).unwrap();
    let d = root.as_dir();
    junction(&d.final_path().join("j"), outside.path());
    std::fs::create_dir(d.final_path().join("sub")).unwrap();
    let before = snapshot(outside.path());
    assert_eq!(
        refusal_of(&d.remove("j").unwrap_err()),
        &Refusal::ReparsePoint {
            tag: TAG_MOUNT_POINT
        }
    );
    assert!(
        std::fs::symlink_metadata(d.final_path().join("j")).is_ok(),
        "リンクを消した"
    );
    assert_eq!(
        refusal_of(&d.remove("sub").unwrap_err()),
        &Refusal::NotAFile
    );
    assert!(d.final_path().join("sub").is_dir());
    if try_symlink(|| std::os::windows::fs::symlink_file(&victim, d.final_path().join("s"))) {
        assert_eq!(
            refusal_of(&d.remove("s").unwrap_err()),
            &Refusal::ReparsePoint { tag: TAG_SYMLINK }
        );
    }
    std::fs::hard_link(&victim, d.final_path().join("h")).unwrap();
    assert!(d.remove("h").unwrap());
    assert!(!d.final_path().join("h").exists());
    assert_eq!(snapshot(outside.path()), before, "外が変わった");
}

/// `remove_where`: 一覧を取った後・消す前に、候補の名前をジャンクションに差し替える →
/// 開いた後の属性で断り（`refused`）、リンクも外も消さない。残りは続けて消す。
#[test]
fn remove_where_rechecks_after_opening_when_a_name_is_swapped() {
    let dir = tempfile::tempdir().unwrap();
    let (outside, _victim) = outside_with_victim();
    let root = open_root(&guarded(dir.path().join("root"))).unwrap();
    let d = root.as_dir();
    std::fs::write(d.final_path().join("a.log"), b"a").unwrap();
    std::fs::write(d.final_path().join("b.log"), b"b").unwrap();
    let swap_dir = d.final_path().to_path_buf();
    let outside_path = outside.path().to_path_buf();
    BEFORE_REMOVE.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |name: &str| {
            if name == "a.log" {
                std::fs::remove_file(swap_dir.join(name)).unwrap();
                junction(&swap_dir.join(name), &outside_path);
            }
        }));
    });
    let before = snapshot(outside.path());
    let report = d.remove_where(&|n| n.ends_with(".log"));
    BEFORE_REMOVE.with(|hook| *hook.borrow_mut() = None);
    let report = report.unwrap();
    assert_eq!(report.removed, ["b.log"]);
    assert_eq!(
        report.refused,
        [(
            "a.log".to_string(),
            Refusal::ReparsePoint {
                tag: TAG_MOUNT_POINT
            }
        )]
    );
    assert!(report.failed.is_empty());
    assert!(std::fs::symlink_metadata(d.final_path().join("a.log")).is_ok());
    assert_eq!(snapshot(outside.path()), before, "外が変わった");
}

/// 握ったフォルダを、別のハンドルでその場でジャンクションにする（締める前の古いハンドルの筋。
/// 設計 §2.9）。`reopen_path` は握ったハンドルで自分の属性を読み直して断り、`create_new`・
/// `write_atomic` は外に何も作らず、`list` は外の中身を返さない。
#[test]
fn a_held_dir_turned_into_a_junction_does_not_leak() {
    let dir = tempfile::tempdir().unwrap();
    let (outside, _victim) = outside_with_victim();
    let root = open_root(&guarded(dir.path().join("root"))).unwrap();
    let set = root
        .open_managed(&[spec("data", None, "data")], None)
        .unwrap();
    let data = set.get("data").unwrap();
    let before = snapshot(outside.path());
    if let Err(e) = set_reparse_to(data.final_path(), outside.path()) {
        if std::env::var_os("CI").is_some() {
            panic!("CI で FSCTL_SET_REPARSE_POINT が失敗した: {e}");
        }
        eprintln!("skip: FSCTL_SET_REPARSE_POINT に権限が無い（{e}）- CI で確かめる");
        return;
    }
    assert_eq!(
        refusal_of(&data.reopen_path("x.sqlite3", &["-wal"]).unwrap_err()),
        &Refusal::ReparsePoint {
            tag: TAG_MOUNT_POINT
        }
    );
    // 握ったハンドルがジャンクションに変わった後は、作る・書くが失敗する（1921 =
    // `ERROR_CANT_ACCESS_FILE`。外には何も作られない - 下の snapshot で確かめる）。
    let created = data.create_new("probe");
    eprintln!("note: ジャンクションに変わったハンドルの下の create_new: {created:?}");
    assert!(created.is_err(), "ジャンクションの下で作れてしまった");
    drop(created);
    let written = data.write_atomic("state.json", b"x");
    eprintln!("note: ジャンクションに変わったハンドルの下の write_atomic: {written:?}");
    assert!(written.is_err(), "ジャンクションの下で書けてしまった");
    let listed = data.list();
    eprintln!("note: ジャンクションに変わったハンドルの list: {listed:?}");
    if let Ok(listed) = listed {
        assert!(
            !listed.iter().any(|e| e.name == "victim.txt"),
            "外の中身を列挙した"
        );
    }
    drop(set);
    assert_eq!(
        snapshot(outside.path()),
        before,
        "ジャンクションの先に作った・書いた"
    );
    let _ = std::fs::remove_dir(root.final_path().join("data"));
}

/// 【仕様の実測】`OpenFileById` は木の外へ移された物も開ける（ヒントのハンドルはボリュームを
/// 選ぶだけ）。`open_child_by_id` は開いた後に本当のパスを確かめ、木の外なら `Vanished` を返す
/// （設計 §2.4 の 3、Fable-2 A-3）。管理者でなくても走る。
#[test]
fn an_object_moved_out_after_enumeration_is_not_opened() {
    use crate::acl::imp::{enumerate_dir, open_child_by_id, ChildOpen};
    let dir = tempfile::tempdir().unwrap();
    let (outside, _victim) = outside_with_victim();
    let tree = dir.path().join("tree");
    std::fs::create_dir_all(tree.join("sub")).unwrap();
    std::fs::write(tree.join("sub").join("child.txt"), b"c").unwrap();
    let root = crate::acl::pin_dir(&tree).unwrap().unwrap();
    let sub = root.open_child_dir("sub").unwrap().unwrap();
    let mut ids = Vec::new();
    enumerate_dir::<SafeRootError>(sub.raw_handle(), &mut |e| {
        ids.push((e.name, e.file_id));
        Ok(())
    })
    .unwrap();
    let (_, id) = ids.into_iter().find(|(n, _)| n == "child.txt").unwrap();

    // 木の中にある間は開ける。
    assert!(matches!(
        open_child_by_id(sub.raw_handle(), id, root.final_path()).unwrap(),
        ChildOpen::Opened(_)
    ));
    // 列挙の後に、木の外（利用者のフォルダ）へ移す。
    std::fs::rename(
        tree.join("sub").join("child.txt"),
        outside.path().join("moved.txt"),
    )
    .unwrap();
    assert!(
        matches!(
            open_child_by_id(sub.raw_handle(), id, root.final_path()).unwrap(),
            ChildOpen::Vanished
        ),
        "木の外へ移された物を開いた"
    );
    // 確かめの基準を外のフォルダにすれば開ける = ID はまだ外の物を指している（仕様の実測）。
    assert!(matches!(
        open_child_by_id(
            sub.raw_handle(),
            id,
            &crate::nofollow::normalize_expected(outside.path())
        )
        .unwrap(),
        ChildOpen::Opened(_)
    ));
}

/// `reset_acl`（#626 の昇格ヘルパーの書き直し）も同じ確かめを通る: 列挙の後・開く前に子を木の
/// 外へ移す → 外の物の記述子は変わらない。所有者を移すので管理者でだけ子まで進む（CI）。
#[test]
fn reset_acl_does_not_rewrite_a_child_moved_out_after_enumeration() {
    let admin = crate::acl::tests::windows::is_elevated_admin();
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let tree = dir.path().join("tree");
    std::fs::create_dir(&tree).unwrap();
    std::fs::write(tree.join("child.txt"), b"c").unwrap();
    let moved = outside.path().join("moved.txt");
    // 名前の変更では記述子は変わらないので、移す前の記述子と比べる。
    let before = crate::acl::inspect_file(&tree.join("child.txt"))
        .unwrap()
        .unwrap();
    let pinned = crate::acl::pin_dir(&tree).unwrap().unwrap();
    let (from, to) = (tree.join("child.txt"), moved.clone());
    crate::acl::imp::BEFORE_CHILD_OPEN.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |child: &Path| {
            if child.file_name().is_some_and(|n| n == "child.txt") {
                std::fs::rename(&from, &to).unwrap();
            }
        }));
    });
    let result = pinned.reset_acl(
        &DirAccess::with_install_user(me()),
        crate::acl::Recurse::Tree,
    );
    crate::acl::imp::BEFORE_CHILD_OPEN.with(|hook| *hook.borrow_mut() = None);
    if !admin {
        // `is_elevated_admin` が `CI` では panic するので、ここへ来るのは手元だけ。
        // 手元でも `CI` と同じ扱い（管理者でなければ skip を明示）に揃える。
        if std::env::var_os("CI").is_some() {
            panic!("CI なのに管理者ではない: 所有者を移す確かめが走らない（{result:?}）");
        }
        eprintln!("skip: 所有者を移すのは管理者だけ（{result:?}）- CI で確かめる");
        return;
    }
    let skips = result.unwrap();
    assert!(moved.exists(), "フックが動いていない");
    let after = crate::acl::inspect_file(&moved).unwrap().unwrap();
    assert_eq!(after, before, "木の外へ移された物の記述子を書き換えた");
    assert_eq!(skips, crate::acl::ResetSkips::default(), "外の物を数えた");
}

/// 同じ握ったハンドルの列挙（`list`・`reset_acl` の再帰の最上段）は直列化される（#623 PR-1b の
/// レビュー S-1）。列挙の位置はハンドルに付くので、重なると `reset_acl` が残りの子を書き直さずに
/// 「成功」を返しうる。ロックを持っている間は、どちらも進まない（管理者でなくても確かめられる
/// 形: `reset_acl` は列挙の前にロックを待つので、失敗するにしても待ってから）。
#[test]
fn listing_and_reset_acl_on_the_same_handle_are_serialized() {
    use std::sync::mpsc::{channel, RecvTimeoutError};
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let tree = dir.path().join("tree");
    std::fs::create_dir(&tree).unwrap();
    std::fs::write(tree.join("a.txt"), b"a").unwrap();
    let root = open_root(&guarded(tree)).unwrap();
    let pinned = root.pinned().unwrap();
    let hold = pinned.enum_guard();
    std::thread::scope(|scope| {
        let (list_done, list_rx) = channel();
        let (reset_done, reset_rx) = channel();
        let dir = root.as_dir();
        scope.spawn(move || {
            let _ = dir.list();
            let _ = list_done.send(());
        });
        scope.spawn(move || {
            let _ = pinned.reset_acl(
                &DirAccess::with_install_user(me()),
                crate::acl::Recurse::Tree,
            );
            let _ = reset_done.send(());
        });
        assert_eq!(
            list_rx.recv_timeout(Duration::from_millis(500)),
            Err(RecvTimeoutError::Timeout),
            "列挙のロックを持っているのに list が進んだ"
        );
        assert_eq!(
            reset_rx.recv_timeout(Duration::from_millis(500)),
            Err(RecvTimeoutError::Timeout),
            "列挙のロックを持っているのに reset_acl が進んだ"
        );
        drop(hold);
        list_rx.recv_timeout(Duration::from_secs(30)).unwrap();
        reset_rx.recv_timeout(Duration::from_secs(30)).unwrap();
    });
}

/// 列挙バッファ（64 KiB）を超える数の子があっても、別スレッドが同じハンドルを `list()` し続けて
/// いる間の `reset_acl(Tree)` が全部の子を書き直す（S-1）。所有者を移すので管理者でだけ走る。
#[test]
fn reset_acl_rewrites_every_child_while_the_same_handle_is_listed() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let admin = crate::acl::tests::windows::is_elevated_admin();
    if !admin {
        eprintln!("skip: 所有者を移すのは管理者だけ - CI で確かめる");
        return;
    }
    const CHILDREN: usize = 1500;
    let dir = tempfile::tempdir().unwrap();
    let tree = dir.path().join("tree");
    std::fs::create_dir(&tree).unwrap();
    let pad = "x".repeat(64);
    let names: Vec<String> = (0..CHILDREN).map(|i| format!("{pad}-{i:05}.txt")).collect();
    for name in &names {
        std::fs::write(tree.join(name), b"c").unwrap();
    }
    let root = open_root(&guarded(tree.clone())).unwrap();
    let pinned = root.pinned().unwrap();
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !stop.load(Ordering::Relaxed) {
                let listed = root.as_dir().list().unwrap();
                assert_eq!(listed.len(), CHILDREN, "列挙が欠けた");
            }
        });
        let skips = pinned
            .reset_acl(
                &DirAccess::with_install_user(me()),
                crate::acl::Recurse::Tree,
            )
            .unwrap();
        stop.store(true, Ordering::Relaxed);
        assert_eq!(skips, crate::acl::ResetSkips::default());
    });
    for name in &names {
        let security = crate::acl::inspect_file(&tree.join(name)).unwrap().unwrap();
        assert_eq!(
            security.dacl.owner,
            crate::acl::ADMINISTRATORS_SID,
            "書き直されなかった子: {name}"
        );
    }
}

/// #677 のレビュー N-5: 無いルートの**親も無い**ときは、何も作らずに `ParentAbsent`。
#[test]
fn a_root_whose_parent_is_absent_is_refused_without_creating_anything() {
    let dir = tempfile::tempdir().unwrap();
    let refusal = open_root(&guarded(dir.path().join("nope").join("root"))).unwrap_err();
    assert_eq!(refusal, RootRefusal::ParentAbsent);
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
}

/// #677 のレビュー N-5: 管理するフォルダの所有者が SYSTEM・Administrators・`owners` の
/// どれでもなければ `ManagedRefusal::ForeignOwner`（ルートの確かめと同じ規則）。管理者（CI）が
/// 作ったフォルダの所有者は Administrators になるので、所有者を今の利用者へ移してから、今の
/// 利用者を許さない spec で開く。
#[test]
fn a_managed_dir_owned_by_someone_not_allowed_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(root.join("data")).unwrap();
    if crate::acl::tests::windows::is_elevated_admin() {
        set_owner_to_me(&root.join("data"));
    }
    let opened = open_root(&RootSpec {
        owners: Vec::new(),
        ..guarded(root.clone())
    });
    let Ok(opened) = opened else {
        // ルート自身が今の利用者の所有（非管理者が作った）なら、ルートで先に断られる。所有者を
        // 許す spec でルートを開き直して、管理するフォルダの確かめだけ見る。
        let opened = open_root(&guarded(root.clone())).unwrap();
        // ルートの所有者を許す spec では管理するフォルダの所有者（同じ利用者）も許されるので、
        // ここでは「許す」側を確かめて終える（非管理者では別の所有者を作れない）。
        opened
            .open_managed(&[spec("data", None, "data")], None)
            .unwrap();
        return;
    };
    let stop = opened
        .open_managed(&[spec("data", None, "data")], None)
        .unwrap_err();
    assert_eq!(stop.key, "data");
    assert_eq!(
        stop.reason,
        ManagedRefusal::ForeignOwner(me().as_str().to_string())
    );
}

/// `pin_file`（#623）: 握っている間、その名前は変更・削除・置換（外のファイル・ハードリンク・
/// シンボリックリンクを用意して付け替える）できず、中身も外も変わらない。落とした後は変えられる。
#[test]
fn a_pinned_name_cannot_be_renamed_removed_or_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let (outside, victim) = outside_with_victim();
    let root = open_root(&guarded(dir.path().join("root"))).unwrap();
    let d = root.as_dir();
    let before = snapshot(outside.path());

    let pin = d.pin_file("db.sqlite3", true).unwrap().expect("作った");
    assert!(pin.is_held());
    assert_eq!(pin.path(), d.final_path().join("db.sqlite3"));
    // 握っている間も、読み書き共有で開く相手は書ける（SQLite と同じ共有）。
    std::fs::write(pin.path(), b"inside").unwrap();

    let moved = d.final_path().join("moved.sqlite3");
    assert!(std::fs::rename(pin.path(), &moved).is_err(), "改名できた");
    assert!(std::fs::remove_file(pin.path()).is_err(), "消せた");
    // 外のファイルで置き換える。
    assert!(
        std::fs::rename(&victim, pin.path()).is_err(),
        "外で置換できた"
    );
    // 用意したハードリンク・シンボリックリンクで置き換える。
    let staged_hard = d.final_path().join("staged-hard");
    std::fs::hard_link(&victim, &staged_hard).unwrap();
    assert!(
        std::fs::rename(&staged_hard, pin.path()).is_err(),
        "ハードリンクで置換できた"
    );
    std::fs::remove_file(&staged_hard).unwrap();
    let staged_sym = d.final_path().join("staged-sym");
    if try_symlink(|| std::os::windows::fs::symlink_file(&victim, &staged_sym)) {
        assert!(
            std::fs::rename(&staged_sym, pin.path()).is_err(),
            "シンボリックリンクで置換できた"
        );
        std::fs::remove_file(&staged_sym).unwrap();
    }
    // 同じ名前へ直接リンクを作る（名前があるので失敗する）。
    assert!(std::fs::hard_link(&victim, pin.path()).is_err());
    // 【実測】握ったファイルへの別名（ハードリンク）を別の場所に足すことは止めない。足した
    // 別名は握っていないので、改名・削除できる。それでも握った名前は変わらない（Windows 11
    // 26300、2026-11-12）。
    let alias = d.final_path().join("alias");
    std::fs::hard_link(pin.path(), &alias).unwrap();
    assert!(
        std::fs::rename(pin.path(), &moved).is_err(),
        "別名があると改名できた"
    );
    assert!(
        std::fs::remove_file(pin.path()).is_err(),
        "別名があると消せた"
    );
    std::fs::remove_file(&alias).unwrap();
    // POSIX の削除・付け替えも `DELETE` で開けないので通らない（このクレートの口でも）。
    assert!(d.remove("db.sqlite3").is_err(), "remove で消せた");
    assert!(
        d.write_atomic("db.sqlite3", b"replaced").is_err(),
        "write_atomic で置換できた"
    );

    assert_eq!(std::fs::read(pin.path()).unwrap(), b"inside");
    assert!(!moved.exists());
    assert_eq!(snapshot(outside.path()), before, "外が変わった");
    assert_eq!(std::fs::read(&victim).unwrap(), VICTIM);
    // 書き込み途中の一時ファイルを残していない。
    let names: Vec<_> = d.list().unwrap().into_iter().map(|e| e.name).collect();
    assert_eq!(names, vec!["db.sqlite3".to_string()]);

    let path = pin.path().to_path_buf();
    drop(pin);
    std::fs::rename(&path, &moved).unwrap();
    assert_eq!(std::fs::read(&moved).unwrap(), b"inside");
}

/// `pin_file` は、既にリンク（ハードリンク・シンボリックリンク・ジャンクション）・フォルダに
/// なっている名前を、握る前に（開いた後の属性で）断る。無い名前は `create` 偽なら `None`。
/// 壊れたリンクの先にファイルを作らない。断った名前は握っていない（改名できる）。
#[test]
fn pin_file_refuses_links_and_dirs_before_holding() {
    let dir = tempfile::tempdir().unwrap();
    let (outside, victim) = outside_with_victim();
    let root = open_root(&guarded(dir.path().join("root"))).unwrap();
    let d = root.as_dir();

    assert!(d.pin_file("absent", false).unwrap().is_none());
    assert!(!d.final_path().join("absent").exists(), "作った");

    std::fs::hard_link(&victim, d.final_path().join("hard")).unwrap();
    for create in [true, false] {
        assert_eq!(
            refusal_of(&d.pin_file("hard", create).unwrap_err()),
            &Refusal::HardLinked { links: 2 }
        );
    }
    std::fs::rename(d.final_path().join("hard"), d.final_path().join("hard2")).unwrap();

    junction(&d.final_path().join("j"), outside.path());
    assert_eq!(
        refusal_of(&d.pin_file("j", true).unwrap_err()),
        &Refusal::ReparsePoint {
            tag: TAG_MOUNT_POINT
        }
    );
    std::fs::create_dir(d.final_path().join("sub")).unwrap();
    assert_eq!(
        refusal_of(&d.pin_file("sub", true).unwrap_err()),
        &Refusal::NotAFile
    );
    if try_symlink(|| std::os::windows::fs::symlink_file(&victim, d.final_path().join("sym"))) {
        assert_eq!(
            refusal_of(&d.pin_file("sym", true).unwrap_err()),
            &Refusal::ReparsePoint { tag: TAG_SYMLINK }
        );
        let dangling = outside.path().join("not-yet");
        std::os::windows::fs::symlink_file(&dangling, d.final_path().join("dangling")).unwrap();
        assert!(d.pin_file("dangling", true).is_err());
        assert!(!dangling.exists(), "壊れたリンクの先に作った");
    }
    // 印のファイル・名前でないものは断る。
    for name in [crate::mode::MARKER_NAME, ".BANTO-SAFE-ROOT", "a\\b", ".."] {
        assert!(d.pin_file(name, true).is_err(), "{name}");
    }
    assert_eq!(std::fs::read(&victim).unwrap(), VICTIM);
}

/// 印のファイルの 8.3 短縮名（文字列比較をすり抜ける）でも `pin_file`・`pin_file_checked` は
/// 断り、握らない（ファイル ID の確かめ。#623 レビュー P2）。短縮名が作られないボリュームは skip。
#[test]
fn pin_file_refuses_the_marker_by_its_short_name() {
    let dir = tempfile::tempdir().unwrap();
    let (root, access) = modify_root(dir.path());
    let d = root.as_dir();
    // 印は所有者 Administrators の記述子で置くので、置けるのは管理者だけ（CI）。
    if !crate::acl::tests::windows::is_elevated_admin() {
        eprintln!("skip: 印を置けるのは管理者だけ - CI で確かめる");
        return;
    }
    d.pinned().unwrap().ensure_marker().expect("印を置く");
    let marker = d.final_path().join(crate::mode::MARKER_NAME);
    assert!(marker.exists(), "印のファイルが無い");
    let Some(short) = crate::root::tests::short_path(&marker) else {
        eprintln!("skip: 8.3 の短縮名が作られないボリューム");
        return;
    };
    let short_name = short.file_name().unwrap().to_str().unwrap().to_owned();
    assert!(
        !short_name.eq_ignore_ascii_case(crate::mode::MARKER_NAME),
        "{short_name}"
    );
    for create in [true, false] {
        // 権限不足などの別の失敗で通らないよう、印の断り（`invalid_name` = InvalidInput）に絞る。
        let pinned = d.pin_file(&short_name, create);
        assert!(
            matches!(
                pinned,
                Err(crate::SafeRootError::Io {
                    kind: std::io::ErrorKind::InvalidInput,
                    ..
                })
            ),
            "pin_file {short_name}: {pinned:?}"
        );
        let checked = d.pin_file_checked(&short_name, create, &access);
        assert!(
            matches!(
                checked,
                Err(crate::SafeRootError::Io {
                    kind: std::io::ErrorKind::InvalidInput,
                    ..
                })
            ),
            "pin_file_checked {short_name}: {checked:?}"
        );
    }
    // 握っていない: 印を改名・削除できる（握っていれば共有違反）。
    let moved = d.final_path().join("moved-marker");
    std::fs::rename(&marker, &moved).unwrap();
    std::fs::rename(&moved, &marker).unwrap();
}

/// 握る時点で、既に `DELETE` の権利で開いている他者のハンドルがあれば、共有違反で失敗する
/// （その間を塞げないので握らない）。
#[test]
fn pin_file_fails_while_someone_holds_delete_access() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_READ_ATTRIBUTES};
    const ERROR_SHARING_VIOLATION: i32 = 32;
    let dir = tempfile::tempdir().unwrap();
    let root = open_root(&guarded(dir.path().join("root"))).unwrap();
    let d = root.as_dir();
    std::fs::write(d.final_path().join("busy"), b"x").unwrap();
    let other = std::fs::OpenOptions::new()
        .access_mode(DELETE | FILE_READ_ATTRIBUTES)
        .open(d.final_path().join("busy"))
        .unwrap();
    match d.pin_file("busy", false).unwrap_err() {
        SafeRootError::Io { os_error, .. } => {
            assert_eq!(os_error, Some(ERROR_SHARING_VIOLATION))
        }
        other => panic!("共有違反ではない: {other:?}"),
    }
    drop(other);
    let pin = d.pin_file("busy", false).unwrap().unwrap();
    // 握った後は、他者が `DELETE` で開けない。
    let err = std::fs::OpenOptions::new()
        .access_mode(DELETE | FILE_READ_ATTRIBUTES)
        .open(pin.path())
        .unwrap_err();
    assert_eq!(err.raw_os_error(), Some(ERROR_SHARING_VIOLATION));
}

/// `pin_file` と SQLite（WAL、sqlx）の両立（#623）。本体・`-wal`・`-shm` を握ったまま、
/// そのパスで開いて書いて読んで閉じられる。
///
/// 【実測】Windows 11 26300、sqlx 0.9（libsqlite3-sys 0.30.1 の同梱 SQLite）、2026-11-12:
/// - 握ったままの `close` は `Ok`。最後の接続が閉じるとき SQLite はチェックポイントしてから
///   `-wal`・`-shm` を消そうとし、共有違反で消せない（Windows の VFS が共有違反を数回待って
///   やり直すので、`close` 1 回に約 2.9 秒かかる）。失敗は `close` の結果に出ない（無視される）。
///   `-wal` はチェックポイント済みの中身のまま残り、開き直しても行は失われない。
/// - `SQLITE_FCNTL_PERSIST_WAL`（sqlx に口が無いので、`lock_handle` の生のハンドルで
///   `sqlite3_file_control`）を接続ごとに立てると、SQLite は `-wal`・`-shm` を消しに行かない
///   （待ちが消えて `close` は約 1 ms）。`journal_size_limit=0` を足すと閉じるときに `-wal` を
///   0 バイトに切り詰める。
/// - `VACUUM INTO` の宛先は、握った空のファイルでよい（宛先の付随の名前を作らない）。
mod sqlite_with_pins {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode};
    use sqlx::{ConnectOptions, Connection, Row};
    use std::time::Instant;

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(f)
    }

    fn len_of(path: &Path) -> Option<u64> {
        std::fs::metadata(path).ok().map(|m| m.len())
    }

    async fn persist_wal(conn: &mut sqlx::SqliteConnection) {
        let mut handle = conn.lock_handle().await.unwrap();
        let mut on: std::ffi::c_int = 1;
        // SAFETY: ロックした接続の生のハンドル。`"main"` は NUL 終端。`on` は呼び出しの間生きる。
        let rc = unsafe {
            libsqlite3_sys::sqlite3_file_control(
                handle.as_raw_handle().as_ptr(),
                c"main".as_ptr(),
                libsqlite3_sys::SQLITE_FCNTL_PERSIST_WAL,
                (&mut on as *mut std::ffi::c_int).cast(),
            )
        };
        assert_eq!(rc, 0, "SQLITE_OK でない");
    }

    async fn count(conn: &mut sqlx::SqliteConnection) -> i64 {
        sqlx::query("SELECT count(*) FROM t")
            .fetch_one(conn)
            .await
            .unwrap()
            .get(0)
    }

    async fn insert(conn: &mut sqlx::SqliteConnection, rows: i64) {
        for v in 0..rows {
            sqlx::query("INSERT INTO t VALUES (?)")
                .bind(v)
                .execute(&mut *conn)
                .await
                .unwrap();
        }
    }

    struct Pins {
        db: PinnedName,
        wal: PinnedName,
        shm: PinnedName,
    }

    fn pin_three(d: &ManagedDir) -> Pins {
        Pins {
            db: d.pin_file("t.sqlite3", true).unwrap().unwrap(),
            wal: d.pin_file("t.sqlite3-wal", true).unwrap().unwrap(),
            shm: d.pin_file("t.sqlite3-shm", true).unwrap().unwrap(),
        }
    }

    fn options(db: &PinnedName) -> SqliteConnectOptions {
        SqliteConnectOptions::new()
            .filename(db.path())
            .journal_mode(SqliteJournalMode::Wal)
            .create_if_missing(false)
    }

    /// 握ったまま、そのままの SQLite で開いて書いて読んで閉じる（`-wal`・`-shm` の削除は
    /// 失敗し、無視される）。
    #[test]
    fn wal_works_while_main_wal_and_shm_are_pinned() {
        let dir = tempfile::tempdir().unwrap();
        let root = open_root(&guarded(dir.path().join("root"))).unwrap();
        let d = root.as_dir();
        let pins = pin_three(d);
        let options = options(&pins.db);
        block_on(async {
            let mut conn = options.connect().await.expect("開けない");
            sqlx::query("CREATE TABLE t (v INTEGER)")
                .execute(&mut conn)
                .await
                .unwrap();
            insert(&mut conn, 100).await;
            assert_eq!(count(&mut conn).await, 100);
            assert!(len_of(pins.wal.path()).unwrap() > 0, "WAL に書いていない");
            let t = Instant::now();
            conn.close().await.expect("閉じられない");
            eprintln!(
                "close took {:?}: db={:?} wal={:?} shm={:?}",
                t.elapsed(),
                len_of(pins.db.path()),
                len_of(pins.wal.path()),
                len_of(pins.shm.path())
            );
            // 消せなかった（握っている）。
            assert!(pins.wal.path().exists() && pins.shm.path().exists());
            let mut conn = options.connect().await.expect("開き直せない");
            assert_eq!(count(&mut conn).await, 100);
            insert(&mut conn, 1).await;
            conn.close().await.expect("閉じられない");
        });
        drop(pins);
        // 握りを落とせば、そのままの SQLite で開いて閉じられ、閉じれば付随を消す。
        let path = d.final_path().join("t.sqlite3");
        block_on(async {
            let mut conn = SqliteConnectOptions::new()
                .filename(&path)
                .journal_mode(SqliteJournalMode::Wal)
                .connect()
                .await
                .unwrap();
            assert_eq!(count(&mut conn).await, 101);
            conn.close().await.unwrap();
        });
        assert!(!d.final_path().join("t.sqlite3-wal").exists());
    }

    /// `SQLITE_FCNTL_PERSIST_WAL` を立てると、SQLite は閉じるときに `-wal`・`-shm` を消しに
    /// 行かない（`journal_size_limit=0` で `-wal` を 0 バイトに切り詰める）。
    #[test]
    fn persist_wal_keeps_pinned_companions_without_trying_to_delete() {
        let dir = tempfile::tempdir().unwrap();
        let root = open_root(&guarded(dir.path().join("root"))).unwrap();
        let d = root.as_dir();
        let pins = pin_three(d);
        let options = options(&pins.db).pragma("journal_size_limit", "0");
        block_on(async {
            for round in 1..=2 {
                let mut conn = options.connect().await.expect("開けない");
                persist_wal(&mut conn).await;
                if round == 1 {
                    sqlx::query("CREATE TABLE t (v INTEGER)")
                        .execute(&mut conn)
                        .await
                        .unwrap();
                }
                insert(&mut conn, 100).await;
                assert_eq!(count(&mut conn).await, 100 * round);
                let t = Instant::now();
                conn.close().await.expect("閉じられない");
                eprintln!("persist close took {:?}", t.elapsed());
                assert_eq!(len_of(pins.wal.path()), Some(0), "切り詰めていない");
                assert!(pins.shm.path().exists());
            }
        });
    }

    /// `VACUUM INTO` の宛先は、握った空のファイルでよい。
    #[test]
    fn vacuum_into_a_pinned_empty_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = open_root(&guarded(dir.path().join("root"))).unwrap();
        let d = root.as_dir();
        let pins = pin_three(d);
        let target = d.pin_file("backup.sqlite3", true).unwrap().unwrap();
        block_on(async {
            let mut conn = options(&pins.db).connect().await.unwrap();
            persist_wal(&mut conn).await;
            sqlx::query("CREATE TABLE t (v INTEGER)")
                .execute(&mut conn)
                .await
                .unwrap();
            insert(&mut conn, 10).await;
            sqlx::query("VACUUM INTO ?")
                .bind(target.path().to_str().unwrap())
                .execute(&mut conn)
                .await
                .expect("VACUUM INTO が通らない");
            conn.close().await.unwrap();
            assert!(len_of(target.path()).unwrap() > 0);
            let mut names: Vec<_> = d.list().unwrap().into_iter().map(|e| e.name).collect();
            names.sort();
            assert_eq!(
                names,
                [
                    "backup.sqlite3",
                    "t.sqlite3",
                    "t.sqlite3-shm",
                    "t.sqlite3-wal"
                ],
                "宛先の付随の名前を作った"
            );
            let mut copy = SqliteConnectOptions::new()
                .filename(target.path())
                .read_only(true)
                .connect()
                .await
                .unwrap();
            assert_eq!(count(&mut copy).await, 10);
            copy.close().await.unwrap();
        });
    }
}

/// `pin_file` は握ったフォルダ自身の属性を読み直し、その場でジャンクションにされていれば断る。
/// 握ったファイルがある間は、フォルダが空でないのでその場でジャンクションにできない。
#[test]
fn pin_file_and_a_held_dir_turned_into_a_junction() {
    let dir = tempfile::tempdir().unwrap();
    let (outside, _victim) = outside_with_victim();
    let root = open_root(&guarded(dir.path().join("root"))).unwrap();
    let set = root
        .open_managed(
            &[spec("data", None, "data"), spec("empty", None, "empty")],
            None,
        )
        .unwrap();
    let data = set.get("data").unwrap();
    let empty = set.get("empty").unwrap();
    let before = snapshot(outside.path());

    let pin = data.pin_file("x.sqlite3", true).unwrap().unwrap();
    assert!(
        set_reparse_to(data.final_path(), outside.path()).is_err(),
        "握ったファイルのあるフォルダをジャンクションにできた"
    );
    drop(pin);

    if let Err(e) = set_reparse_to(empty.final_path(), outside.path()) {
        if std::env::var_os("CI").is_some() {
            panic!("CI で FSCTL_SET_REPARSE_POINT が失敗した: {e}");
        }
        eprintln!("skip: FSCTL_SET_REPARSE_POINT に権限が無い（{e}）- CI で確かめる");
        return;
    }
    assert_eq!(
        refusal_of(&empty.pin_file("x.sqlite3", true).unwrap_err()),
        &Refusal::ReparsePoint {
            tag: TAG_MOUNT_POINT
        }
    );
    assert_eq!(snapshot(outside.path()), before, "外が変わった");
}

// --- #623 Codex P2: 握ったファイルのその場の reparse 化と、記述子の確かめ -----------------

/// `file` をその場で `target` へのシンボリックリンク（`IO_REPARSE_TAG_SYMLINK`、絶対パス）に
/// する（`FSCTL_SET_REPARSE_POINT`）。書き込みの権利で、握っている相手の共有（読み書き）に
/// 合わせて開く。シンボリックリンクの特権が無ければ `ERROR_PRIVILEGE_NOT_HELD` で失敗する。
fn set_symlink_reparse(file: &Path, target: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;
    use windows_sys::Win32::System::IO::DeviceIoControl;

    let sub: Vec<u16> = std::ffi::OsStr::new(r"\??\")
        .encode_wide()
        .chain(target.as_os_str().encode_wide())
        .collect();
    let print: Vec<u16> = target.as_os_str().encode_wide().collect();
    let sub_bytes = (sub.len() * 2) as u16;
    let print_bytes = (print.len() * 2) as u16;
    let mut buf: Vec<u8> = Vec::new();
    buf.extend_from_slice(&TAG_SYMLINK.to_le_bytes()); // ReparseTag
    let data_len = 12 + sub_bytes as usize + print_bytes as usize;
    buf.extend_from_slice(&(data_len as u16).to_le_bytes()); // ReparseDataLength
    buf.extend_from_slice(&0u16.to_le_bytes()); // Reserved
    buf.extend_from_slice(&0u16.to_le_bytes()); // SubstituteNameOffset
    buf.extend_from_slice(&sub_bytes.to_le_bytes()); // SubstituteNameLength
    buf.extend_from_slice(&sub_bytes.to_le_bytes()); // PrintNameOffset
    buf.extend_from_slice(&print_bytes.to_le_bytes()); // PrintNameLength
    buf.extend_from_slice(&0u32.to_le_bytes()); // Flags（0 = 絶対パス）
    for w in sub.iter().chain(&print) {
        buf.extend_from_slice(&w.to_le_bytes());
    }

    let path: Vec<u16> = file
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `path` は NUL 終端。
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    let mut returned = 0u32;
    // SAFETY: `handle` は有効、`buf` は reparse データ。
    let ok = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_SET_REPARSE_POINT,
            buf.as_ptr().cast(),
            buf.len() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    let err = std::io::Error::last_os_error();
    // SAFETY: `handle` は CreateFileW が返したもの。
    unsafe {
        CloseHandle(handle);
    }
    if ok == 0 {
        return Err(err);
    }
    Ok(())
}

/// 反証（`pin_file` の契約の外を固定する）: 確かめない `pin_file` で握った空のファイルでも、
/// そのファイルへの書き込み権を持つ者は、別のハンドルから `FSCTL_SET_REPARSE_POINT` で
/// その場でシンボリックリンクに変えられ、パスで開く相手はそれを辿って外を読む。名前を握る
/// だけでは防げない（防ぐのは記述子 = `pin_file_checked`）。
#[test]
fn an_unchecked_pinned_empty_file_can_be_turned_into_a_symlink_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let (_outside, victim) = outside_with_victim();
    let root = open_root(&guarded(dir.path().join("root"))).unwrap();
    let pin = root
        .as_dir()
        .pin_file("db.sqlite3", true)
        .unwrap()
        .expect("作った");
    if let Err(e) = set_symlink_reparse(pin.path(), &victim) {
        if std::env::var_os("CI").is_some() {
            panic!("CI で FSCTL_SET_REPARSE_POINT（シンボリックリンク）が失敗した: {e}");
        }
        eprintln!(
            "skip: シンボリックリンクの reparse を付けられない（特権?）: {e} - CI で確かめる"
        );
        return;
    }
    assert!(pin.is_held(), "握ったまま");
    let attrs = std::fs::symlink_metadata(pin.path()).unwrap();
    assert!(
        attrs.file_type().is_symlink(),
        "握った名前がその場でリンクになった"
    );
    assert_eq!(
        std::fs::read(pin.path()).unwrap(),
        VICTIM,
        "パスで開く相手は外を辿る"
    );
}

/// 期待の記述子（`with_install_user(me())` = 「変更」）でルートを作る（非昇格で走る）。
fn modify_root(dir: &Path) -> (SafeRoot, DirAccess) {
    let access = DirAccess::with_install_user(me());
    let root = open_root(&RootSpec {
        create_access: Some(access.clone()),
        ..guarded(dir.join("root"))
    })
    .unwrap();
    (root, access)
}

/// `pin_file_checked`: 期待の形のフォルダに作ったばかりのファイル（継承のまま = 形 (1)）と、
/// 保護された flags 0 の形（形 (2)、`reset_acl` の書く形）は通る。無いのは `None`。
#[test]
fn pin_file_checked_accepts_inherited_and_protected_file_shapes() {
    let dir = tempfile::tempdir().unwrap();
    let (root, access) = modify_root(dir.path());
    let d = root.as_dir();

    assert!(d
        .pin_file_checked("absent", false, &access)
        .unwrap()
        .is_none());
    let pin = d
        .pin_file_checked("db.sqlite3", true, &access)
        .unwrap()
        .expect("作った");
    assert!(pin.is_held());
    assert_eq!(pin.path(), d.final_path().join("db.sqlite3"));
    let inherited = crate::acl::inspect_file(pin.path()).unwrap().unwrap();
    assert!(!inherited.dacl.protected, "形 (1): {inherited:?}");
    drop(pin);
    // 既にあるもの（create 偽）も通る。
    assert!(d
        .pin_file_checked("db.sqlite3", false, &access)
        .unwrap()
        .is_some());

    let me = me();
    crate::acl::tests::windows::set_dacl_sddl(
        &d.final_path().join("db.sqlite3"),
        &format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;0x1301bf;;;{})", me.as_str()),
    );
    let pin = d
        .pin_file_checked("db.sqlite3", false, &access)
        .unwrap()
        .expect("形 (2) は通る");
    assert!(pin.is_held());
}

/// `pin_file_checked`: ファイルに一般の主体（Users）への書き込みの ACE を足すと、保護された
/// 形でも継承の形に足しても断る（握らない = 後で改名できる）。
#[test]
fn pin_file_checked_refuses_a_file_writable_by_others() {
    let dir = tempfile::tempdir().unwrap();
    let (root, access) = modify_root(dir.path());
    let d = root.as_dir();
    drop(d.pin_file_checked("db.sqlite3", true, &access).unwrap());
    let path = d.final_path().join("db.sqlite3");
    let me = me();

    for sddl in [
        // 形 (2) に Users の書き込みを足す。
        format!(
            "D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;0x1301bf;;;{me})(A;;FW;;;BU)",
            me = me.as_str()
        ),
        // 継承のまま（形 (1)）に明示の Users の書き込みを足す（混在）。
        format!(
            "D:AI(A;;FW;;;BU)(A;ID;FA;;;SY)(A;ID;FA;;;BA)(A;ID;0x1301bf;;;{me})",
            me = me.as_str()
        ),
    ] {
        crate::acl::tests::windows::set_dacl_sddl(&path, &sddl);
        let err = d
            .pin_file_checked("db.sqlite3", false, &access)
            .unwrap_err();
        assert!(
            matches!(
                err,
                SafeRootError::AclMismatch(crate::AclMismatch::UnexpectedAce { ref sid, .. })
                    if sid == "S-1-5-32-545"
            ),
            "{sddl}: {err:?}"
        );
        // 断ったら握っていない（改名できる）。
        let moved = d.final_path().join("moved");
        std::fs::rename(&path, &moved).unwrap();
        std::fs::rename(&moved, &path).unwrap();
    }
}

/// `pin_file_checked`: フォルダの記述子が `expected` と違えば、開く前に断る（作らない）。
#[test]
fn pin_file_checked_refuses_when_the_dir_does_not_match() {
    let dir = tempfile::tempdir().unwrap();
    let (root, _access) = modify_root(dir.path());
    let d = root.as_dir();
    let readers = DirAccess::with_readers([me()]);
    let err = d
        .pin_file_checked("db.sqlite3", true, &readers)
        .unwrap_err();
    assert!(matches!(err, SafeRootError::AclMismatch(_)), "{err:?}");
    assert!(!d.final_path().join("db.sqlite3").exists(), "作った");
}

/// `pin_file_checked`（運用モードの形。管理者だけ）: 利用者を「読み取り」にして所有者を
/// 移した（`reset_acl`）後、既にあるファイル（形 (2)）も、新しく作るファイル（形 (1)）も通り、
/// 「変更」の期待では断る。
#[test]
fn pin_file_checked_in_the_operating_shape() {
    if !crate::acl::tests::windows::is_elevated_admin() {
        eprintln!("skip: 所有者を移すのは管理者だけ - CI で確かめる");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (root, access) = modify_root(dir.path());
    let d = root.as_dir();
    drop(d.pin_file_checked("db.sqlite3", true, &access).unwrap());
    let readers = DirAccess::with_readers([me()]);
    root.pinned()
        .unwrap()
        .reset_acl(&readers, crate::acl::Recurse::Tree)
        .unwrap();

    assert!(d
        .pin_file_checked("db.sqlite3", false, &readers)
        .unwrap()
        .is_some());
    assert!(d
        .pin_file_checked("db.sqlite3-wal", true, &readers)
        .unwrap()
        .is_some());
    assert!(matches!(
        d.pin_file_checked("db.sqlite3", false, &access),
        Err(SafeRootError::AclMismatch(_))
    ));
}

/// `rename_no_replace`（#623 PR3a）: 普通のファイルが付け替わり、中身が同じ。元の名前は消える。
#[test]
fn rename_no_replace_moves_a_plain_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = open_root(&guarded(dir.path().join("root"))).unwrap();
    let d = root.as_dir();
    std::fs::write(d.final_path().join("a.partial"), b"AAA").unwrap();
    assert!(d.rename_no_replace("a.partial", "a.bak").unwrap());
    assert!(!d.final_path().join("a.partial").exists());
    assert_eq!(std::fs::read(d.final_path().join("a.bak")).unwrap(), b"AAA");
}

/// `move_no_replace`（#1306 ⑤b）: 握った子のフォルダへ移り、中身が同じ。宛先にあれば失敗して
/// 両方変わらない。ハードリンクの元は断る。
#[test]
fn move_no_replace_moves_into_a_child_dir_but_never_replaces() {
    let dir = tempfile::tempdir().unwrap();
    let (outside, _victim) = outside_with_victim();
    let root = open_root(&guarded(dir.path().join("root"))).unwrap();
    let d = root.as_dir();
    let e = d.ensure_child_dir("evacuated", None).unwrap();
    let p = |n: &str| d.final_path().join(n);
    std::fs::write(p("a"), b"AAA").unwrap();
    assert!(d.move_no_replace("a", &e, "a").unwrap());
    assert!(!p("a").exists());
    assert_eq!(std::fs::read(e.final_path().join("a")).unwrap(), b"AAA");

    std::fs::write(p("a"), b"NEW").unwrap();
    let err = d.move_no_replace("a", &e, "a").unwrap_err();
    assert!(
        matches!(
            err,
            SafeRootError::Io {
                kind: std::io::ErrorKind::AlreadyExists,
                ..
            }
        ),
        "{err:?}"
    );
    assert_eq!(std::fs::read(p("a")).unwrap(), b"NEW");
    assert_eq!(std::fs::read(e.final_path().join("a")).unwrap(), b"AAA");
    assert!(!d.move_no_replace("absent", &e, "x").unwrap());

    let linked = outside.path().join("linked");
    std::fs::write(&linked, b"OUT").unwrap();
    std::fs::hard_link(&linked, p("hl")).unwrap();
    assert!(d.move_no_replace("hl", &e, "hl").is_err());
    assert!(p("hl").exists());
    assert!(!e.final_path().join("hl").exists());
}

/// 宛先に普通のファイルがあれば失敗し（AlreadyExists）、両方の中身が変わらない。宛先がジャンクション
/// でも失敗し、ジャンクションも外も変わらない。
#[test]
fn rename_no_replace_never_replaces_the_destination() {
    let dir = tempfile::tempdir().unwrap();
    let (outside, _victim) = outside_with_victim();
    let root = open_root(&guarded(dir.path().join("root"))).unwrap();
    let d = root.as_dir();
    let p = |n: &str| d.final_path().join(n);
    std::fs::write(p("from"), b"FROM").unwrap();
    std::fs::write(p("dest"), b"DEST").unwrap();
    let err = d.rename_no_replace("from", "dest").unwrap_err();
    eprintln!("rename_no_replace onto a file: {err:?}");
    assert!(
        matches!(
            err,
            SafeRootError::Io {
                kind: std::io::ErrorKind::AlreadyExists,
                ..
            }
        ),
        "{err:?}"
    );
    assert_eq!(std::fs::read(p("from")).unwrap(), b"FROM");
    assert_eq!(std::fs::read(p("dest")).unwrap(), b"DEST");

    junction(&p("j"), outside.path());
    let before = snapshot(outside.path());
    let err = d.rename_no_replace("from", "j").unwrap_err();
    eprintln!("rename_no_replace onto a junction: {err:?}");
    assert!(matches!(err, SafeRootError::Io { .. }), "{err:?}");
    assert_eq!(std::fs::read(p("from")).unwrap(), b"FROM");
    assert!(
        std::fs::symlink_metadata(p("j"))
            .unwrap()
            .file_type()
            .is_symlink()
            || std::fs::symlink_metadata(p("j")).unwrap().is_dir(),
        "ジャンクションが消えた"
    );
    assert_eq!(snapshot(outside.path()), before, "外が変わった");
}

/// `to` が `from` と同じファイルを指す名前（同じ綴り・大文字小文字違い・8.3 短縮名）でも
/// AlreadyExists で断り、元の綴りと中身が変わらない。
#[test]
fn rename_no_replace_refuses_a_name_for_the_same_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = open_root(&guarded(dir.path().join("root"))).unwrap();
    let d = root.as_dir();
    let long = d.final_path().join("file.partial");
    std::fs::write(&long, b"SAME").unwrap();
    let mut names = vec!["file.partial".to_owned(), "FILE.PARTIAL".to_owned()];
    match crate::root::tests::short_path(&long) {
        Some(short) => names.push(short.file_name().unwrap().to_str().unwrap().to_owned()),
        None => eprintln!("skip: 8.3 の短縮名が作られないボリューム"),
    }
    eprintln!("names: {names:?}");
    for to in &names {
        let err = d.rename_no_replace("file.partial", to).unwrap_err();
        assert!(
            matches!(
                err,
                SafeRootError::Io {
                    kind: std::io::ErrorKind::AlreadyExists,
                    ..
                }
            ),
            "{to}: {err:?}"
        );
        let spelled: Vec<String> = std::fs::read_dir(d.final_path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(
            spelled.contains(&"file.partial".to_owned()),
            "{to}: {spelled:?}"
        );
        assert_eq!(std::fs::read(&long).unwrap(), b"SAME");
    }
}

/// 元が無ければ `Ok(false)`、ハードリンク（リンク数 2）・ジャンクション・フォルダの元は断る。
#[test]
fn rename_no_replace_refuses_bad_sources() {
    let dir = tempfile::tempdir().unwrap();
    let (outside, victim) = outside_with_victim();
    let root = open_root(&guarded(dir.path().join("root"))).unwrap();
    let d = root.as_dir();
    let p = |n: &str| d.final_path().join(n);
    assert!(!d.rename_no_replace("absent", "x").unwrap());

    std::fs::hard_link(&victim, p("hard")).unwrap();
    assert_eq!(
        refusal_of(&d.rename_no_replace("hard", "x").unwrap_err()),
        &Refusal::HardLinked { links: 2 }
    );
    assert!(p("hard").exists() && !p("x").exists());

    junction(&p("j"), outside.path());
    assert_eq!(
        refusal_of(&d.rename_no_replace("j", "x").unwrap_err()),
        &Refusal::ReparsePoint {
            tag: TAG_MOUNT_POINT
        }
    );
    std::fs::create_dir(p("sub")).unwrap();
    assert_eq!(
        refusal_of(&d.rename_no_replace("sub", "x").unwrap_err()),
        &Refusal::NotAFile
    );
    assert!(!p("x").exists());
    assert_eq!(std::fs::read(&victim).unwrap(), VICTIM);
}

/// 印のファイル名が `from` でも `to` でも断る（綴り違いも）。
#[test]
fn rename_no_replace_refuses_the_marker_name() {
    let dir = tempfile::tempdir().unwrap();
    let root = open_root(&guarded(dir.path().join("root"))).unwrap();
    let d = root.as_dir();
    std::fs::write(d.final_path().join("f"), b"F").unwrap();
    for (from, to) in [
        (crate::mode::MARKER_NAME, "x"),
        (".BANTO-SAFE-ROOT", "x"),
        ("f", crate::mode::MARKER_NAME),
        ("f", ".BANTO-SAFE-ROOT"),
    ] {
        assert!(d.rename_no_replace(from, to).is_err(), "{from} {to}");
    }
    assert_eq!(std::fs::read(d.final_path().join("f")).unwrap(), b"F");
}

/// `_checked` 版は、フォルダの記述子が `expected` と合わなければ付け替えずに断り、合えば付け替える。
#[test]
fn rename_no_replace_checked_refuses_when_the_dir_does_not_match() {
    let dir = tempfile::tempdir().unwrap();
    let (root, access) = modify_root(dir.path());
    let d = root.as_dir();
    std::fs::write(d.final_path().join("f"), b"F").unwrap();
    let readers = DirAccess::with_readers([me()]);
    let err = d.rename_no_replace_checked("f", "g", &readers).unwrap_err();
    assert!(matches!(err, SafeRootError::AclMismatch(_)), "{err:?}");
    assert!(d.final_path().join("f").exists() && !d.final_path().join("g").exists());
    assert!(d.rename_no_replace_checked("f", "g", &access).unwrap());
    assert!(d.final_path().join("g").exists());
}

/// #623 PR6: [`SafeRoot::open_managed_under`] は、握った管理するフォルダを親にして、その下を
/// 1 段ずつ握る（作るときは `create_access` を付ける）。握っている間は途中の段の名前を変え
/// られず、途中の段がリンクなら止まって外に何も作らない。
#[test]
fn open_managed_under_holds_the_tree_below_a_held_dir() {
    let dir = tempfile::tempdir().unwrap();
    let access = DirAccess::with_install_user(me());
    let root = open_root(&guarded(dir.path().join("root"))).unwrap();
    // `data` は親から継承（ジャンクションを利用者のまま作って開けるように）。
    let mut set = root
        .open_managed(&[spec("data", None, "data")], None)
        .unwrap();
    let data = set.take("data").unwrap();
    let below = root
        .open_managed_under(
            &data,
            &[spec("a", None, "a"), spec("b", Some("a"), "b")],
            Some(&access),
        )
        .unwrap();
    let b = below.get("b").unwrap();
    assert!(b.is_guarded());
    assert!(guard::paths_match(
        b.final_path(),
        &data.final_path().join("a").join("b")
    ));
    let dacl = crate::acl::read_dir_dacl(b.final_path()).unwrap();
    crate::acl::check_dacl(&dacl, &access).unwrap();
    std::fs::rename(data.final_path().join("a"), data.final_path().join("a2"))
        .expect_err("握っている間に途中の段の名前を変えられた");
    drop(below);
    std::fs::rename(data.final_path().join("a"), data.final_path().join("a2")).unwrap();

    // 途中の段がジャンクションなら止まり、外に何も作らない。
    let (outside, _victim) = outside_with_victim();
    junction(&data.final_path().join("j"), outside.path());
    let before = snapshot(outside.path());
    let stop = root
        .open_managed_under(
            &data,
            &[spec("j", None, "j"), spec("k", Some("j"), "k")],
            Some(&access),
        )
        .unwrap_err();
    assert_eq!(stop.key, "j");
    assert_eq!(
        stop.reason,
        ManagedRefusal::Refused(Refusal::ReparsePoint {
            tag: TAG_MOUNT_POINT
        })
    );
    assert_eq!(snapshot(outside.path()), before);
}

/// 子のフォルダの口と `exists` の Guarded（#1306 段 3 ①b-2）: 握ったハンドルを基準に開く・作る、
/// ジャンクション・ファイルは開いた後の属性で断る（外は変わらない）、`exists` はジャンクションも
/// 「ある」と答える。
#[test]
fn guarded_child_dirs_refuse_junctions_and_files() {
    let dir = tempfile::tempdir().unwrap();
    let (outside, _victim) = outside_with_victim();
    let root = open_root(&guarded(dir.path().join("root"))).unwrap();
    let d = root.as_dir();
    assert!(d.open_child_dir("y").unwrap().is_none());
    assert!(!d.exists("y").unwrap());
    let y = d.ensure_child_dir("y", None).unwrap();
    assert!(y.is_guarded());
    assert!(guard::paths_match(
        y.final_path(),
        &d.final_path().join("y")
    ));
    let m = y.ensure_child_dir("m", None).unwrap();
    let mut file = m.create_new("a").unwrap().expect("作れる");
    std::io::Write::write_all(&mut file, b"x").unwrap();
    drop(file);
    assert!(m.exists("a").unwrap());
    let reopened = d.open_child_dir("y").unwrap().expect("ある");
    assert!(reopened
        .open_child_dir("m")
        .unwrap()
        .expect("ある")
        .exists("a")
        .unwrap());
    assert!(d.ensure_child_dir("y", None).is_ok(), "あれば開く");

    junction(&d.final_path().join("j"), outside.path());
    std::fs::write(d.final_path().join("f"), b"x").unwrap();
    let before = snapshot(outside.path());
    assert!(d.exists("j").unwrap());
    for result in [
        d.open_child_dir("j"),
        d.ensure_child_dir("j", None).map(Some),
    ] {
        assert_eq!(
            refusal_of(&result.unwrap_err()),
            &Refusal::ReparsePoint {
                tag: TAG_MOUNT_POINT
            }
        );
    }
    for result in [
        d.open_child_dir("f"),
        d.ensure_child_dir("f", None).map(Some),
    ] {
        assert_eq!(refusal_of(&result.unwrap_err()), &Refusal::NotADirectory);
    }
    assert_eq!(snapshot(outside.path()), before, "外が変わった");
}
