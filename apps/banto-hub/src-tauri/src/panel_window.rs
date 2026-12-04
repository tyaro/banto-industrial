//! #1281 PR1（2026-12-04）: Hub の見張りの窓を OS の別ウィンドウへ出す、パネルの窓のシェル側。
//!
//! 窓を作る・前に出す・閉じた知らせ（`banto://panel-closed`、メインの窓にだけ）・位置と大きさの
//! 記憶（パネルの id ごと）・メインの窓の Destroyed で一緒に閉じる、は banto の
//! `banto-tauri-panel`（ADR-0037、v10.3.0 の `Builder::url`・`on_window_created`）に任せる。
//! このモジュールが決めるのは、Hub のシェルに固有の次の 4 つ:
//!
//! - **窓の URL**（[`panel_url`]）: Hub の**今の** origin（Desktop はプロセス専用の HTTPS origin
//!   [`crate::shell_tls`]、Service は [`crate::service_tls::service_url`]）に `panel/{id}` を載せる。
//!   メインの窓の URL ではなくシェルの画面の状態（`AppState::view`）から決めるので、Fallback の窓
//!   （プレースホルダ）の間や origin の切り替えの途中は `Err` で、窓は作られない。
//! - **作った直後・最初の読み込みの前**（[`prepare_window`]、`on_window_created`）: Windows では
//!   (1) 証明書の pin（[`crate::service_tls::try_install_certificate_pin`]）と (2) ナビゲーションの
//!   制限（WebView2 の `NavigationStarting`、[`panel_navigation_allowed`]）を付ける。どちらかが
//!   付けられなければ `Err` を返し、plugin が窓を壊す（fail-closed。メインの窓の pin は従来どおり
//!   失敗をログに残すだけで、挙動は変えない）。
//!   - pin を付けるだけで、`ClearServerCertificateErrorActions` は呼ばない。WebView2 の許可の記憶は
//!     同じプロファイル（同じ環境）の webview すべてに効くので、パネルの窓を作るたびに消すと
//!     メインの窓の許可も消え、[`crate::service_tls::allowed_certificate`] も `None` に戻る
//!     （見張りの (c) が次に許すまで比べなくなる）。pin の入れ替わりは見張りの (c) がプロファイル
//!     ごと消し、古い文書はメインの navigate の前に下の [`close_panel_windows`] で閉じるので、
//!     パネルの窓の側で消す理由がない。
//!   - ナビゲーションの制限: Tauri の `on_navigation` は窓の builder にしか付けられず、plugin が
//!     builder を握っているので、作った後の窓の WebView2 に `NavigationStarting` のハンドラを足す。
//!     許すのは Hub の今の origin だけ（プレースホルダも許さない）。wry の既定のハンドラの後に
//!     走るので、断るときだけ `SetCancel(true)` し、許すときは何もしない（wry の判断を上書きしない）。
//!     ポップアップ（`window.open`・`target=_blank`）は wry の既定（`on_new_window` 未設定）で断られる。
//!   - 非 Windows は pin も制限も付けず `Ok`（メインの窓の pin も Windows だけ。非 Windows の
//!     Desktop は HTTP の origin で、Service の画面は無い）。
//! - **IPC は渡さない**: capability（静的な `capabilities/default.json`・実行時の
//!   [`crate::shell_tls`] の `desktop-shell`）の `windows` は `main` だけで、`panel-*` を足さない。
//!   パネルの窓の画面は IPC を使わない（閉じた知らせはメインの窓が受ける）。plugin のコマンド
//!   （`open`・`list`・`close`）を許すのはメインの窓だけ。
//! - **origin が変わる前に閉じる**（[`close_panel_windows`]）: メインの窓を navigate する箇所
//!   （`navigate_to_hub`・`navigate_to_placeholder`）は、その前にパネルの窓を `destroy` する。
//!   Desktop↔Service・Fallback・pin の更新（見張りの (c) の読み込み直し）で、古い origin・古い
//!   証明書の文書と接続（WebSocket を含む）をパネルの窓に残さない。plugin は Destroyed で
//!   `banto://panel-closed` をメインの窓へ出すが、メインの窓も navigate の途中なので届かないことが
//!   ある。そのときは新しい画面の `createPanelPopOut` の `connect()` が `list` で窓の無いパネルを
//!   dock に戻す。
//!
//! **メインの窓の × とアプリの終了（2026-12-04 オーナー決定）**: × はトレイへ隠すだけ
//! （`banto_desktop_tray::hide_to_tray_on_close`、窓は壊れない）で、このとき見張りの窓は**閉じない**。
//! アプリの終了（メインの窓の Destroyed）では plugin の既定（`close_with_main`）どおり一緒に閉じる。
//! 位置・大きさはパネルごとに覚える（plugin の既定、2026-11-26 オーナー決定）。

use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindow, Wry};

/// パネルの窓のラベルの接頭辞（plugin の既定と同じ。ラベルは `panel-<id>`）。
pub(crate) const PANEL_LABEL_PREFIX: &str = "panel-";

/// `run()` で登録する plugin。route は plugin の既定（`panel/{id}`）。
pub(crate) fn plugin() -> tauri::plugin::TauriPlugin<Wry> {
    banto_tauri_panel::Builder::new()
        .main_label(crate::MAIN_WINDOW_LABEL)
        .label_prefix(PANEL_LABEL_PREFIX)
        .url(|app: &AppHandle, _id: &str, route: &str| {
            panel_url(hub_origin(app).as_ref(), route).map(WebviewUrl::External)
        })
        .on_window_created(prepare_window)
        .build()
}

/// パネルの窓のラベルか（plugin が作る窓は `panel-<id>`。Hub のシェルは他にこの接頭辞の窓を
/// 作らない）。
pub(crate) fn is_panel_label(label: &str) -> bool {
    label.starts_with(PANEL_LABEL_PREFIX)
}

/// Hub の今の origin（シェルの画面の状態から）。Fallback の窓の間・Desktop の待ち受けが無いときは
/// `None`。ロックは**待つ**（ロックの毒は中身を使う）。plugin の `url(...)` の closure（async の
/// コマンドのスレッド）用。WebView2 の UI スレッドのハンドラからは
/// [`current_hub_origin_nonblocking`] を使う。
pub(crate) fn hub_origin(app: &AppHandle) -> Option<Url> {
    let state = app.try_state::<crate::AppState>()?;
    let view = state
        .view
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    origin_of_view(&view)
}

/// [`hub_origin`] の待たない版。UI スレッドのハンドラ（`NavigationStarting`）用。
///
/// lib.rs の `clear_certificate_allowances` の完了の callback（UI スレッド）は `view` のロックを
/// 持ったまま `navigate_to_hub` → [`close_panel_windows`] → `destroy()` へ進む。ハンドラが同じ
/// スレッドで再入のできない Mutex を待てばデッドロックし、別の経路でも UI スレッドが固まりうる。
/// そのためロックが取れなければ `None`（ナビゲーションを断る、fail-closed）。
pub(crate) fn current_hub_origin_nonblocking(app: &AppHandle) -> Option<Url> {
    let state = app.try_state::<crate::AppState>()?;
    let view = try_lock_ignoring_poison(&state.view)?;
    origin_of_view(&view)
}

/// 待たずにロックを取る（純関数）。取れなければ `None`、毒は中身を使う。
fn try_lock_ignoring_poison<T>(
    mutex: &std::sync::Mutex<T>,
) -> Option<std::sync::MutexGuard<'_, T>> {
    match mutex.try_lock() {
        Ok(guard) => Some(guard),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

fn origin_of_view(view: &crate::ShellView) -> Option<Url> {
    match view {
        crate::ShellView::Desktop => crate::shell_tls::transport()
            .ok()
            .and_then(|transport| Url::parse(&transport.url()).ok()),
        crate::ShellView::Service { .. } => Url::parse(&crate::service_tls::service_url()).ok(),
        crate::ShellView::Fallback(_) => None,
    }
}

/// パネルの窓の URL（純関数）: Hub の origin の path を `/` + `route` にし、query・fragment を消す。
/// origin が無い（Fallback の窓の間など）ときは `Err` で、plugin は窓を作らない。
pub(crate) fn panel_url(hub_origin: Option<&Url>, route: &str) -> Result<Url, String> {
    let origin = hub_origin
        .ok_or_else(|| "Hub の画面を出していないので、見張りの窓を開けません".to_string())?;
    let mut url = origin.clone();
    url.set_path(&format!("/{}", route.trim_start_matches('/')));
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

/// パネルの窓が `url` へ移ってよいか（純関数）: Hub の今の origin と scheme・host・port が同じで、
/// 資格情報を含まないときだけ（[`crate::shell_tls::is_origin`]）。origin が無ければ何も許さない。
pub(crate) fn panel_navigation_allowed(url: &Url, hub_origin: Option<&Url>) -> bool {
    hub_origin.is_some_and(|origin| crate::shell_tls::is_origin(url, origin))
}

/// `on_window_created`: 窓を作った直後・最初の読み込みの前（モジュール doc）。`Err` なら plugin が
/// 窓を壊し、`open` がその理由を返す。
fn prepare_window(window: &WebviewWindow) -> Result<(), String> {
    #[cfg(windows)]
    {
        crate::service_tls::try_install_certificate_pin(window)?;
        install_navigation_guard(window)?;
    }
    #[cfg(not(windows))]
    let _ = window;
    Ok(())
}

/// パネルの窓をすべて壊す（モジュール doc「origin が変わる前に閉じる」）。メインの窓を navigate
/// する前に呼ぶ。`destroy` は plugin の `close` と同じ（パネルの画面が拒めない）。
pub(crate) fn close_panel_windows(app: &AppHandle) {
    for (label, window) in app.webview_windows() {
        if !is_panel_label(&label) {
            continue;
        }
        if let Err(err) = window.destroy() {
            banto_hub_core::hub_log::log_err_line(&format!(
                "banto-hub-shell: 見張りの窓（{label}）を閉じられませんでした: {err}"
            ));
        }
    }
}

/// WebView2 の `NavigationStarting` に、Hub の今の origin 以外へのナビゲーションを断るハンドラを
/// 足す（モジュール doc）。UI スレッドで付け終えるのを待つ。
#[cfg(windows)]
fn install_navigation_guard(window: &WebviewWindow) -> Result<(), String> {
    let app = window.app_handle().clone();
    crate::service_tls::with_webview_blocking(window, move |webview| {
        // SAFETY: WebView2 の COM の呼び出し。`with_webview` は窓の UI スレッドで呼ぶ。
        unsafe { register_navigation_guard(webview, app) }
            .map_err(|err| format!("見張りの窓のナビゲーションの制限を付けられませんでした: {err}"))
    })
}

/// ハンドラの登録（COM）。トークンは捨てる（窓と同じ寿命で、外さない）。
#[cfg(windows)]
unsafe fn register_navigation_guard(
    webview: &tauri::webview::PlatformWebview,
    app: AppHandle,
) -> windows_core::Result<()> {
    use banto_hub_core::hub_log::log_err_line;
    use webview2_com::NavigationStartingEventHandler;
    use windows_core::PWSTR;

    let core = unsafe { webview.controller().CoreWebView2() }?;
    let handler = NavigationStartingEventHandler::create(Box::new(move |_sender, args| {
        let Some(args) = args else {
            return Ok(());
        };
        let mut uri = PWSTR::null();
        // SAFETY: WebView2 がこのイベントの間だけ有効な引数を渡す（UI スレッド）。
        let uri = match unsafe { args.Uri(&mut uri) } {
            Ok(()) => webview2_com::take_pwstr(uri),
            Err(_) => String::new(),
        };
        let allowed = Url::parse(&uri).is_ok_and(|url| {
            panel_navigation_allowed(&url, current_hub_origin_nonblocking(&app).as_ref())
        });
        if !allowed {
            log_err_line(&format!(
                "banto-hub-shell: 見張りの窓のナビゲーションを断りました: {uri}"
            ));
            // 断るときだけ書く（許すときに `false` を書くと、先に走った wry の判断を上書きする）。
            // SAFETY: 同上。
            if let Err(err) = unsafe { args.SetCancel(true) } {
                log_err_line(&format!(
                    "banto-hub-shell: 見張りの窓のナビゲーションを断れませんでした: {err}"
                ));
            }
        }
        Ok(())
    }));
    let mut token = 0i64;
    unsafe { core.add_NavigationStarting(&handler, &mut token) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn panel_labels_are_the_plugin_prefix_only() {
        assert!(is_panel_label("panel-watch"));
        assert!(is_panel_label("panel-"));
        for label in ["main", "Panel-watch", "xpanel-watch", "panel_watch", ""] {
            assert!(!is_panel_label(label), "{label}");
        }
        assert_ne!(
            crate::MAIN_WINDOW_LABEL,
            PANEL_LABEL_PREFIX,
            "plugin の validate はメインのラベルが接頭辞で始まると起動を止める"
        );
        assert!(!is_panel_label(crate::MAIN_WINDOW_LABEL));
    }

    #[test]
    fn nonblocking_lock_gives_up_while_held_and_survives_poison() {
        let m = std::sync::Mutex::new(1);
        {
            let _held = m.lock().unwrap();
            assert!(try_lock_ignoring_poison(&m).is_none());
        }
        assert_eq!(*try_lock_ignoring_poison(&m).unwrap(), 1);
        let _ = std::thread::scope(|s| {
            s.spawn(|| {
                let _g = m.lock().unwrap();
                panic!("poison");
            })
            .join()
        });
        assert_eq!(*try_lock_ignoring_poison(&m).unwrap(), 1);
    }

    #[test]
    fn panel_url_puts_the_route_on_the_hub_origin_and_drops_query_and_fragment() {
        for (origin, expected) in [
            (
                "https://127.0.0.1:49152/",
                "https://127.0.0.1:49152/panel/watch",
            ),
            (
                "https://127.0.0.1:8723/tags?focus=1#x",
                "https://127.0.0.1:8723/panel/watch",
            ),
            (
                "http://127.0.0.1:50000/",
                "http://127.0.0.1:50000/panel/watch",
            ),
        ] {
            assert_eq!(
                panel_url(Some(&url(origin)), "panel/watch")
                    .unwrap()
                    .as_str(),
                expected
            );
            assert_eq!(
                panel_url(Some(&url(origin)), "/panel/watch")
                    .unwrap()
                    .as_str(),
                expected
            );
        }
    }

    #[test]
    fn no_hub_origin_opens_no_panel_window() {
        assert!(panel_url(None, "panel/watch").is_err());
    }

    #[test]
    fn navigation_is_allowed_only_on_the_current_hub_origin() {
        let desktop = url("https://127.0.0.1:49152/");
        assert!(panel_navigation_allowed(
            &url("https://127.0.0.1:49152/panel/watch"),
            Some(&desktop)
        ));
        assert!(panel_navigation_allowed(
            &url("https://127.0.0.1:49152/login?next=/panel/watch"),
            Some(&desktop)
        ));
        for target in [
            "https://127.0.0.1:8723/panel/watch",
            "http://127.0.0.1:49152/panel/watch",
            "https://localhost:49152/panel/watch",
            "https://user@127.0.0.1:49152/panel/watch",
            "tauri://localhost/",
            "http://tauri.localhost/",
            "about:blank",
            "data:text/html,<script>alert(1)</script>",
            "https://example.com/",
        ] {
            assert!(
                !panel_navigation_allowed(&url(target), Some(&desktop)),
                "{target}"
            );
        }
        // Fallback の窓の間（origin が無い）は何も許さない。
        assert!(!panel_navigation_allowed(
            &url("https://127.0.0.1:49152/panel/watch"),
            None
        ));
    }
}
