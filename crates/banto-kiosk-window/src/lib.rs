//! `banto-kiosk-window`（#1333）: 現場のパネル PC で常時表示する窓の部品。
//!
//! 派生アプリ（temp-scada など）は「Windows サービスとして常駐するサーバー」と
//! 「同じ PC で画面を全画面表示する Tauri の窓」の組み合わせになる。OS のキオスク
//! （割り当てアクセス・Edge `--kiosk`）で足りない分を、この crate が Tauri 2 の
//! プラグインとして足す（オーナー判断 2026-11-26。banto には入れない）。
//! ChronoGazer の「キオスク」は viewer のセッションの扱いで、これとは別物。
//!
//! # 持つもの
//!
//! - **設定** [`KioskConfig`]: 表示する URL（**ループバックの http/https だけ**。
//!   `127.0.0.1`・`::1`・`localhost` 以外は構築時に [`KioskError::NotLoopback`]）・
//!   窓の題・見張りの間隔・無操作で全画面へ戻るまでの時間・到達の確認（probe）。
//! - **接続の見張りと自動の再表示**: 周期で probe し、届かなければ内蔵の
//!   「サーバーに接続できません。自動で再接続します」の画面（独自の URI scheme
//!   `kiosk-offline`。外部の資産に頼らない）を出し、届くようになったら設定の URL へ
//!   戻す（操作なし）。1 回だけの失敗では切り替えない（連続 [`OFFLINE_AFTER`] 回）。
//!   状態遷移は純関数 [`decide`]。
//! - **全画面の出入り**: 起動時は全画面・装飾なし。[`KioskHandle`] の
//!   `leave_fullscreen` / `enter_fullscreen` / `is_fullscreen`。**抜けてよいかの判断は
//!   アプリ**（例: 管理者のログインを確かめたアプリの command が `leave_fullscreen`
//!   を呼ぶ）で、この crate は呼ばれたら抜ける。全画面でない間は OS の最終入力
//!   時刻（Windows の `GetLastInputInfo`）で無操作を測り、設定の時間を超えたら全画面へ
//!   戻す（[`should_return_to_fullscreen`]）。他 OS は無操作を測れないので戻さない。
//! - **単一起動** [`single_instance`]（`banto-instance-lock` の名前付き mutex）。
//! - **自動起動** [`register_autostart`] ほか（HKCU の Run。Windows だけ）。
//!
//! # 持たないもの
//!
//! - **窓が落ちたときの再起動**: OS のタスク（失敗時の再実行）・サービスに任せる。
//!   ここでは監視しない。
//! - アイコンなど窓の見た目: アプリの `tauri.conf.json` に書く。設定の
//!   [`KioskConfig::with_window_label`] のラベルの窓が既にあればそれを使い（URL・
//!   全画面だけこの crate が操作する）、無ければ題つきで作る。窓は
//!   `RunEvent::Ready`（設定の窓が作られた後）を合図に探す。プラグインの setup は
//!   設定の窓より先に走るので、そこで作ると設定の同名の窓とぶつかる。ただし Ready の
//!   コールバックの中では作らない（tauri はプラグインの置き場のロックを持ったまま
//!   呼ぶので、窓の作成が同じロックを取り直して止まる）。コールバックは見張りの
//!   スレッドを起こすだけで戻り、窓の取得か作成・全画面・最初の頁はそのスレッドで
//!   行う（作成はメインループへ依頼して待つ）。設定の窓の有無で経路は分けない。
//! - 管理者の認証・「抜けてよいか」の判断。
//!
//! # 確かめていない点（PR の受入）
//!
//! - 実際の窓の生成は単体の試験にできない。派生アプリで、**`tauri.conf.json` に
//!   設定のラベルの窓がある場合**と**無い場合（この crate が作る）**のそれぞれで、
//!   起動にタイムアウト（例: 30 秒）をつけて、止まらずに全画面のオフラインの頁 →
//!   設定の URL へ進むことを確かめる。
//!
//! # 使い方
//!
//! ```no_run
//! use banto_kiosk_window::{init, KioskConfig};
//!
//! fn run(context: tauri::Context) {
//!     let config = KioskConfig::new("http://127.0.0.1:8080/").unwrap();
//!     tauri::Builder::default()
//!         .plugin(init(config))
//!         .run(context)
//!         .unwrap();
//! }
//!
//! // アプリの command の中（管理者の確認の後）:
//! //   app.state::<KioskHandle>().leave_fullscreen()?;
//! ```
//!
//! 2 つ目の起動を断るには、`main` の最初に [`single_instance`] を呼び、`None` なら
//! 終わる（既存の窓を前に出したいアプリは `tauri-plugin-single-instance` を併用）。
//!
//! # probe の既定
//!
//! http は TCP 接続 + `HTTP/` で始まる応答（状態コードは問わない）、https は **TCP
//! の接続だけ**（自己署名の証明書を検証せずに握手するには TLS の依存と「検証しない」
//! 設定が要るため）。詳しくは [`default_probe`]。

mod autostart;
mod decide;
pub mod lan;
mod probe;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tauri::plugin::{Builder, TauriPlugin};
use tauri::{AppHandle, Manager, RunEvent, Runtime, Url, WebviewUrl, WebviewWindowBuilder, Wry};

pub use autostart::{
    autostart_command_line, autostart_registered, quote_arg, register_autostart,
    unregister_autostart,
};
pub use banto_instance_lock::InstanceLockGuard;
pub use decide::{
    decide, should_return_to_fullscreen, step, Action, Shown, WatchState, OFFLINE_AFTER,
};
pub use probe::{default_probe, idle_time};

/// プラグインの名前。
pub const PLUGIN_NAME: &str = "banto-kiosk-window";
/// 内蔵の「接続できません」の画面の URI scheme。
pub const OFFLINE_SCHEME: &str = "kiosk-offline";

const OFFLINE_HTML: &str = include_str!("offline.html");

/// この crate の誤り。
#[derive(Debug, thiserror::Error)]
pub enum KioskError {
    #[error("URL を解釈できません: {0}")]
    InvalidUrl(String),
    #[error("http・https 以外の URL は使えません: {0}")]
    UnsupportedScheme(String),
    #[error("ループバック（127.0.0.1・::1・localhost）以外は使えません: {0}")]
    NotLoopback(String),
    #[error("名前が不正です: {0:?}")]
    InvalidName(String),
    #[error("この OS では対応していません")]
    Unsupported,
    #[error("窓の操作に失敗しました: {0}")]
    Window(String),
    #[error("{0}")]
    Io(String),
}

/// 到達の確認。`true` なら届いている。別スレッドから呼ばれ、ブロックしてよい
/// （1 回あたり数秒以内に返すこと）。
pub type Probe = Arc<dyn Fn(&Url) -> bool + Send + Sync>;

/// キオスクの窓の設定。
#[derive(Clone)]
pub struct KioskConfig {
    url: Url,
    title: String,
    window_label: String,
    watch_interval: Duration,
    idle_return: Option<Duration>,
    probe: Probe,
}

impl std::fmt::Debug for KioskConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KioskConfig")
            .field("url", &self.url.as_str())
            .field("title", &self.title)
            .field("window_label", &self.window_label)
            .field("watch_interval", &self.watch_interval)
            .field("idle_return", &self.idle_return)
            .finish_non_exhaustive()
    }
}

/// 既定の見張りの間隔。
pub const DEFAULT_WATCH_INTERVAL: Duration = Duration::from_secs(2);
/// 既定の、無操作で全画面へ戻るまでの時間。
pub const DEFAULT_IDLE_RETURN: Duration = Duration::from_secs(5 * 60);

/// URL が「ループバックの http/https」かを確かめて解釈する（純関数）。
pub fn parse_loopback_url(raw: &str) -> Result<Url, KioskError> {
    let url: Url = raw
        .parse()
        .map_err(|e| KioskError::InvalidUrl(format!("{raw} ({e})")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(KioskError::UnsupportedScheme(raw.to_string()));
    }
    match url.host_str() {
        Some("127.0.0.1" | "[::1]" | "localhost") => Ok(url),
        _ => Err(KioskError::NotLoopback(raw.to_string())),
    }
}

impl KioskConfig {
    /// 表示する URL（ループバックの http/https だけ）で作る。
    pub fn new(url: &str) -> Result<Self, KioskError> {
        Ok(Self {
            url: parse_loopback_url(url)?,
            title: "banto".to_string(),
            window_label: "main".to_string(),
            watch_interval: DEFAULT_WATCH_INTERVAL,
            idle_return: Some(DEFAULT_IDLE_RETURN),
            probe: Arc::new(default_probe),
        })
    }

    /// 窓の題（窓をこの crate が作るときだけ使う）。
    #[must_use]
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// 使う（無ければ作る）窓のラベル。既定は `main`。
    #[must_use]
    pub fn with_window_label(mut self, label: impl Into<String>) -> Self {
        self.window_label = label.into();
        self
    }

    /// 見張りの間隔（100ms 未満は 100ms にする）。
    #[must_use]
    pub fn with_watch_interval(mut self, interval: Duration) -> Self {
        self.watch_interval = interval.max(Duration::from_millis(100));
        self
    }

    /// 全画面でない間、無操作がこの時間を超えたら全画面へ戻す。`None` で戻さない。
    #[must_use]
    pub fn with_idle_return(mut self, idle_return: Option<Duration>) -> Self {
        self.idle_return = idle_return;
        self
    }

    /// 到達の確認を差し替える。
    #[must_use]
    pub fn with_probe(mut self, probe: impl Fn(&Url) -> bool + Send + Sync + 'static) -> Self {
        self.probe = Arc::new(probe);
        self
    }

    pub fn url(&self) -> &Url {
        &self.url
    }
}

/// 全画面の出入りの口。`app.state::<KioskHandle>()` で取れる。
pub struct KioskHandle<R: Runtime = Wry> {
    app: AppHandle<R>,
    label: String,
    fullscreen: Arc<AtomicBool>,
}

impl<R: Runtime> Clone for KioskHandle<R> {
    fn clone(&self) -> Self {
        Self {
            app: self.app.clone(),
            label: self.label.clone(),
            fullscreen: self.fullscreen.clone(),
        }
    }
}

impl<R: Runtime> KioskHandle<R> {
    fn window(&self) -> Result<tauri::WebviewWindow<R>, KioskError> {
        self.app
            .get_webview_window(&self.label)
            .ok_or_else(|| KioskError::Window(format!("窓 {} がありません", self.label)))
    }

    /// 全画面を抜ける（装飾を戻す）。**抜けてよいかの確認はアプリの責任**。
    pub fn leave_fullscreen(&self) -> Result<(), KioskError> {
        let w = self.window()?;
        w.set_fullscreen(false)
            .and_then(|()| w.set_decorations(true))
            .map_err(|e| KioskError::Window(e.to_string()))?;
        self.fullscreen.store(false, Ordering::SeqCst);
        Ok(())
    }

    /// 全画面に入る（装飾なし）。
    pub fn enter_fullscreen(&self) -> Result<(), KioskError> {
        let w = self.window()?;
        w.set_decorations(false)
            .and_then(|()| w.set_fullscreen(true))
            .map_err(|e| KioskError::Window(e.to_string()))?;
        self.fullscreen.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// いま全画面か（この crate が出入りさせた状態）。
    pub fn is_fullscreen(&self) -> bool {
        self.fullscreen.load(Ordering::SeqCst)
    }
}

/// 単一起動。`main` の最初に呼び、`Ok(None)` なら既に起動しているので終わる。
/// 返したガードは終了まで持つ（drop で解放）。
pub fn single_instance(
    mutex_name: &str,
    lock_file: &std::path::Path,
) -> Result<Option<InstanceLockGuard>, KioskError> {
    match banto_instance_lock::try_acquire(mutex_name, lock_file, "kiosk-window") {
        Ok(g) => Ok(Some(g)),
        Err(banto_instance_lock::InstanceLockError::AlreadyHeld { .. }) => Ok(None),
        Err(banto_instance_lock::InstanceLockError::Io(e)) => Err(KioskError::Io(e.to_string())),
    }
}

fn offline_url(checking: bool) -> Url {
    let base = if cfg!(windows) {
        format!("http://{OFFLINE_SCHEME}.localhost/")
    } else {
        format!("{OFFLINE_SCHEME}://localhost/")
    };
    let q = if checking { "?checking" } else { "" };
    format!("{base}{q}").parse().expect("固定の URL")
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

/// プラグインを作る。`tauri::Builder::default().plugin(init(config))`。
pub fn init<R: Runtime>(config: KioskConfig) -> TauriPlugin<R> {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_on_exit = stop.clone();
    let config = Arc::new(config);
    let config_on_event = config.clone();
    let started = Arc::new(AtomicBool::new(false));
    Builder::<R>::new(PLUGIN_NAME)
        .register_uri_scheme_protocol(OFFLINE_SCHEME, |_ctx, _req| {
            tauri::http::Response::builder()
                .header("Content-Type", "text/html; charset=utf-8")
                .header("Cache-Control", "no-store")
                .body(OFFLINE_HTML.as_bytes().to_vec())
                .expect("固定の応答")
        })
        .setup(move |app, _api| {
            // 窓はまだ作らない。プラグインの setup は `Builder::build` の中で走り、
            // `tauri.conf.json` の窓はその後（`run` の setup）で作られるため、
            // ここで同じ名前を作るとアプリ側が `WindowLabelAlreadyExists` になる。
            // 口だけ先に登録する（窓は名前で都度探すので、まだ無くてもよい）。
            app.manage(KioskHandle {
                app: app.clone(),
                label: config.window_label.clone(),
                fullscreen: Arc::new(AtomicBool::new(true)),
            });
            Ok(())
        })
        .on_event(move |app, event| match event {
            RunEvent::Ready => {
                if started.swap(true, Ordering::SeqCst) {
                    return;
                }
                // ここ（メインスレッド・プラグインの置き場のロックの中）では窓を
                // 作らない。別スレッドを起こすだけにして、すぐ戻る（`start_kiosk`）。
                if let Err(e) = start_kiosk(app, &config_on_event, &stop) {
                    eprintln!("banto-kiosk-window: 見張りのスレッドを起こせない: {e}");
                }
            }
            RunEvent::Exit => stop_on_exit.store(true, Ordering::SeqCst),
            _ => {}
        })
        .build()
}

/// `RunEvent::Ready` のコールバックから呼ぶ。**見張りのスレッドを起こすだけで、
/// 窓には触らずに戻る**。窓の取得か作成・全画面・最初の頁はそのスレッドで
/// （[`open_window`]）、終わったら [`watch_loop`] に入る。
///
/// コールバックの中で窓を作らない理由（tauri 2.12.2 で確かめた）: プラグインへの
/// イベントの配信（`app.rs` の `on_event_loop_event` の末尾）は、プラグインの置き場の
/// `Mutex` を持ったまま各プラグインの `on_event` を呼ぶ。窓の作成
/// （`WebviewWindowBuilder::build` → `manager/webview.rs` の `prepare_pending_webview`）は
/// 呼んだスレッドで同じ `Mutex` を取り直すので、コールバックの中で作ると止まる。
/// `AppHandle::run_on_main_thread` へ逃がしても、メインスレッドから呼ぶと
/// `tauri-runtime-wry` の `send_user_message` がその場で同期に実行するので避けられない。
/// 別スレッドなら、`prepare_pending_webview` はコールバックが戻ってロックが外れるまで
/// 待ち、作成そのもの（`create_window`）はメインループへ依頼して応答を待つ。
fn start_kiosk<R: Runtime>(
    app: &AppHandle<R>,
    config: &Arc<KioskConfig>,
    stop: &Arc<AtomicBool>,
) -> std::io::Result<()> {
    let app = app.clone();
    let config = config.clone();
    let stop = stop.clone();
    std::thread::Builder::new()
        .name("banto-kiosk-watch".into())
        .spawn(move || {
            if let Err(e) = open_window(&app, &config) {
                eprintln!("banto-kiosk-window: 窓の開始に失敗: {e}");
                return;
            }
            let handle = app.state::<KioskHandle<R>>().inner().clone();
            watch_loop(&config, &handle, &stop);
        })?;
    Ok(())
}

/// 見張りのスレッドで、窓を探す（無ければ題つきで作る）・装飾を消して全画面にし、
/// 確かめ中のオフラインの頁を出す。**Ready のコールバックの中から呼ばない**
/// （[`start_kiosk`] の理由）。
fn open_window<R: Runtime>(
    app: &AppHandle<R>,
    config: &KioskConfig,
) -> Result<(), Box<dyn std::error::Error>> {
    let window = match app.get_webview_window(&config.window_label) {
        Some(w) => w,
        None => WebviewWindowBuilder::new(
            app,
            &config.window_label,
            WebviewUrl::External(offline_url(true)),
        )
        .title(&config.title)
        .build()?,
    };
    window.set_decorations(false)?;
    window.set_fullscreen(true)?;
    window.navigate(offline_url(true))?;
    Ok(())
}

fn watch_loop<R: Runtime>(config: &KioskConfig, handle: &KioskHandle<R>, stop: &AtomicBool) {
    let mut state = WatchState::initial();
    while !stop.load(Ordering::SeqCst) {
        let ok = (config.probe)(&config.url);
        // 窓の操作の失敗（閉じる途中など）は表示の状態を進めず、次の周期でやり直す。
        state = step(state, ok, OFFLINE_AFTER, |action| match handle.window() {
            Ok(w) => match action {
                Action::None => true,
                Action::ShowOffline => w.navigate(offline_url(false)).is_ok(),
                Action::UpdateOffline => w
                    .eval(format!(
                        "window.kioskLastTry&&window.kioskLastTry({})",
                        now_ms()
                    ))
                    .is_ok(),
                Action::ShowTarget => w.navigate(config.url.clone()).is_ok(),
            },
            Err(_) => false,
        });
        if should_return_to_fullscreen(handle.is_fullscreen(), idle_time(), config.idle_return) {
            let _ = handle.enter_fullscreen();
        }
        // 止める合図をすぐ見るため、短く刻んで待つ。
        let mut waited = Duration::ZERO;
        while waited < config.watch_interval && !stop.load(Ordering::SeqCst) {
            let step = Duration::from_millis(100).min(config.watch_interval - waited);
            std::thread::sleep(step);
            waited += step;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_validation_table() {
        let ok = [
            "http://127.0.0.1:8080/",
            "https://localhost/app",
            "http://[::1]:3000/",
            "HTTP://LOCALHOST:1/",
        ];
        for u in ok {
            assert!(parse_loopback_url(u).is_ok(), "{u}");
        }
        let not_loopback = [
            "http://192.168.1.10/",
            "http://example.com/",
            "http://127.0.0.2/",
            "http://localhost.evil.com/",
            "http://127.0.0.1.evil.com/",
        ];
        for u in not_loopback {
            assert!(
                matches!(parse_loopback_url(u), Err(KioskError::NotLoopback(_))),
                "{u}"
            );
        }
        assert!(matches!(
            parse_loopback_url("file:///C:/x"),
            Err(KioskError::UnsupportedScheme(_))
        ));
        assert!(matches!(
            parse_loopback_url("ftp://127.0.0.1/"),
            Err(KioskError::UnsupportedScheme(_))
        ));
        assert!(matches!(
            parse_loopback_url("not a url"),
            Err(KioskError::InvalidUrl(_))
        ));
    }

    #[test]
    fn config_defaults_and_clamp() {
        let c = KioskConfig::new("http://127.0.0.1:1/").unwrap();
        assert_eq!(c.watch_interval, DEFAULT_WATCH_INTERVAL);
        assert_eq!(c.idle_return, Some(DEFAULT_IDLE_RETURN));
        let c = c
            .with_watch_interval(Duration::from_millis(1))
            .with_idle_return(None);
        assert_eq!(c.watch_interval, Duration::from_millis(100));
        assert_eq!(c.idle_return, None);
    }

    #[test]
    fn offline_page_is_japanese_and_self_contained() {
        assert!(OFFLINE_HTML.contains("サーバーに接続できません"));
        assert!(OFFLINE_HTML.contains("自動で再接続します"));
        assert!(!OFFLINE_HTML.contains("http://") && !OFFLINE_HTML.contains("https://"));
    }

    #[test]
    fn offline_url_shapes() {
        assert!(offline_url(true).as_str().ends_with("?checking"));
        assert!(!offline_url(false).as_str().contains('?'));
    }
}
