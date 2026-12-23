fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        // 単体試験は tauri-build を通らない。`tauri-plugin-dialog` の実物を試験の中で
        // 作ると TaskDialogIndirect を取り込むので、Common Controls v6 を指定する
        // （無いと STATUS_ENTRYPOINT_NOT_FOUND で試験が起動しない）。リンクの引数は
        // この crate の試験にだけ効き、依存する側のアプリには伝わらない。
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
        );
    }
}
