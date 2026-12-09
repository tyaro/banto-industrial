//! 置き場の確かめの試験。偽の [`PlaceOps`] で順序と断る分岐を全 OS で、Windows の実物
//! （一時のフォルダ）で ACL の判定を確かめる（サイドカーの `config::place` の試験と同じ形）。

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use banto_safe_root::acl::{
    Exposure, FileSecurity, ObservedAce, ObservedDacl, ADMINISTRATORS_SID, FULL_ACCESS_MASK,
    SYSTEM_SID,
};

use super::*;

const USERS: &str = "S-1-5-32-545";
const ALICE: &str = "S-1-5-21-1-2-3-1001";

fn root() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(r"C:\ProgramData")
    } else {
        PathBuf::from("/programdata")
    }
}

fn place() -> PathBuf {
    root().join(PRODUCT_DIR)
}

fn protected(is_dir: bool) -> FileSecurity {
    FileSecurity {
        is_dir,
        is_reparse_point: false,
        links: 1,
        dacl: ObservedDacl {
            protected: true,
            owner: ADMINISTRATORS_SID.to_string(),
            aces: Some(vec![
                ObservedAce {
                    ace_type: 0,
                    flags: 0,
                    mask: FULL_ACCESS_MASK,
                    sid: SYSTEM_SID.to_string(),
                },
                ObservedAce {
                    ace_type: 0,
                    flags: 0,
                    mask: FULL_ACCESS_MASK,
                    sid: ADMINISTRATORS_SID.to_string(),
                },
            ]),
        },
    }
}

fn allows(sid: &str) -> ObservedAce {
    ObservedAce {
        ace_type: 0,
        flags: 0,
        mask: 0x1200A9,
        sid: sid.to_string(),
    }
}

/// 偽のフォルダ・ファイル 1 つ。
#[derive(Clone)]
struct Entry {
    security: FileSecurity,
    /// 開いたときの本当のパス（`None` ならパスそのもの）。
    real: Option<PathBuf>,
    contents: String,
}

impl Entry {
    fn dir() -> Self {
        Self {
            security: protected(true),
            real: None,
            contents: String::new(),
        }
    }
    fn file(contents: &str) -> Self {
        Self {
            security: protected(false),
            real: None,
            contents: contents.to_string(),
        }
    }
}

#[derive(Default)]
struct FakeOps {
    dirs: HashMap<PathBuf, Result<Entry, OpenError>>,
    files: HashMap<PathBuf, Result<Entry, OpenError>>,
    log: RefCell<Vec<String>>,
}

struct FakeDir(PathBuf, Entry);
struct FakeFile(PathBuf, Entry);

impl FakeOps {
    /// 既定の置き場が保護されてあり、設定ファイルは無い。
    fn new() -> Self {
        let mut ops = Self::default();
        ops.dirs.insert(place(), Ok(Entry::dir()));
        ops
    }
    fn with_file(mut self, path: PathBuf, contents: &str) -> Self {
        self.files.insert(path, Ok(Entry::file(contents)));
        self
    }
    fn calls(&self) -> Vec<String> {
        self.log.borrow().clone()
    }
}

impl PlaceOps for FakeOps {
    type Dir = FakeDir;
    type File = FakeFile;

    fn pin_dir(&self, dir: &Path) -> Result<Option<FakeDir>, OpenError> {
        self.log.borrow_mut().push(format!("pin {}", dir.display()));
        match self.dirs.get(dir) {
            None => Ok(None),
            Some(Err(error)) => Err(error.clone()),
            Some(Ok(entry)) => Ok(Some(FakeDir(dir.to_path_buf(), entry.clone()))),
        }
    }
    fn dir_final_path(&self, dir: &FakeDir) -> PathBuf {
        dir.1.real.clone().unwrap_or_else(|| dir.0.clone())
    }
    fn dir_security(&self, dir: &FakeDir) -> Result<FileSecurity, String> {
        Ok(dir.1.security.clone())
    }
    fn open_child_file(&self, dir: &FakeDir, name: &str) -> Result<Option<FakeFile>, OpenError> {
        let path = dir.0.join(name);
        self.log
            .borrow_mut()
            .push(format!("open {}", path.display()));
        match self.files.get(&path) {
            None => Ok(None),
            Some(Err(error)) => Err(error.clone()),
            Some(Ok(entry)) => Ok(Some(FakeFile(path, entry.clone()))),
        }
    }
    fn file_final_path(&self, file: &FakeFile) -> PathBuf {
        file.1.real.clone().unwrap_or_else(|| file.0.clone())
    }
    fn file_security(&self, file: &FakeFile) -> FileSecurity {
        file.1.security.clone()
    }
    fn read(&self, file: &mut FakeFile, max_len: usize) -> Result<Vec<u8>, String> {
        self.log
            .borrow_mut()
            .push(format!("read {}", file.0.display()));
        let bytes = file.1.contents.as_bytes();
        if bytes.len() > max_len {
            return Err("大きすぎます".to_string());
        }
        Ok(bytes.to_vec())
    }
}

fn load(ops: &FakeOps, cli: &CliArgs) -> Result<Config, PlaceError> {
    load_protected(ops, cli, || Ok(root()))
}

fn no_program_data() -> Result<PathBuf, String> {
    panic!("既定の置き場を使わないときは ProgramData を取りに行かない")
}

#[test]
fn the_default_place_is_the_data_dir_and_is_read_after_the_checks() {
    let ops = FakeOps::new().with_file(place().join(CONFIG_FILE_NAME), "hub_id = \"hub-a\"\n");
    let config = load(&ops, &CliArgs::default()).unwrap();
    assert_eq!(config.data_dir, place());
    assert_eq!(config.hub_id.as_deref(), Some("hub-a"));
    let file = place().join(CONFIG_FILE_NAME);
    assert_eq!(
        ops.calls(),
        vec![
            format!("pin {}", place().display()),
            format!("open {}", file.display()),
            format!("read {}", file.display()),
        ]
    );
}

#[test]
fn without_a_config_file_the_defaults_are_used_in_the_protected_place() {
    let ops = FakeOps::new();
    let config = load(&ops, &CliArgs::default()).unwrap();
    assert_eq!(config.data_dir, place());
    assert_eq!(config.hub, None);
}

#[test]
fn a_missing_default_place_is_refused_with_the_prepare_guide() {
    let ops = FakeOps::default();
    let err = load(&ops, &CliArgs::default()).unwrap_err();
    assert!(matches!(err, PlaceError::DirMissing { .. }), "{err:?}");
    let lines = err.lines().join("\n");
    assert!(lines.contains(PREPARE_COMMAND), "{lines}");
    assert!(lines.contains("install"), "{lines}");
}

/// 偽の置き場を保護されていない形に変える操作。
type Change = Box<dyn Fn(&mut FakeOps)>;

#[test]
fn every_unprotected_place_is_refused_without_reading() {
    let file = place().join(CONFIG_FILE_NAME);
    let cases: Vec<(&str, Change)> = vec![
        (
            "利用者への許可（置き場）",
            Box::new(|ops| {
                let entry = ops.dirs.get_mut(&place()).unwrap().as_mut().unwrap();
                entry
                    .security
                    .dacl
                    .aces
                    .as_mut()
                    .unwrap()
                    .push(allows(USERS));
            }),
        ),
        (
            "所有者が利用者（置き場）",
            Box::new(|ops| {
                let entry = ops.dirs.get_mut(&place()).unwrap().as_mut().unwrap();
                entry.security.dacl.owner = ALICE.to_string();
            }),
        ),
        (
            "null DACL（置き場）",
            Box::new(|ops| {
                let entry = ops.dirs.get_mut(&place()).unwrap().as_mut().unwrap();
                entry.security.dacl.aces = None;
            }),
        ),
        (
            "ジャンクション（置き場）",
            Box::new(|ops| {
                let entry = ops.dirs.get_mut(&place()).unwrap().as_mut().unwrap();
                entry.security.is_reparse_point = true;
            }),
        ),
        (
            "本当のパスが違う（置き場）",
            Box::new(|ops| {
                let entry = ops.dirs.get_mut(&place()).unwrap().as_mut().unwrap();
                entry.real = Some(root().join("elsewhere"));
            }),
        ),
        (
            "フォルダではない（置き場）",
            Box::new(|ops| {
                let entry = ops.dirs.get_mut(&place()).unwrap().as_mut().unwrap();
                entry.security.is_dir = false;
            }),
        ),
        (
            "利用者への許可（ファイル）",
            Box::new(|ops| {
                let entry = ops
                    .files
                    .get_mut(&place().join(CONFIG_FILE_NAME))
                    .unwrap()
                    .as_mut()
                    .unwrap();
                entry
                    .security
                    .dacl
                    .aces
                    .as_mut()
                    .unwrap()
                    .push(allows(ALICE));
            }),
        ),
        (
            "所有者が利用者（ファイル）",
            Box::new(|ops| {
                let entry = ops
                    .files
                    .get_mut(&place().join(CONFIG_FILE_NAME))
                    .unwrap()
                    .as_mut()
                    .unwrap();
                entry.security.dacl.owner = ALICE.to_string();
            }),
        ),
        (
            "ハードリンク（ファイル）",
            Box::new(|ops| {
                let entry = ops
                    .files
                    .get_mut(&place().join(CONFIG_FILE_NAME))
                    .unwrap()
                    .as_mut()
                    .unwrap();
                entry.security.links = 2;
            }),
        ),
        (
            "フォルダ（ファイル）",
            Box::new(|ops| {
                let entry = ops
                    .files
                    .get_mut(&place().join(CONFIG_FILE_NAME))
                    .unwrap()
                    .as_mut()
                    .unwrap();
                entry.security.is_dir = true;
            }),
        ),
        (
            "本当のパスが違う（ファイル）",
            Box::new(|ops| {
                let entry = ops
                    .files
                    .get_mut(&place().join(CONFIG_FILE_NAME))
                    .unwrap()
                    .as_mut()
                    .unwrap();
                entry.real = Some(root().join("other.toml"));
            }),
        ),
    ];
    for (name, change) in cases {
        let mut ops = FakeOps::new().with_file(file.clone(), "hub_id = \"hub-a\"\n");
        change(&mut ops);
        let err = load(&ops, &CliArgs::default()).unwrap_err();
        match &err {
            PlaceError::Unprotected { problems, .. } => assert!(!problems.is_empty(), "{name}"),
            other => panic!("{name}: {other:?}"),
        }
        assert!(
            !ops.calls().iter().any(|call| call.starts_with("read")),
            "{name}: 保護されていないのに読んだ"
        );
        let lines = err.lines();
        assert!(
            lines.iter().any(|l| l.starts_with("  - ")),
            "{name}: {lines:?}"
        );
        assert!(lines.iter().any(|l| l.contains(PREPARE_COMMAND)), "{name}");
    }
}

#[test]
fn a_readable_config_guides_the_key_reissue() {
    let mut ops = FakeOps::new().with_file(place().join(CONFIG_FILE_NAME), "");
    let entry = ops
        .files
        .get_mut(&place().join(CONFIG_FILE_NAME))
        .unwrap()
        .as_mut()
        .unwrap();
    entry
        .security
        .dacl
        .aces
        .as_mut()
        .unwrap()
        .push(allows(USERS));
    let lines = load(&ops, &CliArgs::default())
        .unwrap_err()
        .lines()
        .join("\n");
    assert!(lines.contains("失効"), "{lines}");
}

#[test]
fn explicit_paths_get_the_same_checks_and_must_be_absolute() {
    let dir = root().join("dev");
    // 保護されていないフォルダを --data-dir で指しても断る。
    let mut ops = FakeOps::default();
    let mut entry = Entry::dir();
    entry.security.dacl.owner = ALICE.to_string();
    ops.dirs.insert(dir.clone(), Ok(entry));
    let cli = CliArgs {
        data_dir: Some(dir.clone()),
        config: None,
    };
    let err = load_protected(&ops, &cli, no_program_data).unwrap_err();
    assert!(matches!(err, PlaceError::Unprotected { .. }), "{err:?}");

    // 保護されていれば通り、データのフォルダは指したもの。
    let mut ops = FakeOps::default();
    ops.dirs.insert(dir.clone(), Ok(Entry::dir()));
    let config = load_protected(&ops, &cli, no_program_data).unwrap();
    assert_eq!(config.data_dir, dir);

    // 相対パス・「..」は開く前に断る。
    for bad in [PathBuf::from("data"), dir.join("..").join("x")] {
        let ops = FakeOps::default();
        let cli = CliArgs {
            data_dir: Some(bad.clone()),
            config: None,
        };
        let err = load_protected(&ops, &cli, no_program_data).unwrap_err();
        assert!(
            matches!(err, PlaceError::BadPath { .. }),
            "{bad:?}: {err:?}"
        );
        assert!(ops.calls().is_empty());
    }
}

#[test]
fn a_config_elsewhere_checks_its_folder_the_file_and_the_data_dir() {
    let conf_dir = root().join("conf");
    let data_dir = root().join("data");
    let conf = conf_dir.join("alarm.toml");
    let body = format!("data_dir = '{}'\n", data_dir.display());
    let mut ops = FakeOps::default().with_file(conf.clone(), &body);
    ops.dirs.insert(conf_dir.clone(), Ok(Entry::dir()));
    let cli = CliArgs {
        config: Some(conf.clone()),
        data_dir: None,
    };
    // データのフォルダが無ければ断る（継承の ACL で作らない）。
    let err = load_protected(&ops, &cli, no_program_data).unwrap_err();
    assert!(matches!(err, PlaceError::DirMissing { .. }), "{err:?}");
    // 保護されていなければ断る。
    let mut unprotected = Entry::dir();
    unprotected
        .security
        .dacl
        .aces
        .as_mut()
        .unwrap()
        .push(allows(USERS));
    ops.dirs.insert(data_dir.clone(), Ok(unprotected));
    let err = load_protected(&ops, &cli, no_program_data).unwrap_err();
    assert!(
        matches!(&err, PlaceError::Unprotected { path, .. } if path == &data_dir),
        "{err:?}"
    );
    // 両方保護されていれば通る。
    ops.dirs.insert(data_dir.clone(), Ok(Entry::dir()));
    let config = load_protected(&ops, &cli, no_program_data).unwrap();
    assert_eq!(config.data_dir, data_dir);

    // --config のファイルが無ければ断る。
    let mut ops = FakeOps::default();
    ops.dirs.insert(conf_dir, Ok(Entry::dir()));
    let err = load_protected(&ops, &cli, no_program_data).unwrap_err();
    assert!(matches!(err, PlaceError::FileMissing { .. }), "{err:?}");
}

#[test]
fn open_failures_are_reported_without_reading() {
    let file = place().join(CONFIG_FILE_NAME);
    let mut ops = FakeOps::new();
    ops.files.insert(file.clone(), Err(OpenError::InUse));
    assert!(matches!(
        load(&ops, &CliArgs::default()).unwrap_err(),
        PlaceError::FileInUse { .. }
    ));
    let mut ops = FakeOps::new();
    ops.dirs.insert(place(), Err(OpenError::Denied));
    let err = load(&ops, &CliArgs::default()).unwrap_err();
    assert!(matches!(err, PlaceError::AccessDenied { .. }), "{err:?}");
    assert!(err.lines().join("\n").contains("管理者"));
    let ops = FakeOps::new();
    let err = load_protected(&ops, &CliArgs::default(), || Err("no".to_string())).unwrap_err();
    assert!(
        matches!(err, PlaceError::ProgramDataUnavailable(_)),
        "{err:?}"
    );
}

#[test]
fn a_bad_config_in_the_protected_place_is_a_config_error() {
    let ops = FakeOps::new().with_file(place().join(CONFIG_FILE_NAME), "unknown = 1\n");
    let err = load(&ops, &CliArgs::default()).unwrap_err();
    assert!(
        matches!(err, PlaceError::Config(ConfigError::Parse { .. })),
        "{err:?}"
    );
}

#[test]
fn every_exposure_has_a_line() {
    for found in [
        Exposure::ReparsePoint,
        Exposure::HardLinked(2),
        Exposure::ForeignOwner(ALICE.to_string()),
        Exposure::NullDacl,
        Exposure::AllowsOther {
            ace_type: 0,
            flags: 0,
            mask: 1,
            sid: USERS.to_string(),
        },
    ] {
        assert!(!exposure_text(&found).is_empty());
    }
}

#[test]
fn skipped_protection_reads_the_plain_way() {
    let dir = tempfile::tempdir().unwrap();
    let cli = CliArgs {
        data_dir: Some(dir.path().to_path_buf()),
        config: None,
    };
    let config = super::load(&cli, Protection::Skipped).unwrap();
    assert_eq!(config.data_dir, dir.path());
    // 既定の置き場は保護を外しても使わない（--data-dir が要る）。
    let err = super::load(&CliArgs::default(), Protection::Skipped).unwrap_err();
    assert!(
        matches!(err, PlaceError::Config(ConfigError::MissingDataDir)),
        "{err:?}"
    );
}

#[cfg(windows)]
mod windows {
    use std::path::{Path, PathBuf};

    use super::super::win::{owner_may_be_taken_over, prepare_place_in, WindowsPlaceOps};
    use super::super::*;
    use banto_safe_root::acl::{Exposure, ADMINISTRATORS_SID, SYSTEM_SID};

    /// 昇格した管理者か。`CI` があるのに管理者でなければ panic（サイドカーの試験と同じ）。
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

    /// 普通に作った（継承の ACL の）フォルダとファイルは、中身を読まずに断る。管理者でなくても
    /// 走る。
    #[test]
    fn an_inherited_folder_is_refused() {
        let base = tempfile::tempdir().unwrap();
        let dir = long(base.path()).join("data");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join(CONFIG_FILE_NAME), "hub_id = \"a\"\n").unwrap();
        let cli = CliArgs {
            data_dir: Some(dir.clone()),
            config: None,
        };
        match load_protected(&WindowsPlaceOps, &cli, || unreachable!()) {
            Err(PlaceError::Unprotected { path, problems }) => {
                assert_eq!(path, dir);
                assert!(
                    problems.iter().any(|p| matches!(
                        p,
                        Problem::Exposure(Exposure::AllowsOther { .. } | Exposure::ForeignOwner(_))
                    )),
                    "{problems:?}"
                );
            }
            other => panic!("{other:?}"),
        }
    }

    /// `prepare-place` の形（SYSTEM・Administrators だけ・所有者 Administrators）の置き場は
    /// 通り、管理者がメモ帳で作った設定ファイルも `prepare-place` の後なら読める。管理者でしか
    /// 走らない（CI）。
    #[test]
    fn a_prepared_place_is_read() {
        if !is_elevated_admin("a_prepared_place_is_read") {
            return;
        }
        let base = tempfile::tempdir().unwrap();
        let base = long(base.path());
        let lines = prepare_place_in(&base).unwrap();
        assert!(lines[0].contains("作りました"), "{lines:?}");
        let place = base.join(PRODUCT_DIR);
        // 管理者が普通に書いたファイル（継承の ACL）。
        std::fs::write(place.join(CONFIG_FILE_NAME), "hub_id = \"hub-a\"\n").unwrap();
        let lines = prepare_place_in(&base).unwrap();
        assert!(
            lines.iter().any(|l| l.contains("設定ファイル")),
            "{lines:?}"
        );
        let cli = CliArgs {
            data_dir: Some(place.clone()),
            config: None,
        };
        let config = load_protected(&WindowsPlaceOps, &cli, || unreachable!()).unwrap();
        assert_eq!(config.hub_id.as_deref(), Some("hub-a"));
        assert_eq!(config.data_dir, place);
        // 何度でも整え直せる。
        prepare_place_in(&base).unwrap();
    }

    #[test]
    fn only_trusted_owners_or_the_caller_are_taken_over() {
        let me = "S-1-5-21-1-2-3-500";
        assert!(owner_may_be_taken_over(SYSTEM_SID, None));
        assert!(owner_may_be_taken_over(ADMINISTRATORS_SID, None));
        assert!(owner_may_be_taken_over(me, Some(me)));
        assert!(!owner_may_be_taken_over("S-1-5-21-1-2-3-1001", Some(me)));
        assert!(!owner_may_be_taken_over("S-1-5-32-545", None));
    }
}
