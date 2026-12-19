//! Windows 専用の表示窓。LAN の URL は一度も WebView に渡さない。
use super::{guard, LanClient, LanError, LanResponse};
use std::{
    sync::{mpsc, Arc, Mutex},
    time::Duration,
};
use tauri::{
    http::{Method, Response},
    plugin::{Builder, TauriPlugin},
    webview::{NewWindowResponse, PageLoadEvent, PermissionResponse},
    AppHandle, Manager, RunEvent, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder, Wry,
};

const STATUS: &str = "banto-kiosk-status";
const INTERNAL: &str = "https://kiosk-lan.localhost";
// 許可パスの文字集合に含まれない ! を使い、開始パス / も中継できるようにする。
const CHECKING: &str = "/!status";
const INTERVAL: Duration = Duration::from_secs(10);
// Wry の既定引数を引き継ぐ。ブラウザーによる先行接続も止めるため、
// ループバックを含めて解決不能なプロキシを指定し、名前解決も失敗させる。
// 内部 URI は Wry が処理し、許可した LAN 通信は Rust 側でのみ行う。
const BROWSER_ARGS: &str = concat!(
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection ",
    "--disable-background-networking --dns-prefetch-disable --disable-quic ",
    "--host-resolver-rules=\"MAP * ~NOTFOUND\" ",
    "--proxy-server=http://blocked.invalid:80 --proxy-bypass-list=<-loopback>"
);
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self'; font-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'; worker-src 'none'";
const HTML: &str = r#"<!doctype html><html lang="ja"><meta charset="utf-8"><title>接続確認</title>
<style>body{display:grid;place-items:center;height:100vh;margin:0;background:#142337;color:#fff;font:3vw sans-serif;text-align:center}</style>
<body><main><p>表示先を確認しています</p><small>接続できない場合は自動で再試行します</small></main></body></html>"#;

fn response(status: u16, mime: &str, body: Vec<u8>) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header("Content-Type", mime)
        .header("Cache-Control", "no-store")
        .header("Content-Security-Policy", CSP)
        .header("Referrer-Policy", "no-referrer")
        .header("X-Content-Type-Options", "nosniff")
        .header("X-DNS-Prefetch-Control", "off")
        .body(body)
        .expect("固定ヘッダーと HTTP 検証済みの Content-Type")
}

fn denied() -> Response<Vec<u8>> {
    response(403, "text/plain", Vec::new())
}

fn relay(result: Result<LanResponse, LanError>, api: bool) -> Result<Response<Vec<u8>>, LanError> {
    let reply = result?;
    match reply.status {
        200..=299 => {
            let mime = reply
                .content_type
                .as_deref()
                .unwrap_or("application/octet-stream");
            Ok(response(reply.status, mime, reply.body))
        }
        // API のエラー本文は HTML 等を含み得るため、状態だけをページへ返す。
        400..=599 if api => Ok(response(reply.status, "text/plain", Vec::new())),
        _ => Err(LanError::Transport),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum End {
    Failed(LanError),
    Closed,
}

struct Generation {
    label: String,
    end: mpsc::Sender<End>,
}
type Active = Arc<Mutex<Option<Generation>>>;

// 終了理由の確定と応答引き渡しを直列化。窓の破棄は通知を受けた見張り側で行う。
// その Destroyed 通知や古い世代の遅延応答では終了理由を上書きできない。
fn retire(active: &Active, label: &str, reason: End) {
    let mut live = active.lock().unwrap();
    if current(&live, label) {
        let old = live.take().unwrap();
        let _ = old.end.send(reason);
    }
}

fn current(active: &Option<Generation>, label: &str) -> bool {
    active.as_ref().is_some_and(|g| g.label == label)
}

/// 専用アプリで使う LAN 窓。設定側の窓と Tauri の操作権限を割り当てないこと。
pub fn init(client: LanClient) -> TauriPlugin<Wry> {
    let active = Active::default();
    let worker = active.clone();
    let watch = client.clone();
    let mut started = false;
    Builder::<Wry>::new("banto-kiosk-lan")
        .setup(|app, _| {
            if app.config().app.windows.iter().any(|w| w.create) {
                return Err("LAN 表示には起動時の窓がない専用アプリが必要です".into());
            }
            Ok(())
        })
        .register_asynchronous_uri_scheme_protocol("kiosk-lan", move |ctx, req, send| {
            let label = ctx.webview_label();
            let uri = req.uri();
            // Windows では Wry が https://kiosk-lan.localhost を元の URI に戻す。
            if req.method() != Method::GET
                || !req.body().is_empty()
                || uri.scheme_str() != Some("kiosk-lan")
                || uri.authority().map(|a| a.as_str()) != Some("localhost")
            {
                return send.respond(denied());
            }
            let path = uri.path_and_query().map_or("/", |p| p.as_str());
            if path == CHECKING && (label == STATUS || label.starts_with("banto-kiosk-lan-")) {
                return send.respond(response(
                    200,
                    "text/html; charset=utf-8",
                    HTML.as_bytes().to_vec(),
                ));
            }
            if !current(&active.lock().unwrap(), label) || client.config.target(path).is_err() {
                return send.respond(denied());
            }
            let label = label.to_owned();
            let active = active.clone();
            let client = client.clone();
            let path = path.to_owned();
            tauri::async_runtime::spawn(async move {
                match relay(client.get(&path).await, client.config.is_api(&path)) {
                    Ok(reply) => {
                        let live = active.lock().unwrap();
                        if current(&live, &label) {
                            return send.respond(reply);
                        }
                    }
                    Err(err) => {
                        eprintln!("banto-kiosk-window: LAN 本文・資産の取得失敗 ({err})");
                        retire(&active, &label, End::Failed(err));
                    }
                }
                send.respond(denied());
            });
        })
        .on_event(move |app, event| {
            if matches!(event, RunEvent::Ready) && !started {
                started = true;
                let app = app.clone();
                let active = worker.clone();
                let client = watch.clone();
                // プラグインのロック中に窓を作らない。
                let _ = std::thread::spawn(move || {
                    if let Err(stage) = run(&app, client, active) {
                        eprintln!("banto-kiosk-window: LAN 表示に失敗しました ({stage})");
                        app.exit(1);
                    }
                });
            }
        })
        .build()
}

struct Panel {
    window: WebviewWindow,
    navigation: Arc<Mutex<Option<Url>>>,
    _profile: tempfile::TempDir,
}

impl Drop for Panel {
    fn drop(&mut self) {
        if self
            .window
            .app_handle()
            .get_webview_window(self.window.label())
            .is_some()
        {
            let _ = self.window.hide();
            let _ = self.window.destroy();
        }
    }
}

fn open(app: &AppHandle, label: &str) -> Result<Panel, &'static str> {
    let profile = tempfile::tempdir().map_err(|_| "一時プロファイルの作成")?;
    let checking = Url::parse(&format!("{INTERNAL}{CHECKING}")).map_err(|_| "状態画面の準備")?;
    let navigation = Arc::new(Mutex::new(Some(checking.clone())));
    let allowed = navigation.clone();
    let (loaded, ready) = mpsc::channel();
    let window = WebviewWindowBuilder::new(app, label, WebviewUrl::External(checking.clone()))
        .visible(false)
        .fullscreen(true)
        .decorations(false)
        .incognito(true)
        .data_directory(profile.path().to_owned())
        .use_https_scheme(true)
        .additional_browser_args(BROWSER_ARGS)
        .devtools(false)
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .on_permission_request(|_, _| PermissionResponse::Deny)
        .on_download(|_, _| false)
        .on_navigation(move |url| {
            let mut permit = allowed.lock().unwrap();
            if permit.as_ref() != Some(url) {
                return false;
            }
            permit.take();
            true
        })
        .on_page_load(move |_, page| {
            if page.url() == &checking && matches!(page.event(), PageLoadEvent::Finished) {
                let _ = loaded.send(());
            }
        })
        .build()
        .map_err(|_| "専用窓の作成")?;
    let panel = Panel {
        window,
        navigation,
        _profile: profile,
    };
    ready
        .recv_timeout(INTERVAL)
        .map_err(|_| "内蔵画面の読み込み待ち")?;
    let (installed, result) = mpsc::channel();
    panel
        .window
        .with_webview(move |webview| {
            let _ = installed.send(guard::install(webview));
        })
        .map_err(|_| "WebView2 の取得")?;
    result
        .recv_timeout(INTERVAL)
        .map_err(|_| "WebView2 制限の設定待ち")?
        .map_err(|_| "WebView2 の制限の設定")?;
    Ok(panel)
}

async fn probe(client: &LanClient) -> Result<(), LanError> {
    client
        .get(client.start_path())
        .await
        .and_then(|reply| {
            if reply.status == 200 {
                Ok(())
            } else {
                Err(LanError::Transport)
            }
        })
        .inspect_err(|err| eprintln!("banto-kiosk-window: LAN 到達確認失敗 ({err})"))
}

fn watch(
    client: &LanClient,
    active: &Active,
    label: &str,
    events: mpsc::Receiver<End>,
) -> Result<End, &'static str> {
    let mut pending: Option<tauri::async_runtime::JoinHandle<()>> = None;
    loop {
        match events.recv_timeout(INTERVAL) {
            Ok(reason) => {
                if let Some(task) = pending {
                    task.abort();
                }
                return Ok(reason);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err("監視の切断"),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // 到達確認が遅くても失敗や手動終了の通知を受け続ける。同時に 1 件だけ。
                if pending
                    .as_ref()
                    .is_some_and(|task| !task.inner().is_finished())
                {
                    continue;
                }
                let client = client.clone();
                let active = active.clone();
                let label = label.to_owned();
                pending = Some(tauri::async_runtime::spawn(async move {
                    if !current(&active.lock().unwrap(), &label) {
                        return;
                    }
                    if let Err(err) = probe(&client).await {
                        retire(&active, &label, End::Failed(err));
                    }
                }));
            }
        }
    }
}

fn run(app: &AppHandle, client: LanClient, active: Active) -> Result<(), &'static str> {
    if !app.webview_windows().is_empty() {
        return Err("既存の窓を検出");
    }
    // 最後の窓の破棄でプロセスが終了しないよう、LAN を一切中継しない状態画面を残す。
    let status = open(app, STATUS)?;
    status.window.show().map_err(|_| "状態画面の表示")?;
    let start =
        Url::parse(&format!("{INTERNAL}{}", client.start_path())).map_err(|_| "開始画面の準備")?;
    for generation in 1_u64.. {
        if app.get_webview_window(STATUS).is_none() {
            break;
        }
        let reason = match tauri::async_runtime::block_on(probe(&client)) {
            Err(err) => err,
            Ok(()) => {
                let label = format!("banto-kiosk-lan-{generation}");
                let panel = open(app, &label)?;
                let (end, events) = mpsc::channel();
                *active.lock().unwrap() = Some(Generation {
                    label: label.clone(),
                    end,
                });
                let on_close = active.clone();
                let closing_label = label.clone();
                panel.window.on_window_event(move |event| {
                    if matches!(event, tauri::WindowEvent::Destroyed) {
                        retire(&on_close, &closing_label, End::Closed);
                    }
                });
                *panel.navigation.lock().unwrap() = Some(start.clone());
                panel.window.show().map_err(|_| "表示窓の表示")?;
                status.window.hide().map_err(|_| "状態画面の非表示")?;
                panel
                    .window
                    .navigate(start.clone())
                    .map_err(|_| "開始画面への遷移")?;
                match watch(&client, &active, &label, events)? {
                    End::Failed(err) => err,
                    End::Closed => {
                        // 隠れた状態画面だけがアプリを生かし続けないようにする。
                        app.exit(0);
                        return Ok(());
                    }
                }
            }
        };
        // 表示するのは固定文だけ。アドレス、要求、エラー応答を HTML に埋め込まない。
        let message = if reason == LanError::Tls {
            "証明書または TLS の確認に失敗しました"
        } else {
            "画面を取得できませんでした"
        };
        status
            .window
            .eval(format!(
                "document.querySelector('p').textContent='{message}'"
            ))
            .map_err(|_| "接続失敗理由の表示")?;
        status.window.show().map_err(|_| "状態画面の再表示")?;
        std::thread::sleep(INTERVAL);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_end_reason_wins_even_when_destroyed_and_probe_failure_race() {
        let active = Active::default();
        let (end, events) = mpsc::channel();
        *active.lock().unwrap() = Some(Generation {
            label: "first".into(),
            end,
        });
        retire(&active, "first", End::Failed(LanError::Tls));
        assert!(!current(&active.lock().unwrap(), "first"));
        retire(&active, "first", End::Closed);
        assert_eq!(events.try_recv().unwrap(), End::Failed(LanError::Tls));
        assert!(events.try_recv().is_err());

        let (end, events) = mpsc::channel();
        *active.lock().unwrap() = Some(Generation {
            label: "second".into(),
            end,
        });
        retire(&active, "first", End::Failed(LanError::Transport));
        assert!(current(&active.lock().unwrap(), "second"));
        retire(&active, "second", End::Closed);
        retire(&active, "second", End::Failed(LanError::Transport));
        assert_eq!(events.try_recv().unwrap(), End::Closed);
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn only_api_http_errors_keep_the_window_and_do_not_expose_the_server_body() {
        let reply = |status| {
            Ok(LanResponse {
                status,
                content_type: Some("text/html".into()),
                body: b"private".to_vec(),
            })
        };
        for status in [400, 401, 404, 429, 500, 503, 599] {
            let api = relay(reply(status), true).unwrap();
            assert_eq!(api.status().as_u16(), status);
            assert!(api.body().is_empty());
            assert_eq!(api.headers()["content-type"], "text/plain");
            assert_eq!(api.headers()["cache-control"], "no-store");
            assert!(relay(reply(status), false).is_err());
        }
        for api in [false, true] {
            assert_eq!(relay(reply(200), api).unwrap().body(), b"private");
            assert!(relay(reply(302), api).is_err());
            for error in [
                LanError::Tls,
                LanError::Transport,
                LanError::Redirect,
                LanError::TooLarge,
            ] {
                assert_eq!(relay(Err(error), api).unwrap_err(), error);
            }
        }
    }
}
