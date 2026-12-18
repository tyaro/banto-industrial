use super::*;

fn key(kind: &str, period: &str) -> FinalKey {
    FinalKey {
        report_id: 42,
        kind: kind.into(),
        period: period.into(),
    }
}

#[test]
fn names_are_single_components_and_disambiguate_reports_and_revisions() {
    let month = key("monthly", "2026-02");
    let year = key("yearly", "2026");
    assert_eq!(
        Target::new(&month, 1, "温度", false).unwrap().relative(),
        "reports/monthly/2026/温度_202602.xlsx"
    );
    assert_eq!(
        Target::new(&year, 2, "温度", true).unwrap().relative(),
        "reports/yearly/2026/温度_42_FY2026_r2.xlsx"
    );
    for name in [
        "../..",
        r"C:\bad\path:?",
        "con.test",
        "NUL.txt",
        "x\n\0",
        &"あ".repeat(200),
    ] {
        let target = Target::new(&year, 1, name, false).unwrap();
        assert!(is_plain_child_name(&target.file));
        assert!(target.file.len() < 256);
        assert_eq!(target.relative().split('/').count(), 4);
    }
    assert!(Target::new(&key("yearly", "../bad"), 1, "x", false).is_err());
    assert!(Target::new(&key("../bad", "2026"), 1, "x", false).is_err());
}

#[test]
fn managed_publish_never_replaces_and_cleans_up_on_failure() {
    use banto_safe_root::{open_root, Mode, RootSpec};
    let base = crate::test_support::TempDir::new();
    #[cfg(windows)]
    let (mode, owners) = (
        Mode::Guarded,
        vec![banto_safe_root::acl::current_user_sid().unwrap()],
    );
    #[cfg(not(windows))]
    let (mode, owners) = (Mode::Plain, Vec::new());
    let root = open_root(&RootSpec {
        expected: base.path().to_owned(),
        known: Default::default(),
        owners,
        create_access: None,
        create: false,
        mode,
    })
    .unwrap();
    let dir = root.as_dir().ensure_child_dir("data", None).unwrap();
    let place = DataPlace::Managed {
        dir: Arc::new(dir),
        expected: None,
    };
    let target = Target::new(&key("daily", "2026-12-01"), 1, "日報", false).unwrap();
    target.save(&place, b"first").unwrap();
    assert!(target.save(&place, b"second").is_err());
    let file = base.path().join("data").join(target.relative());
    assert_eq!(std::fs::read(&file).unwrap(), b"first");
    assert_eq!(
        std::fs::read_dir(file.parent().unwrap()).unwrap().count(),
        1
    );
}
