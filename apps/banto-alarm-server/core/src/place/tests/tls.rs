//! TLS の鍵と証明書を置き場から読む確かめ（偽の [`PlaceOps`]、全 OS）。

use super::*;
use crate::config::TlsFilesConfig;
use crate::place::tls::{read_tls_files, TlsSource};
use crate::tls_identity::{CERT_FILE, KEY_FILE, TLS_DIR};

fn tls_dir() -> PathBuf {
    place().join(TLS_DIR)
}

/// 保護された置き場に、保護された `tls\` と鍵・証明書を置いた偽物。
fn with_tls() -> FakeOps {
    let mut ops = with_children();
    ops.dirs.insert(tls_dir(), Ok(Entry::dir()));
    ops.with_file(tls_dir().join(CERT_FILE), "CERT")
        .with_file(tls_dir().join(KEY_FILE), "KEY")
}

#[test]
fn the_place_tls_is_read_after_every_check() {
    let ops = with_tls();
    let files = read_tls_files(&ops, &TlsSource::Place(place())).unwrap();
    assert_eq!(files.cert_pem, b"CERT");
    assert_eq!(files.key_pem.as_slice(), b"KEY");
    assert_eq!(files.key_path, tls_dir().join(KEY_FILE));
    let calls = ops.calls();
    let first_read = calls.iter().position(|c| c.starts_with("read")).unwrap();
    for checked in [
        format!(
            "child {}",
            place().join(crate::store::DB_FILE_NAME).display()
        ),
        format!("child {}", tls_dir().join(KEY_FILE).display()),
        format!("open {}", tls_dir().join(CERT_FILE).display()),
    ] {
        let at = calls
            .iter()
            .position(|c| c == &checked)
            .unwrap_or_else(|| panic!("{checked}: {calls:?}"));
        assert!(at < first_read, "{checked}");
    }
}

#[test]
fn an_unprotected_key_or_tls_folder_is_refused_without_reading() {
    for target in [tls_dir(), tls_dir().join(KEY_FILE)] {
        let mut ops = with_tls();
        entry_mut(&mut ops, &target)
            .security
            .dacl
            .aces
            .as_mut()
            .unwrap()
            .push(allows(USERS));
        let err = read_tls_files(&ops, &TlsSource::Place(place())).unwrap_err();
        match &err {
            PlaceError::UnprotectedTls { path, .. } => assert_eq!(path, &target),
            other => panic!("{other:?}"),
        }
        let lines = err.lines();
        assert!(
            lines.iter().any(|l| l.contains("秘密鍵を読めた")),
            "{lines:?}"
        );
        assert!(
            !ops.calls().iter().any(|c| c.starts_with("read")),
            "{:?}",
            ops.calls()
        );
    }
    // リンク（reparse point）の鍵も断る。
    let mut ops = with_tls();
    entry_mut(&mut ops, &tls_dir().join(KEY_FILE))
        .security
        .is_reparse_point = true;
    assert!(matches!(
        read_tls_files(&ops, &TlsSource::Place(place())),
        Err(PlaceError::UnprotectedTls { .. })
    ));
}

#[test]
fn a_missing_tls_guides_prepare_tls() {
    let ops = with_children();
    let err = read_tls_files(&ops, &TlsSource::Place(place())).unwrap_err();
    assert!(
        matches!(&err, PlaceError::TlsMissing { path } if path == &tls_dir()),
        "{err}"
    );
    assert!(err.lines().iter().any(|l| l.contains("prepare-tls")));
    let mut ops = with_children();
    ops.dirs.insert(tls_dir(), Ok(Entry::dir()));
    let ops = ops.with_file(tls_dir().join(CERT_FILE), "CERT");
    let err = read_tls_files(&ops, &TlsSource::Place(place())).unwrap_err();
    assert!(
        matches!(&err, PlaceError::TlsMissing { path } if path == &tls_dir().join(KEY_FILE)),
        "{err}"
    );
}

#[test]
fn administrator_pem_files_get_the_same_checks_on_their_folders() {
    let certs = root().join("certs");
    let files = TlsFilesConfig {
        cert: certs.join("a.crt"),
        key: certs.join("a.key"),
    };
    let mut ops = FakeOps::new()
        .with_file(files.cert.clone(), "CERT")
        .with_file(files.key.clone(), "KEY");
    ops.dirs.insert(certs.clone(), Ok(Entry::dir()));
    let read = read_tls_files(&ops, &TlsSource::Files(files.clone())).unwrap();
    assert_eq!(read.key_pem.as_slice(), b"KEY");
    assert!(ops.calls().contains(&format!("pin {}", certs.display())));
    // フォルダが保護されていなければ読まない。
    entry_mut(&mut ops, &certs)
        .security
        .dacl
        .aces
        .as_mut()
        .unwrap()
        .push(allows(USERS));
    match read_tls_files(&ops, &TlsSource::Files(files.clone())) {
        Err(PlaceError::UnprotectedTls { path, .. }) => assert_eq!(path, certs),
        other => panic!("{other:?}"),
    }
    // 鍵のファイルが無い・フォルダが無い。
    let mut ops = FakeOps::new().with_file(files.cert.clone(), "CERT");
    ops.dirs.insert(certs.clone(), Ok(Entry::dir()));
    assert!(matches!(
        read_tls_files(&ops, &TlsSource::Files(files.clone())),
        Err(PlaceError::TlsMissing { path }) if path == files.key
    ));
    assert!(matches!(
        read_tls_files(&FakeOps::new(), &TlsSource::Files(files)),
        Err(PlaceError::TlsMissing { .. })
    ));
}
