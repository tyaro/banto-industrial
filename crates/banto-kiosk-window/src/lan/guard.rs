//! WebView2 専用窓の追加制限。Wry 側でも作成時から新規窓・遷移を拒否し、
//! この登録がすべて成功するまでは内蔵画面しか読み込まない。
use tauri::webview::PlatformWebview;
use webview2_com::{
    take_pwstr, DownloadStartingEventHandler, LaunchingExternalUriSchemeEventHandler,
    Microsoft::Web::WebView2::Win32::{
        ICoreWebView2Controller4, ICoreWebView2Settings6, ICoreWebView2_22,
        COREWEBVIEW2_PERMISSION_STATE_DENY, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
        COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
    },
    NavigationStartingEventHandler, NewWindowRequestedEventHandler,
    PermissionRequestedEventHandler, WebResourceRequestedEventHandler,
};
use windows_core::{w, Error, Interface, PWSTR};

pub(super) fn install(webview: PlatformWebview) -> Result<(), ()> {
    configure(webview).map_err(|_| ())
}

// WebView2 がシリアライズした絶対 URI。末尾の / で authority の境界を固定する。
// 許可パスと読み取りメソッドの確認は Wry の専用ハンドラーで別に行う。
fn internal(uri: &str) -> bool {
    uri.starts_with("https://kiosk-lan.localhost/")
}

fn configure(webview: PlatformWebview) -> windows_core::Result<()> {
    // SAFETY: with_webview の UI スレッド上だけで COM を操作する。各リスナーは
    // WebView2 が窓の寿命まで保持し、解除用トークンや窓への強参照を捕捉しない。
    unsafe {
        let controller = webview.controller().cast::<ICoreWebView2Controller4>()?;
        controller.SetAllowExternalDrop(false)?;
        let view = controller.CoreWebView2()?.cast::<ICoreWebView2_22>()?;
        let settings = view.Settings()?.cast::<ICoreWebView2Settings6>()?;
        settings.SetIsWebMessageEnabled(false)?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetAreDevToolsEnabled(false)?;
        settings.SetAreDefaultContextMenusEnabled(false)?;
        settings.SetAreBrowserAcceleratorKeysEnabled(false)?;
        settings.SetAreDefaultScriptDialogsEnabled(false)?;
        settings.SetIsBuiltInErrorPageEnabled(false)?;
        settings.SetIsPasswordAutosaveEnabled(false)?;
        settings.SetIsGeneralAutofillEnabled(false)?;
        settings.SetIsSwipeNavigationEnabled(false)?;

        let mut token = 0;
        view.add_LaunchingExternalUriScheme(
            &LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, args| {
                args.ok_or_else(Error::empty)?.SetCancel(true)
            })),
            &mut token,
        )?;
        view.add_FrameNavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(|_, args| {
                args.ok_or_else(Error::empty)?.SetCancel(true)
            })),
            &mut token,
        )?;
        view.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(|_, args| {
                args.ok_or_else(Error::empty)?.SetHandled(true)
            })),
            &mut token,
        )?;
        view.add_DownloadStarting(
            &DownloadStartingEventHandler::create(Box::new(|_, args| {
                let args = args.ok_or_else(Error::empty)?;
                args.SetCancel(true)?;
                args.SetHandled(true)
            })),
            &mut token,
        )?;
        view.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(|_, args| {
                args.ok_or_else(Error::empty)?
                    .SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)
            })),
            &mut token,
        )?;
        view.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(|_, args| {
                let args = args.ok_or_else(Error::empty)?;
                let mut uri = PWSTR::null();
                if args.Uri(&mut uri).is_err() || !internal(&take_pwstr(uri)) {
                    args.SetCancel(true)?;
                }
                Ok(())
            })),
            &mut token,
        )?;

        // 旧 API への切替はしない。フレームや worker 由来の要求も対象にする。
        view.AddWebResourceRequestedFilterWithRequestSourceKinds(
            w!("*"),
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
            COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
        )?;
        let denied = webview.environment().CreateWebResourceResponse(
            None,
            403,
            w!("Forbidden"),
            w!("Cache-Control: no-store\r\nContent-Security-Policy: default-src 'none'\r\n"),
        )?;
        view.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let args = args.ok_or_else(Error::empty)?;
                let mut uri = PWSTR::null();
                if args.Request().and_then(|req| req.Uri(&mut uri)).is_err()
                    || !internal(&take_pwstr(uri))
                {
                    args.SetResponse(&denied)?;
                }
                // 内部要求には先に Wry が設定した応答・非同期の保留をそのまま使う。
                Ok(())
            })),
            &mut token,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::internal;

    #[test]
    fn only_the_internal_https_authority_is_eligible_for_protocol_handling() {
        assert!(internal("https://kiosk-lan.localhost/!status"));
        assert!(internal("https://kiosk-lan.localhost/assets/view.js?v=1"));
        for uri in [
            "http://kiosk-lan.localhost/",
            "https://kiosk-lan.localhost.example/",
            "https://kiosk-lan.localhost@example.org/",
            "https://kiosk-lan.localhost:9443/",
            "https://ipc.localhost/",
            "kiosk-lan://localhost/",
            "file:///C:/",
            "mailto:example@example.org",
        ] {
            assert!(!internal(uri), "{uri}");
        }
    }
}
