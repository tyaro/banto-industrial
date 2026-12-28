//! 表示・組の確かめ・理由の文の単体の試験。操作は `crate::rest` の試験（本物のサーバー）で見る。

use super::*;
use banto_opcua_server::ApplicationIdentity;

fn identity() -> ApplicationIdentity {
    ApplicationIdentity::new("test", "urn:test:opcua:certificates")
}

/// 作り直しの失敗の後の、鍵と証明書の組の確かめ。
#[test]
fn the_pair_check_tells_a_matching_pair_from_a_mixed_one() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    for dir in [&a, &b] {
        regenerate_own_certificate(dir.path(), &identity()).unwrap();
    }
    assert_eq!(check_pair(a.path()), Some(true));
    let key = |dir: &tempfile::TempDir| dir.path().join("private").join("private.pem");
    std::fs::copy(key(&b), key(&a)).unwrap();
    assert_eq!(check_pair(a.path()), Some(false));
    std::fs::write(key(&a), "broken").unwrap();
    assert_eq!(check_pair(a.path()), None);

    // 組の状態が分からない失敗は、文に拇印の変わりうることを書き、パスを書かない。
    let err = RegenerateError::Inconsistent {
        source: io::Error::other(format!("{}", a.path().display())),
        restore: io::Error::from(io::ErrorKind::PermissionDenied),
    };
    let RegenerateOutcome::Inconsistent(reason) = failed_outcome(&err, a.path()) else {
        panic!("組が分からない失敗として扱う");
    };
    assert!(reason.contains("拇印が変わる"), "{reason}");
    assert!(
        !reason.contains(&a.path().display().to_string()),
        "{reason}"
    );
    let err = RegenerateError::Unchanged(io::Error::other(a.path().display().to_string()));
    assert_eq!(
        failed_outcome(&err, a.path()),
        RegenerateOutcome::Unchanged("ファイルを読み書きできません".to_owned())
    );
}

#[test]
fn subjects_are_cut_and_lose_control_characters() {
    assert_eq!(shown_subject("CN=装置 1/O=x"), "CN=装置 1/O=x");
    assert_eq!(
        shown_subject("a\r\nb\u{202E}c"),
        "a\u{FFFD}\u{FFFD}b\u{FFFD}c"
    );
    assert_eq!(shown_subject(&"あ".repeat(200)), "あ".repeat(200));
    let cut = shown_subject(&"あ".repeat(201));
    assert_eq!(cut, format!("{}…", "あ".repeat(199)));
}

#[test]
fn the_validity_follows_the_clock_and_warns_90_days_before_the_end() {
    use OpcUaCertificateValidity::{Expired, ExpiresSoon, NotYetValid, Unknown, Valid};
    let day = Duration::from_secs(24 * 60 * 60);
    let start = UNIX_EPOCH + day * 1000;
    let end = start + day * 1000;
    let info = CertificateInfo::new("AB", "CN=x", Some(start), Some(end));
    for (now, own, peer) in [
        (start - day, NotYetValid, NotYetValid),
        (start + day, Valid, Valid),
        (end - day * 90, Valid, Valid),
        (end - day * 89, ExpiresSoon, Valid),
        (end + day, Expired, Expired),
    ] {
        assert_eq!(own_summary(&info, now).validity, own);
        assert_eq!(summary(&info, now).validity, peer);
    }
    let unknown = CertificateInfo::new("AB", "CN=x", None, Some(end));
    assert_eq!(own_summary(&unknown, start).validity, Unknown);
}

/// 応答とログに出す理由から、置き場の絶対パスを除く。知らないパスが残れば理由ごと出さない。
#[test]
fn reasons_lose_absolute_paths() {
    let root = crate::test_support::TempDir::new("opcua-cert-redact");
    let data = root.path().join("data");
    let place = PkiPlace {
        dir: crate::opcua_pki::pki_dir(&data),
        profile: None,
    };
    let own = place.dir.join("own");
    let shown = place.redact(&format!(
        "{} と {} を読めません",
        own.display(),
        data.join("opcua").display()
    ));
    assert!(shown.starts_with("<置き場>"), "{shown}");
    assert!(!shown.contains("opcua-cert-redact"), "{shown}");
    assert!(shown.contains("<data>"), "{shown}");
    let elsewhere = std::env::temp_dir().join("elsewhere");
    let shown = place.redact(&format!("{} を読めません", elsewhere.display()));
    assert!(!shown.contains("elsewhere"), "{shown}");
}

/// 大文字の混じる名前は、小文字のパスが同じファイルを指す置き場でだけ改名する。区別する置き場で
/// 改名すると、サーバーが見ていなかったファイルが信頼に変わる。
#[test]
fn uppercase_names_are_settled_only_where_the_server_sees_them() {
    for case_sensitive in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        settle_names(dir.path()).expect("置き場がまだ無い");
        let trusted = dir.path().join(TRUSTED_DIR);
        std::fs::create_dir_all(&trusted).unwrap();
        if case_sensitive && cfg!(windows) {
            // NTFS はフォルダごとに区別させられる。できない環境では、区別しない側だけを見る。
            let _ = std::process::Command::new("fsutil")
                .args(["file", "setCaseSensitiveInfo"])
                .arg(&trusted)
                .arg("enable")
                .output();
        }
        let upper = format!("{}.DER", "AB".repeat(20));
        let other = format!("{}.DER", "AB".repeat(19));
        for name in [&upper, &other] {
            std::fs::write(trusted.join(name), name).unwrap();
        }
        let seen = server_path(dir.path(), TRUSTED_DIR, &"AB".repeat(20)).exists();
        if cfg!(windows) && !case_sensitive {
            assert!(seen);
        }
        if cfg!(target_os = "linux") {
            assert!(!seen);
        }
        println!("case_sensitive={case_sensitive} seen={seen}");
        settle_names(dir.path()).unwrap();
        let names: std::collections::BTreeSet<_> = std::fs::read_dir(&trusted)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        let settled = if seen {
            upper.to_ascii_lowercase()
        } else {
            upper
        };
        assert_eq!(names, [settled, other].into(), "拇印でない名前は触らない");
    }
}
