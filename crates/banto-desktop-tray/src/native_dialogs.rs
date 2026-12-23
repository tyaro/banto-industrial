//! `tauri-plugin-dialog` を、画面の `window.confirm`・`window.alert` を壊さずに
//! 登録する（#1628 の受入、2026-12-23）。
//!
//! このプラグインは、登録しただけですべての窓に init script を入れ、
//! `window.confirm` を **Promise を返す関数**に差し替える（`init-iife.js`）。画面の
//! コードは同期の `if (!window.confirm(...)) return;` なので、Promise が常に真になり、
//! 削除・API キーの失効・未保存の破棄などが**確認なしで実行される**。ブラウザで開いた
//! 画面では起きないので、E2E では見つからない。アプリが使うのは Rust 側の
//! `DialogExt` だけで、JS 側の差し替えは要らない。
//!
//! そこで [`register_dialog`] が、本来の関数に固定するプラグイン（`native_dialogs.js`）を
//! 先に、`tauri-plugin-dialog` を後に登録する。アプリは `tauri_plugin_dialog` の `init` を
//! 直接呼ばない（両アプリの試験 `dialog_plugin_is_registered_only_through_register_dialog`
//! が確かめる）。
//!
//! # 順の根拠
//!
//! Tauri は登録の順に並べたプラグインの init script を、その順で webview に渡す
//! （`PluginStore::register`・`PluginStore::initialization_script`、`manager/webview.rs` の
//! `prepare_pending_webview`）。wry もその順で 1 本ずつ登録する。順を間違えた場合は
//! `confirm` が常に `false` を返す（確認なしで進むことはない）。
//!
//! # 効く範囲
//!
//! init script はアプリのすべての窓（別オリジンの画面を開く窓、後から作る窓を含む）に
//! 入る。Windows の WebView2 は iframe にも入れるので、固定する側は全フレームを指定する。
//!
//! macOS の wry 0.57 は `confirm`・`alert` の窓の処理（`WKUIDelegate`）を持たないので、
//! 本来の `confirm` は窓を出さずに `false` を返す見込み（未確認。確認の要る操作が
//! できなくなるが、確認なしで進むことはない）。

use tauri::plugin::TauriPlugin;
use tauri::{Builder, Runtime};

/// `tauri-plugin-dialog` を登録する。画面の `window.confirm`・`window.alert` は WebView の
/// 本来のもののまま（モジュールの doc）。
pub fn register_dialog<R: Runtime>(builder: Builder<R>) -> Builder<R> {
    dialog_plugins()
        .into_iter()
        .fold(builder, |builder, plugin| builder.plugin(plugin))
}

/// 登録する順のプラグイン。固定する側が必ず先。
fn dialog_plugins<R: Runtime>() -> [TauriPlugin<R>; 2] {
    [
        tauri::plugin::Builder::new("banto-native-dialogs")
            .js_init_script_on_all_frames(include_str!("native_dialogs.js"))
            .build(),
        tauri_plugin_dialog::init(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};
    use tauri::plugin::Plugin;

    /// 登録する順の init script（実物。Tauri と同じ形に包む）。
    fn scripts() -> Vec<String> {
        dialog_plugins::<tauri::Wry>()
            .iter()
            .filter_map(|plugin| plugin.initialization_script_2())
            .map(|script| format!("(function () {{ {} }})();", script.script))
            .collect()
    }

    /// 偽の `window` の中で `scripts` を順に走らせ、`probe` の値を文字列で返す。
    /// 本来の `confirm` は、`answer` を返し、聞かれた文言を `asked` に残す関数で代える。
    fn eval(scripts: &[String], probe: &str) -> String {
        let harness = format!(
            r#"
const vm = require('node:vm');
const window = {{ console: {{ error() {{}} }}, asked: [], answer: true, invoked: 0 }};
window.window = window;
// bind した関数は、本来の関数と同じく toString が [native code] になる。
window.confirm = ((m) => (window.asked.push(m), window.answer)).bind(null);
window.alert = ((m) => void window.asked.push(m)).bind(null);
window.__TAURI_INTERNALS__ = {{ invoke: async () => (window.invoked++, 'Cancel') }};
vm.createContext(window);
for (const script of {scripts}) vm.runInContext(script, window);
process.stdout.write(String(vm.runInContext({probe}, window)));
"#,
            scripts = serde_json::to_string(scripts).unwrap(),
            probe = serde_json::to_string(probe).unwrap(),
        );
        let mut node = Command::new("node")
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("この試験には node が要る（画面のビルドと同じもの）");
        node.stdin
            .take()
            .unwrap()
            .write_all(harness.as_bytes())
            .unwrap();
        let output = node.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    #[test]
    fn pin_comes_before_the_dialog_plugin() {
        let plugins = dialog_plugins::<tauri::Wry>();
        assert_eq!(
            plugins.each_ref().map(|plugin| plugin.name()),
            ["banto-native-dialogs", "dialog"]
        );
        let pin = plugins[0].initialization_script_2().unwrap();
        assert!(!pin.for_main_frame_only, "iframe にも入れる");
    }

    #[test]
    fn confirm_stays_synchronous_with_the_real_plugin_script() {
        let probe = "answer = false; const no = window.confirm('a'); \
                     answer = true; const yes = confirm('b'); \
                     alert('c'); window.alert('d'); \
                     JSON.stringify([no, yes, asked, invoked])";
        assert_eq!(
            eval(&scripts(), probe),
            r#"[false,true,["a","b","c","d"],0]"#
        );
    }

    /// 前提の確認: 固定しなければ、プラグインの実物が Promise を返す `confirm` に
    /// 差し替える。ここが落ちたら、プラグインの側が変わって固定が要らなくなった
    /// 可能性がある。
    #[test]
    fn the_dialog_plugin_alone_replaces_confirm() {
        assert_eq!(
            eval(
                &scripts()[1..],
                "Object.prototype.toString.call(confirm('a'))"
            ),
            "[object Promise]"
        );
    }

    #[test]
    fn wrong_order_refuses_instead_of_going_ahead() {
        let mut reversed = scripts();
        reversed.reverse();
        assert_eq!(
            eval(&reversed, "JSON.stringify([window.confirm('a'), asked])"),
            "[false,[]]"
        );
    }

    #[test]
    fn running_the_pin_twice_is_harmless() {
        let mut twice = scripts();
        twice.extend(scripts());
        assert_eq!(
            eval(&twice, "JSON.stringify([confirm('a'), asked])"),
            r#"[true,["a"]]"#
        );
    }
}
