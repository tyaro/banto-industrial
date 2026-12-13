//! 公開鍵の一覧の読み口。TLS の置き場も鍵も無い状態で確かめる。

use super::*;

fn identity() -> PathBuf {
    root().join("identity")
}

fn keys() -> PathBuf {
    identity().join("public-keys.json")
}

fn prepared() -> FakeOps {
    FakeOps {
        env: FakeEnv,
        dirs: HashMap::from([
            (root(), DirEntry::owned_by(SYSTEM_SID)),
            (identity(), DirEntry::users_read()),
        ]),
        files: HashMap::from([(keys(), FileEntry::users_read(b"untrusted contents"))]),
        open_error: HashMap::new(),
        log: RefCell::new(Vec::new()),
    }
}

#[test]
fn reads_only_the_fixed_file_without_tls_up_to_64_kib() {
    let mut ops = prepared();
    let expected = vec![0xab; 64 * 1024];
    ops.files
        .get_mut(&keys())
        .unwrap()
        .contents
        .clone_from(&expected);
    assert_eq!(read_identity_public_keys(&ops).unwrap(), expected);
    assert_eq!(
        ops.calls(),
        [
            "pin BantoHub",
            "open_dir identity",
            "open_file public-keys.json"
        ]
    );
    ops.files.get_mut(&keys()).unwrap().contents.push(0);
    let err = read_identity_public_keys(&ops).unwrap_err();
    assert!(err.reason.contains("64 KiB"));
}

#[test]
fn rejects_missing_components_and_stops_at_the_first_untrusted_directory() {
    for path in [root(), identity()] {
        let mut ops = prepared();
        ops.dirs.remove(&path);
        assert_eq!(
            read_identity_public_keys(&ops).unwrap_err().remedy,
            Remedy::Prepare
        );
        for case in ["owner", "dacl", "link", "path"] {
            let mut ops = prepared();
            let dir = ops.dirs.get_mut(&path).unwrap();
            match case {
                "owner" => dir.owner = EVIL.into(),
                "dacl" => dir.aces.push(ace(USERS, MODIFY_ACCESS_MASK | 0x40, 0x03)),
                "link" => dir.is_reparse_point = true,
                "path" => dir.real = Some(abs("Elsewhere")),
                _ => unreachable!(),
            }
            let error = read_identity_public_keys(&ops).unwrap_err();
            assert_eq!(
                ops.calls().len(),
                if path == root() { 1 } else { 2 },
                "{case}"
            );
            assert!(!error.reason.contains("untrusted contents"));
        }
    }
    let mut ops = prepared();
    ops.files.clear();
    assert_eq!(
        read_identity_public_keys(&ops).unwrap_err().remedy,
        Remedy::Prepare
    );
}

#[test]
fn rejects_a_substituted_or_exposed_file() {
    for case in ["owner", "dacl", "null", "link", "hardlink", "path", "dir"] {
        let mut ops = prepared();
        let file = ops.files.get_mut(&keys()).unwrap();
        let security = &mut file.security;
        let expected = match case {
            "owner" => {
                security.dacl.owner = EVIL.into();
                PlaceFault::ForeignOwner
            }
            "dacl" => {
                security
                    .dacl
                    .aces
                    .as_mut()
                    .unwrap()
                    .push(ace(USERS, MODIFY_ACCESS_MASK, 0));
                PlaceFault::Exposed
            }
            "null" => {
                security.dacl.aces = None;
                PlaceFault::Exposed
            }
            "link" => {
                security.is_reparse_point = true;
                PlaceFault::Other
            }
            "hardlink" => {
                security.links = 2;
                PlaceFault::Other
            }
            "path" => {
                file.real = Some(identity().join("different.json"));
                PlaceFault::Other
            }
            "dir" => {
                security.is_dir = true;
                PlaceFault::Other
            }
            _ => unreachable!(),
        };
        let error = read_identity_public_keys(&ops).unwrap_err();
        assert_eq!(error.fault, expected, "{case}");
        assert!(!error.reason.contains("untrusted contents"));
    }
}

#[test]
fn open_errors_do_not_echo_external_text() {
    for failure in [
        FileOpenError::InUse,
        FileOpenError::Other("untrusted contents".into()),
    ] {
        let mut ops = prepared();
        ops.open_error.insert("public-keys.json".into(), failure);
        let error = read_identity_public_keys(&ops).unwrap_err();
        assert_eq!(error.remedy, Remedy::Retry);
        assert!(!error.reason.contains("untrusted contents"));
    }
}
