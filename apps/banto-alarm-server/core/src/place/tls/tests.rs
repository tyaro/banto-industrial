//! `prepare-tls` の作り方（偽の `tls\` で途中で落ちた場面も、全 OS）と、普通のフォルダでの
//! 作る → 読む（`--allow-unprotected-place` の形、全 OS）、Windows の保護された置き場での
//! 作る → 読む・保護が外れた鍵を断る（管理者だけ。CI）。

use std::cell::RefCell;
use std::collections::BTreeMap;

use super::*;
use crate::tls_identity::Identity;

const NOW: i64 = 1_765_238_400;

fn request(replace: bool) -> PrepareRequest {
    PrepareRequest {
        replace,
        if_missing: false,
        loopback_only: false,
        sans: vec![SanEntry::dns("alarm-pc").unwrap()],
        now_unix: NOW,
    }
}

/// 偽の `tls\`（名前 → 中身）。`fail_on` の操作で 1 度だけ失敗する（途中で落ちた場面）。
#[derive(Default)]
struct FakeDir {
    files: RefCell<BTreeMap<String, Vec<u8>>>,
    fail_on: RefCell<Option<String>>,
    /// この名前の読みは（残っていても）エラーになる。
    read_fail: RefCell<Option<String>>,
}

impl FakeDir {
    fn with(files: &[(&str, &[u8])]) -> Self {
        let dir = Self::default();
        for (name, bytes) in files {
            dir.files
                .borrow_mut()
                .insert(name.to_string(), bytes.to_vec());
        }
        dir
    }
    fn names(&self) -> Vec<String> {
        self.files.borrow().keys().cloned().collect()
    }
    fn get(&self, name: &str) -> Vec<u8> {
        self.files.borrow()[name].clone()
    }
    fn trip(&self, op: &str) -> Result<(), String> {
        if self.fail_on.borrow().as_deref() == Some(op) {
            *self.fail_on.borrow_mut() = None;
            return Err(format!("落ちた（{op}）"));
        }
        Ok(())
    }
}

impl TlsWriteDir for FakeDir {
    fn exists(&self, name: &str) -> Result<bool, String> {
        Ok(self.files.borrow().contains_key(name))
    }
    fn read(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        if self.read_fail.borrow().as_deref() == Some(name) {
            return Err("読めない（偽）".into());
        }
        Ok(self.files.borrow().get(name).cloned().map(Zeroizing::new))
    }
    fn create_new(&self, name: &str, contents: &[u8]) -> Result<(), String> {
        self.trip(&format!("create {name}"))?;
        let mut files = self.files.borrow_mut();
        if files.contains_key(name) {
            return Err("既にあります".into());
        }
        files.insert(name.to_string(), contents.to_vec());
        Ok(())
    }
    fn remove(&self, name: &str) -> Result<bool, String> {
        self.trip(&format!("remove {name}"))?;
        Ok(self.files.borrow_mut().remove(name).is_some())
    }
    fn rename_no_replace(&self, from: &str, to: &str) -> Result<(), String> {
        self.trip(&format!("rename {from}"))?;
        let mut files = self.files.borrow_mut();
        if files.contains_key(to) {
            return Err("既にあります".into());
        }
        let bytes = files.remove(from).ok_or("ありません")?;
        files.insert(to.to_string(), bytes);
        Ok(())
    }
}

fn pair_of(dir: &FakeDir) -> CheckedIdentity {
    inspect_identity(&dir.get(CERT_FILE), &dir.get(KEY_FILE), NOW).unwrap()
}

fn identity() -> Identity {
    generate_identity(NOW, &request(false).sans).unwrap()
}

#[test]
fn a_new_pair_is_made_through_temporary_names() {
    let dir = FakeDir::default();
    let prepared = prepare_in(&dir, &request(false)).unwrap();
    assert_eq!(prepared.replaced, None);
    assert!(prepared.notes.is_empty());
    assert_eq!(
        dir.names(),
        vec![CERT_FILE.to_string(), KEY_FILE.to_string()]
    );
    assert_eq!(pair_of(&dir).sans, vec!["DNS:alarm-pc"]);
}

#[test]
fn an_existing_pair_is_not_overwritten_without_replace() {
    let dir = FakeDir::default();
    prepare_in(&dir, &request(false)).unwrap();
    let before = pair_of(&dir).fingerprint;
    let refused = prepare_in(&dir, &request(false)).unwrap_err();
    assert!(
        refused.iter().any(|l| l.contains("--replace")),
        "{refused:?}"
    );
    assert_eq!(pair_of(&dir).fingerprint, before);
    // 片方だけでも断る。
    let half = FakeDir::with(&[(CERT_FILE, b"x")]);
    assert!(prepare_in(&half, &request(false)).is_err());
    assert_eq!(half.names(), vec![CERT_FILE.to_string()]);
}

#[test]
fn replace_reports_the_old_fingerprint_and_makes_a_new_pair() {
    let dir = FakeDir::default();
    prepare_in(&dir, &request(false)).unwrap();
    let old = pair_of(&dir).fingerprint;
    let prepared = prepare_in(&dir, &request(true)).unwrap();
    assert_eq!(prepared.replaced, Some(Some(old)));
    let new = pair_of(&dir);
    assert_ne!(new.fingerprint, old);
    let loaded = LoadedTls {
        identity: new.clone(),
        cert_path: PathBuf::from("c"),
        key_path: PathBuf::from("k"),
    };
    let lines = prepared_lines(&prepared, &loaded);
    assert!(
        lines
            .iter()
            .any(|l| l.contains(&old.colon_hex()) && l.contains("古い")),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains(&new.fingerprint.plain_hex())),
        "{lines:?}"
    );
    assert!(
        lines.iter().any(|l| l.contains("SCADA の固定")),
        "{lines:?}"
    );
    // 壊れた古い証明書も置き換えられる。
    let broken = FakeDir::with(&[(CERT_FILE, b"broken"), (KEY_FILE, b"broken")]);
    assert_eq!(
        prepare_in(&broken, &request(true)).unwrap().replaced,
        Some(None)
    );
    pair_of(&broken);
}

/// 付け替えのどこで落ちても、次の実行で対が揃う（読む側は落ちた直後の半端な対を断る）。
#[test]
fn a_crash_at_any_step_is_finished_or_cleaned_by_the_next_run() {
    for op in [
        format!("create {CERT_TEMP}"),
        format!("remove {CERT_FILE}"),
        format!("rename {CERT_TEMP}"),
        format!("remove {KEY_FILE}"),
        format!("rename {KEY_TEMP}"),
    ] {
        let dir = FakeDir::default();
        prepare_in(&dir, &request(false)).unwrap();
        let old = pair_of(&dir).fingerprint;
        *dir.fail_on.borrow_mut() = Some(op.clone());
        assert!(prepare_in(&dir, &request(true)).is_err(), "{op}");
        // 次の実行（--replace なし）が最後まで済ませるか、付け替える前なら古い対のまま断る。
        match prepare_in(&dir, &request(false)) {
            Ok(prepared) => {
                assert!(prepared.notes[0].contains("最後まで"), "{op}");
                assert_eq!(prepared.replaced, Some(None), "{op}");
            }
            Err(lines) => assert!(
                lines.iter().any(|l| l.contains("既にあります")),
                "{op}: {lines:?}"
            ),
        }
        let names = dir.names();
        assert!(
            !names.iter().any(|n| n.ends_with(".new")),
            "{op}: {names:?}"
        );
        let now = pair_of(&dir).fingerprint;
        if op.starts_with("create") {
            assert_eq!(now, old, "{op}: 付け替える前に落ちたら古い対のまま");
        } else {
            assert_ne!(now, old, "{op}: 付け替えの途中で落ちたら新しい対へ済ませる");
        }
    }
}

/// 古い鍵を消した後で止まったとき、一時の鍵が読めなくても消さない。読めるようになれば
/// 付け替えを済ませ、証明書は最初に作ったまま（指紋が同じ）。
#[test]
fn an_unreadable_temporary_key_is_never_deleted() {
    let dir = FakeDir::default();
    prepare_in(&dir, &request(false)).unwrap();
    // 付け替えの途中: 証明書は新しく、古い鍵を消す所で落ちる（一時の鍵が唯一の対の鍵）。
    *dir.fail_on.borrow_mut() = Some(format!("remove {KEY_FILE}"));
    assert!(prepare_in(&dir, &request(true)).is_err());
    let cert_after_crash = dir.get(CERT_FILE);
    let temp_key = dir.get(KEY_TEMP);
    // 一時の鍵の読みがエラー: 断って何も消さない。
    *dir.read_fail.borrow_mut() = Some(KEY_TEMP.to_string());
    let lines = prepare_in(&dir, &request(false)).unwrap_err();
    assert!(
        lines.iter().any(|l| l.contains("片付けられません")),
        "{lines:?}"
    );
    assert!(recover(&dir).is_err());
    assert_eq!(dir.get(KEY_TEMP), temp_key);
    assert_eq!(dir.get(CERT_FILE), cert_after_crash);
    // 読めるようになった再実行は付け替えを済ませ、証明書はそのまま。
    *dir.read_fail.borrow_mut() = None;
    let prepared = prepare_in(&dir, &request(false)).unwrap();
    assert!(prepared.notes[0].contains("最後まで"));
    assert_eq!(dir.get(CERT_FILE), cert_after_crash);
    assert_eq!(dir.get(KEY_FILE), temp_key);
    assert!(!dir.names().iter().any(|n| n.ends_with(".new")));
    pair_of(&dir);
    // 証明書の一時ファイルの読みのエラーも同じ（消さない）。
    let a = identity();
    let dir = FakeDir::with(&[
        (CERT_TEMP, a.cert_pem.as_bytes()),
        (KEY_TEMP, a.key_pem.as_bytes()),
    ]);
    *dir.read_fail.borrow_mut() = Some(CERT_TEMP.to_string());
    assert!(recover(&dir).is_err());
    assert_eq!(dir.names().len(), 2);
}

#[test]
fn leftover_temporaries_that_do_not_pair_are_removed() {
    let a = identity();
    let b = identity();
    let dir = FakeDir::with(&[
        (KEY_TEMP, a.key_pem.as_bytes()),
        (CERT_TEMP, b.cert_pem.as_bytes()),
    ]);
    assert!(matches!(recover(&dir).unwrap(), Recovered::Cleaned(_)));
    assert!(dir.names().is_empty());
    // 鍵の一時ファイルだけで、今の証明書と対でない（書いている途中で落ちた）。
    let dir = FakeDir::with(&[
        (CERT_FILE, a.cert_pem.as_bytes()),
        (KEY_FILE, a.key_pem.as_bytes()),
        (KEY_TEMP, b.key_pem.as_bytes()),
    ]);
    assert!(matches!(recover(&dir).unwrap(), Recovered::Cleaned(_)));
    assert_eq!(
        dir.names(),
        vec![CERT_FILE.to_string(), KEY_FILE.to_string()]
    );
    assert_eq!(dir.get(KEY_FILE), a.key_pem.as_bytes());
    assert_eq!(recover(&FakeDir::default()).unwrap(), Recovered::Nothing);
}

#[test]
fn a_plain_folder_is_prepared_and_read_back_the_same() {
    let base = tempfile::tempdir().unwrap();
    let place = base.path().to_path_buf();
    let dir = PlainTlsDir::create_in(&place).unwrap();
    let prepared = prepare_in(&dir, &request(false)).unwrap();
    let cli = CliArgs {
        data_dir: Some(place.clone()),
        config: None,
    };
    let config = Config::with_data_dir(&place);
    let loaded = load_identity(&cli, &config, Protection::Skipped, NOW).unwrap();
    require_valid(&loaded).unwrap();
    assert_eq!(loaded.cert_path, place.join(TLS_DIR).join(CERT_FILE));
    assert!(prepared_lines(&prepared, &loaded)
        .iter()
        .any(|l| l.contains(&loaded.identity.fingerprint.colon_hex())));
    // 管理者の PEM を [tls] で指すとそちらを読む。
    let other = generate_identity(NOW, &[SanEntry::ip("10.0.0.9").unwrap()]).unwrap();
    std::fs::write(place.join("x.crt"), &other.cert_pem).unwrap();
    std::fs::write(place.join("x.key"), other.key_pem.as_bytes()).unwrap();
    let mut config = config;
    config.tls = Some(TlsFilesConfig {
        cert: place.join("x.crt"),
        key: place.join("x.key"),
    });
    let loaded = load_identity(&cli, &config, Protection::Skipped, NOW).unwrap();
    assert_eq!(loaded.identity.sans, vec!["IP:10.0.0.9"]);
    // 対でない組み合わせは使わない。
    std::fs::write(place.join("x.key"), prepared_key(&place)).unwrap();
    let err = load_identity(&cli, &config, Protection::Skipped, NOW).unwrap_err();
    assert!(matches!(err, TlsLoadError::Identity { .. }), "{err}");
    assert!(
        err.lines().iter().any(|l| l.contains("対になっていません")),
        "{:?}",
        err.lines()
    );
    // 無ければ prepare-tls を案内する。
    let empty = tempfile::tempdir().unwrap();
    let cli = CliArgs {
        data_dir: Some(empty.path().to_path_buf()),
        config: None,
    };
    let err = load_identity(
        &cli,
        &Config::with_data_dir(empty.path()),
        Protection::Skipped,
        NOW,
    )
    .unwrap_err();
    assert!(
        err.lines().iter().any(|l| l.contains("prepare-tls")),
        "{:?}",
        err.lines()
    );
}

fn prepared_key(place: &Path) -> Vec<u8> {
    std::fs::read(place.join(TLS_DIR).join(KEY_FILE)).unwrap()
}

#[test]
fn the_key_is_not_in_debug() {
    let files = TlsFiles {
        cert_path: PathBuf::from("c"),
        key_path: PathBuf::from("k"),
        cert_pem: b"cert".to_vec(),
        key_pem: Zeroizing::new(b"SECRET-KEY".to_vec()),
    };
    let debug = format!("{files:?}");
    assert!(!debug.contains("SECRET"), "{debug}");
}

#[cfg(windows)]
mod windows {
    use std::path::{Path, PathBuf};

    use super::super::win::prepare_tls_protected;
    use super::super::*;
    use super::{request, NOW};
    use crate::place::win::{prepare_place_in, WindowsPlaceOps};
    use crate::place::PRODUCT_DIR;

    fn is_elevated_admin(test: &str) -> bool {
        let admin = banto_service_elev::is_current_process_admin().unwrap_or(false);
        if !admin && std::env::var_os("CI").is_some() {
            panic!("{test}: CI なのに昇格した管理者ではない");
        }
        if !admin {
            eprintln!("skip {test}: 保護された置き場は管理者でしか作れない（CI で確かめる）");
        }
        admin
    }

    fn long(path: &Path) -> PathBuf {
        let c = std::fs::canonicalize(path).unwrap();
        PathBuf::from(c.to_string_lossy().trim_start_matches(r"\\?\").to_string())
    }

    fn icacls(args: &[&str]) {
        let status = std::process::Command::new("icacls")
            .args(args)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "icacls {args:?}");
    }

    /// 保護された置き場に作った鍵と証明書は、読む側の確かめに通り、`prepare-place` でも
    /// 崩れない。鍵に一般の利用者の許可を足すと断る（中身を読まずに）。管理者だけ（CI）。
    #[test]
    fn a_protected_identity_is_read_and_an_exposed_key_is_refused() {
        if !is_elevated_admin("a_protected_identity_is_read_and_an_exposed_key_is_refused") {
            return;
        }
        let base = tempfile::tempdir().unwrap();
        let base = long(base.path());
        prepare_place_in(&base).unwrap();
        let place = base.join(PRODUCT_DIR);
        let prepared = prepare_tls_protected(&place, &request(false)).unwrap();
        assert_eq!(prepared.replaced, None);
        let source = TlsSource::Place(place.clone());
        let files = read_tls_files(&WindowsPlaceOps, &source).unwrap();
        let first = inspect_identity(&files.cert_pem, &files.key_pem, NOW).unwrap();
        // 置き場を整え直しても読める（tls\ も機微な子として同じ形に書く）。
        prepare_place_in(&base).unwrap();
        read_tls_files(&WindowsPlaceOps, &source).unwrap();
        // --replace なしは断り、--replace で新しい対。
        assert!(prepare_tls_protected(&place, &request(false)).is_err());
        let replaced = prepare_tls_protected(&place, &request(true)).unwrap();
        assert_eq!(replaced.replaced, Some(Some(first.fingerprint)));
        let files = read_tls_files(&WindowsPlaceOps, &source).unwrap();
        let second = inspect_identity(&files.cert_pem, &files.key_pem, NOW).unwrap();
        assert_ne!(second.fingerprint, first.fingerprint);
        // 鍵に Users の読み取りを足すと、読まずに断る。
        let key = place.join(TLS_DIR).join(KEY_FILE);
        icacls(&[key.to_str().unwrap(), "/grant", "*S-1-5-32-545:R"]);
        match read_tls_files(&WindowsPlaceOps, &source) {
            Err(PlaceError::UnprotectedTls { path, problems }) => {
                assert_eq!(path, key);
                assert!(!problems.is_empty());
                let lines = PlaceError::UnprotectedTls { path, problems }.lines();
                assert!(
                    lines.iter().any(|l| l.contains("秘密鍵を読めた")),
                    "{lines:?}"
                );
            }
            other => panic!("{other:?}"),
        }
        // 置き場の起動の確かめ（機微な子の木）でも断る。
        assert!(crate::place::check_place(&WindowsPlaceOps, &place).is_err());
        // prepare-place で整え直せば読める。
        prepare_place_in(&base).unwrap();
        read_tls_files(&WindowsPlaceOps, &source).unwrap();
    }

    /// 普通に作った（継承の ACL の）フォルダの管理者の PEM は、中身を読まずに断る。管理者で
    /// なくても走る。
    #[test]
    fn administrator_pem_files_in_an_inherited_folder_are_refused() {
        let base = tempfile::tempdir().unwrap();
        let dir = long(base.path());
        let made = generate_identity(NOW, &request(false).sans).unwrap();
        std::fs::write(dir.join("a.crt"), &made.cert_pem).unwrap();
        std::fs::write(dir.join("a.key"), made.key_pem.as_bytes()).unwrap();
        let source = TlsSource::Files(TlsFilesConfig {
            cert: dir.join("a.crt"),
            key: dir.join("a.key"),
        });
        match read_tls_files(&WindowsPlaceOps, &source) {
            Err(PlaceError::UnprotectedTls { path, .. }) => assert_eq!(path, dir),
            other => panic!("{other:?}"),
        }
    }
}
