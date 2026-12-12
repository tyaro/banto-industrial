//! ファイルの置換の各段階での失敗・中断を、上流の本物の発行元と組み合わせて確かめる。

use super::*;

#[derive(Default)]
struct State {
    secret: Option<Secret>,
    public: Option<Vec<u8>>,
    fail_public: bool,
    fail_staging: bool,
    fail_cleanup: bool,
}

#[derive(Default, Clone)]
struct Fake(Arc<Mutex<State>>);

impl Storage for Fake {
    fn secret(&self) -> Result<Option<Secret>, BantoError> {
        Ok(self.0.lock().unwrap().secret.clone())
    }

    fn public(&self) -> Result<Option<Vec<u8>>, BantoError> {
        Ok(self.0.lock().unwrap().public.clone())
    }

    fn write_secret(&self, data: &[u8]) -> Result<(), BantoError> {
        assert!(data.len() <= MAX_SECRET);
        let mut state = self.0.lock().unwrap();
        let fail = if data.contains(&b'\n') {
            state.fail_staging
        } else {
            state.fail_cleanup
        };
        if fail {
            return Err(error("秘密を書けない"));
        }
        state.secret = Some(Zeroizing::new(data.to_vec()));
        Ok(())
    }

    fn write_public(&self, data: &[u8]) -> Result<(), BantoError> {
        let mut state = self.0.lock().unwrap();
        if state.fail_public {
            return Err(error("一覧を書けない"));
        }
        state.public = Some(data.to_vec());
        Ok(())
    }
}

fn prepared() -> Fake {
    let files = Fake::default();
    prepare(files.clone(), true, false).unwrap();
    files
}

fn running(files: &Fake) -> IssuerService {
    issuer(Arc::new(Store::new(files.clone()))).unwrap()
}

#[test]
fn prepare_keeps_the_issuer_and_replaces_the_key_only_on_request() {
    let files = prepared();
    let before = current(&files).unwrap();
    assert_eq!(
        prepare(files.clone(), false, false).unwrap(),
        describe(&before)
    );
    let change = prepare(files.clone(), false, true).unwrap();
    let after = current(&files).unwrap();
    assert_eq!(before.iss(), after.iss());
    assert_ne!(before.current_key(), after.current_key());
    assert!(change.contains(&describe(&before)));
    assert!(change.contains(&describe(&after)));
}

#[test]
fn missing_invalid_or_mismatched_files_never_trigger_generation() {
    let files = prepared();
    let initial = files.secret().unwrap();
    for bad in [
        None,
        Some(Zeroizing::new(b"private garbage".to_vec())),
        Some(row(&IssuerSecrets::generate()).unwrap()),
    ] {
        files.0.lock().unwrap().secret = bad;
        for replace in [false, true] {
            let err = prepare(files.clone(), false, replace).unwrap_err();
            assert!(!err.to_string().contains("private garbage"));
        }
        assert!(Store::new(files.clone()).load().is_err());
    }
    files.0.lock().unwrap().secret = initial;
    files.0.lock().unwrap().public = None;
    assert!(prepare(files.clone(), false, false).is_err());
    assert!(Store::new(files).load().is_err());
}

#[test]
fn failed_staging_or_publication_keeps_both_memory_and_restart_on_the_old_key() {
    for (fail_staging, fail_cleanup) in [(true, false), (false, false), (false, true)] {
        let files = prepared();
        let service = running(&files);
        let before = service.key_snapshot().unwrap();
        {
            let mut state = files.0.lock().unwrap();
            state.fail_staging = fail_staging;
            state.fail_public = true;
            state.fail_cleanup = fail_cleanup;
        }
        assert!(service.rotate_key_state().is_err());
        assert_eq!(service.key_snapshot().unwrap(), before);
        assert_eq!(running(&files).key_snapshot().unwrap(), before);
    }
}

#[test]
fn a_crash_after_publication_selects_the_new_key_and_preserves_rotation() {
    let files = prepared();
    let service = running(&files);
    files.0.lock().unwrap().fail_cleanup = true;
    let next = service.prepare_next_key_state().unwrap().value;
    let key = current(&files).unwrap().next_key().unwrap();
    assert_eq!(running(&files).key_snapshot().unwrap(), next);
    let rotated = service.rotate_key_state().unwrap().value;
    assert_eq!(rotated.key, key.to_hex());
    assert_eq!(running(&files).key_snapshot().unwrap(), rotated);
}

#[test]
fn generation_only_makes_one_atomic_secret_write() {
    let files = prepared();
    let mut secrets = current(&files).unwrap();
    let generation = secrets.advance_igen().unwrap();
    {
        let mut state = files.0.lock().unwrap();
        state.fail_staging = true;
        state.fail_public = true;
    }
    Store::new(files.clone()).save(&secrets).unwrap();
    assert_eq!(current(&files).unwrap().igen(), generation);
}
