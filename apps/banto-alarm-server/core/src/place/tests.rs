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
    /// 握った後に名前を差し替えられたフォルダ（開いたパス → 今の本当のパス）。
    moved: RefCell<HashMap<PathBuf, PathBuf>>,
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
    fn open_child(&self, dir: &FakeDir, name: &str) -> Result<Option<FakeDir>, OpenError> {
        let path = dir.0.join(name);
        self.log
            .borrow_mut()
            .push(format!("child {}", path.display()));
        match self.dirs.get(&path).or_else(|| self.files.get(&path)) {
            None => Ok(None),
            Some(Err(error)) => Err(error.clone()),
            Some(Ok(entry)) => Ok(Some(FakeDir(path, entry.clone()))),
        }
    }
    fn child_names(&self, dir: &FakeDir) -> Result<Vec<String>, String> {
        let mut names: Vec<String> = self
            .dirs
            .keys()
            .chain(self.files.keys())
            .filter(|path| path.parent() == Some(dir.0.as_path()))
            .map(|path| path.file_name().unwrap().to_str().unwrap().to_string())
            .collect();
        names.sort();
        Ok(names)
    }
    fn dir_current_path(&self, dir: &FakeDir) -> Result<PathBuf, String> {
        Ok(self
            .moved
            .borrow()
            .get(&dir.0)
            .cloned()
            .unwrap_or_else(|| self.dir_final_path(dir)))
    }
}

fn load(ops: &FakeOps, cli: &CliArgs) -> Result<Config, PlaceError> {
    load_protected(ops, cli, || Ok(root())).map(|(config, _)| config)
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
    // 置き場 → 中の機微な子（無ければ飛ばす）→ 設定ファイルを確かめて読む。
    let mut expected = vec![format!("pin {}", place().display())];
    expected.extend(
        sensitive_children()
            .into_iter()
            .map(|(name, _)| format!("child {}", place().join(name).display())),
    );
    expected.push(format!("open {}", file.display()));
    expected.push(format!("read {}", file.display()));
    assert_eq!(ops.calls(), expected);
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
    let config = load_protected(&ops, &cli, no_program_data).unwrap().0;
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
    let config = load_protected(&ops, &cli, no_program_data).unwrap().0;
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
    let (config, guard) = super::load(&cli, Protection::Skipped).unwrap();
    assert_eq!(config.data_dir, dir.path());
    // 確かめていないので握らず、確かめ直しも何もしない。
    assert!(guard.held_paths().is_empty());
    guard.confirm_data_dir().unwrap();
    // 既定の置き場は保護を外しても使わない（--data-dir が要る）。
    let Err(err) = super::load(&CliArgs::default(), Protection::Skipped) else {
        panic!("既定の置き場は保護を外しても使わない");
    };
    assert!(
        matches!(err, PlaceError::Config(ConfigError::MissingDataDir)),
        "{err:?}"
    );
}

/// 確かめたフォルダ（設定ファイルのフォルダとデータのフォルダ）は握ったまま返り、開く直前の
/// 確かめ直しは、握ったフォルダの今の場所が同じなら通り、差し替えられていたら・握っていない
/// パスなら断る（#1493 の Codex P1）。
#[test]
fn the_checked_folders_are_held_and_confirmed_before_use() {
    // 既定の置き場: 設定ファイルのフォルダ＝データのフォルダで、握るのは 1 つ。
    let ops = FakeOps::new();
    let (config, hold) = load_protected(&ops, &CliArgs::default(), || Ok(root())).unwrap();
    assert_eq!(hold.held_paths(), vec![place().as_path()]);
    hold.confirm(&ops, &config.data_dir).unwrap();

    // 設定の data_dir が別のフォルダなら両方を握る。
    let data_dir = root().join("alarm-data");
    let mut ops = FakeOps::new().with_file(
        place().join(CONFIG_FILE_NAME),
        &format!(
            "data_dir = '{}'
",
            data_dir.display()
        ),
    );
    ops.dirs.insert(data_dir.clone(), Ok(Entry::dir()));
    let (config, hold) = load_protected(&ops, &CliArgs::default(), || Ok(root())).unwrap();
    assert_eq!(config.data_dir, data_dir);
    assert_eq!(
        hold.held_paths(),
        vec![place().as_path(), data_dir.as_path()]
    );
    hold.confirm(&ops, &data_dir).unwrap();

    // 握っていないパスは断る。
    let other = root().join("other");
    assert!(
        matches!(hold.confirm(&ops, &other), Err(PlaceError::NotHeld { path }) if path == other)
    );

    // 握ったフォルダの今の場所が違えば（差し替えられた）断る。
    let elsewhere = root().join("moved-away");
    ops.moved
        .borrow_mut()
        .insert(data_dir.clone(), elsewhere.clone());
    match hold.confirm(&ops, &data_dir) {
        Err(err @ PlaceError::Moved { .. }) => {
            assert!(
                matches!(&err, PlaceError::Moved { path, real } if path == &data_dir && real == &elsewhere)
            );
            assert!(err.lines().len() >= 2, "{:?}", err.lines());
        }
        other => panic!("{other:?}"),
    }
}

#[cfg(windows)]
mod windows {
    use std::path::{Path, PathBuf};

    use super::super::win::{
        fix_refusal, owner_may_be_taken_over, prepare_place_in, FixKind, WindowsPlaceOps,
    };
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
        let config = load_protected(&WindowsPlaceOps, &cli, || unreachable!())
            .unwrap()
            .0;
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

    /// `prepare-place` が書き直してよいか: 設定ファイル・置き場・機微な子に同じ規則。
    #[test]
    fn links_wrong_kinds_and_foreign_owners_are_not_fixed() {
        let me = "S-1-5-21-1-2-3-500";
        let file = super::protected(false);
        let dir = super::protected(true);
        assert_eq!(fix_refusal(FixKind::File, &file, Some(me)), None);
        assert_eq!(fix_refusal(FixKind::Dir, &dir, Some(me)), None);
        assert_eq!(fix_refusal(FixKind::Any, &file, Some(me)), None);
        assert_eq!(fix_refusal(FixKind::Any, &dir, Some(me)), None);
        let mut mine = file.clone();
        mine.dacl.owner = me.to_string();
        assert_eq!(fix_refusal(FixKind::File, &mine, Some(me)), None);
        let mut cases = Vec::new();
        let mut reparse = file.clone();
        reparse.is_reparse_point = true;
        cases.push((FixKind::File, reparse));
        let mut linked = file.clone();
        linked.links = 2;
        cases.push((FixKind::File, linked.clone()));
        cases.push((FixKind::Any, linked));
        cases.push((FixKind::File, dir.clone()));
        cases.push((FixKind::Dir, file.clone()));
        let mut foreign = file.clone();
        foreign.dacl.owner = "S-1-5-21-1-2-3-1001".to_string();
        cases.push((FixKind::File, foreign));
        let mut foreign_dir = dir.clone();
        foreign_dir.dacl.owner = "S-1-5-32-545".to_string();
        cases.push((FixKind::Any, foreign_dir));
        for (kind, security) in cases {
            assert!(
                fix_refusal(kind, &security, Some(me)).is_some(),
                "{kind:?} {security:?}"
            );
        }
    }

    /// `icacls` で一般の利用者（`BUILTIN\Users`）に読み書きを足す（試験の中だけ）。
    fn grant_users(path: &Path) {
        let status = std::process::Command::new("icacls")
            .arg(path)
            .arg("/grant")
            .arg("*S-1-5-32-545:(M)")
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "icacls {}", path.display());
    }

    /// 握り 1 つ（保護の確かめを経ずに、本番と同じ開き方で握る。管理者でなくても走る試験用）。
    fn hold_of(dir: &Path) -> PlaceHold<banto_safe_root::acl::PinnedDir> {
        let handle = WindowsPlaceOps.pin_dir(dir).unwrap().unwrap();
        let real = WindowsPlaceOps.dir_final_path(&handle);
        PlaceHold {
            dirs: vec![(dir.to_path_buf(), CheckedDir { handle, real })],
        }
    }

    /// 握っている間は、データのフォルダの名前の変更・削除も、祖先（一時のフォルダの中に作った
    /// 親）の名前の変更も断られ、確かめ直しは通る。手放した後は変えられる（#1493 の Codex P1）。
    /// 管理者でなくても走る。
    #[test]
    fn a_held_place_and_its_ancestors_cannot_be_renamed_or_removed() {
        let base = tempfile::tempdir().unwrap();
        let base = long(base.path());
        let parent = base.join("parent");
        let data = parent.join("data");
        std::fs::create_dir_all(&data).unwrap();
        let hold = hold_of(&data);
        hold.confirm(&WindowsPlaceOps, &data).unwrap();

        assert!(std::fs::rename(&data, parent.join("swapped")).is_err());
        assert!(std::fs::remove_dir(&data).is_err());
        assert!(std::fs::rename(&parent, base.join("parent-swapped")).is_err());
        assert!(data.is_dir());
        hold.confirm(&WindowsPlaceOps, &data).unwrap();

        drop(hold);
        std::fs::rename(&parent, base.join("parent-swapped")).unwrap();
        assert!(base.join("parent-swapped").join("data").is_dir());
    }

    /// 握ったまま、排他のファイル・DB を開いて管理者を作り、控えから戻せる（握りが警報サーバー
    /// 自身の DB の操作を妨げない）。管理者でなくても走る。
    #[tokio::test]
    async fn create_admin_and_restore_work_while_the_data_dir_is_held() {
        let base = tempfile::tempdir().unwrap();
        let data = long(base.path()).join("data");
        std::fs::create_dir(&data).unwrap();
        let hold = hold_of(&data);

        hold.confirm(&WindowsPlaceOps, &data).unwrap();
        crate::first_admin::run_create_admin(
            &data,
            crate::first_admin::NewAdmin {
                username: "operator1",
                password: "correct horse battery staple",
                display_name: "operator1",
            },
        )
        .await
        .unwrap();

        // 控えを取って（`VACUUM INTO`）、握ったまま戻す。
        let backup = long(base.path()).join("backup.db");
        let pool = banto_storage::connect_sqlite(data.join(crate::store::DB_FILE_NAME))
            .await
            .unwrap();
        let escaped = backup.to_string_lossy().replace('\'', "''");
        sqlx::query(sqlx::AssertSqlSafe(format!("VACUUM INTO '{escaped}'")))
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
        hold.confirm(&WindowsPlaceOps, &data).unwrap();
        let restored = crate::restore::run_restore(&data, &backup).await.unwrap();
        assert!(restored.pre_restore_backup_file_name.is_some());
        hold.confirm(&WindowsPlaceOps, &data).unwrap();
        assert!(std::fs::rename(&data, long(base.path()).join("swapped")).is_err());
    }

    /// `prepare-place` の形の置き場を読んだ握りは、DB を使い終えるまで置き場と祖先の名前の
    /// 変更を断り、握ったまま管理者を作れる（`create-admin` の流れ: 確かめた握りのまま DB を
    /// 開く）。管理者でしか走らない（CI）。
    #[tokio::test]
    async fn a_loaded_place_stays_held_until_the_db_work_is_done() {
        if !is_elevated_admin("a_loaded_place_stays_held_until_the_db_work_is_done") {
            return;
        }
        let base = tempfile::tempdir().unwrap();
        let base = long(base.path());
        let parent = base.join("parent");
        std::fs::create_dir(&parent).unwrap();
        prepare_place_in(&parent).unwrap();
        let place = parent.join(PRODUCT_DIR);
        let (config, hold) =
            load_protected(&WindowsPlaceOps, &data_cli(&place), || unreachable!()).unwrap();
        assert_eq!(hold.held_paths(), vec![place.as_path()]);

        assert!(std::fs::rename(&place, parent.join("swapped")).is_err());
        assert!(std::fs::rename(&parent, base.join("parent-swapped")).is_err());
        hold.confirm(&WindowsPlaceOps, &config.data_dir).unwrap();
        crate::first_admin::run_create_admin(
            &config.data_dir,
            crate::first_admin::NewAdmin {
                username: "operator1",
                password: "correct horse battery staple",
                display_name: "operator1",
            },
        )
        .await
        .unwrap();
        assert!(std::fs::rename(&place, parent.join("swapped")).is_err());

        drop(hold);
        std::fs::rename(&parent, base.join("parent-swapped")).unwrap();
    }

    fn data_cli(place: &Path) -> CliArgs {
        CliArgs {
            data_dir: Some(place.to_path_buf()),
            config: None,
        }
    }

    /// 前からある DB・`-wal`・ログ・`logs\`・バックアップが一般の利用者に開けると、起動の確かめは
    /// 断り、`prepare-place` が直して通る。管理者でしか走らない（CI）。
    #[test]
    fn existing_exposed_children_are_refused_then_fixed_by_prepare() {
        if !is_elevated_admin("existing_exposed_children_are_refused_then_fixed_by_prepare") {
            return;
        }
        let base = tempfile::tempdir().unwrap();
        let base = long(base.path());
        prepare_place_in(&base).unwrap();
        let place = base.join(PRODUCT_DIR);
        let db = crate::store::DB_FILE_NAME;
        let backups = place.join(BACKUPS_DIR).join(db);
        let logs = place.join(LOGS_DIR);
        std::fs::create_dir_all(&backups).unwrap();
        std::fs::create_dir_all(&logs).unwrap();
        let children = [
            place.join(db),
            place.join(format!("{db}-wal")),
            logs.join(SERVICE_LOG_FILE_NAME),
            backups.join("pre-restore-1.sqlite3"),
        ];
        for child in &children {
            std::fs::write(child, b"x").unwrap();
        }
        // 保護された置き場の中に普通に作った物（継承の ACL）は通る。
        check_place(&WindowsPlaceOps, &place).unwrap();
        drop(load_protected(&WindowsPlaceOps, &data_cli(&place), || unreachable!()).unwrap());
        for exposed in children.iter().chain([&logs]) {
            grant_users(exposed);
            match load_protected(&WindowsPlaceOps, &data_cli(&place), || unreachable!()) {
                Err(PlaceError::UnprotectedChild { path, problems }) => {
                    assert_eq!(&path, exposed);
                    assert!(
                        problems
                            .iter()
                            .any(|p| matches!(p, Problem::Exposure(Exposure::AllowsOther { .. }))),
                        "{problems:?}"
                    );
                }
                other => panic!("{}: {other:?}", exposed.display()),
            }
            let lines = prepare_place_in(&base).unwrap();
            assert!(lines.iter().any(|l| l.contains("個")), "{lines:?}");
            check_place(&WindowsPlaceOps, &place).unwrap();
            drop(load_protected(&WindowsPlaceOps, &data_cli(&place), || unreachable!()).unwrap());
        }
    }

    /// ハードリンクの DB は起動の確かめも `prepare-place` も断る（直さない）。管理者でしか
    /// 走らない（CI）。
    #[test]
    fn a_hard_linked_db_is_refused_and_not_fixed() {
        if !is_elevated_admin("a_hard_linked_db_is_refused_and_not_fixed") {
            return;
        }
        let base = tempfile::tempdir().unwrap();
        let base = long(base.path());
        prepare_place_in(&base).unwrap();
        let place = base.join(PRODUCT_DIR);
        let db = place.join(crate::store::DB_FILE_NAME);
        let other = base.join("other-name.db");
        std::fs::write(&other, b"x").unwrap();
        std::fs::hard_link(&other, &db).unwrap();
        match load_protected(&WindowsPlaceOps, &data_cli(&place), || unreachable!()) {
            Err(PlaceError::UnprotectedChild { path, problems }) => {
                assert_eq!(path, db);
                assert!(
                    problems.contains(&Problem::Exposure(Exposure::HardLinked(2))),
                    "{problems:?}"
                );
            }
            other => panic!("{other:?}"),
        }
        let lines = prepare_place_in(&base).unwrap_err().join("\n");
        assert!(lines.contains("ハードリンク"), "{lines}");
        assert!(lines.contains("何も変えていません"), "{lines}");
        // 何も変えていない: 置き場の外の名前のアクセスはそのまま（継承の ACL）。
        let outside = banto_safe_root::acl::inspect_file(&other).unwrap().unwrap();
        assert!(!outside.dacl.protected, "{outside:?}");
        std::fs::remove_file(&db).unwrap();
    }

    /// 確かめの開き方（属性と記述子だけ・共有は読み書き）は、開いている SQLite の DB・`-wal`・
    /// `-shm` と両立する（サービスが動いている間も確かめられる）。管理者でなくても走る。
    #[test]
    fn the_check_open_coexists_with_an_open_db() {
        let base = tempfile::tempdir().unwrap();
        let dir = long(base.path());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let pool = runtime.block_on(crate::store::open(&dir)).unwrap();
        let pinned = WindowsPlaceOps.pin_dir(&dir).unwrap().unwrap();
        let db = crate::store::DB_FILE_NAME;
        for name in [db.to_string(), format!("{db}-wal"), format!("{db}-shm")] {
            let child = WindowsPlaceOps
                .open_child(&pinned, &name)
                .unwrap_or_else(|err| panic!("{name}: {err:?}"))
                .unwrap_or_else(|| panic!("{name} が無い"));
            let security = WindowsPlaceOps.dir_security(&child).unwrap();
            assert!(!security.is_dir, "{name}");
            assert_eq!(security.links, 1, "{name}");
        }
        drop(pinned);
        runtime.block_on(pool.close());
    }

    /// 保護された置き場で警報サーバーが新しく作った DB（`-wal`・`-shm` も）は確かめを通り、
    /// 開いている間も確かめられる（共有が両立する）。管理者でしか走らない（CI）。
    #[test]
    fn a_db_created_in_a_prepared_place_passes_while_open() {
        if !is_elevated_admin("a_db_created_in_a_prepared_place_passes_while_open") {
            return;
        }
        let base = tempfile::tempdir().unwrap();
        let base = long(base.path());
        prepare_place_in(&base).unwrap();
        let place = base.join(PRODUCT_DIR);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let pool = runtime.block_on(crate::store::open(&place)).unwrap();
        assert!(place.join(crate::store::DB_FILE_NAME).exists());
        check_place(&WindowsPlaceOps, &place).unwrap();
        drop(load_protected(&WindowsPlaceOps, &data_cli(&place), || unreachable!()).unwrap());
        runtime.block_on(pool.close());
        check_place(&WindowsPlaceOps, &place).unwrap();
    }
}

#[test]
fn the_sensitive_children_follow_the_store_and_the_lock() {
    let names: Vec<String> = sensitive_children().into_iter().map(|(n, _)| n).collect();
    let db = crate::store::DB_FILE_NAME;
    for want in [
        db.to_string(),
        format!("{db}-wal"),
        format!("{db}-shm"),
        format!("{db}-journal"),
        crate::lock::LOCK_FILE_NAME.to_string(),
        BACKUPS_DIR.to_string(),
        LOGS_DIR.to_string(),
        crate::tls_identity::TLS_DIR.to_string(),
    ] {
        assert!(names.contains(&want), "{want}");
    }
}

/// 置き場の中の機微な子を、保護された形で全部置いた偽の置き場。
fn with_children() -> FakeOps {
    let mut ops = FakeOps::new().with_file(place().join(CONFIG_FILE_NAME), "hub_id = \"hub-a\"\n");
    let db = crate::store::DB_FILE_NAME;
    for name in [
        db.to_string(),
        format!("{db}-wal"),
        format!("{db}-shm"),
        crate::lock::LOCK_FILE_NAME.to_string(),
    ] {
        ops = ops.with_file(place().join(name), "");
    }
    for dir in [
        place().join(BACKUPS_DIR),
        place().join(BACKUPS_DIR).join(db),
        place().join(LOGS_DIR),
    ] {
        ops.dirs.insert(dir, Ok(Entry::dir()));
    }
    ops.with_file(
        place()
            .join(BACKUPS_DIR)
            .join(db)
            .join("pre-restore-1.sqlite3"),
        "",
    )
    .with_file(place().join(LOGS_DIR).join(SERVICE_LOG_FILE_NAME), "")
}

/// 偽の置き場の中の物（フォルダかファイル）を書き換える。
fn entry_mut<'a>(ops: &'a mut FakeOps, path: &Path) -> &'a mut Entry {
    if ops.dirs.contains_key(path) {
        ops.dirs.get_mut(path).unwrap().as_mut().unwrap()
    } else {
        ops.files.get_mut(path).unwrap().as_mut().unwrap()
    }
}

#[test]
fn protected_children_pass_and_every_one_is_checked_before_reading() {
    let ops = with_children();
    let config = load(&ops, &CliArgs::default()).unwrap();
    assert_eq!(config.hub_id.as_deref(), Some("hub-a"));
    let calls = ops.calls();
    let read_at = calls.iter().position(|c| c.starts_with("read")).unwrap();
    let db = crate::store::DB_FILE_NAME;
    for child in [
        place().join(db),
        place().join(format!("{db}-wal")),
        place().join(BACKUPS_DIR).join(db),
        place()
            .join(BACKUPS_DIR)
            .join(db)
            .join("pre-restore-1.sqlite3"),
        place().join(LOGS_DIR).join(SERVICE_LOG_FILE_NAME),
    ] {
        let at = calls
            .iter()
            .position(|c| c == &format!("child {}", child.display()))
            .unwrap_or_else(|| panic!("{} を確かめていない: {calls:?}", child.display()));
        assert!(at < read_at, "{}", child.display());
    }
}

#[test]
fn every_unprotected_sensitive_child_is_refused_without_reading_the_config() {
    let db = crate::store::DB_FILE_NAME;
    let targets = [
        place().join(db),
        place().join(format!("{db}-wal")),
        place().join(format!("{db}-shm")),
        place().join(crate::lock::LOCK_FILE_NAME),
        place().join(BACKUPS_DIR),
        place()
            .join(BACKUPS_DIR)
            .join(db)
            .join("pre-restore-1.sqlite3"),
        place().join(LOGS_DIR),
        place().join(LOGS_DIR).join(SERVICE_LOG_FILE_NAME),
    ];
    type ChildChange = fn(&mut Entry);
    let changes: [(&str, ChildChange); 5] = [
        ("利用者への許可", |e| {
            e.security.dacl.aces.as_mut().unwrap().push(allows(USERS))
        }),
        ("所有者が利用者", |e| {
            e.security.dacl.owner = ALICE.to_string()
        }),
        ("null DACL", |e| e.security.dacl.aces = None),
        ("reparse point", |e| e.security.is_reparse_point = true),
        ("本当のパスが違う", |e| {
            e.real = Some(PathBuf::from(r"C:\elsewhere"))
        }),
    ];
    for target in &targets {
        for (what, change) in &changes {
            let mut ops = with_children();
            change(entry_mut(&mut ops, target));
            let name = format!("{}（{what}）", target.display());
            let err = load(&ops, &CliArgs::default()).unwrap_err();
            match &err {
                PlaceError::UnprotectedChild { path, problems } => {
                    assert_eq!(path, target, "{name}");
                    assert!(!problems.is_empty(), "{name}");
                }
                other => panic!("{name}: {other:?}"),
            }
            assert!(
                !ops.calls().iter().any(|call| call.starts_with("read")),
                "{name}: 保護されていない子があるのに設定を読んだ"
            );
            let lines = err.lines();
            assert!(lines.iter().any(|l| l.starts_with("  - ")), "{name}");
            assert!(lines.iter().any(|l| l.contains(PREPARE_COMMAND)), "{name}");
        }
    }
    // ハードリンクのファイル（DB・ログ）も断る。
    for target in [
        place().join(db),
        place().join(LOGS_DIR).join(SERVICE_LOG_FILE_NAME),
    ] {
        let mut ops = with_children();
        entry_mut(&mut ops, &target).security.links = 2;
        match load(&ops, &CliArgs::default()).unwrap_err() {
            PlaceError::UnprotectedChild { problems, .. } => assert!(
                problems.contains(&Problem::Exposure(Exposure::HardLinked(2))),
                "{problems:?}"
            ),
            other => panic!("{other:?}"),
        }
    }
    // DB がフォルダ・logs がファイルなど、種類の違う物も断る。
    let mut ops = with_children();
    entry_mut(&mut ops, &place().join(db)).security.is_dir = true;
    assert!(matches!(
        load(&ops, &CliArgs::default()).unwrap_err(),
        PlaceError::UnprotectedChild { .. }
    ));
    let mut ops = with_children();
    entry_mut(&mut ops, &place().join(LOGS_DIR)).security.is_dir = false;
    assert!(matches!(
        load(&ops, &CliArgs::default()).unwrap_err(),
        PlaceError::UnprotectedChild { .. }
    ));
}

#[test]
fn a_readable_db_guides_the_password_change() {
    let mut ops = with_children();
    entry_mut(&mut ops, &place().join(crate::store::DB_FILE_NAME))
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
    assert!(lines.contains("パスワード"), "{lines}");
}

#[test]
fn the_children_of_a_data_dir_elsewhere_are_checked() {
    let conf_dir = root().join("conf");
    let data_dir = root().join("data");
    let conf = conf_dir.join("alarm.toml");
    let body = format!("data_dir = '{}'\n", data_dir.display());
    let mut ops = FakeOps::default().with_file(conf.clone(), &body);
    ops.dirs.insert(conf_dir, Ok(Entry::dir()));
    ops.dirs.insert(data_dir.clone(), Ok(Entry::dir()));
    let db = data_dir.join(crate::store::DB_FILE_NAME);
    let mut exposed = Entry::file("");
    exposed.security.dacl.owner = ALICE.to_string();
    ops.files.insert(db.clone(), Ok(exposed));
    let cli = CliArgs {
        config: Some(conf),
        data_dir: None,
    };
    let err = load_protected(&ops, &cli, no_program_data).unwrap_err();
    assert!(
        matches!(&err, PlaceError::UnprotectedChild { path, .. } if path == &db),
        "{err:?}"
    );
}

#[test]
fn a_child_that_cannot_be_opened_is_not_called_protected() {
    let db = place().join(crate::store::DB_FILE_NAME);
    for error in [
        OpenError::InUse,
        OpenError::Denied,
        OpenError::Other("x".into()),
    ] {
        let mut ops = with_children();
        ops.files.insert(db.clone(), Err(error.clone()));
        let err = load(&ops, &CliArgs::default()).unwrap_err();
        assert!(
            matches!(
                err,
                PlaceError::Unverifiable { .. } | PlaceError::AccessDenied { .. }
            ),
            "{error:?}: {err:?}"
        );
    }
}

#[test]
fn a_too_deep_tree_is_not_called_protected() {
    let mut ops = with_children();
    let mut dir = place().join(BACKUPS_DIR);
    for depth in 0..=MAX_TREE_DEPTH {
        dir = dir.join(format!("d{depth}"));
        ops.dirs.insert(dir.clone(), Ok(Entry::dir()));
    }
    let err = load(&ops, &CliArgs::default()).unwrap_err();
    assert!(matches!(err, PlaceError::Unverifiable { .. }), "{err:?}");
}

#[test]
fn check_place_checks_the_folder_the_config_and_the_children() {
    assert!(check_place(&with_children(), &place()).is_ok());
    // 設定ファイルは設定ファイルとして案内する。
    let mut ops = with_children();
    entry_mut(&mut ops, &place().join(CONFIG_FILE_NAME))
        .security
        .dacl
        .owner = ALICE.to_string();
    assert!(matches!(
        check_place(&ops, &place()).unwrap_err(),
        PlaceError::Unprotected { .. }
    ));
    // 既存のログが保護されていなければ断る（サービスが追記する前）。
    let mut ops = with_children();
    let log = place().join(LOGS_DIR).join(SERVICE_LOG_FILE_NAME);
    entry_mut(&mut ops, &log)
        .security
        .dacl
        .aces
        .as_mut()
        .unwrap()
        .push(allows(USERS));
    assert!(matches!(
        check_place(&ops, &place()).unwrap_err(),
        PlaceError::UnprotectedChild { path, .. } if path == log
    ));
    // 中身は読まない。
    assert!(!ops.calls().iter().any(|c| c.starts_with("read")));
}

mod tls;
