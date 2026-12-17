//! 試験の補助（`test-support` feature、または この crate の試験で公開）。握ったフォルダの試験は
//! 握り方ごとに回すので、その一覧と、`root\data` を握る関数をここに置く。呼ぶ側（chronogazer-core）の
//! 収集の試験も使う。製品のビルドでは有効にしない（`Cargo.toml` の `test-support`）。

use banto_safe_root::{open_root, ManagedDir, ManagedSpec, Mode, RootSpec, SafeRoot};
use std::path::Path;
use std::sync::Arc;

/// 試す握り方（Plain はどの OS でも、Windows は Guarded も）。
pub fn modes() -> Vec<Mode> {
    let mut modes = vec![Mode::Plain];
    if cfg!(windows) {
        modes.push(Mode::Guarded);
    }
    modes
}

/// `parent` の下の `root\data` を `mode` で握る（無ければ作る）。返す [`SafeRoot`] は握りを
/// 保つために持ち続ける。`data` は `parent.join("root").join("data")`。
pub fn held_data(parent: &Path, mode: Mode) -> (SafeRoot, Arc<ManagedDir>) {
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
