//! [`super`]（握ったフォルダの `ArchiveDir`）の試験。`Mode::Plain` はどの OS でも、Windows は
//! `Mode::Guarded` も（昇格は要らない: 今の利用者を所有者として握る）。`PathDir` の試験
//! （`banto_tarchive::dir`）と同じ約束を確かめる。

use super::*;
use banto_safe_root::{open_root, ManagedSpec, Mode, RootSpec, SafeRoot};
use std::path::Path;

/// 試す握り方（Plain はどの OS でも、Windows は Guarded も）。
pub(crate) fn modes() -> Vec<Mode> {
    let mut modes = vec![Mode::Plain];
    if cfg!(windows) {
        modes.push(Mode::Guarded);
    }
    modes
}

/// `parent` の下の `root\data` を `mode` で握る（無ければ作る）。返す [`SafeRoot`] は握りを
/// 保つために持ち続ける。`data` は `parent.join("root").join("data")`。
pub(crate) fn held_data(parent: &Path, mode: Mode) -> (SafeRoot, Arc<ManagedDir>) {
    let owners = match mode {
        #[cfg(windows)]
        Mode::Guarded => vec![banto_safe_root::acl::current_user_sid().expect("今の利用者の SID")],
        _ => Vec::new(),
    };
    std::fs::create_dir_all(parent).unwrap();
    let root = open_root(&RootSpec {
        expected: parent.join("root"),
        known: banto_safe_root::guard::KnownFolders::default(),
        owners,
        create_access: None,
        create: true,
        mode,
    })
    .expect("ルートを握る");
    let mut set = root
        .open_managed(
            &[ManagedSpec {
                key: "data",
                parent: None,
                name: "data",
                create: true,
            }],
            None,
        )
        .expect("data を握る");
    let data = Arc::new(set.take("data").unwrap());
    (root, data)
}

#[test]
fn names_with_more_than_one_element_are_refused() {
    for mode in modes() {
        let temp = tempfile::tempdir().unwrap();
        let (_root, data) = held_data(temp.path(), mode);
        std::fs::create_dir(data.final_path().join("sub")).unwrap();
        let dir = ManagedArchiveDir::new(data.clone());
        for bad in [
            "", ".", "..", "sub/x", "sub\\x", "../x", "a:b", "x.", "x ", "a*", "a\0b",
        ] {
            assert_eq!(
                dir.create_new(bad).unwrap_err().kind(),
                io::ErrorKind::InvalidInput,
                "{mode:?} {bad:?}"
            );
            assert!(dir.open_read(bad).is_err(), "{mode:?} {bad:?}");
            assert!(dir.file_size(bad).is_err(), "{mode:?} {bad:?}");
            assert!(dir.remove(bad).is_err(), "{mode:?} {bad:?}");
            assert!(dir.exists(bad).is_err(), "{mode:?} {bad:?}");
            assert!(dir.open_dir(bad).is_err(), "{mode:?} {bad:?}");
            assert!(dir.ensure_dir(bad).is_err(), "{mode:?} {bad:?}");
            assert!(dir.rename_no_replace("a", bad).is_err(), "{mode:?} {bad:?}");
            assert!(dir.rename_no_replace(bad, "a").is_err(), "{mode:?} {bad:?}");
        }
        assert!(!data.final_path().join("sub").join("x").exists());
    }
}

#[test]
fn rename_no_replace_leaves_an_existing_target_alone() {
    for mode in modes() {
        let temp = tempfile::tempdir().unwrap();
        let (_root, data) = held_data(temp.path(), mode);
        let p = |n: &str| data.final_path().join(n);
        let dir = ManagedArchiveDir::new(data.clone());
        std::fs::write(p("from"), b"new").unwrap();
        std::fs::write(p("to"), b"old").unwrap();
        let err = dir.rename_no_replace("from", "to").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists, "{mode:?} {err}");
        assert_eq!(std::fs::read(p("to")).unwrap(), b"old");
        assert_eq!(std::fs::read(p("from")).unwrap(), b"new");
        // 相手がフォルダでも置き換えない。
        std::fs::create_dir(p("d")).unwrap();
        assert!(dir.rename_no_replace("from", "d").is_err(), "{mode:?}");
        assert!(p("from").is_file());
        // 元が無ければ Ok(false)、あれば改名する。
        assert!(!dir.rename_no_replace("none", "x").unwrap());
        assert!(dir.rename_no_replace("from", "x").unwrap());
        assert_eq!(std::fs::read(p("x")).unwrap(), b"new");
    }
}

#[test]
fn create_new_file_size_and_remove_follow_the_contract() {
    use std::io::Write;
    for mode in modes() {
        let temp = tempfile::tempdir().unwrap();
        let (_root, data) = held_data(temp.path(), mode);
        let p = |n: &str| data.final_path().join(n);
        let dir = ManagedArchiveDir::new(data.clone());
        std::fs::write(p("a"), b"keep").unwrap();
        assert!(dir.create_new("a").unwrap().is_none(), "{mode:?}");
        assert_eq!(std::fs::read(p("a")).unwrap(), b"keep");
        let mut b = dir.create_new("b").unwrap().expect("作れる");
        b.write_all(b"12345").unwrap();
        b.sync_all().unwrap();
        drop(b);
        // 書き終えた直後に読み取りで開ける（書き出し後のハッシュの確かめと同じ順）。
        assert_eq!(dir.file_size("b").unwrap(), Some(5), "{mode:?}");
        assert!(dir.open_read("b").unwrap().is_some());
        assert!(dir.open_read("none").unwrap().is_none());
        assert_eq!(dir.file_size("none").unwrap(), None);
        std::fs::create_dir(p("sub")).unwrap();
        assert_eq!(
            dir.file_size("sub").unwrap(),
            None,
            "{mode:?}: フォルダは None"
        );
        assert!(dir.exists("b").unwrap() && dir.exists("sub").unwrap());
        assert!(!dir.exists("none").unwrap());
        assert!(dir.remove("b").unwrap());
        assert!(!dir.remove("b").unwrap());
        assert!(!p("b").exists());
    }
}

#[test]
fn child_dirs_are_opened_created_and_refused_when_a_file_is_in_the_way() {
    for mode in modes() {
        let temp = tempfile::tempdir().unwrap();
        let (_root, data) = held_data(temp.path(), mode);
        let dir = ManagedArchiveDir::new(data.clone());
        assert!(dir.open_dir("y").unwrap().is_none());
        let y = dir.ensure_dir("y").unwrap();
        assert_eq!(y.display_path(), data.path().join("y"));
        assert!(data.final_path().join("y").is_dir());
        let m = y.ensure_dir("m").unwrap();
        assert!(m.create_new("f").unwrap().is_some());
        m.sync().unwrap();
        let reopened = dir.open_dir("y").unwrap().expect("ある");
        assert_eq!(
            reopened
                .open_dir("m")
                .unwrap()
                .expect("ある")
                .list_names()
                .unwrap(),
            ["f"]
        );
        assert_eq!(
            dir.ensure_dir("y").unwrap().display_path(),
            y.display_path()
        );
        std::fs::write(data.final_path().join("f"), b"x").unwrap();
        assert!(dir.ensure_dir("f").is_err(), "{mode:?}");
        assert!(dir.open_dir("f").is_err(), "{mode:?}");
        let mut names = dir.list_names().unwrap();
        names.sort();
        assert_eq!(names, ["f", "y"], "{mode:?}");
    }
}

/// `SafeRootError` → `io::Error` は種類を保つ。
#[test]
fn errors_keep_their_kind() {
    let err = to_io(SafeRootError::Io {
        op: banto_safe_root::IoOp::RenameFile,
        kind: io::ErrorKind::AlreadyExists,
        os_error: Some(183),
    });
    assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
    let err = to_io(SafeRootError::Refused {
        path: PathBuf::from("x"),
        refusal: Refusal::NotADirectory,
    });
    assert_eq!(err.kind(), io::ErrorKind::NotADirectory);
    assert!(err.to_string().contains('x'), "{err}");
}
