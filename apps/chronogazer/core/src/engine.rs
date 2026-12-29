//! 収集エンジンの起動と終了（#392 段階 B の B1-1、2026-10-12。B1-2 でデスクトップも
//! 乗り換えた）。
//!
//! ChronoGazer の「DB を開き、サービスを組み、収集を動かし、REST を
//! 待ち受ける」組み立ては、これまでデスクトップ（`src-tauri` の `setup()` と
//! `shutdown_app_state`）と開発用の `banto-serve`（`bin/banto-serve.rs` の
//! `main`）に**別々に**書かれていた（約 300 行の重複。順序の違い・失敗の
//! 扱いの違い・`banto-serve` が `pool.close` を
//! 呼ばない、という食い違いがあった）。段階 B では host が 3 つ
//! （デスクトップ／headless の `chronogazer-server`／Windows サービス）に増える
//! ので、組み立てをこのモジュールの [`EngineRuntime`] 1 か所に寄せる
//! （banto-hub の `HubRuntime` と同じ型。計画は
//! docs/chronogazer/chronogazer-service-design.md §3.1(a)）。
//!
//! # 起動の順序（[`EngineRuntime::open`] → [`OpenedEngine::start`]）
//!
//! 1. **A1 の排他**（[`crate::instance_lock::acquire_for_db`]）。**DB に触れる
//!    前**。取れなければ DB・リストア予約・監査の保留のどれにも触れずに
//!    [`EngineStartError::InstanceLock`] を返す。
//! 2. **旧形式の拒否とリストア予約の適用**。先に [`crate::db::refuse_legacy_profile`]
//!    （banto v8 への追従）で今の DB と予約のファイルを読み取り専用で確かめ、どちらかが
//!    旧形式なら何も変えずに [`EngineStartError::Database`]（`InitDbError::Legacy`）を返す
//!    （適用が旧形式の DB の上に予約を当てる・旧形式の予約を「不正」として消すのを防ぐ）。
//!    予約があるのに形式を確かめられない（開けない・空でない `-wal` が残っている など）ときも、
//!    予約を当てずに `InitDbError::Undetermined` で止まる。
//!    次に予約の適用（`BackupService::apply_pending_restore_at_startup`、pool を作る前で
//!    なければならない）。適用の失敗では起動は止めない（今までどおり）。予約は banto の検査
//!    （履歴と [`crate::db::sqlite_restore_manifest`] の起動時の検査）を通ったものだけが当たる。
//! 3. **`init_db`**。旧形式の DB・開けない DB は [`EngineStartError::Database`]。
//!    サービス（[`DbPin::InRoot`]、#623 PR2b）は 2. の**後**・`init_db` の**前**に、握った
//!    ルートで DB の本体・`-wal`・`-shm` を握り（`ManagedDir::pin_sqlite(_checked)`。先に
//!    握ると 2. の置き換えが共有違反になる）、その組で開く（`crate::db::init_db_pinned`）。
//!    握りは pool を閉じ終えるまで持つ: 起動の途中の失敗・[`OpenedEngine::close`] は pool を
//!    閉じてから離し（`close_then_release`）、停止は 7. の後で離す。閉じ終えたと確かめられ
//!    ないまま（停止の時間切れ）drop されたら離さない（`DbPins`）。
//!
//!    ここまでが [`EngineRuntime::open`]。**デスクトップは DB を開けてから
//!    窓を作る**（旧形式の DB のときに空の画面を先に出さない）ので、B1-2 では
//!    `open` と `start` の間で窓を作る。そのために 2 段に分けてある。
//! 4. サービス（users・settings・backup・レジストリ 3 つ・表示グループ・監査）、
//!    監査の保留の起動時の流し込み、`restore_applied` の記録、監査ログの剪定、
//!    （`banto-serve` だけ）閲覧公開の種まき。
//! 5. （欠番。#1324 段 5 で Hub 経由のつなぎ（`HubService`）を消した。番号は保つ）
//! 6. 収集の保存先を確かめる（保存設定 `data.dir` を読めないとき、
//!    [`EngineConfig::store_config_required`] なら pool を閉じてから
//!    [`EngineStartError::StoreConfig`]、そうでなければ既定値で続行。保存先がこの DB の
//!    世代のものでなければ、どの host でも保存先に書かずに
//!    [`EngineStartError::StoreGeneration`]。[`crate::store_generation`]）。
//! 7. **listener の bind**（ポートの確保だけ。まだ要求を受けない）。先に
//!    常時の loopback の listener（[`OpenedEngine::with_loopback`]、
//!    `chronogazer-server` だけ。#392 B1-5）を必須で、次に LAN の listener。
//!    loopback か [`EngineListen::Required`] で bind できなければ、ここで
//!    pool を閉じてから [`EngineStartError::Listen`] を返す - **収集を始める前に
//!    失敗する**ので、失敗して戻る経路に収集・保持期間の掃除の
//!    タスクが残らない（計画書の順序「resume/autostart/retention → listener」
//!    から、bind だけを前に出した。serve は下の 9.）。
//! 8. 出来事の正本を開き、収集サービスを組む（H2）。正本が開けなくても収集を続ける。
//!    `collect.autostart()`（spawn して投げっぱなし。
//!    失敗しても起動は止めず、理由は状態に残る）、保持期間の掃除
//!    （[`banto_historian::retention`]）、2 段目への書き出し（[`banto_historian::archive`]、#1306 段 3。置き場が
//!    パスでも握ったフォルダでも。止め方と終わりを待つ位置〔下の 6.〕は保持の掃除と同じ）。
//! 9. bind 済みの listener で serve を始め、[`ServerSlot`] に置く（loopback は
//!    入れ替えない別の slot、LAN は入れ替えられる slot）。
//! 10. **監査の保留の定期の流し込み**。起動の失敗しうる手順がすべて済んでから
//!     起こす（先に起こすと失敗して戻る経路にタスクが残る。banto-hub #557）。
//!
//! # 終了の順序（[`RunningEngine::shutdown`]）
//!
//! B1-1 より前のデスクトップの `shutdown_app_state` と同じ（「消費者を先に止め、
//! 書き手はその後、みんなが書き込む先は最後」。B1-2 からデスクトップの
//! `shutdown_app_state` はこれを呼ぶだけ）:
//!
//! 1. **収集の取り消せない終了の印**（`CollectorService::begin_shutdown`）。
//!    予算の外で、待たずに立てる。以降の開始（まだ止めていない REST・遅れて
//!    動いた自動開始）は断られ、下の 4. の `stop()` が終端の操作になる。
//! 2. 背景タスク: 監査の保留の定期の流し込みを abort し、保持期間の掃除に
//!    止まる合図を送る。流し込みは途中で止めても失われない（ファイルは行が
//!    入ってから消す）。これも予算の外（どちらも待たない）。**掃除の終わりを
//!    待つのは 6.**（下）。
//! 3. **listener**（LAN の [`ServerSlot`] と常時の loopback の slot から取り出して
//!    `stop`）。ハンドラーは同じ pool を使うので pool より前。**slot の lock の取得から
//!    停止までを待つのは [`listener_stop_cap`]（予算の 4 分の 1、最大 1 秒）まで**
//!    （#598 のオーナーレビュー P1。lock の取得を含めたのは同じ PR の Copilot の指摘で、
//!    デスクトップの `server_apply` が適用の間ずっと lock を持つため）: banto の
//!    `RunningServer::stop` は開いている要求の完了を最大 5 秒待つので、本文を送り
//!    切らない要求 1 本で、コンソールを閉じたときの予算（約 3.5 秒）を使い切って
//!    4. の最終 flush を飛ばしていた。上限を超えたら待つのをやめて 4. へ進む（停止
//!    そのものは裏のタスクで続き、banto の 5 秒で中断される。
//!    [`ShutdownReport::listener_stop_abandoned`]）。**順序の約束（消費者 → 書き手 →
//!    生産者 → DB）は変わらない**: 新しい接続は停止の合図で受け付けなくなり、残った
//!    要求が収集を始めることは 1. の取り消せない印が断る。残った要求が DB を触っても
//!    pool はまだ開いている（8. で閉じる。閉じた後に届いた要求は DB のエラーになる
//!    だけで、記録は失わない）。デスクトップ（5 秒）・Ctrl-C（15 秒）の経路も同じ。
//!    待つのをやめた停止のタスクは、lock が空き次第そのとき slot にあるもの（適用が
//!    置いた新しい listener を含む）を止めるので、終了の後に listener を残さない。
//!    `server_apply` の側を「停止の間 lock を持たない」形に変えなかったのは、適用の間
//!    lock を持つことが、並行する適用の直列化と、状態の表示が停止〜再起動の隙間を
//!    見ないための約束（banto #287・#294 の形）で、崩すと途中の状態が見えるため。
//! 4. **収集の停止**（最終 flush）。消費者（LAN）の後・DB の前。
//! 5. **出来事の書き込みを流し込む**（H2）。この先でも正本は開いたままとする。
//! 6. **保持期間の掃除の終わりを待つ**（#597、2026-10-13。#598 で収集の停止の後へ
//!    移した）。掃除の途中なら、その掃除が終わってから止まる。掃除は設定 DB を
//!    読むので pool より前で、abort はしない（接続の確立の途中で落とすと、その
//!    接続が pool の外に残り、8. の後で WAL を本体へ書き戻す。理由は
//!    [`banto_historian::retention`] の「止め方」）。#597 の約束は「終了の後に DB に触れない」
//!    （= pool を閉じる前に掃除が終わっている）なので、待つ位置が pool を閉じる
//!    直前でも守れる。**収集の停止より後に置くのは**、掃除の待ち（設定の読み取り・
//!    次の確認までの待ちを含む）が最終 flush の予算を食わないようにするため
//!    （#598 のオーナーレビュー P1 の方針。コンソールを閉じたときは約 3.5 秒しか
//!    無い）。**掃除と収集の停止が重なっても壊れない**: 削除
//!    （[`CollectorService::prune_data_files_checked`]）と停止はどちらも収集の
//!    `writer_gate` を取ってから書き手に触れるので直列になる（削除が書き手を
//!    掴んだまま停止が close に進むことも、close の途中で書き手なしの削除が走る
//!    ことも無い。`collect` の `Published::writer` の doc）。ただし**削除の最中に
//!    終了が来たら、4. はその削除が終わるまで待つ**（ゲートの直列化。削除そのものは
//!    同期のファイル削除で短い。これは待つ位置を動かしても変わらない残りの待ち）。
//!    予算が切れてこの待ちが落ちても、掃除のタスクは終わりが取れるまで追い続ける:
//!    もう一度 `shutdown` を呼ぶと、まだ走っている掃除の終わりを（その予算の中で）
//!    待ち、終わっていなければ [`ShutdownStep::RetentionStopped`] を報告せず、
//!    **pool も閉じずに**時間切れを返す（PR #597 のレビュー。以前は handle を
//!    取り出していたので、2 回目は掃除の途中でも素通りして pool を閉じていた）。
//! 7. **出来事の正本を閉じる**。締める巡回も終了した後に最後の流し込みを行う。
//!    時間切れでも閉じるタスクは中断せず、終了まで正本の排他を持たせる。
//! 8. **設定 DB の pool を閉じる**（`-wal`/`-shm` を畳む。[`DbPin::InRoot`] なら閉じ終えた後に
//!    設定 DB の握りを離す - #623 PR2b）。
//!
//! 残りの危険: 監査の保留の定期の流し込み（banto の `spawn_spool_flusher`）は
//! 止める口が abort しかないので abort のままにしてある。30 秒ごとの流し込みの
//! 最中に終了が重なると、保持期間の掃除と同じく pool の外の接続が 8. の後で
//! DB を書き戻しうる。banto 側に止める合図を足すのが筋（ここでは直していない）。
//!
//! 3.〜8. は呼び出し側が渡す予算（デスクトップは 5 秒、`banto-serve` は 15 秒）
//! の中で行い、切れたら途中で切り上げて [`ShutdownReport::timed_out`] を立てる
//! （終了で固まるより後始末の一部を失う方がよい。理由はデスクトップの
//! `EXIT_CLEANUP_BUDGET` の doc）。どこまで済んだかは
//! [`ShutdownReport::completed`] に順に残る。
//!
//! 時間切れで返った後も保持期間の掃除が走っていることがある（6. の待ちを
//! 落としただけで、掃除そのものは止めない）。その掃除のタスクは **A1 の排他
//! （の `Arc`）を持っている**ので、[`RunningEngine`] を drop しても掃除が
//! 終わるまで排他は返らず、別のプロセスが同じ DB を開いている間に裏で掃除が
//! DB に触れることはない（PR #597 のレビュー）。同じプロセスで同じ DB を
//! 開き直す経路（起動時の対処の窓など）も、それまでは排他を取れない。
//!
//! **A1 の排他は `shutdown` では返さない**。[`RunningEngine`] を drop したとき
//! （普通はプロセスの終わり）に返る。終了の途中で別のプロセスが同じ DB を
//! 開き始めないようにするため。
//!
//! # host ごとの差（[`EngineConfig`]）
//!
//! - 待ち受け（[`EngineListen`]、`chronogazer-server` は加えて常時の loopback）と、
//!   この PC からの接続の grant `localDesktop` を開けるか（`chronogazer-server` の常時の
//!   listener への**この PC からの要求だけ**（peer と Host。2026-10-14 オーナー決定で
//!   listener 単位から要求ごとに変えた）。[`OpenedEngine::with_loopback_local_access`]。
//!   banto v8 で初回セットアップ `POST /api/auth/setup` は無くなった）。
//! - ログの接頭辞（`banto` / `banto-serve`）と、起動時の `restore_applied` の
//!   監査の `origin`（`tauri` / `rest`）。今までの各 host の文言・値を保つため。
//! - 保存設定を読めないときに起動を止めるか（`store_config_required`。
//!   デスクトップ = 止める、`banto-serve` = 既定値で続行。どちらも B1-1 より前からの
//!   各 host の扱い。`chronogazer-server` はデスクトップと同じく止める）。
//!
//! `chronogazer-server`（#392 B1-5）の組み立ては [`crate::server_host::start`]
//! （`open` → 設定から待ち受けの形 → `with_loopback`（`0.0.0.0` なら
//! `with_loopback_fallback` も）・`with_listen`・`with_loopback_local_access` → `start` →
//! `run\endpoint.json`）。
//!
//! **このモジュールに入れないもの**（host 固有）: 窓・トレイ・自動ログイン
//! （パスワードは OS キーリング）・Acrylic・イベントの webview への転送・単一インスタンスの
//! プラグイン。これらはデスクトップのシェル（`src-tauri`）に残る。
//!
//! # デスクトップの呼び方（B1-2、2026-10-12 実装。同日 #392 の起動時の対処で更新）
//!
//! ```text
//! setup() → launch_desktop(prelude なし)（対処の窓で対処を選んだ後も同じ関数でやり直す）:
//!   opened = EngineRuntime::open(cfg{ host: Desktop, listen: Disabled,
//!                                     store_config_required: true, .. })
//!   prelude: 保存先の書き換え（startup_recovery::apply_store_dir、失敗は opened.close()）
//!            または対処の監査の予約（opened.with_recovery_note）
//!   events の webview への転送を opened.events() に張る   // start より前に購読する
//!   LAN の自動起動の判定（lan_autostart_allowed）を opened.settings() で読み
//!     （読めなければ opened.close() して Err）、
//!     opened.with_listen(EngineListen::BestEffort(cfg) または Disabled)
//!   engine = opened.start()
//!   自動ログイン（engine.services() の users/audit を使う）
//!   AppState { services: engine.services().clone(), server: engine.server_slot() }、
//!   エンジンを管理状態に置く（プロセスの終わりまで drop しない）
//!   create_main_window(); hide_to_tray_on_close(); Acrylic; tray::install()
//! 失敗（すべて Err、panic しない）:
//!   Err(InstanceLock) / Err(Database(Legacy)) -> 今までのエラーの窓
//!   それ以外 -> 対処の窓（crate::startup_recovery の classify / plan）
//! shutdown_app_state(): engine.shutdown(予算) → ExitCleanupReport へ写す
//!   （トレイの終了と RunEvent::Exit で 1 回だけ。banto_desktop_tray::ExitCleanupOnce）
//! server_apply: engine.server_slot().lock() を入れ替える
//! ```
//!
//! メインの窓は B1-2 では `open` と `start` の間に作っていたが、#392 の起動時の
//! 対処で `start` の後（`AppState` を manage した後）に移した（`start` の失敗で
//! メインの画面を出してから対処の窓に切り替えないため）。
//!
//! B1-1 より前のデスクトップとの差（どれも観測できる挙動を変えないと判断した。
//! 理由は docs/chronogazer/chronogazer-service-design.md §4 の B1-2 の実装メモ）:
//! (a) 自動ログイン（監査に `login` を書く）が収集の組み立ての後になる
//! （spawn して投げっぱなしで、Tauri のコマンドはまだ受けない）、
//! (b) LAN の listener の bind が自動開始の spawn より前になる（serve は後。上の 7.）、
//! (c) 起動時にリストアを適用したときに標準出力へ 1 行出す（リリースビルドの
//! デスクトップは標準出力が見えない）、(d) 保持期間の掃除を終了で止める
//! （以前はプロセスの終わりまで放っておいた。B1-2 では abort していたが、
//! 2026-10-13 から止める合図を送って予算の中で終わりを待つ。掃除の途中なら
//! それを終えてから止まるので、終了がその分だけ延びうる）。

//! # テスト
//!
//! 起動の失敗が `Result` で返ること（排他の競合では DB に触れない・DB を開けない・
//! 待ち受けを開けない）と、終了の順序。順序は各手順の**直前の実際の状態**
//! （印・listener・収集・pool）をテスト専用の記録点で採り、シミュレータ
//! 相手に本当に収集している状態から確かめる（手順を入れ替えると落ちる）。

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use banto_core::BantoError;
use banto_server::{
    bind as bind_listener, static_router, with_security_headers, AuthState, BoundServer,
    RunningServer, ServerConfig, ServerEvent, WriteBudget,
};
use tokio::sync::{broadcast, Mutex as AsyncMutex, MutexGuard as AsyncMutexGuard};
use tokio::task::JoinHandle;

use crate::assets::FrontendAssets;
use crate::audit::{AuditEntry, AuditLogService};
use crate::audit_spool::{build_audit_service, flush_at_startup};
use crate::backup::{AppliedRestoreInfo, BackupService};
use crate::collect::{resolve_data_dir, CollectorEvents, CollectorService};
use crate::db::{init_db, Db, DbPool, InitDbError};
use crate::display_groups::DisplayGroupService;
use crate::events::event_channel;
use crate::host_info::{host_router, HostInfo};
use crate::instance_lock::{acquire_for_db, ChronoGazerHost, InstanceGuard, InstanceLockFailure};
use crate::leftover_writes::LeftoverWrites;
use crate::local_grant::{LocalAccess, LocalGrantStart};
use crate::rest::{api_router, user_auth_state, HostAccess};
use crate::server_admin::{
    lan_listener_router, AlwaysOnListener, LanControl, LanRouterFactory, LanStatusCache,
};
use crate::service_data_dir::{check_service_writable_dir, open_service_data_dir};
use crate::settings::{data_dir_value_unreadable, store_config, ServerSettings, SettingsService};
use crate::startup_recovery::{check_writable_dir, RecoveryLock, RecoveryNote};
use crate::users::UsersService;
use crate::{CollectionGroupService, PlcConnectionService, TagService};
use banto_historian::retention::RetentionTask;

/// LAN（REST・SSE・静的 UI）の待ち受けをどうするか。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineListen {
    /// 起動時には待ち受けない（[`ServerSlot`] は空。後から入れられる）。
    Disabled,
    /// 待ち受けが必須。bind できなければ起動を失敗にする
    /// （[`EngineStartError::Listen`]）。`banto-serve`。
    Required(ServerConfig),
    /// 待ち受けを試み、bind できなければログに出して空のまま起動を続ける
    /// （[`RunningEngine::listen_error`]）。デスクトップの LAN の自動起動。
    BestEffort(ServerConfig),
}

/// [`EngineRuntime`] の起動に要るもの（host ごとの差はすべてここに出す）。
pub struct EngineConfig {
    /// 設定 DB のファイル。A1 の排他の単位でもある。
    pub db_path: PathBuf,
    /// 収集の計画を組み、broker のセッションがダイヤルするドライバ（R2b-3a-3、
    /// docs/hub/driver/banto-hub-driver-io-design.md §8）。host が `banto_drivers::builtin().registry`
    /// を詰める（このクレートは組み込みのドライバを名指ししない）。
    pub drivers: Arc<banto_driver_api::DriverRegistry>,
    /// `data.dir` の相対パスの基準（[`resolve_data_dir`]）。デスクトップは
    /// アプリのデータディレクトリ、`banto-serve` は DB の置き場
    /// （[`EngineConfig::db_dir_of`]）。
    pub data_base: PathBuf,
    /// Service mode uses the root already pinned by `run-service` to validate
    /// `data.dir` before any probe or collector is created. Other hosts leave
    /// this unset and keep their existing path behavior.
    pub service_data_root: Option<Arc<banto_safe_root::SafeRoot>>,
    /// A1 の診断ファイルに書く host の種別。
    pub host: ChronoGazerHost,
    /// LAN の待ち受け。
    pub listen: EngineListen,
    /// 起動時に保存済みの設定 `server.viewer_public` を `true` にする
    /// （`banto-serve` の `BANTO_VIEWER_PUBLIC`。開発・E2E 用）。
    pub seed_viewer_public: bool,
    /// ログ（標準出力・標準エラー出力）の接頭辞（`banto` / `banto-serve`）。
    pub log_label: &'static str,
    /// 起動時の `restore_applied` の監査の `origin`（`tauri` / `rest`）。
    pub audit_origin: &'static str,
    /// 時系列データの保存設定（`data.dir` など、[`store_config`]）を読めなかった
    /// ときに起動を止めるか（B1-2、2026-10-12）。`false`（`banto-serve`）は既定値で
    /// 続行する。`true`（デスクトップ）は pool を閉じてから
    /// [`EngineStartError::StoreConfig`] を返す - 利用者が `data.dir` を別の場所に
    /// 設定していると、既定値で続けたときに時系列データを**違う場所へ**書き始めて
    /// しまうため（デスクトップは B1-1 より前から、ここで起動を止めていた）。
    pub store_config_required: bool,
    /// 起動時に、解決済みの保存先（`data.dir`）に書き込めるかを確かめ、書けなければ
    /// 起動を止めるか（#392、2026-10-12 オーナー決定）。`true`（デスクトップ）は
    /// pool を閉じてから [`EngineStartError::StoreDirUnwritable`] を返す
    /// （USB の取り外し・権限・ドライブが無いなどで、収集の開始で初めてエラーに
    /// なるのを起動時の対処の窓に前倒しする）。確かめ方は
    /// [`crate::startup_recovery::check_writable_dir`]（無ければフォルダを作る - 収集の
    /// 開始も作るので同じ扱い - 一時ファイルを書いて消す。既存の中身には触れない）。
    /// `false`（`banto-serve`）は今までどおり確かめない（開発・E2E 用。書けなければ
    /// 収集の開始がエラーを状態に残す）。
    pub store_dir_check_required: bool,
    /// 設定 DB を本体・`-wal`・`-shm` を握ったまま開くか（#623 PR2b。[`DbPin`]）。サービス
    /// だけ [`DbPin::InRoot`]、デスクトップ・`banto-serve`・コンソールは [`DbPin::Off`]
    /// （今までどおりパスで開く）。
    pub db_pin: DbPin,
}

/// 設定 DB の開き方（#623 PR2b、[`EngineConfig::db_pin`]）。
#[derive(Debug, Clone, Default)]
pub enum DbPin {
    /// パスで開く（`init_db`）。
    #[default]
    Off,
    /// [`EngineConfig::service_data_root`] の直下の DB（`db_path` はそのルートの直下で
    /// なければならない）を、リストア予約の適用の**後**・`init_db` の**前**に
    /// `ManagedDir::pin_sqlite(_checked)` で握り、その組で開く（banto-hub の `profile_db`
    /// と同じ考え方）。`expected` が `Some`（運用モードの形）なら、ルートと 3 つのファイルの
    /// 記述子がその形かも確かめる（`pin_sqlite_checked`。サービスの本番）。握りは pool を
    /// 閉じ終えるまで持つ（`DbPins`）。
    InRoot {
        expected: Option<banto_safe_root::DirAccess>,
    },
}

/// 設定 DB の握り（#623 PR2b、[`DbPin::InRoot`]）。pool を閉じ終えた後に
/// [`DbPins::release`] で離す。**離さずに drop したら握りを離さない**（`forget`。ハンドルは
/// プロセスの終わりに閉じる）: pool を閉じ終えたと確かめられないまま名前を空けない
/// （返らない接続が残っている間・終了の時間切れ。banto-hub の `close_db_then_release` と
/// 同じ扱い）。A1 の排他（`lock`）を持たせたら、それも同じく離さない（返らない接続が
/// 残る間に同じ DB を別の host に開かせない。banto-hub の PR2a レビュー P2 と同じ）。
/// [`DbPin::Off`] では空で、何もしない。
#[derive(Default)]
pub(crate) struct DbPins {
    pinned: Option<banto_safe_root::sqlite::PinnedSqlite>,
    lock: Option<Arc<InstanceGuard>>,
}

impl DbPins {
    /// 握った組（[`DbPin::Off`] なら `None`）。
    fn pinned(&self) -> Option<&banto_safe_root::sqlite::PinnedSqlite> {
        self.pinned.as_ref()
    }

    /// 握りを離さない間、A1 の排他も持たせる（[`RunningEngine`] へ移すとき）。
    fn holding_lock(mut self, lock: &Arc<InstanceGuard>) -> Self {
        if self.pinned.is_some() {
            self.lock = Some(lock.clone());
        }
        self
    }

    /// pool を閉じ終えた後に握り（と持たせた排他の写し）を離す。2 回目以降は何もしない。
    fn release(&mut self) {
        drop(self.pinned.take());
        drop(self.lock.take());
    }
}

impl Drop for DbPins {
    fn drop(&mut self) {
        if let Some(pinned) = self.pinned.take() {
            std::mem::forget(pinned);
            if let Some(lock) = self.lock.take() {
                std::mem::forget(lock);
            }
        }
    }
}

/// pool を閉じ終えてから握りを離す（#623 PR2b。起動の途中の失敗と `OpenedEngine::close`）。
/// `close` は返るまで待つ（上限なし。今までどおり）ので、返らなければ握りも離れない。
async fn close_then_release(pool: &DbPool, pins: &mut DbPins) {
    pool.close().await;
    pins.release();
}

/// [`DbPin::InRoot`] なら設定 DB の本体・`-wal`・`-shm` を握る（#623 PR2b）。`Off` なら空。
/// 失敗は [`InitDbError::Storage`]（DB を開けない失敗と同じ分類）。
fn pin_db(cfg: &EngineConfig) -> Result<DbPins, InitDbError> {
    let DbPin::InRoot { expected } = &cfg.db_pin else {
        return Ok(DbPins::default());
    };
    let refuse = |why: String| InitDbError::Storage(BantoError::Storage(why));
    let root = cfg
        .service_data_root
        .as_deref()
        .ok_or_else(|| refuse("設定 DB を握るルートのハンドルがありません".to_string()))?;
    let name = cfg
        .db_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            refuse(format!(
                "設定 DB のファイル名を読めません: {}",
                cfg.db_path.display()
            ))
        })?;
    let parent = cfg.db_path.parent();
    if parent != Some(root.path()) && parent != Some(root.final_path()) {
        return Err(refuse(format!(
            "設定 DB（{}）が握ったルート（{}）の直下にありません",
            cfg.db_path.display(),
            root.final_path().display()
        )));
    }
    let dir = root.as_dir();
    let pinned = match expected {
        Some(expected) => dir.pin_sqlite_checked(name, expected),
        None => dir.pin_sqlite(name),
    }
    .map_err(|error| refuse(format!("設定 DB（{name}）を握れませんでした: {error}")))?;
    Ok(DbPins {
        pinned: Some(pinned),
        lock: None,
    })
}

impl EngineConfig {
    /// The built-in drivers (Modbus TCP and SLMP) every host fills
    /// [`Self::drivers`] with (R2b-3a-3). One place, so `src-tauri` needs no
    /// dependency of its own on `banto-drivers`.
    pub fn builtin_drivers() -> Arc<banto_driver_api::DriverRegistry> {
        Arc::new(banto_drivers::builtin().registry)
    }

    /// DB ファイルの置き場（`data.dir` の基準などに使う）。ファイル名だけの
    /// パス（`parent()` が空）は作業ディレクトリ（`"."`）。
    pub fn db_dir_of(db_path: &Path) -> PathBuf {
        match db_path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => PathBuf::from("."),
        }
    }
}

/// [`EngineRuntime::open`] / [`OpenedEngine::start`] の失敗。
#[derive(Debug)]
pub enum EngineStartError {
    /// 同じ DB を別のプロセスが使用中など（A1）。DB には触れていない。
    InstanceLock(InstanceLockFailure),
    /// DB を開けない・旧形式の DB（`InitDbError::Legacy`）。
    Database(InitDbError),
    /// 時系列データの保存設定を読めなかった（[`EngineConfig::store_config_required`]
    /// のときだけ）。`data_dir_unreadable` は、読めなかったのが保存先
    /// （`data.dir`）そのものか（起動時の対処の窓の分類に使う。
    /// [`crate::startup_recovery::classify`]）。
    StoreConfig {
        source: BantoError,
        data_dir_unreadable: bool,
    },
    /// 解決済みの保存先に書き込めない（[`EngineConfig::store_dir_check_required`]
    /// のときだけ）。`reason` は利用者向けの理由。
    StoreDirUnwritable { dir: PathBuf, reason: String },
    /// Service `data.dir` does not resolve to a safe child of its held root.
    StoreDirNotAllowed { dir: PathBuf, reason: String },
    /// 保存先がこの DB の世代のものでない（v8 より前の版・作り直す前の DB の保存先）か、
    /// それを確かめられなかった（[`crate::store_generation`]）。断ったときは保存先に何も
    /// 書いていない。
    StoreGeneration(crate::store_generation::ClaimError),
    /// [`EngineListen::Required`] の待ち受けを開けなかった。
    Listen {
        config: ServerConfig,
        source: BantoError,
    },
}

impl std::fmt::Display for EngineStartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InstanceLock(err) => err.fmt(f),
            // 旧形式の DB は、何をすればよいかを書いた文言をそのまま出す
            // （`crate::db` のモジュール doc「旧形式の DB の拒否」）。
            Self::Database(InitDbError::Legacy(legacy)) => legacy.fmt(f),
            // 予約があるのに形式を確かめられない（`crate::db::refuse_legacy_profile`）も、対処を
            // 書いた文言をそのまま出す。
            Self::Database(InitDbError::Undetermined(undetermined)) => undetermined.fmt(f),
            Self::Database(err) => write!(f, "DB の初期化に失敗しました: {err}"),
            Self::StoreConfig { source, .. } => {
                write!(
                    f,
                    "時系列データの保存設定の読み取りに失敗しました: {source}"
                )
            }
            Self::StoreDirUnwritable { reason, .. } => f.write_str(reason),
            Self::StoreDirNotAllowed { reason, .. } => f.write_str(reason),
            Self::StoreGeneration(err) => err.fmt(f),
            Self::Listen { config, source } => write!(
                f,
                "待ち受け（{}:{}）を開始できませんでした: {source}",
                config.bind, config.port
            ),
        }
    }
}

impl std::error::Error for EngineStartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InstanceLock(err) => Some(err),
            Self::Database(err) => Some(err),
            Self::StoreConfig { source: err, .. } | Self::Listen { source: err, .. } => Some(err),
            Self::StoreGeneration(err) => Some(err),
            Self::StoreDirUnwritable { .. } | Self::StoreDirNotAllowed { .. } => None,
        }
    }
}

/// 入れ替えられる LAN の listener の入れ物。デスクトップの `server_apply`
/// （B1-2）は [`ServerSlot::lock`] を今の `AppState::server` と同じく使う
/// （止めて、新しいものを置く）。終了は [`RunningEngine::shutdown`] が
/// 取り出して止める。
///
/// #1401（banto の ADR-0035 §5・§7）: 中身は listener だけでなく、止めた listener に
/// 残った書き込み（[`ServerSlotState::leftover_writes`]）と、この slot のすべての世代が
/// 共有する書き込みの枠（[`ServerSlotState::write_budget`]）を同じ lock の下に持つ。
#[derive(Default)]
pub struct ServerSlot {
    inner: AsyncMutex<ServerSlotState>,
    /// 終了の停止タスク（[`stop_slot_until`]）だけが使う。停止タスク同士を直列にし、
    /// やり直した終了が前の停止タスクの終わりを自身の上限の中で待てるようにする。
    /// `inner` と分けてあるので、停止の待ちの間も状態の表示・適用は `inner` を待たない。
    stop_gate: AsyncMutex<()>,
    /// テスト専用: 終わった停止タスク（[`stop_slot_until`]）の数。
    #[cfg(test)]
    finished_stops: std::sync::atomic::AtomicU64,
}

/// [`ServerSlot`] の中身（lock の下）。
#[derive(Default)]
pub struct ServerSlotState {
    /// 走っている listener（無効・bind の失敗・巻き戻せなかった・書き込みが残って
    /// 閉じたままのときは `None`）。
    pub live: Option<RunningServer>,
    /// これまでの適用で止めた listener が受け付け、停止の待ちを過ぎても走っていた
    /// 書き込み（#1401、ADR-0035 §5）。どれかが走っている間は、新しい構成の listener を
    /// 起こさない（[`crate::server_admin::apply_server_settings`]）。
    pub leftover_writes: LeftoverWrites,
    /// 新しい書き込みの枠（ADR-0035 §7）。この slot が serve するすべての listener
    /// （起動時・適用で新しく起こす・巻き戻しで戻す）が共有する: 止めた listener に残った
    /// 書き込みは、置き換えた listener の枠も使い続ける。
    pub write_budget: WriteBudget,
}

impl ServerSlotState {
    /// `bound` をこの slot の書き込みの枠で serve する（ADR-0035 §7）。
    pub fn serve(&self, bound: BoundServer, router: Router) -> RunningServer {
        bound
            .with_write_budget(self.write_budget.clone())
            .serve(router)
    }
}

impl ServerSlot {
    pub fn new(server: Option<RunningServer>) -> Self {
        // 起動時の listener（あれば）はもう枠を持っている。それを引き継ぐ。
        let write_budget = server
            .as_ref()
            .map(RunningServer::write_budget)
            .unwrap_or_default();
        Self {
            inner: AsyncMutex::new(ServerSlotState {
                live: server,
                leftover_writes: LeftoverWrites::default(),
                write_budget,
            }),
            stop_gate: AsyncMutex::new(()),
            #[cfg(test)]
            finished_stops: Default::default(),
        }
    }

    /// 中身を直接扱う（入れ替え・状態の表示）。
    pub async fn lock(&self) -> AsyncMutexGuard<'_, ServerSlotState> {
        self.inner.lock().await
    }

    /// 待たずに取る（取れなければ `Err`）。状態の表示が、適用の途中で待たないため
    /// （`crate::server_admin::current_status`）。
    pub fn try_lock(
        &self,
    ) -> Result<AsyncMutexGuard<'_, ServerSlotState>, tokio::sync::TryLockError> {
        self.inner.try_lock()
    }

    /// 走っている listener の実際のアドレス。
    pub async fn local_addr(&self) -> Option<SocketAddr> {
        self.inner
            .lock()
            .await
            .live
            .as_ref()
            .map(RunningServer::local_addr)
    }

    /// 取り出して止める。走っていれば `true`。停止の結果（残った書き込み）は見ない
    /// （試験・後片付け用。適用と終了は自分で `StopOutcome` を見る）。
    pub async fn stop(&self) -> bool {
        // ロックは取り出すまで。停止（最長 5 秒の graceful）を待つ間は握らない。
        let running = self.inner.lock().await.live.take();
        match running {
            Some(running) => {
                running.stop().await;
                true
            }
            None => false,
        }
    }
}

/// 動いているエンジンの各サービスの `Clone` ハンドル（中身は `Arc`）。
/// B1-2 でデスクトップの `AppState` がそのまま受け取る。
#[derive(Clone)]
pub struct EngineServices {
    pub alarm_feed: crate::alarm_feed::Service,
    pub users: UsersService,
    pub settings: SettingsService,
    pub audit: AuditLogService,
    pub backup: BackupService,
    pub plc_connections: PlcConnectionService,
    pub collection_groups: CollectionGroupService,
    pub tags: TagService,
    pub display_groups: DisplayGroupService,
    pub collect: CollectorService,
    /// LAN の REST の bearer トークンの状態（listener を入れ替えてもトークンが
    /// 続くよう、エンジンが 1 つ持つ）。
    pub rest_auth: AuthState,
    /// 組み込みの `admin` の行の id（banto v8、ADR-0034 §3。起動時の検査で 1 回読む）。
    /// デスクトップのコマンドの監査の主体（ログインなしの間）に使う。
    pub builtin_admin_id: Option<i64>,
    /// 参加時の署名の検証と管理者の確認に使う。利用者は発行元が管理する。
    pub joiner: Option<banto_server::identity::JoinerRole>,
    pub events: broadcast::Sender<ServerEvent>,
    /// 全サービスが共有する SQLite の pool（終了の最後に閉じる）。
    pub pool: DbPool,
    /// `GET /api/host` の応答（host 種別と排他の単位。#392 B1-4）。
    pub host: HostInfo,
    /// 入れ替えられる LAN の listener（[`RunningEngine::server_slot`] と同じもの。
    /// #392 B2-1 で REST の `PUT /api/settings/server` も入れ替えるので、ルーターから
    /// 届くようにここにも持つ）。
    pub lan_slot: Arc<ServerSlot>,
    /// 常時の listener（`chronogazer-server` だけ。[`OpenedEngine::with_loopback`]）。
    pub always_on: Option<AlwaysOnListener>,
    /// この PC からの接続（`localDesktop` の grant、#392 B2-1）の発行の形。起動時に決まる
    /// （[`crate::local_grant`]「ロールの変更は再起動で反映」）。
    pub local_grant: LocalGrantStart,
    /// REST の設定の書き込み（`/api/settings/*`）を直列にする lock（#392 B2-1）。
    /// デスクトップの Tauri のコマンドは `AppState::auth_config_lock` を使う。
    pub settings_lock: Arc<AsyncMutex<()>>,
    /// ログの接頭辞（[`EngineConfig::log_label`]）。
    pub log_label: &'static str,
    /// 最後に一貫して読めた LAN の状態（`GET /api/settings/server` が適用の途中に返す。
    /// `crate::server_admin::LanStatusCache`）。
    pub lan_status: LanStatusCache,
    /// バックアップの REST の受け付けの門（[`BackupGate`]。#623 PR-3）。
    pub backup_gate: Arc<BackupGate>,
}

/// バックアップの REST（`/api/backups` の下の作る・適用する・予約を消す）の受け付けの門
/// （#623 PR-3、設計 §3.2 の 1）。サービスが STOP で設定モードへ戻すとき、**新しい受け付けを
/// 止め、進行中の物（`VACUUM INTO`・restore の適用）が終わるのを待つ**ために使う（決定 1。
/// 打ち切らない）。ルーターの最外の層（[`EngineServices::router`]）が、`GET` 以外の
/// `/api/backups…` の要求ごとに [`BackupGate::try_enter`] を通す。閉じた後の要求は 503。
#[derive(Debug, Default)]
pub struct BackupGate {
    inflight: AtomicUsize,
    closed: AtomicBool,
    idle: tokio::sync::Notify,
}

/// [`BackupGate::try_enter`] が返す、進行中の印（drop で数を戻す）。
pub struct BackupGuard(Arc<BackupGate>);

impl Drop for BackupGuard {
    fn drop(&mut self) {
        if self.0.inflight.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.idle.notify_waiters();
        }
    }
}

impl BackupGate {
    /// 新しい受け付けを止める（戻さない。止めた後に始まる要求は 503）。
    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }

    /// 受け付けを止めているか。
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// 進行中の数。
    pub fn inflight(&self) -> usize {
        self.inflight.load(Ordering::Acquire)
    }

    /// 受け付ける（止めていなければ）。印を持っている間が「進行中」。
    pub fn try_enter(self: &Arc<Self>) -> Option<BackupGuard> {
        if self.is_closed() {
            return None;
        }
        self.inflight.fetch_add(1, Ordering::AcqRel);
        // 数えた後に閉じられていたら、数を戻して断る（閉じた側が「0 になった」を見逃さない）。
        if self.is_closed() {
            drop(BackupGuard(self.clone()));
            return None;
        }
        Some(BackupGuard(self.clone()))
    }

    /// 進行中が 0 になるまで待つ（既に 0 ならすぐ戻る）。
    pub async fn wait_idle(&self) {
        loop {
            let notified = self.idle.notified();
            let mut notified = std::pin::pin!(notified);
            notified.as_mut().enable();
            if self.inflight() == 0 {
                return;
            }
            notified.await;
        }
    }

    /// この要求を門に通すか（純関数）: `/api/backups` と、その下の `GET` 以外。
    pub fn guards(method: &axum::http::Method, path: &str) -> bool {
        method != axum::http::Method::GET
            && (path == "/api/backups" || path.starts_with("/api/backups/"))
    }
}

/// [`BackupGate`] をルーターに載せる層。
fn backup_gate_layer(router: Router, gate: Arc<BackupGate>) -> Router {
    router.layer(axum::middleware::from_fn(
        move |request: axum::extract::Request, next: axum::middleware::Next| {
            let gate = gate.clone();
            async move {
                if !BackupGate::guards(request.method(), request.uri().path()) {
                    return next.run(request).await;
                }
                match gate.try_enter() {
                    Some(_inflight) => next.run(request).await,
                    None => axum::response::IntoResponse::into_response((
                        axum::http::StatusCode::SERVICE_UNAVAILABLE,
                        "設定モードへ切り替えるため停止中です。バックアップの操作は受け付けません",
                    )),
                }
            }
        },
    ))
}

impl EngineServices {
    /// listener に載せるルーター（REST・SSE・静的 UI、最外に `with_security_headers`。
    /// banto #500）。`always_on_listener` は `chronogazer-server` の常時の listener の印
    /// （`127.0.0.1` でも、`0.0.0.0` にまとめた 1 本でも `true`。bind のアドレスは見ない）。
    /// `true` のルーターでは、この PC からの要求（要求ごとに peer と Host の両方が
    /// loopback）にだけ `localDesktop` の grant を開け、最初の管理者の作成にも同じ確認を
    /// かける（#392 B2-1、[`crate::local_grant`]）。LAN 専用の listener は `false`。
    pub fn router(&self, always_on_listener: bool) -> Router {
        // LAN の listener を入れ替えるときに載せるルーター（REST の `PUT
        // /api/settings/server`）。閉じた形（setup も grant も無し）。この関数は
        // `EngineServices` の写しを持つので、slot → listener → ルーター → この関数 →
        // slot の参照の輪ができる。終了（`RunningEngine::shutdown`）が slot から
        // listener を取り出すので輪はそこで切れる。
        let factory: LanRouterFactory = {
            let services = self.clone();
            Arc::new(move || services.router(false))
        };
        let access = HostAccess {
            alarm_feed: self.alarm_feed.clone(),
            joiner: self.joiner.clone(),
            local: LocalAccess {
                start: self.local_grant,
                always_on_listener,
            },
            lan: LanControl {
                slot: self.lan_slot.clone(),
                always_on: self.always_on.clone(),
                router: Some(factory),
                published: self.lan_status.clone(),
            },
            settings_lock: self.settings_lock.clone(),
            log_label: self.log_label,
        };
        let router = backup_gate_layer(
            api_router(
                self.users.clone(),
                self.settings.clone(),
                self.audit.clone(),
                self.backup.clone(),
                self.plc_connections.clone(),
                self.collection_groups.clone(),
                self.tags.clone(),
                self.collect.clone(),
                self.display_groups.clone(),
                self.rest_auth.clone(),
                self.events.clone(),
                access,
            ),
            self.backup_gate.clone(),
        );
        with_security_headers(
            router
                .merge(host_router(self.host.clone()))
                .merge(static_router::<FrontendAssets>()),
        )
    }
}

/// 起動の入口。
pub struct EngineRuntime;

impl EngineRuntime {
    /// [`EngineRuntime::open`] と [`OpenedEngine::start`] を続けて行う
    /// （間に何も挟まない host 用。`banto-serve`）。
    pub async fn start(cfg: EngineConfig) -> Result<RunningEngine, EngineStartError> {
        Self::open(cfg).await?.start().await
    }

    /// 起動の前半: A1 の排他 → リストア予約の適用 → `init_db`（モジュール doc の
    /// 1.〜3.）。排他を取れなければ DB には一切触れない。
    pub async fn open(cfg: EngineConfig) -> Result<OpenedEngine, EngineStartError> {
        Self::lock(cfg)?.open().await
    }

    /// 起動の最初の段だけ: A1 の排他を取る（DB・リストア予約・監査の保留のどれにも
    /// 触れない）。続きは [`LockedEngine::open`]。間に host の準備を挟みたいとき用
    /// （#598 のオーナーレビュー P2: `chronogazer-server` は排他を取った後・リストア
    /// 予約の適用と `init_db` の前にログを開き、DB を開けない理由やリストアの警告を
    /// 日次ログに残す）。
    pub fn lock(cfg: EngineConfig) -> Result<LockedEngine, EngineStartError> {
        let instance_lock =
            acquire_for_db(&cfg.db_path, cfg.host).map_err(EngineStartError::InstanceLock)?;
        Ok(LockedEngine { cfg, instance_lock })
    }

    /// 呼ぶ側が**既に取った** A1 の排他（握ったルートの中で取った
    /// `instance_lock::acquire_for_db_in`）を引き継ぐ（サービス。#623 PR-3）。取り直さない。
    /// `cfg.db_path` はその排他の DB（呼ぶ側の責任）。
    pub fn lock_with(cfg: EngineConfig, instance_lock: InstanceGuard) -> LockedEngine {
        LockedEngine { cfg, instance_lock }
    }

    /// [`EngineRuntime::open`] と同じだが、起動時の対処が**先に取った** A1 の排他
    /// （[`RecoveryLock`]）をそのまま引き継ぐ（取り直さない。復旧の変更から
    /// エンジンまで排他が途切れない - #594 のオーナーレビュー P1）。対処の中で
    /// 適用したリストアは `restore_applied` の監査に残る。`lock` の DB が `cfg` と
    /// 違えば（呼び出し側の誤り）、`lock` を返して普通に排他を取る。
    pub async fn open_with_recovery_lock(
        cfg: EngineConfig,
        lock: RecoveryLock,
    ) -> Result<OpenedEngine, EngineStartError> {
        if lock.db_path != cfg.db_path {
            debug_assert_eq!(lock.db_path, cfg.db_path, "別の DB の排他");
            drop(lock);
            return Self::open(cfg).await;
        }
        let RecoveryLock {
            guard,
            applied_restore,
            ..
        } = lock;
        Self::open_locked(cfg, guard, applied_restore).await
    }

    async fn open_locked(
        cfg: EngineConfig,
        instance_lock: InstanceGuard,
        preapplied_restore: Option<AppliedRestoreInfo>,
    ) -> Result<OpenedEngine, EngineStartError> {
        let label = cfg.log_label;

        // banto v8（docs/banto-v8-upgrade-plan.md §5 の 2）: 予約の適用より前に、今の DB と
        // 予約のファイルが旧形式でないかを読み取り専用で確かめる。旧形式なら何も変えずに
        // 止まる（予約を適用しない・消さない。`crate::db::refuse_legacy_profile`）。
        // 起動時の対処で適用済みのリストアがあるとき（予約はもう無い）も、今の DB を確かめる。
        let joined = crate::db::is_joiner_profile(&cfg.db_path)
            .await
            .map_err(EngineStartError::Database)?;
        if joined {
            crate::db::refuse_legacy_profile_joiner(&cfg.db_path).await
        } else {
            crate::db::refuse_legacy_profile(&cfg.db_path).await
        }
        .map_err(EngineStartError::Database)?;

        // Spec M17: リストア予約は pool を作る前に適用する
        // （`BackupService::apply_pending_restore_at_startup` の doc）。失敗しても
        // 起動は止めない（今の DB はそのまま残る）。I2a（banto #280）: 予約も
        // バックアップも `<DB の親>/backups/<DB ファイル名>/`。それより前の共有領域
        // に残ったファイルは警告だけ（2026-10-04 オーナー決定）。
        // 起動時の対処で適用したリストアがあればそれ（そのときは予約は残っていない）。
        // 通常の起動では、ここでの適用の失敗は今までどおり記録して続ける（今の DB は
        // そのまま残る）。対処の窓の「バックアップから戻す」は適用を確かめてから
        // ここへ来る（`startup_recovery::restore_from_backup`）。
        let applied_restore = match preapplied_restore {
            Some(applied) => Some(applied),
            None => match BackupService::apply_pending_restore_at_startup(
                &cfg.db_path,
                &if joined {
                    crate::db::sqlite_restore_manifest_joiner(&cfg.db_path)
                } else {
                    crate::db::sqlite_restore_manifest()
                },
            )
            .await
            {
                Ok(applied) => applied,
                Err(err) => {
                    eprintln!("{label}: 起動時のリストア適用に失敗しました: {err}");
                    None
                }
            },
        };

        // #623 PR2b: サービス（`DbPin::InRoot`）は、リストア予約の適用（DB の本体を
        // 置き換え、古い `-wal`・`-shm` を消す）の**後**に本体・`-wal`・`-shm` を握る
        // （先に握ると置き換えが共有違反になる）。握りは最初の接続より前から、pool を
        // 閉じ終えるまで持つ（`DbPins`）。
        let mut db_pins = pin_db(&cfg).map_err(EngineStartError::Database)?;

        // DB スキーマの整理（2026-10-02）: 旧形式の DB は起動を拒否する（自動移行は
        // 無い）。何をすればよいかは `InitDbError::Legacy` の文言にある。
        let opened = match db_pins.pinned() {
            // #623 PR3b: 0025 の前の一時ファイルも握ったルートのハンドル基準で扱う。`pin_db` が
            // 握るのは `service_data_root` があり `DbPin::InRoot` のときだけ。
            Some(pinned) => match (cfg.service_data_root.as_deref(), &cfg.db_pin) {
                (Some(root), DbPin::InRoot { expected }) => {
                    if joined {
                        crate::db::init_db_pinned_joiner(pinned, root.as_dir(), expected.as_ref())
                            .await
                    } else {
                        crate::db::init_db_pinned(pinned, root.as_dir(), expected.as_ref()).await
                    }
                }
                _ => Err(InitDbError::Storage(BantoError::Storage(
                    "設定 DB を握ったルートのハンドルがありません".to_string(),
                ))),
            },
            None if joined => crate::db::init_db_joiner(&cfg.db_path).await,
            None => init_db(&cfg.db_path).await,
        };
        let pool = match opened {
            Ok(pool) => pool,
            Err(err) => {
                // `init_db(_pinned)` の失敗は接続をすべて閉じ終えてから返るので、すぐ離してよい。
                db_pins.release();
                return Err(EngineStartError::Database(err));
            }
        };

        Ok(OpenedEngine {
            joined,
            cfg,
            pool,
            db_pins,
            instance_lock,
            applied_restore,
            recovery_note: None,
            loopback: None,
            loopback_fallback: None,
            loopback_local_access: false,
            events: event_channel(),
        })
    }
}

/// A1 の排他だけを取ったエンジン（[`EngineRuntime::lock`]）。drop すると排他を返す。
pub struct LockedEngine {
    cfg: EngineConfig,
    instance_lock: InstanceGuard,
}

impl LockedEngine {
    /// 起動の前半の残り: リストア予約の適用 → `init_db`（モジュール doc の 2.〜3.）。
    pub async fn open(self) -> Result<OpenedEngine, EngineStartError> {
        EngineRuntime::open_locked(self.cfg, self.instance_lock, None).await
    }
}

/// DB を開けた後・サービスを組む前のエンジン（[`EngineRuntime::open`]）。
/// デスクトップはここで窓を作る（モジュール doc「B1-2」）。drop すると pool の
/// ハンドルと A1 の排他を返す（何も起動していない）。欄は **`pool` を `instance_lock` より
/// 前**に置く（Rust は宣言順に drop するので、drop でも pool の方が先に手放される。
/// 接続を同期的に閉じ終えてから排他を返すのは [`OpenedEngine::close`]。#623 PR-3、
/// 設計 §3.1 の 5 の Fable-2 B-3）。
pub struct OpenedEngine {
    joined: bool,
    cfg: EngineConfig,
    pool: DbPool,
    /// 設定 DB の握り（#623 PR2b、[`DbPin::InRoot`] のときだけ）。[`OpenedEngine::close`]・
    /// `start` の失敗では pool を閉じ終えてから離す。`close` せずに drop すると離さない
    /// （`DbPins` の doc）。
    db_pins: DbPins,
    instance_lock: InstanceGuard,
    applied_restore: Option<AppliedRestoreInfo>,
    /// 起動時の対処の窓で選ばれた対処（[`OpenedEngine::with_recovery_note`]）。
    recovery_note: Option<RecoveryNote>,
    /// 常時の loopback の listener（[`OpenedEngine::with_loopback`]）。
    loopback: Option<ServerConfig>,
    /// 常時の listener を開けなかったときの代わり（[`OpenedEngine::with_loopback_fallback`]）。
    loopback_fallback: Option<ServerConfig>,
    /// 常時の listener のルーターで、最初の管理者の作成とこの PC からの接続
    /// （`localDesktop`）を、この PC からの要求にだけ開ける
    /// （[`OpenedEngine::with_loopback_local_access`]）。
    loopback_local_access: bool,
    events: broadcast::Sender<ServerEvent>,
}

impl OpenedEngine {
    pub fn is_joiner(&self) -> bool {
        self.joined
    }
    /// 設定 DB のファイル。
    pub fn db_path(&self) -> &Path {
        &self.cfg.db_path
    }

    /// 起動時の対処の窓で選ばれた対処を、`start` で監査に残す
    /// （`startup_recovery`。DB を開けない間は書けないので、開けた後に書く。
    /// [`crate::startup_recovery`] のモジュール doc「監査」）。
    pub fn with_recovery_note(mut self, note: RecoveryNote) -> Self {
        self.recovery_note = Some(note);
        self
    }

    /// `start` せずに閉じる: pool を閉じ（ファイルのハンドルを返す）、**それから** A1 の
    /// 排他を返す。drop でも両方返るが、pool の接続は裏で閉じるので、続けて
    /// DB のファイルを触る（名前を変える）前・別の host がすぐ同じ DB を開く前
    /// （設定モードへ戻るデスクトップ）にはこちらを待つ（#623 PR-3、Fable-2 B-3）。
    pub async fn close(self) {
        let OpenedEngine {
            pool,
            mut db_pins,
            instance_lock,
            ..
        } = self;
        close_then_release(&pool, &mut db_pins).await;
        drop(instance_lock);
    }
    /// 開いた pool（`start` の前に設定を読みたい host 用）。
    pub fn pool(&self) -> &DbPool {
        &self.pool
    }

    /// 開いた DB の設定（`start` の前に LAN の自動起動を判定したい host 用）。
    pub fn settings(&self) -> SettingsService {
        let settings = SettingsService::new(Db::Sqlite(self.pool.clone()));
        if self.joined {
            settings.without_local_accounts()
        } else {
            settings
        }
    }

    /// 変更通知の放送（`start` より前に購読しておけば、取りこぼさない）。
    pub fn events(&self) -> &broadcast::Sender<ServerEvent> {
        &self.events
    }

    /// 待ち受けを差し替える（`start` の前に設定から決める host 用）。
    pub fn with_listen(mut self, listen: EngineListen) -> Self {
        self.cfg.listen = listen;
        self
    }

    /// 常時の loopback の listener を足す（#392 B1-5、`chronogazer-server`。
    /// 設計書 §3.1(b)「loopback の listener は常に開く」・決定 9）。**必須**: bind
    /// できなければ [`EngineListen::Required`] と同じく収集を始める前に
    /// [`EngineStartError::Listen`] で戻る。LAN の [`ServerSlot`] とは別の入れ物に
    /// 置き、LAN の入れ替え（決定 9）の対象にしない。LAN と重なる bind（`0.0.0.0`）
    /// を 1 本にまとめるのは呼び出し側（`chronogazer_core::server_host::ListenPlan`）。
    pub fn with_loopback(mut self, config: ServerConfig) -> Self {
        self.loopback = Some(config);
        self
    }

    /// 常時の listener（[`OpenedEngine::with_loopback`]）を開けなかったときに代わりに
    /// 開くもの（#598 のレビュー）。`chronogazer-server` は LAN の `0.0.0.0` を常時の
    /// listener に 1 本にまとめるので、別のプロセスが `<LAN の IP>:port` を持っている
    /// などでワイルドカードの bind が失敗しても、`127.0.0.1:port` に落として起動を
    /// 続ける（「loopback は常に、LAN は best-effort」）。落としたときの理由は
    /// [`RunningEngine::listen_error`] に残る。代わりも開けなければ `Err(Listen)`。
    pub fn with_loopback_fallback(mut self, config: ServerConfig) -> Self {
        self.loopback_fallback = Some(config);
        self
    }

    /// 常時の listener（[`OpenedEngine::with_loopback`]）のルーターで、**この PC からの
    /// 要求だけ**にこの PC からの接続の grant（`localDesktop`、[`crate::local_grant`]）を
    /// 開ける（`chronogazer-server`）。
    /// 「この PC から」は要求ごとに peer と Host の両方が loopback かで決める
    /// （[`crate::local_grant::local_access_middleware`]）。これが本当の境界で、常時の
    /// listener が `0.0.0.0` にまとめた 1 本でも、LAN からの要求は peer が LAN なので
    /// 閉じる（2026-10-14 オーナー決定。B1-5 では「loopback に bind できた listener
    /// だけ」と listener 単位で決めていた）。LAN 専用の listener（LAN の slot）と、後から
    /// LAN を入れ替えるときの [`RunningEngine::router`]（決定 9）は常に閉じる
    /// （多層の防御。LAN の IP に bind した listener に loopback の peer は来ない）。
    /// 発行の形（起動時にログインなしならそのモードのロール、ログイン必須なら設定
    /// `auth.local_grant`）は `start` で 1 回だけ決める。
    pub fn with_loopback_local_access(mut self) -> Self {
        self.loopback_local_access = true;
        self
    }

    /// 起動の後半（モジュール doc の 4.〜10.）。
    pub async fn start(self) -> Result<RunningEngine, EngineStartError> {
        let settings = self.settings();
        let OpenedEngine {
            joined,
            cfg,
            pool,
            mut db_pins,
            instance_lock,
            applied_restore,
            recovery_note,
            loopback,
            loopback_fallback,
            loopback_local_access,
            events,
        } = self;
        let label = cfg.log_label;

        // I2a: users/settings/audit/backup は banto の `banto_admin_services`。
        // バックエンドを問わない `Db` ハンドルを受けるので同じ pool を包んで渡す。
        let db = Db::Sqlite(pool.clone());
        let users = UsersService::new(db.clone())
            .with_reserved_usernames(crate::local_grant::reserved_usernames());
        if joined {
            let lan = match &cfg.listen {
                EngineListen::Disabled => None,
                EngineListen::BestEffort(config) | EngineListen::Required(config) => Some(config),
            };
            for listener in lan.into_iter().chain(&loopback).chain(&loopback_fallback) {
                if let Err(err) = crate::server_host::validate_joiner_bind(&listener.bind) {
                    close_then_release(&pool, &mut db_pins).await;
                    return Err(EngineStartError::Database(InitDbError::Storage(err)));
                }
            }
        }
        // banto v8: 起動時の検査（`crate::db::startup_check`）。満たさない DB では起動しない。
        let checked = if joined {
            crate::db::startup_check_joiner(&db).await.map(|()| None)
        } else {
            crate::db::startup_check(&db).await.map(Some)
        };
        let builtin_admin_id = match checked {
            Ok(id) => id,
            Err(err) => {
                close_then_release(&pool, &mut db_pins).await;
                return Err(EngineStartError::Database(crate::db::InitDbError::Storage(
                    err,
                )));
            }
        };
        let backup =
            BackupService::new(cfg.db_path.clone(), db.clone()).with_migrations(if joined {
                crate::db::sqlite_restore_manifest_joiner(&cfg.db_path)
            } else {
                crate::db::sqlite_restore_manifest()
            });
        // #383 段階2a / R1-B: レジストリ 3 サービス（テーブルは `init_db` が呼ぶ
        // `banto_tags::migrate` で作成済み）。#393: 表示グループ。
        // #1324 段 5: 接続の種別 `hub`（Hub 経由の接続）は消えた（banto-tags の migration 0028）。
        let plc_connections =
            PlcConnectionService::with_registry(pool.clone(), cfg.drivers.clone());
        let collection_groups =
            CollectionGroupService::with_registry(pool.clone(), cfg.drivers.clone());
        let tags = TagService::with_registry(pool.clone(), cfg.drivers.clone());
        let display_groups = DisplayGroupService::new(pool.clone());

        // #437（banto ADR-0019）: 監査は保留つき（DB に書けない監査は DB の隣の
        // `audit-spool/` に退避）。マイグレーションは済んでいるので、前回の実行で
        // 残った保留をここで 1 回流し込む。定期の流し込みは最後（10.）。
        let audit = build_audit_service(db, &cfg.db_path);
        flush_at_startup(&audit, label).await;
        // LAN のセッション（spec §8.2）。`login`/`login_failed` を監査に書き、
        // 要求のたびにアカウントを確かめ直す（banto v1.7.0 #204）。
        let (rest_auth, joiner) = match builtin_admin_id {
            Some(id) => (
                user_auth_state(users.clone(), audit.clone()).with_builtin_admin_id(id),
                None,
            ),
            None => {
                let result = async {
                    let disabled = settings.auth_config().await?.disabled;
                    let role =
                        crate::identity::open(&cfg.db_path, &pool, audit.clone(), cfg.host).await?;
                    let auth = role.auth_state();
                    if disabled {
                        auth.switch_auth_mode(banto_server::auth::AuthMode::NoLogin);
                    }
                    Ok((auth, Some(role)))
                }
                .await;
                match result {
                    Ok(pair) => pair,
                    Err(err) => {
                        close_then_release(&pool, &mut db_pins).await;
                        return Err(EngineStartError::Database(InitDbError::Storage(err)));
                    }
                }
            }
        };

        // Spec M17: `restore_applied` は監査サービスができた今記録する
        // （適用そのものは pool より前に済んでいる）。
        if let Some(applied) = &applied_restore {
            audit
                .record(AuditEntry {
                    actor_username: None,
                    actor_role: None,
                    actor_id: None,
                    actor_uid: None,
                    actor_kind: None,
                    action: "restore_applied",
                    resource: "backups",
                    entity_id: None,
                    detail: Some(serde_json::json!({
                        "preRestoreBackupFileName": applied.pre_restore_backup_file_name,
                    })),
                    origin: cfg.audit_origin,
                    result: "ok",
                })
                .await;
            println!(
                "{label}: 起動時にリストアを適用しました（適用前の自動バックアップ: {}）",
                applied.pre_restore_backup_file_name
            );
        }
        // 起動時の対処の窓で選ばれた対処（作り直し・バックアップからの戻し・
        // 保存先の変更）。DB を開けない間は書けないので、開けた今記録する。
        // 「もう一度確かめる」だけは何も変えない対処なので、`start` の失敗しうる処理
        // （保存先の書き込み確認・listener の bind）がすべて済んだ後に記録する（下）。
        // 失敗して窓へ戻る再試行に成功の行を残さない（#594 のオーナーレビュー P2）。
        if let Some(note) = &recovery_note {
            if note.choice != crate::startup_recovery::RecoveryChoice::RetryStoreCheck {
                audit.record(note.audit_entry(cfg.audit_origin)).await;
            }
        }

        // 起動時の剪定（spec M14「起動時に 1 回 + list 実行時に軽く」）。失敗しても
        // 起動は止めない。
        match settings.audit_config().await {
            Ok(config) => {
                if let Err(err) = audit
                    .prune(config.retention_days, config.retention_rows)
                    .await
                {
                    eprintln!("{label}: 起動時の監査ログの剪定に失敗しました: {err}");
                }
            }
            Err(err) => eprintln!("{label}: 監査ログの保持設定の読み取りに失敗しました: {err}"),
        }

        // #600 のレビュー: 合成の identity と同じ名前（`crate::local_grant::RESERVED_USERNAMES`）
        // のアカウントは、監査で資格情報なしのセッションと区別できない。今は作れないが、
        // それより前に作られた DB にあれば警告を出す（アカウントは変えない・起動も
        // 止めない）。その間、初期化後の `localDesktop` の発行は断る（fail closed。
        // `crate::local_grant::has_reserved_accounts`、#600 の Copilot レビュー）。
        if !joined {
            if let Ok(accounts) = users.list_users().await {
                let reserved = crate::local_grant::reserved_accounts(
                    accounts.iter().map(|account| account.username.as_str()),
                );
                if !reserved.is_empty() {
                    eprintln!(
                    "{label}: 警告: アカウント名 {} は、ログインなしのセッション（ログイン不要モード・この PC からの接続・閲覧公開）と同じ名前のため、監査ログで区別できません。解消するまで、この PC からの接続（localDesktop）は発行しません。別の名前のアカウントを作って移り、このアカウントを削除してください",
                    reserved.join("・")
                );
                }
            }
        }
        // 閲覧公開の種まき（`banto-serve` の `BANTO_VIEWER_PUBLIC`、admin-template
        // v3.0.0 と同じ）。保存済みの設定を読み書きするので `enabled`/bind/port は
        // 残る。失敗しても起動は止めない。
        if cfg.seed_viewer_public {
            match settings.server_config().await {
                Ok(config) => {
                    let seeded = ServerSettings {
                        viewer_public: true,
                        ..config
                    };
                    if let Err(err) = settings.set_server_config(&seeded).await {
                        eprintln!("{label}: 閲覧公開設定の保存に失敗しました: {err}");
                    }
                }
                Err(err) => eprintln!("{label}: サーバー設定の読み取りに失敗しました: {err}"),
            }
        }

        // #383 段階2b / R1-C: 収集。`data.dir` の相対パスは `data_base` 基準
        // （既定 `"./data/history"` をそのまま使うとプロセスの作業ディレクトリに書いて
        // しまう）。設定を読めなければ、`store_config_required` なら起動を止め
        // （pool を閉じて返す）、そうでなければ既定値で続行する。
        let store_settings = match store_config(&settings).await {
            Ok(store_settings) => store_settings,
            Err(err) if cfg.store_config_required => {
                // 読めないのが保存先（`data.dir`）そのものかを、pool を閉じる前に
                // 確かめる（起動時の対処の窓が「保存先を選び直す」を出すか決める）。
                let data_dir_unreadable = data_dir_value_unreadable(&pool).await;
                close_then_release(&pool, &mut db_pins).await;
                return Err(EngineStartError::StoreConfig {
                    source: err,
                    data_dir_unreadable,
                });
            }
            Err(err) => {
                eprintln!(
                    "{label}: 時系列データの保存設定の読み取りに失敗しました（既定値で続行します）: {err}"
                );
                Default::default()
            }
        };
        let (collect_data_dir, service_data_dir) = if cfg.host == ChronoGazerHost::Service {
            let checked = cfg
                .service_data_root
                .as_deref()
                .ok_or_else(|| "サービスのデータルートのハンドルがありません".to_string())
                .and_then(|root| open_service_data_dir(root, &store_settings.data_dir));
            match checked {
                Ok((dir, held)) => (dir, Some(held)),
                Err(reason) => {
                    close_then_release(&pool, &mut db_pins).await;
                    return Err(EngineStartError::StoreDirNotAllowed {
                        dir: resolve_data_dir(&cfg.data_base, &store_settings.data_dir),
                        reason,
                    });
                }
            }
        } else {
            (
                resolve_data_dir(&cfg.data_base, &store_settings.data_dir),
                None,
            )
        };
        // banto v8 への追従（docs/banto-v8-upgrade-plan.md §5 の 1、`crate::store_generation`）:
        // 保存先がこの DB の世代のものか。書き込みの確かめ（下）より前に、どの host でも確かめる
        // （断るときは保存先に何も書かない。旧い履歴が新しいタグに混ざらないため）。
        let generation = match crate::store_generation::db_generation(&settings).await {
            Ok(generation) => generation,
            Err(err) => {
                close_then_release(&pool, &mut db_pins).await;
                return Err(EngineStartError::StoreConfig {
                    source: err,
                    data_dir_unreadable: false,
                });
            }
        };
        let claimed = match &service_data_dir {
            Some(held) => {
                crate::store_generation::claim_managed_dir(held, &collect_data_dir, &generation)
            }
            None => crate::store_generation::claim_dir(&collect_data_dir, &generation),
        };
        if let Err(err) = claimed {
            close_then_release(&pool, &mut db_pins).await;
            return Err(EngineStartError::StoreGeneration(err));
        }
        // #392: 保存先に書き込めるか（`store_dir_check_required` のときだけ）。
        if cfg.store_dir_check_required {
            let check = match &service_data_dir {
                Some(held) => {
                    check_service_writable_dir(held).map_err(crate::startup_recovery::RecoveryError)
                }
                None => check_writable_dir(&collect_data_dir).await,
            };
            if let Err(err) = check {
                close_then_release(&pool, &mut db_pins).await;
                return Err(EngineStartError::StoreDirUnwritable {
                    dir: collect_data_dir,
                    reason: err.0,
                });
            }
        }
        // 7. listener の bind（ポートの確保だけ）。収集を始める前に失敗を決める
        // （モジュール doc の 7.）。常時の loopback（必須）が先。
        // 開けなければ代わり（`with_loopback_fallback`）を試し、理由を残す。
        let mut fallback_error = None;
        let bound_loopback = match &loopback {
            None => None,
            Some(config) => {
                let first = bind_listener(config.clone()).await;
                let result = match (first, &loopback_fallback) {
                    (Ok(bound), _) => Ok(bound),
                    (Err(err), Some(fallback)) => {
                        eprintln!(
                            "{label}: 待ち受け（{}:{}）を開けなかったため、{}:{} だけで続けます: {err}",
                            config.bind, config.port, fallback.bind, fallback.port
                        );
                        fallback_error = Some(err.to_string());
                        bind_listener(fallback.clone())
                            .await
                            .map_err(|source| (fallback.clone(), source))
                    }
                    (Err(source), None) => Err((config.clone(), source)),
                };
                match result {
                    Ok(bound) => Some(bound),
                    Err((config, source)) => {
                        close_then_release(&pool, &mut db_pins).await;
                        return Err(EngineStartError::Listen { config, source });
                    }
                }
            }
        };
        let (bound, listen_error) = match &cfg.listen {
            EngineListen::Disabled => (None, None),
            EngineListen::Required(config) => match bind_listener(config.clone()).await {
                Ok(bound) => (Some(bound), None),
                Err(source) => {
                    close_then_release(&pool, &mut db_pins).await;
                    return Err(EngineStartError::Listen {
                        config: config.clone(),
                        source,
                    });
                }
            },
            EngineListen::BestEffort(config) => match bind_listener(config.clone()).await {
                Ok(bound) => (Some(bound), None),
                Err(err) => {
                    // LAN が無くてもエンジンは動く（デスクトップの今の扱い）。
                    eprintln!("{label}: 起動時のLANアクセス開始に失敗しました: {err}");
                    (None, Some(err.to_string()))
                }
            },
        };

        // H2: 世代の一致と必須 listener の確保が済んでから、収集・配信の開始より先に
        // 出来事の正本を開く。値の収集とは独立なので、開けなくても値の収集は続ける。
        // サービスは tstore と同じ握った data.dir と記述子の形で events/ を開く。
        let service_data_dir = service_data_dir.map(|dir| {
            let expected = match &cfg.db_pin {
                DbPin::InRoot { expected } => expected.clone(),
                DbPin::Off => None,
            };
            (dir, expected)
        });
        let event_place = match &service_data_dir {
            Some((dir, expected)) => banto_tstore::DataPlace::Managed {
                dir: dir.clone(),
                expected: expected.clone(),
            },
            None => banto_tstore::DataPlace::Path(collect_data_dir.clone()),
        };
        let clock: Arc<dyn banto_tstore::Clock> = Arc::new(banto_tstore::SystemClock);
        let event_history = match banto_historian::events::EventStore::open(
            &event_place,
            clock.clone(),
            cfg.host.as_str(),
        )
        .await
        {
            Ok(store) => {
                if let Some(warning) = store.lock_warning() {
                    eprintln!("{label}: 出来事の記録の排他情報を保存できませんでした: {warning}");
                }
                CollectorEvents::Historian(crate::historian::event_writer::EventWriter::spawn(
                    Arc::new(store),
                    clock.clone(),
                ))
            }
            Err(err) => {
                eprintln!("{label}: 出来事の記録を開けなかったため、過去の出来事は読み書きできません: {err}");
                CollectorEvents::Unavailable
            }
        };
        let collect = CollectorService::with_event_history(
            pool.clone(),
            collect_data_dir,
            cfg.drivers.clone(),
            service_data_dir,
            clock.clone(),
            event_history,
        );

        // 8. 自動開始は spawn して投げっぱなし（失敗しても起動は止めず、
        // 理由は状態に残る）。レジストリを後から編集しても自動では再起動しない
        // （反映は `restart`）。
        {
            let collect = collect.clone();
            tokio::spawn(async move { collect.autostart().await });
        }
        // #538: 保持期間を過ぎた時系列データファイルの削除（起動時 + 日付が
        // 変わるたび）。
        // 掃除のタスクにも A1 の排他を持たせる（[`spawn_retention`]）。
        let instance_lock = Arc::new(instance_lock);
        let retention = {
            let (settings, collect) = (settings.clone(), collect.clone());
            spawn_retention(&instance_lock, move |stop| {
                banto_historian::retention::run(
                    crate::historian::retention_days_from(settings),
                    collect,
                    Arc::new(banto_tstore::SystemClock),
                    stop,
                )
            })
        };
        // #1306 段 3 の ①a: 締めた日の tstore のファイルを 2 段目へ書き出す（起動時 + 翌日の
        // 1 時）。保持の掃除と同じ止め方で、A1 の排他も持たせる。置き場がパス（デスクトップ）でも
        // サービスの握ったフォルダ（`DataPlace::Managed`、①b-2。握った根の下に辿らずに
        // `archive` を作る）でも同じに起こす（`banto_historian::archive::archive_root`）。
        let (alarm_feed, controller) = crate::alarm_feed::channel(cfg.db_path.clone(), cfg.host);
        let archive = {
            let collect = collect.clone();
            let pool = pool.clone();
            let events = match collect.event_history() {
                CollectorEvents::Historian(writer) => Some(writer.store().clone()),
                CollectorEvents::Legacy | CollectorEvents::Unavailable => None,
            };
            // #1232 段 4c。締めを帳票の計算待ちにせず、終了時は両方が終わるまで
            // 同じ排他と pool を保持する。起動直後の巡回より先に受け口を作る。
            Some(Arc::new(spawn_retention(
                &instance_lock,
                move |stop| async move {
                    let (tx, passes) = tokio::sync::watch::channel(());
                    tokio::join!(
                        // 収集の開始・停止とは独立。終了時は EventStore を閉じる前に待つ。
                        controller.run(pool.clone(), events.clone(), stop.clone()),
                        banto_historian::archive::run_with_pass_notifications(
                            collect,
                            events.clone(),
                            clock.clone(),
                            stop.clone(),
                            Some(tx),
                        ),
                        crate::reports::finals::xlsx::run(
                            pool.clone(),
                            event_place.clone(),
                            clock.clone(),
                            stop.clone()
                        ),
                        crate::reports::sweep::run(pool, event_place, events, clock, passes, stop),
                    );
                },
            )))
        };

        // #392 B2-1: この PC からの接続（`localDesktop`）の発行の形。常時の listener を
        // 開けた host（`chronogazer-server`）だけ、起動時に 1 回決める（ロールの変更は
        // 再起動で反映 - `crate::local_grant`）。bind のアドレス（`0.0.0.0` にまとめたか）
        // では決めない: 「この PC から」は要求ごとに peer と Host で確かめる
        // （2026-10-14 オーナー決定）。
        let always_on_local_access = loopback_local_access && bound_loopback.is_some();
        let local_grant = if always_on_local_access {
            LocalGrantStart::resolve(&settings, label).await
        } else {
            LocalGrantStart::Unsupported
        };
        let lan_slot = Arc::new(ServerSlot::default());
        let loopback_slot = Arc::new(ServerSlot::default());
        let always_on = loopback.clone().map(|config| AlwaysOnListener {
            config,
            slot: loopback_slot.clone(),
        });

        let services = EngineServices {
            alarm_feed,
            builtin_admin_id,
            joiner,
            users,
            settings,
            audit,
            backup,
            plc_connections,
            collection_groups,
            tags,
            display_groups,
            collect,
            rest_auth,
            events,
            pool,
            host: HostInfo::new(cfg.host, instance_lock.scope()),
            lan_slot: lan_slot.clone(),
            always_on,
            local_grant,
            settings_lock: Arc::new(AsyncMutex::new(())),
            log_label: label,
            lan_status: Arc::new(std::sync::Mutex::new(None)),
            backup_gate: Arc::new(BackupGate::default()),
        };

        let listen_error = listen_error.or(fallback_error);

        // 9. serve を始める。この PC からの接続の grant（#392 B2-1）は、
        // `loopback_local_access` なら常時の listener の、この PC からの要求（peer と
        // Host の両方が loopback）だけ（LAN の listener と後の入れ替えは閉じる）。
        // LAN の slot の listener は、その slot の書き込みの枠で serve し（ADR-0035 §7。
        // 後の適用で起こす世代と共有する）、「LAN の listener を通った」印を付ける
        // （#1401。`PUT /api/settings/server` はこの印があれば断る - `server_admin` の
        // モジュール doc「LAN の入れ替え」）。
        {
            let mut lan = lan_slot.lock().await;
            let server = bound.map(|bound: BoundServer| {
                lan.serve(bound, lan_listener_router(services.router(false)))
            });
            lan.live = server;
        }
        let loopback_server = bound_loopback
            .map(|bound: BoundServer| bound.serve(services.router(always_on_local_access)));
        loopback_slot.lock().await.live = loopback_server;

        // 10. 監査の保留の定期の流し込み（失敗しうる手順がすべて済んだ後）。
        let spool_flusher = services.audit.spawn_spool_flusher();
        if let Some(note) = &recovery_note {
            if note.choice == crate::startup_recovery::RecoveryChoice::RetryStoreCheck {
                services
                    .audit
                    .record(note.audit_entry(cfg.audit_origin))
                    .await;
            }
        }

        Ok(RunningEngine {
            services,
            server: lan_slot,
            loopback: loopback_slot,
            log_label: label,
            listen_error,
            background: std::sync::Mutex::new(BackgroundTasks {
                spool_flusher,
                retention: Arc::new(retention),
                archive,
            }),
            event_finish: AsyncMutex::new(None),
            #[cfg(test)]
            observations: std::sync::Mutex::new(None),
            db_pins: std::sync::Mutex::new(db_pins.holding_lock(&instance_lock)),
            _instance_lock: instance_lock,
        })
    }
}

/// 保持期間の掃除を spawn し、A1 の排他（の `Arc`）を掃除のタスクに持たせる。
/// 終了が時間切れで返り [`RunningEngine`] が drop されても、掃除が終わる
/// まで排他を返さない（別のプロセスが同じ DB を開いている間に、裏で掃除が
/// DB に触れない。PR #597 のレビュー）。
fn spawn_retention<F, Fut>(instance_lock: &Arc<InstanceGuard>, make: F) -> RetentionTask
where
    F: FnOnce(tokio::sync::watch::Receiver<bool>) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    banto_historian::retention::spawn_holding(instance_lock.clone(), make)
}

/// 終了で止める背景タスク。監査の保留の流し込みは abort、保持期間の掃除は
/// 止める合図を送って終わりを待つ（モジュール doc「終了の順序」の 2.・3.）。
/// 掃除は終わりを取れるまで**取り出さない**: 終了が時間切れで手順 3. の
/// 待ちを落としても、もう一度の `shutdown` がまだ走っている掃除を待つ
/// （[`banto_historian::retention`] の「止め方」、PR #597 のレビュー）。
struct BackgroundTasks {
    spool_flusher: Option<JoinHandle<()>>,
    retention: Arc<RetentionTask>,
    /// 2 段目への書き出し（#1306 段 3。置き場がパスでも握ったフォルダでも起こす）。止め方は保持の掃除と同じで、
    /// 終わりを待つのも同じ手順 6.（[`banto_historian::archive`]）。
    archive: Option<Arc<RetentionTask>>,
}

/// [`RunningEngine::shutdown`] の手順（[`ShutdownReport::completed`] に、
/// 済んだ順に入る）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownStep {
    /// 収集の取り消せない終了の印を立てた。
    Marked,
    /// 監査の保留の定期の流し込みを abort し、保持期間の掃除に止まる合図を
    /// 送った（どちらも待たない）。
    BackgroundTasksStopRequested,
    /// listener（LAN と常時の loopback）を止めた（走っていなければ何もしない。
    /// 上限で待つのをやめたときも、待つのをやめた時点で済んだものとする）。
    ListenerStopped,
    /// 収集を止めた（最終 flush。失敗は [`ShutdownReport::collect_stop_error`]）。
    CollectStopped,
    /// 収集から受け取った出来事と欠けの記録を流し込む処理が終わった。
    EventsDrained,
    /// 保持期間の掃除が終わった（掃除の途中なら終わってから）。収集の停止の後
    /// （モジュール doc の 6.）。
    RetentionStopped,
    /// 出来事の正本を閉じ終えた。
    EventStoreClosed,
    /// SQLite の pool を閉じた。
    PoolClosed,
}

/// [`RunningEngine::shutdown`] の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShutdownReport {
    /// 済んだ手順（順に）。予算が切れたらそこで途切れる。
    pub completed: Vec<ShutdownStep>,
    /// `CollectorService::stop` の失敗（最終 flush）の文言。
    pub collect_stop_error: Option<String>,
    /// 予算以内に終わらず、途中で切り上げた。
    pub timed_out: bool,
    /// listener の停止を [`listener_stop_cap`] で待ちきれず、裏に残して次へ進んだ
    /// （開いたままの要求があった）。
    pub listener_stop_abandoned: bool,
    /// 渡された予算。
    pub budget: Duration,
}

/// 終了で listener の停止を待つ上限（モジュール doc「終了の順序」の 3.）。予算の
/// 4 分の 1、最大 1 秒。残りを最終 flush（収集の停止）以降に回す。
pub fn listener_stop_cap(budget: Duration) -> Duration {
    (budget / 4).min(Duration::from_secs(1))
}

/// 動いているエンジン（[`OpenedEngine::start`]）。
pub struct RunningEngine {
    services: EngineServices,
    server: Arc<ServerSlot>,
    /// 常時の loopback の listener（[`OpenedEngine::with_loopback`]）。入れ替えない。
    loopback: Arc<ServerSlot>,
    log_label: &'static str,
    listen_error: Option<String>,
    background: std::sync::Mutex<BackgroundTasks>,
    /// 正本を閉じる処理は予算切れで中断せず、次の shutdown でも待ち直せる。
    event_finish: AsyncMutex<Option<JoinHandle<Result<(), String>>>>,
    /// テスト専用: `Some` なら、終了の各手順の直前の状態を記録する。
    #[cfg(test)]
    observations: std::sync::Mutex<Option<Vec<ShutdownObservation>>>,
    /// 設定 DB の握り（#623 PR2b、[`DbPin::InRoot`] のときだけ）。[`RunningEngine::shutdown`]
    /// で pool を閉じ終えた後に離す。閉じ終える前に予算が切れた（`timed_out`）まま drop
    /// されたら、握りと（持たせた写しの）A1 の排他を離さず、プロセスの終わりまで持つ
    /// （`DbPins` の doc。サービスは時間切れなら緩めずに終了コード 5 で終わる）。
    db_pins: std::sync::Mutex<DbPins>,
    /// A1 の排他。drop で返る（モジュール doc）。
    /// 保持期間の掃除のタスクも同じ `Arc` を持つので、排他が返るのは両方が
    /// いなくなったとき（[`spawn_retention`]）。
    _instance_lock: Arc<InstanceGuard>,
}

/// 終了の停止タスクの本体（[`RunningEngine::shutdown`] が slot ごとに裏で走らせる）。
///
/// slot の lock（`inner`）は await を挟んで持たない。常時の listener の上の処理が状態の
/// 表示（`server_admin::current_status`）などで slot の lock を待つので、停止がそれを
/// 持ったまま処理の終わりを待つと、終われる処理が上限まで残る。停止の進み具合の追跡は
/// `stop_gate`（停止タスクだけが使う）で行う: 終了をもう一度呼んだとき、次の停止タスクは
/// 前のタスクが残りを登録し終えるまで `stop_gate` で待ち（この待ちは親の上限の区間に
/// 含まれる）、その後に slot の残りを見て自身の上限の範囲で待つ。
async fn stop_slot_until(
    slot: Arc<ServerSlot>,
    deadline: tokio::time::Instant,
    label: &'static str,
    which: &'static str,
) {
    let left = || deadline.saturating_duration_since(tokio::time::Instant::now());
    let _gate = slot.stop_gate.lock().await;
    let live = slot.inner.lock().await.live.take();
    let remaining = match live {
        Some(running) => running.stop_waiting_writes_for(left()).await.remaining(),
        None => None,
    };
    let mut pending = {
        let mut state = slot.inner.lock().await;
        if let Some(remaining) = remaining {
            state.leftover_writes.add(remaining);
        }
        state.leftover_writes.clone()
    };
    pending.wait(left()).await;
    let mut state = slot.inner.lock().await;
    state.leftover_writes.prune();
    if state.leftover_writes.count() > 0 {
        eprintln!(
            "{label}: {which}の待ち受けを止めましたが、処理中の書き込みが{}件残ったまま終了へ進みます: {}",
            state.leftover_writes.count(),
            state.leftover_writes.audit_detail()["operations"]
        );
    }
    // 残りを slot に足し終えた後、`stop_gate`（`_gate`）を離す前に数える。
    #[cfg(test)]
    slot.finished_stops.fetch_add(1, Ordering::SeqCst);
}

impl RunningEngine {
    /// 各サービスのハンドル。
    pub fn services(&self) -> &EngineServices {
        &self.services
    }

    /// LAN の listener の入れ物（デスクトップの `server_apply` が入れ替える）。
    /// バックアップの REST の受け付けの門（[`BackupGate`]。#623 PR-3）。
    pub fn backup_gate(&self) -> &Arc<BackupGate> {
        &self.services.backup_gate
    }

    pub fn server_slot(&self) -> &Arc<ServerSlot> {
        &self.server
    }

    /// 常時の loopback の listener の実際のアドレス（[`OpenedEngine::with_loopback`]
    /// を使っていなければ `None`）。`run\endpoint.json` の `port` に使う。
    pub async fn loopback_addr(&self) -> Option<SocketAddr> {
        self.loopback.local_addr().await
    }

    /// LAN に出すルーター（この PC からの接続の grant は閉じたまま）。listener を
    /// 入れ替えるときに使う。
    pub fn router(&self) -> Router {
        self.services.router(false)
    }

    /// [`EngineListen::BestEffort`] の待ち受けを開けなかったとき、または常時の
    /// listener を代わり（[`OpenedEngine::with_loopback_fallback`]）に落としたときの理由。
    pub fn listen_error(&self) -> Option<&str> {
        self.listen_error.as_deref()
    }

    /// 終了（モジュール doc「終了の順序」）。何度呼んでもよい（2 回目以降は
    /// 止めるものが残っていない。ただし前回が時間切れで保持期間の掃除が
    /// まだ終わっていなければ、それを待つ）が、同時に 2 回走らせないのは呼び出し側の
    /// 責任（デスクトップは `ExitCleanupOnce`）。
    pub async fn shutdown(&self, budget: Duration) -> ShutdownReport {
        let label = self.log_label;
        let services = &self.services;
        let mut completed = Vec::new();

        // 1. 取り消せない印（予算の外、待たない）。
        self.observe(ShutdownStep::Marked);
        let _ = services.collect.begin_shutdown();
        completed.push(ShutdownStep::Marked);

        // 2. 背景タスク（流し込みは abort、掃除は合図だけ。どちらも待たない）。
        self.observe(ShutdownStep::BackgroundTasksStopRequested);
        let (retention, archive) = {
            let mut background = self
                .background
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(handle) = background.spool_flusher.take() {
                handle.abort();
            }
            background.retention.request_stop();
            if let Some(archive) = &background.archive {
                archive.request_stop();
            }
            (background.retention.clone(), background.archive.clone())
        };
        completed.push(ShutdownStep::BackgroundTasksStopRequested);

        let mut collect_stop_error = None;
        let mut listener_stop_abandoned = false;
        // 待つのをやめたときに裏へ残す停止のタスク（`cleanup` の外に置き、予算切れで
        // `cleanup` が捨てられても handle を失わない）。
        let mut stops: Vec<JoinHandle<()>> = Vec::new();
        let cleanup = async {
            // 3. 消費者（LAN、続いて常時の loopback）。
            // 停止は裏のタスクで並べて始め、上限までだけ待つ（モジュール doc の 3.）。
            self.observe(ShutdownStep::ListenerStopped);
            // slot の lock の取得も上限の区間に含める（#598 の Copilot の指摘）: デスク
            // トップの `server_apply` は適用の間ずっと slot の lock を持ち、その中で古い
            // listener の graceful な停止（最大 5 秒）を待つので、lock を上限の外で待つと
            // 予算を使い切って最終 flush を飛ばしうる。上限で待つのをやめたタスクは、
            // lock が空き次第そのとき slot にあるもの（適用が置いた新しい listener を
            // 含む）を取り出して止める - 終了の後に listener を残さない。
            //
            // #1401（ADR-0035 §8 のヘッドレスの扱い）: 止めた listener に残った書き込みと、
            // 前の適用が残した書き込み（`leftover_writes`）を、プールを閉じる前に同じ上限の
            // 中で待つ。上限を過ぎても残っていれば打ち切らず、ログに残して先へ進む。
            let cap = listener_stop_cap(budget);
            let deadline = tokio::time::Instant::now() + cap;
            for (slot, which) in [(&self.server, "LAN"), (&self.loopback, "常時")] {
                let slot = Arc::clone(slot);
                stops.push(tokio::spawn(stop_slot_until(slot, deadline, label, which)));
            }
            let waited =
                tokio::time::timeout(cap, futures_util::future::join_all(stops.iter_mut())).await;
            if waited.is_err() {
                listener_stop_abandoned = true;
                eprintln!(
                    "{label}: 待ち受けの停止が{}ミリ秒で終わらなかった（開いたままの要求がある）ため、待たずに収集の停止へ進みます。",
                    cap.as_millis()
                );
            }
            completed.push(ShutdownStep::ListenerStopped);

            // 4. 書き手（収集）。走っていなければ何もしない（冪等）。失敗しても
            // 終了は止めない。
            self.observe(ShutdownStep::CollectStopped);
            loop {
                match services.collect.stop().await {
                    Ok(result) if result.pending => continue,
                    Ok(_) => break,
                    Err(err) => {
                        eprintln!("{label}: 終了時の収集の停止に失敗しました: {err}");
                        collect_stop_error = Some(err.to_string());
                        break;
                    }
                }
            }
            completed.push(ShutdownStep::CollectStopped);

            // 5. 収集から受け取った出来事と欠けを確定する。正本はまだ閉じない。
            self.observe(ShutdownStep::EventsDrained);
            if let CollectorEvents::Historian(writer) = services.collect.event_history() {
                if let Err(err) = writer.drain().await {
                    eprintln!("{label}: 終了時の出来事の記録の流し込みに失敗しました: {err}");
                }
            }
            completed.push(ShutdownStep::EventsDrained);

            // 6. 保持期間の掃除の終わり（abort しない。設定 DB を読むので pool より前。
            // 収集の停止の後に待つ - モジュール doc の 6.）。前回の終了が時間切れで
            // ここを落としていても、まだ走っている掃除を待つ（終わっていなければ
            // `RetentionStopped` を報告せず、pool も閉じない）。
            self.observe(ShutdownStep::RetentionStopped);
            // #1306 段 3: 2 段目への書き出しも同じ位置で終わりを待つ（tstore のファイルを
            // 読むので収集の停止の後。行の塊の間で合図を見て、公開せずに抜ける）。
            if let Some(archive) = &archive {
                archive.stop().await;
            }
            retention.stop().await;
            completed.push(ShutdownStep::RetentionStopped);

            // 7. 締める処理も止まった後に、最後の書き込みと正常終了の印を確定して閉じる。
            self.observe(ShutdownStep::EventStoreClosed);
            if let CollectorEvents::Historian(writer) = services.collect.event_history() {
                let mut finish = self.event_finish.lock().await;
                let handle = finish.get_or_insert_with(|| {
                    let writer = writer.clone();
                    tokio::spawn(async move { writer.finish().await })
                });
                match handle.await {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => {
                        eprintln!("{label}: 出来事の記録を正常終了できませんでした: {err}")
                    }
                    Err(err) => eprintln!("{label}: 出来事の記録の終了処理に失敗しました: {err}"),
                }
                *finish = None;
            }
            completed.push(ShutdownStep::EventStoreClosed);

            // 8. みんなが書き込む先（設定 DB）。
            self.observe(ShutdownStep::PoolClosed);
            services.pool.close().await;
            // #623 PR2b: 閉じ終えたので設定 DB の握りを離す（予算が切れてここまで来なければ
            // 離さない - `db_pins` の doc）。
            self.db_pins
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .release();
            completed.push(ShutdownStep::PoolClosed);
        };
        let timed_out = tokio::time::timeout(budget, cleanup).await.is_err();
        if timed_out {
            eprintln!(
                "{label}: 終了時の後始末が{}秒以内に終わらなかったため、途中で切り上げて終了します。",
                budget.as_secs()
            );
        }
        // 待ち切れなかった停止のタスクは裏に残す（handle は捨ててよい。サービスの STOP は
        // 緩める前にランタイムごと終わらせるので、残った停止のタスクも開いていた要求も
        // そこで止まる - #623 PR-3 のオーナーレビュー P1）。
        drop(stops);
        ShutdownReport {
            completed,
            collect_stop_error,
            timed_out,
            listener_stop_abandoned,
            budget,
        }
    }

    #[cfg(not(test))]
    fn observe(&self, _step: ShutdownStep) {}

    #[cfg(test)]
    fn observe(&self, step: ShutdownStep) {
        let mut slot = self
            .observations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(observations) = slot.as_mut() {
            observations.push(ShutdownObservation {
                before: step,
                marked: self.services.collect.shutdown_marked(),
                listener_open: [&self.server, &self.loopback].iter().any(|slot| {
                    slot.inner
                        .try_lock()
                        .map(|server| server.live.is_some())
                        .unwrap_or(true)
                }),
                collecting: self.services.collect.state().is_collecting(),
                pool_closed: self.services.pool.is_closed(),
            });
        }
    }
}

/// テスト専用: 終了の手順 `before` の直前の実際の状態。
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
struct ShutdownObservation {
    before: ShutdownStep,
    marked: bool,
    listener_open: bool,
    collecting: bool,
    pool_closed: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collect::{CollectEventRow, CollectorState, EventPage, Readout};
    use crate::test_support::TempDir;
    use banto_plc::ramp::{self, RampProtocol};
    use banto_tags::{CollectionGroupInput, PlcConnectionInput, TagInput};
    use std::time::Instant;

    mod alarm_acceptance;
    mod event_acceptance;

    fn config(dir: &Path, listen: EngineListen) -> EngineConfig {
        let db_path = dir.join("chronogazer.sqlite3");
        EngineConfig {
            drivers: crate::test_support::drivers(),
            data_base: EngineConfig::db_dir_of(&db_path),
            service_data_root: None,
            db_pin: DbPin::Off,
            db_path,
            host: ChronoGazerHost::Serve,
            listen,
            seed_viewer_public: false,
            log_label: "engine-test",
            audit_origin: "rest",
            store_config_required: false,
            store_dir_check_required: false,
        }
    }

    #[tokio::test]
    async fn joined_profile_rejects_every_plain_lan_listener_and_never_falls_back() {
        let dir = TempDir::new();
        let cfg = config(dir.path(), EngineListen::Disabled);
        crate::db::init_db_joiner(&cfg.db_path)
            .await
            .unwrap()
            .close()
            .await;
        let lan = ServerConfig {
            bind: "0.0.0.0".to_string(),
            port: 0,
        };
        for mode in 0..4 {
            let opened = EngineRuntime::open(config(dir.path(), EngineListen::Disabled))
                .await
                .unwrap();
            assert!(opened.is_joiner());
            let opened = match mode {
                0 => opened.with_listen(EngineListen::Required(lan.clone())),
                1 => opened.with_listen(EngineListen::BestEffort(lan.clone())),
                2 => opened.with_loopback(lan.clone()),
                _ => opened
                    .with_loopback(loopback_any_port())
                    .with_loopback_fallback(lan.clone()),
            };
            assert!(matches!(opened.start().await,
                Err(EngineStartError::Database(InitDbError::Storage(BantoError::BadRequest(message)))) if message.contains("ループバック")));
        }
        // loopback だけでも資格が無ければ自前の認証に切り替えない。
        let opened = EngineRuntime::open(cfg).await.unwrap();
        assert!(opened
            .with_loopback(loopback_any_port())
            .start()
            .await
            .is_err());
    }

    fn loopback_any_port() -> ServerConfig {
        ServerConfig {
            bind: "127.0.0.1".to_string(),
            port: 0,
        }
    }

    async fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !cond() {
            assert!(
                Instant::now() < deadline,
                "{what} が 20 秒以内に成り立たなかった"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// B1-4: 本番と同じ組み立ての listener が `GET /api/host` に未認証で答え、
    /// host 種別と A1 の排他の単位（DB のパスのハッシュ）を返す。DB のパスは出ない。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn api_host_answers_unauthenticated_with_kind_and_scope_but_no_path() {
        let dir = TempDir::new();
        let mut cfg = config(dir.path(), EngineListen::Required(loopback_any_port()));
        cfg.host = ChronoGazerHost::Server;
        let db_path = cfg.db_path.clone();
        let engine = EngineRuntime::start(cfg).await.expect("start");
        let addr = engine.server_slot().local_addr().await.expect("listening");

        let (expected_scope, _) = banto_instance_lock::path_scope_id(&db_path).unwrap();
        let client = reqwest::Client::new();
        let url = format!("http://{addr}/api/host");
        let response = client
            .get(&url)
            .header("X-Banto-Client", "banto")
            .send()
            .await
            .expect("send");
        assert_eq!(response.status(), 200);
        let json: serde_json::Value =
            serde_json::from_str(&response.text().await.expect("text")).expect("json");
        assert_eq!(json["product"], "chronogazer");
        assert_eq!(json["hostKind"], "server");
        assert_eq!(json["scope"], expected_scope.as_str());
        assert!(!json.to_string().contains(dir.path().to_str().unwrap()));

        // ヘッダが無ければ他の /api と同じく 403。
        let no_header = client.get(&url).send().await.expect("send");
        assert_eq!(no_header.status(), 403);

        engine.shutdown(Duration::from_secs(15)).await;
    }

    /// 排他の競合では `Err(InstanceLock)` を返し、DB・監査の保留・バックアップの
    /// どれにも触れない（ファイルもディレクトリも作らない）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn lock_conflict_is_an_error_and_does_not_touch_the_db() {
        let dir = TempDir::new();
        let cfg = config(dir.path(), EngineListen::Disabled);
        let db_path = cfg.db_path.clone();
        let _held = acquire_for_db(&db_path, ChronoGazerHost::Desktop).expect("先に取る");

        let err = match EngineRuntime::start(cfg).await {
            Ok(_) => panic!("同じ DB の 2 つ目の起動が通った"),
            Err(err) => err,
        };
        assert!(
            matches!(
                err,
                EngineStartError::InstanceLock(InstanceLockFailure::AlreadyRunning { .. })
            ),
            "{err:?}"
        );
        assert!(!db_path.exists(), "排他を取れないのに DB を作った");
        assert!(!dir.path().join("audit-spool").exists());
        assert!(!dir.path().join("backups").exists());
        assert!(!dir.path().join("data").exists());
    }

    /// DB を開けない（DB のパスがディレクトリ）ときは `Err(Database)`。
    /// 排他は返っている（もう一度取れる）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unopenable_db_is_an_error() {
        let dir = TempDir::new();
        let cfg = config(dir.path(), EngineListen::Disabled);
        let db_path = cfg.db_path.clone();
        std::fs::create_dir_all(&db_path).expect("DB のパスにディレクトリを置く");

        let err = match EngineRuntime::start(cfg).await {
            Ok(_) => panic!("ディレクトリを DB として開けた"),
            Err(err) => err,
        };
        assert!(
            matches!(err, EngineStartError::Database(InitDbError::Storage(_))),
            "{err:?}"
        );
        drop(
            acquire_for_db(&db_path, ChronoGazerHost::Serve)
                .expect("失敗した起動の後は排他が返っている"),
        );
    }

    /// 必須の待ち受けを開けないときは `Err(Listen)` を返し、排他と pool を返す
    /// （同じ DB でもう一度起動できる）。収集は始めていない。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn busy_required_port_is_an_error_and_releases_everything() {
        let dir = TempDir::new();
        let occupied = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = occupied.local_addr().expect("addr").port();
        let cfg = config(
            dir.path(),
            EngineListen::Required(ServerConfig {
                bind: "127.0.0.1".to_string(),
                port,
            }),
        );

        let err = match EngineRuntime::start(cfg).await {
            Ok(_) => panic!("使用中のポートで起動できた"),
            Err(err) => err,
        };
        assert!(
            matches!(&err, EngineStartError::Listen { config, .. } if config.port == port),
            "{err:?}"
        );

        // 同じ DB で、もう一度（今度は待ち受けなしで）起動できる。
        let engine = EngineRuntime::start(config(dir.path(), EngineListen::Disabled))
            .await
            .expect("失敗した起動の後に同じ DB で起動できる");
        let report = engine.shutdown(Duration::from_secs(10)).await;
        assert!(!report.timed_out);
    }

    /// 保存設定 `data.dir` を読めない DB（値を TEXT として読めない BLOB にする。
    /// 監査の設定は読める）で、
    /// `store_config_required` なら `Err(StoreConfig)` を返して排他と pool を返し、
    /// 収集のデータディレクトリを作らない。`false` なら既定値で起動を続ける
    /// （`banto-serve` の今までの扱い）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unreadable_store_config_stops_only_when_required() {
        let dir = TempDir::new();
        let opened = EngineRuntime::open(EngineConfig {
            drivers: crate::test_support::drivers(),
            store_config_required: true,
            ..config(dir.path(), EngineListen::Required(loopback_any_port()))
        })
        .await
        .expect("open");
        let db_path = dir.path().join("chronogazer.sqlite3");
        sqlx::query("INSERT INTO settings (key, value) VALUES ('data.dir', X'FF00FE')")
            .execute(opened.pool())
            .await
            .expect("data.dir を読めない値にする");
        let err = match opened.start().await {
            Ok(_) => panic!("保存設定を読めないのに起動した"),
            Err(err) => err,
        };
        assert!(
            matches!(
                err,
                EngineStartError::StoreConfig {
                    data_dir_unreadable: true,
                    ..
                }
            ),
            "{err:?}"
        );
        assert!(!dir.path().join("data").exists(), "収集の置き場を作った");
        drop(
            acquire_for_db(&db_path, ChronoGazerHost::Serve)
                .expect("失敗した起動の後は排他が返っている"),
        );

        // 必須でなければ既定値で続行する。
        let engine = EngineRuntime::start(config(dir.path(), EngineListen::Disabled))
            .await
            .expect("既定値で続行する");
        let report = engine.shutdown(Duration::from_secs(10)).await;
        assert!(!report.timed_out);
    }

    /// #392 B1-5: 常時の loopback と LAN の 2 本を同時に待ち受け、`/api/host` に
    /// どちらからも答え、終了で両方が閉じる。`loopback_addr` は loopback の方。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn loopback_and_lan_listeners_serve_together_and_both_stop() {
        let dir = TempDir::new();
        let engine = EngineRuntime::open(config(dir.path(), EngineListen::Disabled))
            .await
            .expect("open")
            .with_loopback(loopback_any_port())
            .with_listen(EngineListen::BestEffort(loopback_any_port()))
            .start()
            .await
            .expect("start");
        let loopback = engine.loopback_addr().await.expect("loopback");
        let lan = engine.server_slot().local_addr().await.expect("lan");
        assert_ne!(loopback, lan, "2 本の別々の listener");
        let client = reqwest::Client::new();
        for addr in [loopback, lan] {
            let response = client
                .get(format!("http://{addr}/api/host"))
                .header("X-Banto-Client", "banto")
                .send()
                .await
                .expect("send");
            assert_eq!(response.status(), 200, "{addr}");
        }
        let report = engine.shutdown(Duration::from_secs(10)).await;
        assert!(!report.timed_out);
        assert!(
            std::net::TcpStream::connect(loopback).is_err(),
            "loopback が残った"
        );
        assert!(std::net::TcpStream::connect(lan).is_err(), "LAN が残った");
        assert_eq!(engine.loopback_addr().await, None);
    }

    /// #598 の Copilot の指摘: デスクトップの `server_apply` のように LAN の slot の lock を
    /// 持ったまま止まっている者がいても、終了は上限で listener の待ちをやめて収集を止め、
    /// `collection_stopped` が残る。lock が空いたら、そのとき slot にある listener
    /// （適用が置いた新しいもの）も止める。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_held_server_slot_lock_does_not_skip_the_final_flush() {
        let dir = TempDir::new();
        let sim = ramp::start(RampProtocol::ModbusTcp).await;
        let cfg = config(dir.path(), EngineListen::Required(loopback_any_port()));
        let opened = EngineRuntime::open(cfg).await.expect("open");
        register_modbus(opened.pool(), sim.addr().port()).await;
        let engine = opened.start().await.expect("start");
        let collect = engine.services().collect.clone();
        wait_until("自動開始で収集が走ること", || {
            matches!(collect.state(), CollectorState::Running { .. })
        })
        .await;

        // 適用の途中: slot の lock を持ったまま、終了の予算より長く止まる。
        let slot = engine.server_slot().clone();
        let (locked_tx, locked_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let applier = tokio::spawn(async move {
            let guard = slot.lock().await;
            let _ = locked_tx.send(());
            let _ = release_rx.await;
            drop(guard);
        });
        locked_rx.await.expect("lock を取った");

        // 実際のヘッドレスの終了と同じ予算で、listener の lock は終了後まで保持する。
        // listener の待機上限自体は別の単体試験で確かめる。ここでは最終 flush を確かめる。
        let budget = Duration::from_secs(15);
        let report = engine.shutdown(budget).await;
        assert!(!report.timed_out, "{report:?}");
        assert!(report.listener_stop_abandoned);
        assert!(report.completed.contains(&ShutdownStep::CollectStopped));
        let lan = engine.server_slot().clone();

        // lock が空けば、裏の停止のタスクが残っていた listener を止める（サービスの STOP は
        // これを待たず、緩める前にランタイムごと終わらせる - オーナーレビュー P1）。
        let _ = release_tx.send(());
        applier.await.unwrap();
        wait_until("裏の停止で LAN の slot が空になること", || {
            lan.inner
                .try_lock()
                .map(|s| s.live.is_none())
                .unwrap_or(false)
        })
        .await;

        let data_dir = engine.services().collect.data_dir().to_path_buf();
        drop(engine);
        let rows = reopen_event_rows(data_dir).await;
        assert_eq!(
            rows.first().map(|row| row.kind.as_str()),
            Some("collection_stopped")
        );
    }

    /// listener の停止を待つ上限は予算の 4 分の 1、最大 1 秒（最終 flush の予算を残す）。
    #[test]
    fn listener_stop_cap_leaves_most_of_the_budget_to_the_final_flush() {
        assert_eq!(
            listener_stop_cap(Duration::from_millis(3_500)),
            Duration::from_millis(875)
        );
        assert_eq!(
            listener_stop_cap(Duration::from_secs(5)),
            Duration::from_secs(1)
        );
        assert_eq!(
            listener_stop_cap(Duration::from_secs(15)),
            Duration::from_secs(1)
        );
    }

    /// `POST /api/auth/grant/localDesktop` の HTTP の状態（この PC からの接続。banto v8 で
    /// 初回セットアップ `POST /api/auth/setup` は無くなったので、listener が開いているかは
    /// これで見る。新しい DB はログインなしで、常時の listener なら admin で発行する）。
    async fn post_local_grant(addr: SocketAddr) -> u16 {
        reqwest::Client::new()
            .post(format!("http://{addr}/api/auth/grant/localDesktop"))
            .header("X-Banto-Client", "banto")
            .send()
            .await
            .expect("send")
            .status()
            .as_u16()
    }

    /// 管理者のアカウント `testadmin`（パスワード `admin-pass-1`）を作る（banto v8 で初回
    /// セットアップは無くなった。前は `POST /api/auth/setup` で作っていた）。
    async fn create_test_admin(engine: &RunningEngine) {
        engine
            .services()
            .users
            .create_user(
                "testadmin",
                "admin-pass-1",
                "管理者",
                crate::users::Role::Admin,
            )
            .await
            .expect("create_user");
    }

    /// 起動の前に、管理者 `testadmin`（パスワード `admin-pass-1`）を作ってログイン必須にする
    /// （banto v8 の新しい DB はログインなしで始まり、ログインなしの間は閲覧公開なしの
    /// LAN を開けない。前の DB は既定でログイン必須だった）。`local_grant` を渡せば
    /// `auth.local_grant` も書く（起動時に決まる `localDesktop` の権限）。
    async fn require_login_with_admin(opened: &OpenedEngine, local_grant: Option<&str>) {
        crate::users::UsersService::new(crate::db::Db::Sqlite(opened.pool().clone()))
            .create_user(
                "testadmin",
                "admin-pass-1",
                "管理者",
                crate::users::Role::Admin,
            )
            .await
            .expect("create_user");
        let settings = opened.settings();
        settings.set("auth.disabled", "false").await.unwrap();
        if let Some(role) = local_grant {
            settings
                .set(crate::local_grant::LOCAL_GRANT_SETTING_KEY, role)
                .await
                .unwrap();
        }
    }

    /// bind できないアドレス（TEST-NET-3。この PC のアドレスではない）。
    fn unbindable() -> ServerConfig {
        ServerConfig {
            bind: "203.0.113.1".to_string(),
            port: 0,
        }
    }

    /// #598 のレビュー: 常時の listener（`0.0.0.0` にまとめたもの）を開けなくても、
    /// 代わりの `127.0.0.1` に落として起動を続け、理由を残す。落とした先は loopback
    /// なのでこの PC からの接続（`localDesktop`）が開く。代わりが無ければ `Err(Listen)`（反証の対照）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unbindable_primary_falls_back_to_loopback_and_keeps_running() {
        let dir = TempDir::new();
        let engine = EngineRuntime::open(config(dir.path(), EngineListen::Disabled))
            .await
            .expect("open")
            .with_loopback(unbindable())
            .with_loopback_fallback(loopback_any_port())
            .with_loopback_local_access()
            .start()
            .await
            .expect("代わりの loopback で起動を続ける");
        let addr = engine.loopback_addr().await.expect("loopback");
        assert!(addr.ip().is_loopback(), "{addr}");
        assert!(engine.listen_error().is_some(), "落とした理由が残らない");
        assert_eq!(post_local_grant(addr).await, 200);
        assert!(!engine.shutdown(Duration::from_secs(10)).await.timed_out);
        drop(engine);

        // 代わりが無ければ起動を止める。
        let result = EngineRuntime::open(config(dir.path(), EngineListen::Disabled))
            .await
            .expect("open")
            .with_loopback(unbindable())
            .start()
            .await;
        assert!(matches!(result, Err(EngineStartError::Listen { .. })));
    }

    /// #392 B1-5: 常時の loopback は必須。ポートが塞がっていれば LAN が無くても
    /// `Err(Listen)` で戻り、排他と pool を返す（同じ DB でもう一度起動できる）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn busy_loopback_port_is_an_error_and_releases_everything() {
        let dir = TempDir::new();
        let occupied = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = occupied.local_addr().expect("addr").port();
        let result = EngineRuntime::open(config(dir.path(), EngineListen::Disabled))
            .await
            .expect("open")
            .with_loopback(ServerConfig {
                bind: "127.0.0.1".to_string(),
                port,
            })
            .start()
            .await;
        match result {
            Ok(_) => panic!("塞がった loopback のポートで起動できた"),
            Err(EngineStartError::Listen { config, .. }) => assert_eq!(config.port, port),
            Err(other) => panic!("{other:?}"),
        }
        let engine = EngineRuntime::start(config(dir.path(), EngineListen::Disabled))
            .await
            .expect("失敗した起動の後に同じ DB で起動できる");
        assert!(!engine.shutdown(Duration::from_secs(10)).await.timed_out);
    }

    /// 任意の待ち受けを開けないときは起動を続け、理由を残す。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn busy_best_effort_port_keeps_the_engine() {
        let dir = TempDir::new();
        let occupied = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = occupied.local_addr().expect("addr").port();
        let engine = EngineRuntime::start(config(
            dir.path(),
            EngineListen::BestEffort(ServerConfig {
                bind: "127.0.0.1".to_string(),
                port,
            }),
        ))
        .await
        .expect("任意の待ち受けの失敗では起動は止まらない");
        assert!(engine.listen_error().is_some());
        assert_eq!(engine.server_slot().local_addr().await, None);
        let report = engine.shutdown(Duration::from_secs(10)).await;
        assert!(!report.timed_out);
        assert!(engine.services().pool.is_closed());
    }

    /// 保持期間の掃除が終了の予算より長いとき: 1 回目の `shutdown` は時間切れで
    /// 掃除の待ちを落とすが、掃除のタスクは追い続ける。2 回目の `shutdown` は
    /// 掃除がまだ走っていれば `RetentionStopped` を報告せず（pool も閉じない）、
    /// 掃除を放せば待って最後まで終える（PR #597 のレビュー）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_again_waits_for_a_retention_sweep_that_outlived_the_budget() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = TempDir::new();
        let engine = EngineRuntime::start(config(dir.path(), EngineListen::Disabled))
            .await
            .expect("start");

        // 掃除を「途中で止まっている掃除」（合図を見ずに `release` を待つ）に差し替える。
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let finished = Arc::new(AtomicBool::new(false));
        let stuck = {
            let (entered, release, finished) = (entered.clone(), release.clone(), finished.clone());
            Arc::new(RetentionTask::spawn_with(move |_stop| async move {
                entered.notify_one();
                release.notified().await;
                finished.store(true, Ordering::SeqCst);
            }))
        };
        let original = {
            let mut background = engine.background.lock().unwrap();
            std::mem::replace(&mut background.retention, stuck)
        };
        original.stop().await;
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .expect("掃除が途中に入る");

        let short = Duration::from_millis(200);
        for attempt in 1..=2 {
            let report = engine.shutdown(short).await;
            assert!(report.timed_out, "{attempt} 回目が時間切れにならない");
            // 収集の停止までは進み（#598: 掃除の待ちは収集の停止の後）、掃除の
            // 終わりと pool を閉じる手順は報告しない。
            assert_eq!(
                report.completed,
                vec![
                    ShutdownStep::Marked,
                    ShutdownStep::BackgroundTasksStopRequested,
                    ShutdownStep::ListenerStopped,
                    ShutdownStep::CollectStopped,
                    ShutdownStep::EventsDrained,
                ],
                "{attempt} 回目: 掃除が終わっていないのに先へ進んだ"
            );
            assert!(!finished.load(Ordering::SeqCst));
            assert!(
                !engine.services().pool.is_closed(),
                "{attempt} 回目: 掃除の途中で pool を閉じた"
            );
        }

        // 掃除を放すと、次の `shutdown` は掃除の終わりを待ってから最後まで進む。
        release.notify_one();
        let report = engine.shutdown(Duration::from_secs(10)).await;
        assert!(!report.timed_out);
        assert!(report.completed.contains(&ShutdownStep::RetentionStopped));
        assert_eq!(report.completed.last(), Some(&ShutdownStep::PoolClosed));
        assert!(finished.load(Ordering::SeqCst), "掃除が最後まで走った");
        assert!(engine.services().pool.is_closed());
    }

    /// #598: 保持期間の掃除が終わらないまま（途中で止まっている）でも、コンソールを
    /// 閉じたときと同じ短い予算の終了で、収集の停止（最終 flush・`collection_stopped`）
    /// は行われる。掃除の終わりは収集の停止の後に待つので、時間切れでも pool は
    /// 閉じない（#597 の約束）。反証: 掃除の待ちを収集の停止の前に戻すと落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_long_retention_sweep_does_not_skip_the_final_flush() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = TempDir::new();
        let sim = ramp::start(RampProtocol::ModbusTcp).await;
        let opened = EngineRuntime::open(config(dir.path(), EngineListen::Disabled))
            .await
            .expect("open");
        register_modbus(opened.pool(), sim.addr().port()).await;
        let engine = opened.start().await.expect("start");
        let collect = engine.services().collect.clone();
        wait_until("自動開始で収集が走ること", || {
            matches!(collect.state(), CollectorState::Running { .. })
        })
        .await;

        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let finished = Arc::new(AtomicBool::new(false));
        let stuck = {
            let (entered, release, finished) = (entered.clone(), release.clone(), finished.clone());
            Arc::new(RetentionTask::spawn_with(move |_stop| async move {
                entered.notify_one();
                release.notified().await;
                finished.store(true, Ordering::SeqCst);
            }))
        };
        let original = {
            let mut background = engine.background.lock().unwrap();
            std::mem::replace(&mut background.retention, stuck)
        };
        original.stop().await;
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .expect("掃除が途中に入る");

        // コンソールを閉じたときのエンジンの予算（約 3.5 秒）。
        let report = engine.shutdown(Duration::from_millis(3_500)).await;
        assert!(
            report.timed_out,
            "掃除が終わっていないのに時間切れにならない"
        );
        assert!(
            report.completed.contains(&ShutdownStep::CollectStopped),
            "{report:?}"
        );
        assert!(!report.completed.contains(&ShutdownStep::RetentionStopped));
        assert!(
            !engine.services().pool.is_closed(),
            "掃除の途中で pool を閉じた"
        );
        let rows: Vec<CollectEventRow> = match collect.events(EventPage::default()).await {
            Readout::Ready { data } => data.rows,
            other => panic!("イベントが読めない: {}", other.as_str()),
        };
        assert_eq!(
            rows.first().map(|row| row.kind.as_str()),
            Some("collection_stopped")
        );

        release.notify_one();
        let report = engine.shutdown(Duration::from_secs(10)).await;
        assert!(!report.timed_out);
        assert_eq!(report.completed.last(), Some(&ShutdownStep::PoolClosed));
        assert!(finished.load(Ordering::SeqCst));
    }

    /// 終了が時間切れで返り、エンジンが drop されても、まだ走っている保持期間の
    /// 掃除が A1 の排他を持ち続ける（別のプロセスが同じ DB を開けない）。掃除が
    /// 終わると排他が返る（PR #597 のレビュー）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_retention_sweep_that_outlived_shutdown_keeps_the_instance_lock() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = TempDir::new();
        let cfg = config(dir.path(), EngineListen::Disabled);
        let db_path = cfg.db_path.clone();
        let engine = EngineRuntime::start(cfg).await.expect("start");

        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let finished = Arc::new(AtomicBool::new(false));
        let stuck = {
            let (entered, release, finished) = (entered.clone(), release.clone(), finished.clone());
            Arc::new(spawn_retention(
                &engine._instance_lock,
                move |_stop| async move {
                    entered.notify_one();
                    release.notified().await;
                    finished.store(true, Ordering::SeqCst);
                },
            ))
        };
        let original = {
            let mut background = engine.background.lock().unwrap();
            std::mem::replace(&mut background.retention, stuck)
        };
        original.stop().await;
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .expect("掃除が途中に入る");

        let report = engine.shutdown(Duration::from_millis(200)).await;
        assert!(report.timed_out);
        drop(engine);
        assert!(
            matches!(
                acquire_for_db(&db_path, ChronoGazerHost::Serve),
                Err(InstanceLockFailure::AlreadyRunning { .. })
            ),
            "掃除が走っているのに排他が返った"
        );

        release.notify_one();
        wait_until("掃除が終わって排他が返ること", || {
            acquire_for_db(&db_path, ChronoGazerHost::Serve).is_ok()
        })
        .await;
        assert!(finished.load(Ordering::SeqCst));
    }

    /// レジストリに「シミュレータの Modbus TCP 接続 1 / グループ 1 / タグ 1」を
    /// 入れる（`tests/collect_roundtrip.rs` の `register` と同じ形）。
    async fn register_modbus(pool: &DbPool, port: u16) -> i64 {
        let conn = PlcConnectionService::new(pool.clone())
            .create(PlcConnectionInput {
                name: "engine-sim".to_string(),
                protocol: "modbus-tcp".to_string(),
                host: "127.0.0.1".to_string(),
                port: i64::from(port),
                unit_id: 1,
                enabled: true,
                simulation: false,
                word_order: String::new(),
                cpu_type: None,
                database: None,
                username: None,
                secrets: Default::default(),
                settings: None,
            })
            .await
            .expect("接続");
        let group = CollectionGroupService::new(pool.clone())
            .create(CollectionGroupInput {
                name: "engine".to_string(),
                plc_connection_id: conn.id,
                period_ms: 100,
                enabled: true,
                default_writable: false,
                query_sql: None,
            })
            .await
            .expect("グループ");
        TagService::new(pool.clone())
            .create(TagInput {
                comment: None,
                name: "ランプ".to_string(),
                collection_group_id: group.id,
                address: "40001".to_string(),
                data_type: "u16".to_string(),
                string_length: None,
                string_encoding: "utf8".to_string(),
                raw_lo: None,
                raw_hi: None,
                eng_lo: None,
                eng_hi: None,
                unit: None,
                decimals: 0,
                enabled: true,
                writable: false,
                write_kind: None,
                tag_kind: "plc".to_string(),
                expression: None,
                retain: false,
                expected_revision: None,
            })
            .await
            .expect("タグ")
            .id
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn startup_archive_pass_rechecks_finals_and_delivers_queued_report_notices() {
        use banto_tsquery::{SourceRead, SourceVersion, UsedSource, UsedSources, UsedWindow};
        use banto_tstore::Clock;
        let dir = TempDir::new();
        let opened = EngineRuntime::open(config(dir.path(), EngineListen::Disabled))
            .await
            .unwrap();
        // 過去の UTC 日を使った完成版。定義も元ファイルも既に消えている。
        let end = 86_400_000;
        let sources = UsedSources {
            windows: vec![UsedWindow {
                start_ms: 0,
                end_ms: end,
                group_keys: vec!["line".into()],
                sources: vec![UsedSource {
                    name: "19700101-001".into(),
                    file_id: None,
                    created_at_ms: Some(0),
                    group_keys: vec!["line".into()],
                    read: SourceRead::Archive {
                        source_version: SourceVersion::DataVersion(1),
                        generation: 1,
                    },
                }],
            }],
        };
        sqlx::query(
            "INSERT INTO report_finals
             (report_id, kind, period, revision, definition_revision, from_ms, to_ms,
              utc_offset_ms, created_at_ms, actor, automatic, missing, definition_json, table_json, sources_json)
             VALUES (1,'daily','1970-01-01',1,1,0,?,0,?,'system',1,0,'{}','{}',?)",
        )
        .bind(end)
        .bind(end + 3_600_000)
        .bind(serde_json::to_string(&sources).unwrap())
        .execute(opened.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO report_final_notices (report_id,kind,period,revision,at_ms,message)
             VALUES (2,'daily','1970-01-02',0,?,'前回の未送信分')",
        )
        .bind(banto_tstore::SystemClock.now_ms())
        .execute(opened.pool())
        .await
        .unwrap();
        let engine = opened.start().await.unwrap();
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let sent: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM report_final_notices WHERE sent=1 AND
                     ((report_id=1 AND revision=1 AND changes_json IS NOT NULL) OR
                      (report_id=2 AND revision=0))",
                )
                .fetch_one(&engine.services().pool)
                .await
                .unwrap();
                if sent == 2 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("起動時の締め後に完成版の印と未送信分を H2 へ送る");
        assert!(!engine.shutdown(Duration::from_secs(10)).await.timed_out);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn events_are_in_the_historian_and_filter_period_with_gaps() {
        use banto_historian::events::{
            EventBody, EventCategory, GapRange, GapReason, NewEvent, NewGap, LOCAL_PRODUCER,
        };
        use banto_tstore::Clock;
        let dir = TempDir::new();
        let sim = ramp::start(RampProtocol::ModbusTcp).await;
        let opened = EngineRuntime::open(config(dir.path(), EngineListen::Disabled))
            .await
            .unwrap();
        register_modbus(opened.pool(), sim.addr().port()).await;
        sqlx::query("INSERT INTO collect_events (ts, kind) VALUES (1, 'legacy')")
            .execute(opened.pool())
            .await
            .unwrap();
        let engine = opened.start().await.unwrap();
        let collect = &engine.services().collect;
        wait_until("収集が自動開始する", || {
            matches!(collect.state(), CollectorState::Running { .. })
        })
        .await;
        collect.stop().await.unwrap();
        let CollectorEvents::Historian(writer) = collect.event_history() else {
            panic!("出来事の正本を開けていない");
        };
        writer.drain().await.unwrap();
        let old = banto_tstore::SystemClock.now_ms() - 86_400_000;
        let store = writer.store();
        store
            .append(&[NewEvent {
                producer: LOCAL_PRODUCER.into(),
                producer_event_id: "test-note".into(),
                body: EventBody::new(EventCategory::Note, "note", old),
            }])
            .await
            .unwrap()[0]
            .as_ref()
            .unwrap();
        store
            .write_gap(&NewGap {
                producer: LOCAL_PRODUCER.into(),
                reason: GapReason::Dropped,
                range: GapRange::Time {
                    from_ms: old,
                    to_ms: old,
                },
                count: Some(1),
            })
            .await
            .unwrap();
        let Readout::Ready { data } = collect.events(EventPage::default()).await else {
            panic!("停止中の収集イベントを読めない");
        };
        assert!(data.rows.iter().any(|row| row.kind == "collection_started"));
        assert!(data.rows.iter().any(|row| row.kind == "collection_stopped"));
        assert!(!data
            .rows
            .iter()
            .any(|row| row.kind == "note" || row.kind == "legacy"));
        assert!(data.gap_in_period);
        let Readout::Ready { data } = collect
            .events(EventPage::default().in_period(Some(old), Some(old)))
            .await
        else {
            panic!("期間を絞った出来事を読めない");
        };
        assert_eq!(data.total_count, 0);
        assert!(data.rows.is_empty());
        assert!(data.gap_in_period, "欠けを含む 0 件を知らせない");
        assert!(!engine.shutdown(Duration::from_secs(10)).await.timed_out);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unavailable_event_store_does_not_stop_collection_or_live_events() {
        let dir = TempDir::new();
        let sim = ramp::start(RampProtocol::ModbusTcp).await;
        let cfg = config(dir.path(), EngineListen::Disabled);
        let data_dir = resolve_data_dir(
            &cfg.data_base,
            &crate::settings::StoreSettings::default().data_dir,
        );
        let opened = EngineRuntime::open(cfg).await.unwrap();
        let generation = crate::store_generation::db_generation(&opened.settings())
            .await
            .unwrap();
        crate::store_generation::claim_dir(&data_dir, &generation).unwrap();
        std::fs::write(data_dir.join("events"), b"not a directory").unwrap();
        register_modbus(opened.pool(), sim.addr().port()).await;
        let engine = opened.start().await.unwrap();
        let collect = &engine.services().collect;
        wait_until(
            "出来事の正本を開けなくても収集が開始する",
            || matches!(collect.state(), CollectorState::Running { .. }),
        )
        .await;
        let mut events = collect.subscribe_events();
        collect.stop().await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if events.recv().await.unwrap().kind == banto_collect::EventKind::CollectionStopped
                {
                    break;
                }
            }
        })
        .await
        .unwrap();
        assert!(matches!(
            collect.events(EventPage::default()).await,
            Readout::Unavailable
        ));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM collect_events")
                .fetch_one(&engine.services().pool)
                .await
                .unwrap(),
            0
        );
        assert!(!engine.shutdown(Duration::from_secs(10)).await.timed_out);
    }

    /// 終了の順序: 印 → 背景タスク → 保持期間の掃除の終わり → listener → 収集
    /// → pool。シミュレータ
    /// 相手に**本当に収集している**エンジンで、各手順の直前の実際の状態を見る。
    /// どの 2 つを入れ替えても、どこかの直前の状態が食い違って落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_runs_in_order_against_a_collecting_engine() {
        let dir = TempDir::new();
        let sim = ramp::start(RampProtocol::ModbusTcp).await;
        let cfg = config(dir.path(), EngineListen::Required(loopback_any_port()));
        let opened = EngineRuntime::open(cfg).await.expect("open");
        register_modbus(opened.pool(), sim.addr().port()).await;
        let engine = opened.start().await.expect("start");
        let addr = engine
            .server_slot()
            .local_addr()
            .await
            .expect("待ち受けている");
        std::net::TcpStream::connect(addr).expect("listener に繋がる");

        // 自動開始で収集が走る。
        let collect = engine.services().collect.clone();
        wait_until("自動開始で収集が走ること", || {
            matches!(collect.state(), CollectorState::Running { .. })
        })
        .await;

        *engine.observations.lock().unwrap() = Some(Vec::new());
        let report = engine.shutdown(Duration::from_secs(15)).await;
        let observations = engine.observations.lock().unwrap().take().unwrap();

        assert_eq!(
            report.completed,
            vec![
                ShutdownStep::Marked,
                ShutdownStep::BackgroundTasksStopRequested,
                ShutdownStep::ListenerStopped,
                ShutdownStep::CollectStopped,
                ShutdownStep::EventsDrained,
                ShutdownStep::RetentionStopped,
                ShutdownStep::EventStoreClosed,
                ShutdownStep::PoolClosed,
            ]
        );
        assert!(!report.timed_out);
        assert_eq!(report.collect_stop_error, None);

        let obs = |before: ShutdownStep| ShutdownObservation {
            before,
            marked: false,
            listener_open: false,
            collecting: false,
            pool_closed: false,
        };
        let expected = vec![
            // 何も止めていない。
            ShutdownObservation {
                listener_open: true,
                collecting: true,
                ..obs(ShutdownStep::Marked)
            },
            // 印だけが立っている。
            ShutdownObservation {
                marked: true,
                listener_open: true,
                collecting: true,
                ..obs(ShutdownStep::BackgroundTasksStopRequested)
            },
            ShutdownObservation {
                marked: true,
                listener_open: true,
                collecting: true,
                ..obs(ShutdownStep::ListenerStopped)
            },
            // listener は止まり、収集はまだ走っている。
            ShutdownObservation {
                marked: true,
                collecting: true,
                ..obs(ShutdownStep::CollectStopped)
            },
            // 収集が止まり、保持期間の掃除の終わりを待つ前。
            ShutdownObservation {
                marked: true,
                ..obs(ShutdownStep::EventsDrained)
            },
            ShutdownObservation {
                marked: true,
                ..obs(ShutdownStep::RetentionStopped)
            },
            // 掃除が終わり、pool はまだ開いている。
            ShutdownObservation {
                marked: true,
                ..obs(ShutdownStep::EventStoreClosed)
            },
            ShutdownObservation {
                marked: true,
                ..obs(ShutdownStep::PoolClosed)
            },
        ];
        assert_eq!(observations, expected);
        assert!(engine.services().pool.is_closed());
        assert!(
            std::net::TcpStream::connect(addr).is_err(),
            "終了後も listener に繋がる"
        );
        // 終了の印の後は開始を断る。
        assert!(engine.services().collect.start().await.is_err());

        // 最終 flush が通った: 別に開き直した DB に `collection_stopped` が残る。
        let data_dir = engine.services().collect.data_dir().to_path_buf();
        drop(engine);
        let rows = reopen_event_rows(data_dir).await;
        assert_eq!(
            rows.first().map(|row| row.kind.as_str()),
            Some("collection_stopped"),
            "最新のイベントが collection_stopped でない: {:?}",
            rows.iter().map(|row| row.kind.as_str()).collect::<Vec<_>>()
        );
    }

    async fn reopen_event_rows(data_dir: PathBuf) -> Vec<banto_historian::events::EventRecord> {
        use banto_historian::events::{EventFilter, EventOrder, EventStore};
        let store = EventStore::open(
            &banto_tstore::DataPlace::Path(data_dir),
            Arc::new(banto_tstore::SystemClock),
            "test",
        )
        .await
        .expect("出来事の正本を開き直す");
        let page = store
            .list_events(
                &EventFilter::default(),
                EventOrder::NewestFirst,
                0,
                50,
                None,
            )
            .await
            .expect("出来事が読める");
        assert!(!page.gap_in_period, "正常終了後に欠けが残った");
        store.close().await.expect("正常終了");
        page.events
    }

    // --- #392 B2-1: この PC からの接続と LAN の入れ替え（本物の TCP） -------------

    /// 1 つの HTTP/1.1 の要求（`Host` を自由に決める）。(状態, 本文)。
    async fn http(
        addr: SocketAddr,
        method: &str,
        path: &str,
        host: &str,
        token: Option<&str>,
        body: Option<serde_json::Value>,
    ) -> (u16, serde_json::Value) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let body = body.map(|value| value.to_string()).unwrap_or_default();
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\
             X-Banto-Client: banto\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\n",
            body.len()
        );
        if let Some(token) = token {
            request.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
        request.push_str("\r\n");
        request.push_str(&body);
        let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
        stream.write_all(request.as_bytes()).await.expect("write");
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.expect("read");
        let text = String::from_utf8_lossy(&response).into_owned();
        let status = text
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse().ok())
            .unwrap_or_else(|| panic!("malformed response: {text}"));
        let body = text
            .split_once("\r\n\r\n")
            .map(|(_, body)| body.to_string())
            .unwrap_or_default();
        // chunked で返ることがあるので、最初の `{` から最後の `}` までを読む。
        let json = match (body.find('{'), body.rfind('}')) {
            (Some(start), Some(end)) if start <= end => {
                serde_json::from_str(&body[start..=end]).unwrap_or(serde_json::Value::Null)
            }
            _ => serde_json::Value::Null,
        };
        (status, json)
    }

    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .expect("bind")
            .local_addr()
            .expect("addr")
            .port()
    }

    /// この PC の非 loopback の IPv4（LAN 側）。無い環境（ネットワークの無いコンテナ）は `None`。
    fn first_lan_ipv4() -> Option<std::net::Ipv4Addr> {
        banto_server::lan_urls_for_bind("0.0.0.0", 1)
            .into_iter()
            .filter_map(|url| {
                url.strip_prefix("http://")?
                    .strip_suffix(":1")?
                    .parse::<std::net::Ipv4Addr>()
                    .ok()
            })
            .find(|ip| !ip.is_loopback())
    }

    /// `localDesktop` は常時の listener（の、この PC からの要求）だけで発行し、LAN の
    /// slot の listener（アドレスが loopback でも）では `403`。Host が loopback で
    /// なければ常時の listener でも `403`（本物の serve の `ConnectInfo` の上で）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn local_grant_opens_only_on_the_always_on_listener() {
        let dir = TempDir::new();
        let engine = EngineRuntime::open(config(dir.path(), EngineListen::Disabled))
            .await
            .expect("open")
            .with_loopback(loopback_any_port())
            .with_listen(EngineListen::BestEffort(loopback_any_port()))
            .with_loopback_local_access()
            .start()
            .await
            .expect("start");
        assert_eq!(
            engine.services().local_grant,
            LocalGrantStart::NoLogin(crate::users::Role::Admin)
        );
        let lan = engine.server_slot().local_addr().await.expect("lan");
        let loopback = engine.loopback_addr().await.expect("loopback");
        let grant = "/api/auth/grant/localDesktop";

        let (status, body) =
            http(lan, "GET", "/api/auth/status", &lan.to_string(), None, None).await;
        assert_eq!(status, 200);
        assert_eq!(body["grants"]["localDesktop"], false, "{body}");
        let (status, _) = http(lan, "POST", grant, &lan.to_string(), None, None).await;
        assert_eq!(status, 403, "LAN の listener で発行した");

        let (status, _) = http(loopback, "POST", grant, "evil.example", None, None).await;
        assert_eq!(status, 403, "Host が loopback でないのに発行した");
        let (status, body) = http(
            loopback,
            "GET",
            "/api/auth/status",
            &loopback.to_string(),
            None,
            None,
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(body["grants"]["localDesktop"], true, "{body}");
        let (status, body) = http(loopback, "POST", grant, &loopback.to_string(), None, None).await;
        assert_eq!(status, 200, "{body}");
        let token = body["token"].as_str().expect("token").to_string();
        let (status, me) = http(
            loopback,
            "GET",
            "/api/auth/identity",
            &loopback.to_string(),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(me["role"], "admin", "{me}");
        assert!(!engine.shutdown(Duration::from_secs(10)).await.timed_out);
    }

    /// REST の `PUT /api/settings/server`（`chronogazer-server`、決定 9）: 常時の listener の
    /// 形が変わる設定（ポート・`0.0.0.0`）は保存だけして `restartRequired`、塞がった
    /// 新しいポートは保存しない、この PC 以外の Host は `403`。LAN の IP があれば、LAN の
    /// listener をその場で開け閉めし、LAN から来た `PUT` は `403`。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rest_put_swaps_the_lan_listener_and_defers_always_on_changes() {
        let dir = TempDir::new();
        let port = free_port();
        let opened = EngineRuntime::open(config(dir.path(), EngineListen::Disabled))
            .await
            .expect("open");
        require_login_with_admin(&opened, None).await;
        let settings = opened.settings();
        let saved = settings.server_config().await.unwrap();
        settings
            .set_server_config(&ServerSettings { port, ..saved })
            .await
            .unwrap();
        let engine = opened
            .with_loopback(ServerConfig {
                bind: "127.0.0.1".to_string(),
                port,
            })
            .with_loopback_local_access()
            .start()
            .await
            .expect("start");
        let loopback = engine.loopback_addr().await.expect("loopback");
        let host = loopback.to_string();
        let (status, body) = http(
            loopback,
            "POST",
            "/api/auth/login",
            &host,
            None,
            Some(serde_json::json!({ "username": "testadmin", "password": "admin-pass-1" })),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let token = body["token"].as_str().expect("token").to_string();
        let put = |body: serde_json::Value, host: String, addr: SocketAddr| {
            let token = token.clone();
            async move {
                http(
                    addr,
                    "PUT",
                    "/api/settings/server",
                    &host,
                    Some(&token),
                    Some(body),
                )
                .await
            }
        };
        let server = |enabled: bool, bind: &str, port: u16| serde_json::json!({ "enabled": enabled, "bind": bind, "port": port, "viewerPublic": false });

        let (status, body) = http(
            loopback,
            "GET",
            "/api/settings/server",
            &host,
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["restartRequired"], false, "{body}");

        let (status, _) = put(
            server(false, "127.0.0.1", port),
            "evil.example".into(),
            loopback,
        )
        .await;
        assert_eq!(status, 403, "この PC 以外の Host で変えられた");

        // 塞がった新しいポートは保存しない。
        let occupied = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let busy = occupied.local_addr().unwrap().port();
        let (status, body) = put(server(false, "127.0.0.1", busy), host.clone(), loopback).await;
        assert_ne!(status, 200, "{body}");
        assert_eq!(
            engine
                .services()
                .settings
                .server_config()
                .await
                .unwrap()
                .port,
            port
        );
        drop(occupied);

        // ポートの変更は保存だけ（次の起動から）。常時の listener はそのまま。
        let other = free_port();
        let (status, body) = put(server(false, "127.0.0.1", other), host.clone(), loopback).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["restartRequired"], true, "{body}");
        assert_eq!(
            engine
                .services()
                .settings
                .server_config()
                .await
                .unwrap()
                .port,
            other
        );
        assert_eq!(engine.loopback_addr().await, Some(loopback));
        // `0.0.0.0` にまとめるのも次の起動から。
        let (status, body) = put(server(true, "0.0.0.0", port), host.clone(), loopback).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["restartRequired"], true, "{body}");
        assert!(engine.server_slot().local_addr().await.is_none());
        // 元の形に戻せば再起動は要らない。
        let (status, body) = put(server(false, "127.0.0.1", port), host.clone(), loopback).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["restartRequired"], false, "{body}");

        if let Some(lan_ip) = first_lan_ipv4() {
            let (status, body) = put(
                server(true, &lan_ip.to_string(), port),
                host.clone(),
                loopback,
            )
            .await;
            assert_eq!(status, 200, "{body}");
            assert_eq!(body["running"], true, "{body}");
            assert_eq!(body["restartRequired"], false, "{body}");
            let lan = engine
                .server_slot()
                .local_addr()
                .await
                .expect("LAN の listener");
            assert_eq!(lan, SocketAddr::from((lan_ip, port)));
            // LAN から来た要求では入れ替えない（自分の通る listener を止めない）。
            let (status, _) = put(server(false, "127.0.0.1", port), lan.to_string(), lan).await;
            assert_eq!(status, 403);
            let (status, body) = http(
                lan,
                "GET",
                "/api/settings/server",
                &lan.to_string(),
                Some(&token),
                None,
            )
            .await;
            assert_eq!(status, 200, "{body}");
            let (status, body) = put(
                server(false, &lan_ip.to_string(), port),
                host.clone(),
                loopback,
            )
            .await;
            assert_eq!(status, 200, "{body}");
            assert_eq!(body["running"], false, "{body}");
            assert!(engine.server_slot().local_addr().await.is_none());
        } else {
            eprintln!(
                "skip: この環境には非 loopback の IPv4 アドレスが無い（LAN の入れ替えは確かめない）"
            );
        }
        assert!(!engine.shutdown(Duration::from_secs(10)).await.timed_out);
    }

    /// #600 の再レビュー: 状態の `GET /api/settings/server` は LAN の slot を待たない。
    /// 適用は slot を持ったまま古い LAN の listener を graceful に止め、停止はその listener
    /// の上の要求の終わりを待つので、その listener 経由の `GET` が slot を待つと、適用が
    /// banto の 5 秒の打ち切りまで止まる。ここでは適用の途中を「slot を外から持つ」ことで
    /// 作り（時間に頼らない）、LAN の listener 経由の `GET` がすぐ（上限 2 秒）、適用の前の
    /// 一貫した状態で返ることを確かめる。slot を放した後は新しい状態を読む。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn status_get_does_not_wait_for_an_apply_in_progress() {
        let dir = TempDir::new();
        let port = free_port();
        let opened = EngineRuntime::open(config(dir.path(), EngineListen::Disabled))
            .await
            .expect("open");
        let settings = opened.settings();
        let saved = settings.server_config().await.unwrap();
        settings
            .set_server_config(&ServerSettings { port, ..saved })
            .await
            .unwrap();
        let engine = opened
            .with_loopback(ServerConfig {
                bind: "127.0.0.1".to_string(),
                port,
            })
            .with_listen(EngineListen::BestEffort(loopback_any_port()))
            .with_loopback_local_access()
            .start()
            .await
            .expect("start");
        let loopback = engine.loopback_addr().await.expect("loopback");
        let lan = engine.server_slot().local_addr().await.expect("lan");
        create_test_admin(&engine).await;
        let (_, body) = http(
            loopback,
            "POST",
            "/api/auth/login",
            &loopback.to_string(),
            None,
            Some(serde_json::json!({ "username": "testadmin", "password": "admin-pass-1" })),
        )
        .await;
        let token = body["token"].as_str().expect("token").to_string();
        let get = || {
            let token = token.clone();
            async move {
                tokio::time::timeout(
                    Duration::from_secs(2),
                    http(
                        lan,
                        "GET",
                        "/api/settings/server",
                        &lan.to_string(),
                        Some(&token),
                        None,
                    ),
                )
                .await
                .expect("GET が LAN の slot を待って止まった")
            }
        };
        let (status, before) = get().await;
        assert_eq!(status, 200, "{before}");
        assert_eq!(before["running"], true, "{before}");

        // 適用の途中（slot を持っている）。`GET` は待たずに適用の前の状態を返す。
        let guard = engine.server_slot().lock().await;
        let (status, during) = get().await;
        assert_eq!(status, 200, "{during}");
        assert_eq!(during, before);
        drop(guard);

        assert!(!engine.shutdown(Duration::from_secs(10)).await.timed_out);
    }

    /// 要求を送り、`started()` が成り立つ（handler の処理が始まった）のを待ってから
    /// 書き込み側を閉じ（FIN）、応答が来ずに接続が閉じられる（hyper が service の future
    /// を捨てた）ことを確かめる。待ちはどれも上限つき（時間で成否を決めない）。
    async fn send_then_disconnect(addr: SocketAddr, request: String, started: impl Fn() -> bool) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
        stream.write_all(request.as_bytes()).await.expect("write");
        wait_until("handler の処理の開始", &started).await;
        stream.shutdown().await.expect("shutdown");
        let mut response = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut response))
            .await
            .expect("FIN の後も接続が閉じられない（hyper が future を捨てていない）")
            .expect("read");
        assert!(
            response.is_empty(),
            "切断した要求に応答が返った（処理が止まっていない）: {}",
            String::from_utf8_lossy(&response)
        );
    }

    /// 生の HTTP/1.1 の要求（`Connection: close` は付けない - 応答の前に切る）。
    fn raw_request(
        method: &str,
        path: &str,
        host: &str,
        token: Option<&str>,
        body: &serde_json::Value,
    ) -> String {
        let body = body.to_string();
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\nX-Banto-Client: banto\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        );
        if let Some(token) = token {
            request.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
        request.push_str("\r\n");
        request.push_str(&body);
        request
    }

    async fn settings_changes_ok(engine: &RunningEngine) -> usize {
        engine
            .services()
            .audit
            .list(banto_core::ListParams::default())
            .await
            .unwrap()
            .rows
            .into_iter()
            .filter(|row| {
                row.action == "settings_change" && row.origin == "rest" && row.result == "ok"
            })
            .count()
    }

    /// #600 の監査 F2: `PUT /api/settings/server` を送った側が適用の途中で接続を切っても、
    /// 適用（古い LAN の listener の停止・保存・監査）は最後まで完結し、保存値と実際の
    /// listener が食い違わない。適用の途中は「設定の lock を外から持つ」ことで作る
    /// （古い listener を止めた後、保存の手前で決定的に止まる。時間に頼らない）。
    ///
    /// 切り離しは banto v11.1.0 の `BoundServer::serve` の一番外の層（`detach_writes`、
    /// ADR-0035、tyaro/banto#793）が受け持ち、handler は本体を直接 `.await` する。
    ///
    /// 反証（2026-12-04 に実際に試した）: 同じ `services().router(true)` を banto の層の無い
    /// `axum::serve`（`into_make_service_with_connect_info`）の listener に載せ、`PUT` を
    /// そちらへ送ると、切断で future が捨てられ、監査の行が出ずにこの上限つきの待ち
    /// （20 秒）で落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rest_put_completes_even_if_the_client_disconnects() {
        let dir = TempDir::new();
        let port = free_port();
        let opened = EngineRuntime::open(config(dir.path(), EngineListen::Disabled))
            .await
            .expect("open");
        require_login_with_admin(&opened, None).await;
        let settings = opened.settings();
        let saved = settings.server_config().await.unwrap();
        settings
            .set_server_config(&ServerSettings {
                enabled: true,
                bind: "127.0.0.1".to_string(),
                port,
                ..saved
            })
            .await
            .unwrap();
        let engine = opened
            .with_loopback(ServerConfig {
                bind: "127.0.0.1".to_string(),
                port,
            })
            .with_listen(EngineListen::BestEffort(loopback_any_port()))
            .with_loopback_local_access()
            .start()
            .await
            .expect("start");
        let loopback = engine.loopback_addr().await.expect("loopback");
        let host = loopback.to_string();
        assert!(engine.server_slot().local_addr().await.is_some());
        let (_, body) = http(
            loopback,
            "POST",
            "/api/auth/login",
            &host,
            None,
            Some(serde_json::json!({ "username": "testadmin", "password": "admin-pass-1" })),
        )
        .await;
        let token = body["token"].as_str().expect("token").to_string();

        // 適用が slot を取ったら（= 処理が始まったら）切る。適用は保存の手前の設定の
        // lock で止まっている。
        let disconnect = |body: serde_json::Value| {
            let request = raw_request("PUT", "/api/settings/server", &host, Some(&token), &body);
            let slot = engine.server_slot().clone();
            let lock = engine.services().settings_lock.clone();
            async move {
                let held = lock.lock_owned().await;
                send_then_disconnect(loopback, request, || slot.try_lock().is_err()).await;
                drop(held);
            }
        };
        let engine_ref = &engine;
        let wait_for_changes = |count: usize| async move {
            let deadline = Instant::now() + Duration::from_secs(20);
            while settings_changes_ok(engine_ref).await < count {
                assert!(
                    Instant::now() < deadline,
                    "切断した適用の監査の行（settings_change ok）が 20 秒以内に出なかった"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };

        disconnect(serde_json::json!({
            "enabled": false, "bind": "127.0.0.1", "port": port, "viewerPublic": false
        }))
        .await;
        wait_for_changes(1).await;
        let saved = engine.services().settings.server_config().await.unwrap();
        assert!(!saved.enabled, "切断で保存が飛んだ: {saved:?}");
        assert!(engine.server_slot().local_addr().await.is_none());
        let (status, body) = http(
            loopback,
            "GET",
            "/api/settings/server",
            &host,
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["enabled"], false, "{body}");
        assert_eq!(body["running"], false, "{body}");

        // LAN の IP があれば、開く方向（新しい listener を bind して置く）も切断で
        // 捨てられないことを確かめる。
        if let Some(lan_ip) = first_lan_ipv4() {
            disconnect(serde_json::json!({
                "enabled": true, "bind": lan_ip.to_string(), "port": port, "viewerPublic": false
            }))
            .await;
            wait_for_changes(2).await;
            assert_eq!(
                engine.server_slot().local_addr().await,
                Some(SocketAddr::from((lan_ip, port)))
            );
            let (status, body) = http(
                loopback,
                "GET",
                "/api/settings/server",
                &host,
                Some(&token),
                None,
            )
            .await;
            assert_eq!(status, 200, "{body}");
            assert_eq!(body["running"], true, "{body}");
            assert_eq!(body["bind"], lan_ip.to_string(), "{body}");
            assert_eq!(body["urls"][0], format!("http://{lan_ip}:{port}"), "{body}");
        } else {
            eprintln!(
                "skip: この環境には非 loopback の IPv4 アドレスが無い（開く方向は確かめない）"
            );
        }
        assert!(!engine.shutdown(Duration::from_secs(10)).await.timed_out);
    }

    /// #941 の試験の組み立て: 常時の listener（`127.0.0.1:<port>`）と LAN の slot の
    /// listener（`127.0.0.1:<任意>`）があり、保存値は `enabled: true`・`127.0.0.1`・`<port>`。
    /// 新しい DB はログインなし（既定 admin）で始まるので、この PC からの `localDesktop` の
    /// grant で admin のトークンを得る。
    async fn engine_for_recheck(dir: &Path) -> (RunningEngine, u16, SocketAddr, String) {
        let port = free_port();
        let opened = EngineRuntime::open(config(dir, EngineListen::Disabled))
            .await
            .expect("open");
        require_login_with_admin(&opened, Some("admin")).await;
        let settings = opened.settings();
        let saved = settings.server_config().await.unwrap();
        settings
            .set_server_config(&ServerSettings {
                enabled: true,
                bind: "127.0.0.1".to_string(),
                port,
                ..saved
            })
            .await
            .unwrap();
        let engine = opened
            .with_loopback(ServerConfig {
                bind: "127.0.0.1".to_string(),
                port,
            })
            .with_listen(EngineListen::BestEffort(loopback_any_port()))
            .with_loopback_local_access()
            .start()
            .await
            .expect("start");
        let loopback = engine.loopback_addr().await.expect("loopback");
        let (status, body) = http(
            loopback,
            "POST",
            "/api/auth/grant/localDesktop",
            &loopback.to_string(),
            None,
            None,
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let token = body["token"].as_str().expect("token").to_string();
        (engine, port, loopback, token)
    }

    /// `settings_change`（`origin: rest`）の監査の行の `(result, detail)`。
    async fn rest_settings_changes(engine: &RunningEngine) -> Vec<(String, serde_json::Value)> {
        engine
            .services()
            .audit
            .list(banto_core::ListParams::default())
            .await
            .unwrap()
            .rows
            .into_iter()
            .filter(|row| row.action == "settings_change" && row.origin == "rest")
            .map(|row| {
                let detail = row
                    .detail
                    .as_deref()
                    .map(|detail| serde_json::from_str(detail).expect("detail"))
                    .unwrap_or(serde_json::Value::Null);
                (row.result, detail)
            })
            .collect()
    }

    /// #941: `PUT /api/settings/server` の LAN の listener を入れ替える経路で、
    /// `auth_config_lock` を待つ間に要求のトークンが失効したら、保存せず `401` を返し、
    /// 既存の失敗の経路で、もう止めた古い LAN の listener を同じアドレスで開き直し、状態を
    /// 公開し、`failed`（`saved: false`・`restoredPrevious: true`）を監査に残す。
    ///
    /// 決定的に置くため、テストが設定の lock（`auth_config_lock`）を先に握る。古い LAN の
    /// listener が止まった（接続できない）のを見てから失効させる - 停止は slot の下の最初の
    /// 再確認の後なので、この時点で適用は最初の再確認を通り、保存の手前の lock で止まって
    /// いる。それから lock を放す。時間の長さに頼らない（待ちは上限つきの条件待ち）。
    ///
    /// 反証: `save_server_config_locked` の再確認を外すと、失効したトークンの変更が保存され
    /// （`enabled: false`）、`200` が返って落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rest_put_swap_refuses_a_token_revoked_while_waiting_for_the_settings_lock() {
        let dir = TempDir::new();
        let (engine, port, loopback, token) = engine_for_recheck(dir.path()).await;
        let lan = engine.server_slot().local_addr().await.expect("lan");

        let held = engine.services().settings_lock.clone().lock_owned().await;
        let put = {
            let (host, token) = (loopback.to_string(), token.clone());
            tokio::spawn(async move {
                http(
                    loopback,
                    "PUT",
                    "/api/settings/server",
                    &host,
                    Some(&token),
                    Some(serde_json::json!({
                        "enabled": false, "bind": "127.0.0.1", "port": port, "viewerPublic": false
                    })),
                )
                .await
            })
        };
        // 古い LAN の listener が止まるまで待つ（= 最初の再確認を通り、保存の手前の lock を
        // 待っている）。
        let deadline = Instant::now() + Duration::from_secs(20);
        while tokio::net::TcpStream::connect(lan).await.is_ok() {
            assert!(
                Instant::now() < deadline,
                "古い LAN の listener が 20 秒以内に止まらなかった"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!put.is_finished(), "lock を握っている間に適用が終わった");
        engine
            .services()
            .rest_auth
            .revoke_grant_tokens(&crate::local_grant::local_desktop_grant_kind());
        drop(held);

        let (status, body) = tokio::time::timeout(Duration::from_secs(20), put)
            .await
            .expect("PUT が終わらない")
            .unwrap();
        assert_eq!(status, 401, "{body}");
        let saved = engine.services().settings.server_config().await.unwrap();
        assert!(
            saved.enabled,
            "失効したトークンの変更が保存された: {saved:?}"
        );
        assert_eq!(
            engine.server_slot().local_addr().await,
            Some(lan),
            "古い LAN の listener が開き直されていない"
        );
        tokio::net::TcpStream::connect(lan)
            .await
            .expect("開き直した LAN の listener に繋がらない");
        let published = engine
            .services()
            .lan_status
            .lock()
            .unwrap()
            .clone()
            .expect("公開された状態");
        assert!(published.enabled && published.running, "{published:?}");
        let changes = rest_settings_changes(&engine).await;
        assert_eq!(changes.len(), 1, "{changes:?}");
        let (result, detail) = &changes[0];
        assert_eq!(result, "failed", "{detail}");
        assert_eq!(detail["saved"], false, "{detail}");
        assert_eq!(detail["restoredPrevious"], true, "{detail}");
        assert!(!engine.shutdown(Duration::from_secs(10)).await.timed_out);
    }

    /// #941: `PUT /api/settings/server` の保存だけして再起動を求める経路（ポートの変更）でも、
    /// `auth_config_lock` を待つ間に失効したトークンでは保存せず `401` を返し、既存の失敗の
    /// 経路で状態を公開し、`failed`（`saved: false`）を監査に残す。listener には触れない。
    ///
    /// 決定的に置くため、テストが設定の lock を先に握り、適用が LAN の slot を取った
    /// （`try_lock` が失敗する）のを見てから失効させ、lock を放す。この経路のトークンの
    /// 再確認は保存の直前（lock の下）の 1 か所だけなので、slot を取った後のどの時点で
    /// 失効させても結果は同じ（時間に頼らない）。
    ///
    /// 反証: `save_server_config_locked` の再確認を外すと、新しいポートが保存され、`200`
    /// （`restartRequired: true`）が返って落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rest_put_restart_required_refuses_a_token_revoked_while_waiting_for_the_settings_lock()
    {
        let dir = TempDir::new();
        let (engine, port, loopback, token) = engine_for_recheck(dir.path()).await;
        let lan = engine.server_slot().local_addr().await.expect("lan");
        let other = free_port();

        let held = engine.services().settings_lock.clone().lock_owned().await;
        let put = {
            let (host, token) = (loopback.to_string(), token.clone());
            tokio::spawn(async move {
                http(
                    loopback,
                    "PUT",
                    "/api/settings/server",
                    &host,
                    Some(&token),
                    Some(serde_json::json!({
                        "enabled": true, "bind": "127.0.0.1", "port": other, "viewerPublic": false
                    })),
                )
                .await
            })
        };
        let slot = engine.server_slot().clone();
        wait_until("適用が LAN の slot を取る", || {
            slot.try_lock().is_err()
        })
        .await;
        assert!(!put.is_finished(), "lock を握っている間に適用が終わった");
        engine
            .services()
            .rest_auth
            .revoke_grant_tokens(&crate::local_grant::local_desktop_grant_kind());
        drop(held);

        let (status, body) = tokio::time::timeout(Duration::from_secs(20), put)
            .await
            .expect("PUT が終わらない")
            .unwrap();
        assert_eq!(status, 401, "{body}");
        let saved = engine.services().settings.server_config().await.unwrap();
        assert_eq!(saved.port, port, "失効したトークンの変更が保存された");
        assert_eq!(engine.loopback_addr().await, Some(loopback));
        assert_eq!(engine.server_slot().local_addr().await, Some(lan));
        let published = engine
            .services()
            .lan_status
            .lock()
            .unwrap()
            .clone()
            .expect("公開された状態");
        assert_eq!(published.port, port, "{published:?}");
        assert!(!published.restart_required, "{published:?}");
        let changes = rest_settings_changes(&engine).await;
        assert_eq!(changes.len(), 1, "{changes:?}");
        let (result, detail) = &changes[0];
        assert_eq!(result, "failed", "{detail}");
        assert_eq!(detail["saved"], false, "{detail}");
        assert_eq!(detail["restartRequired"], true, "{detail}");
        assert!(!engine.shutdown(Duration::from_secs(10)).await.timed_out);
    }

    /// #623 PR2b: Guarded で握ったルートの直下の DB を [`DbPin::InRoot`] で開く設定と、本体・
    /// `-wal`・`-shm` のパス。host はサービスにしない（Guarded のルートの中の `data.dir` は
    /// 運用モードの持ち主でないと開けないので、収集の保存先はパスのまま）。
    #[cfg(windows)]
    fn pinned_config(dir: &Path) -> (EngineConfig, [PathBuf; 3]) {
        let root = banto_safe_root::open_root(&banto_safe_root::RootSpec {
            expected: dir.to_path_buf(),
            known: banto_safe_root::guard::KnownFolders::default(),
            owners: vec![banto_safe_root::acl::current_user_sid().expect("今の利用者の SID")],
            create_access: None,
            create: false,
            mode: banto_safe_root::Mode::Guarded,
        })
        .expect("guarded root");
        let mut cfg = config(dir, EngineListen::Disabled);
        cfg.service_data_root = Some(Arc::new(root));
        cfg.db_pin = DbPin::InRoot { expected: None };
        let files = ["", "-wal", "-shm"]
            .map(|suffix| PathBuf::from(format!("{}{suffix}", cfg.db_path.display())));
        (cfg, files)
    }

    /// 3 つとも在り、改名も削除もできない（握っているか、接続が開いている）。
    #[cfg(windows)]
    fn assert_db_held(files: &[PathBuf; 3]) {
        for file in files {
            assert!(file.is_file(), "{file:?} が無い");
            let moved = file.with_extension("moved");
            assert!(
                std::fs::rename(file, &moved).is_err(),
                "{file:?} を改名できた"
            );
            assert!(std::fs::remove_file(file).is_err(), "{file:?} を消せた");
        }
    }

    /// #623 PR2b: [`DbPin::InRoot`] は本体・`-wal`・`-shm` を握ったまま開き、動いている間は
    /// 3 つとも改名・削除できない。`shutdown` で pool を閉じ終えたら（`RunningEngine` を drop
    /// する前に）握りを離す。PERSIST_WAL なので `-wal`・`-shm` は残り、`-journal` は作らない。
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pinned_db_is_held_while_running_and_released_by_shutdown() {
        let dir = TempDir::new();
        let (cfg, files) = pinned_config(dir.path());
        let journal = PathBuf::from(format!("{}-journal", cfg.db_path.display()));
        let engine = EngineRuntime::start(cfg).await.expect("start");
        assert!(engine
            .db_pins
            .lock()
            .unwrap()
            .pinned()
            .expect("握っていない")
            .is_held());
        assert_db_held(&files);
        let report = engine.shutdown(Duration::from_secs(10)).await;
        assert!(!report.timed_out, "{report:?}");
        assert!(engine.db_pins.lock().unwrap().pinned().is_none());
        assert!(
            files[1].is_file() && files[2].is_file(),
            "PERSIST_WAL なら -wal・-shm を消さない"
        );
        assert!(!journal.exists());
        for file in &files {
            std::fs::remove_file(file).unwrap_or_else(|e| panic!("{file:?} を消せない: {e}"));
        }
        drop(engine);
    }

    /// #623 PR2b: `shutdown` が pool を閉じる前に予算を使い切ったら（保持期間の掃除が
    /// 止まっている）、握りを離さない。掃除が終わってからもう一度の `shutdown` が pool を
    /// 閉じ終えたら離す。
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pinned_db_stays_held_while_the_shutdown_has_not_closed_the_pool() {
        let dir = TempDir::new();
        let (cfg, files) = pinned_config(dir.path());
        let engine = EngineRuntime::start(cfg).await.expect("start");

        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let stuck = {
            let (entered, release) = (entered.clone(), release.clone());
            Arc::new(spawn_retention(
                &engine._instance_lock,
                move |_stop| async move {
                    entered.notify_one();
                    release.notified().await;
                },
            ))
        };
        let original = {
            let mut background = engine.background.lock().unwrap();
            std::mem::replace(&mut background.retention, stuck)
        };
        original.stop().await;
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .expect("掃除が途中に入る");

        let report = engine.shutdown(Duration::from_millis(200)).await;
        assert!(report.timed_out);
        assert!(!report.completed.contains(&ShutdownStep::PoolClosed));
        assert!(engine.db_pins.lock().unwrap().pinned().is_some());
        assert_db_held(&files);

        release.notify_one();
        let report = engine.shutdown(Duration::from_secs(10)).await;
        assert!(!report.timed_out, "{report:?}");
        assert!(engine.db_pins.lock().unwrap().pinned().is_none());
        for file in &files {
            std::fs::remove_file(file).unwrap_or_else(|e| panic!("{file:?} を消せない: {e}"));
        }
    }

    // --- #1401: 止めた LAN の listener に書き込みが残ったときの適用（ADR-0035 §5） ------

    /// 握る書き込みのラベル（監査の `operations` に出る）。
    const HELD_WRITE: &str = "PUT /api/tags/1";

    /// デスクトップの形（常時の listener なし）のエンジン（ログイン必須）。
    async fn desktop_engine(dir: &TempDir) -> RunningEngine {
        let opened = EngineRuntime::open(config(dir.path(), EngineListen::Disabled))
            .await
            .expect("open");
        require_login_with_admin(&opened, None).await;
        opened.start().await.expect("start")
    }

    /// デスクトップの `server_apply` と同じ形で [`crate::server_admin::apply_server_settings`]
    /// を呼ぶ（監査の `origin` は `rest_settings_changes` で読めるよう `rest`）。
    async fn apply_lan(
        engine: &RunningEngine,
        bind: &str,
        port: u16,
        enabled: bool,
        viewer_public: bool,
    ) -> Result<crate::server_admin::ServerStatusView, BantoError> {
        apply_lan_for_profile(
            engine,
            bind,
            port,
            enabled,
            viewer_public,
            engine.services().joiner.is_some(),
        )
        .await
    }

    async fn apply_lan_for_profile(
        engine: &RunningEngine,
        bind: &str,
        port: u16,
        enabled: bool,
        viewer_public: bool,
        joined: bool,
    ) -> Result<crate::server_admin::ServerStatusView, BantoError> {
        let services = engine.services();
        let lan = LanControl {
            slot: services.lan_slot.clone(),
            always_on: None,
            router: None,
            published: services.lan_status.clone(),
        };
        let router = || services.router(false);
        let lock = AsyncMutex::new(());
        let ctx = crate::server_admin::ApplyContext {
            joined,
            settings: &services.settings,
            audit: &services.audit,
            rest_auth: &services.rest_auth,
            lan: &lan,
            router: &router,
            auth_config_lock: &lock,
            origin: "rest",
            log_label: "engine-test",
            recheck_token: None,
        };
        crate::server_admin::apply_server_settings(
            &ctx,
            crate::settings::ServerSettings {
                enabled,
                bind: bind.to_string(),
                port,
                viewer_public,
            },
            None,
        )
        .await
    }

    #[tokio::test]
    async fn joined_rebind_rejects_plain_lan_before_stopping_or_saving() {
        let dir = TempDir::new();
        let engine = desktop_engine(&dir).await;
        let port = free_port();
        apply_lan_for_profile(&engine, "127.0.0.1", port, true, false, true)
            .await
            .unwrap();
        let addr = engine.server_slot().local_addr().await.unwrap();
        let result = apply_lan_for_profile(&engine, "0.0.0.0", port, true, true, true).await;
        assert!(
            matches!(result,Err(BantoError::BadRequest(message)) if message.contains("ループバック"))
        );
        assert!(answers(addr).await);
        let saved = engine.services().settings.server_config().await.unwrap();
        assert_eq!(saved.bind, "127.0.0.1");
        assert!(!saved.viewer_public);
        assert!(!engine.shutdown(Duration::from_secs(10)).await.timed_out);
    }

    /// いまの LAN の listener の上で、書き込みを 1 件走っている扱いにする（手放すまで）。
    async fn hold_lan_write(engine: &RunningEngine) -> impl Send + 'static {
        engine
            .server_slot()
            .lock()
            .await
            .live
            .as_ref()
            .expect("LAN の listener")
            .hold_write_for_test(HELD_WRITE)
            .expect("書き込みを受け付ける")
    }

    fn one_held_write() -> serde_json::Value {
        serde_json::json!({ "count": 1, "operations": [HELD_WRITE] })
    }

    async fn answers(addr: SocketAddr) -> bool {
        tokio::net::TcpStream::connect(addr).await.is_ok()
    }

    async fn last_change(engine: &RunningEngine) -> (String, serde_json::Value) {
        // 既定の一覧は古い順なので、最後の行が直前の適用。
        rest_settings_changes(engine)
            .await
            .into_iter()
            .last()
            .expect("settings_change の行")
    }

    /// ① 広げる・同等の変更（ポートだけ変える・閲覧公開を始める）で書き込みが残る:
    /// 失敗し、保存せず、前の listener が同じアドレスで戻る。監査は `failed` で残りを載せる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_widening_change_with_remaining_writes_fails_and_restores_the_previous_listener() {
        let dir = TempDir::new();
        let engine = desktop_engine(&dir).await;
        let port_a = free_port();
        apply_lan(&engine, "127.0.0.1", port_a, true, false)
            .await
            .expect("A");
        let addr_a = engine.server_slot().local_addr().await.expect("A");
        let held = hold_lan_write(&engine).await;

        for (port, viewer_public) in [(free_port(), false), (port_a, true)] {
            let err = apply_lan(&engine, "127.0.0.1", port, true, viewer_public)
                .await
                .expect_err("書き込みが残っているのに切り替えた");
            assert!(err.to_string().contains("書き込みが残っている"), "{err}");
            let saved = engine.services().settings.server_config().await.unwrap();
            assert_eq!((saved.port, saved.viewer_public), (port_a, false));
            assert_eq!(engine.server_slot().local_addr().await, Some(addr_a));
            assert!(answers(addr_a).await, "前の listener が戻っていない");
            let (result, detail) = last_change(&engine).await;
            assert_eq!(result, "failed", "{detail}");
            assert_eq!(detail["saved"], false, "{detail}");
            assert_eq!(detail["restoredPrevious"], true, "{detail}");
            assert_eq!(detail["remainingWrites"], one_held_write(), "{detail}");
            assert!(detail.get("listening").is_none(), "{detail}");
        }
        drop(held);
        assert!(!engine.shutdown(Duration::from_secs(10)).await.timed_out);
    }

    /// ② 無効化（LAN の listener が要らない）で書き込みが残る: 保存し、成功で返し、閉じた
    /// まま。監査は `ok` で残りを載せる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disabling_with_remaining_writes_saves_and_stays_closed() {
        let dir = TempDir::new();
        let engine = desktop_engine(&dir).await;
        let port = free_port();
        apply_lan(&engine, "127.0.0.1", port, true, false)
            .await
            .expect("A");
        let addr = engine.server_slot().local_addr().await.expect("A");
        let held = hold_lan_write(&engine).await;

        let view = apply_lan(&engine, "127.0.0.1", port, false, false)
            .await
            .expect("無効化は成功で返す");
        assert!(!view.running);
        assert!(
            !engine
                .services()
                .settings
                .server_config()
                .await
                .unwrap()
                .enabled
        );
        assert_eq!(engine.server_slot().local_addr().await, None);
        assert!(!answers(addr).await, "閉じたはずの listener が答えた");
        let (result, detail) = last_change(&engine).await;
        assert_eq!(result, "ok", "{detail}");
        assert_eq!(detail["remainingWrites"], one_held_write(), "{detail}");
        assert!(detail.get("listening").is_none(), "{detail}");
        drop(held);
        assert!(!engine.shutdown(Duration::from_secs(10)).await.timed_out);
    }

    /// ③ 狭める変更（閲覧公開をやめる、LAN は要る）で書き込みが残る: 保存し、前を戻さず
    /// 閉じたまま、エラーで返す。監査は `ok` で `listening: false` と残りを載せる。
    /// ④ 残りは次の適用へ持ち越され、まだ残っていれば（閉じた状態から開く = 広げる）断り、
    /// 終わっていれば通常どおり起動する。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_narrowing_change_saves_and_stays_closed_until_the_writes_finish() {
        let dir = TempDir::new();
        let engine = desktop_engine(&dir).await;
        let port = free_port();
        apply_lan(&engine, "127.0.0.1", port, true, true)
            .await
            .expect("A（閲覧公開）");
        let addr = engine.server_slot().local_addr().await.expect("A");
        let held = hold_lan_write(&engine).await;

        // ③
        let err = apply_lan(&engine, "127.0.0.1", port, true, false)
            .await
            .expect_err("閉じたままなのに成功で返した");
        assert!(err.to_string().contains("設定を保存し"), "{err}");
        let saved = engine.services().settings.server_config().await.unwrap();
        assert!(saved.enabled && !saved.viewer_public, "{saved:?}");
        assert_eq!(engine.server_slot().local_addr().await, None);
        assert!(!answers(addr).await, "前の listener を戻した");
        let published = engine
            .services()
            .lan_status
            .lock()
            .unwrap()
            .clone()
            .expect("公開された状態");
        assert!(
            !published.running && !published.viewer_public,
            "{published:?}"
        );
        let (result, detail) = last_change(&engine).await;
        assert_eq!(result, "ok", "{detail}");
        assert_eq!(detail["listening"], false, "{detail}");
        assert_eq!(detail["remainingWrites"], one_held_write(), "{detail}");

        // ④ まだ残っている: 閉じた状態から開くのは広げる変更なので断る（戻すものは無い）。
        let err = apply_lan(&engine, "127.0.0.1", port, true, false)
            .await
            .expect_err("前の適用の残りを見落とした");
        assert!(err.to_string().contains("書き込みが残っている"), "{err}");
        assert_eq!(engine.server_slot().local_addr().await, None);
        let (result, detail) = last_change(&engine).await;
        assert_eq!(result, "failed", "{detail}");
        assert_eq!(detail["remainingWrites"], one_held_write(), "{detail}");

        // 終わった後の適用は通常どおり起動する。
        drop(held);
        let view = apply_lan(&engine, "127.0.0.1", port, true, false)
            .await
            .expect("書き込みが終わった後の適用");
        assert!(view.running);
        assert!(answers(engine.server_slot().local_addr().await.expect("起動")).await);
        let (result, detail) = last_change(&engine).await;
        assert_eq!(result, "ok", "{detail}");
        assert!(detail.get("remainingWrites").is_none(), "{detail}");
        assert!(!engine.shutdown(Duration::from_secs(10)).await.timed_out);
    }

    /// #1401（オーナーのレビュー P2）: 終了が上限で待ち切れなかった書き込みは slot に
    /// 保持され、終了をもう一度呼んでも参照できる（握りを放すまで残りとして扱い、放した
    /// 後の終了で消える）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_keeps_writes_that_outlived_the_cap_for_the_next_shutdown() {
        let dir = TempDir::new();
        let engine = desktop_engine(&dir).await;
        apply_lan(&engine, "127.0.0.1", free_port(), true, false)
            .await
            .expect("A");
        let held = hold_lan_write(&engine).await;
        let count = || async { engine.server_slot().lock().await.leftover_writes.count() };
        // 終了は上限で待つのをやめると停止タスクを裏に残して返り、タスクが残りを slot に
        // 足すのは少し後になりうる（まだ走り始めていないこともある）。停止タスクの完了の
        // 数が終了の前の値から増えるのを待ってから残りを見る。
        let finished = || engine.server_slot().finished_stops.load(Ordering::SeqCst);
        let stop_task_finished = |before: u64| async move {
            tokio::time::timeout(Duration::from_secs(10), async {
                while finished() == before {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("停止タスクが終わらない");
        };
        // 上限は予算の 4 分の 1（200 ミリ秒）。握ったままなので待ち切れない。
        let budget = Duration::from_millis(800);

        // ① 1 回目: 待ち切れず、残りを slot に保持する（listener は取り出して止めた）。
        let before = finished();
        engine.shutdown(budget).await;
        stop_task_finished(before).await;
        assert_eq!(count().await, 1, "残りを slot に保持していない");

        // ② 2 回目: 握ったままなら再び残りとして扱い、手放さない。
        let before = finished();
        engine.shutdown(budget).await;
        stop_task_finished(before).await;
        assert_eq!(count().await, 1, "2 回目の終了が残りを手放した");

        // 握りを放せば次の終了で待ちが終わり、残りは消える。
        drop(held);
        let before = finished();
        assert!(!engine.shutdown(Duration::from_secs(10)).await.timed_out);
        stop_task_finished(before).await;
        assert_eq!(count().await, 0);
    }

    /// #1402 のオーナーのレビュー P2: 前の終了の停止タスクがまだ走っている（lock を持ち、
    /// `live` は取り出し済み）うちに終了をもう一度呼んでも、「何も無い」として待たずに
    /// プールを閉じに進まない。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_second_shutdown_waits_for_the_previous_stop_task_that_still_runs() {
        let dir = TempDir::new();
        let engine = desktop_engine(&dir).await;
        apply_lan(&engine, "127.0.0.1", free_port(), true, false)
            .await
            .expect("A");
        let held = hold_lan_write(&engine).await;
        let slot = engine.server_slot();

        // 前の終了の停止タスク: 遠い締め切りで走り続ける（stop_gate を持ち、live は取り出し済み）。
        let previous = tokio::spawn(stop_slot_until(
            Arc::clone(slot),
            tokio::time::Instant::now() + Duration::from_secs(60),
            "engine-test",
            "LAN",
        ));
        // タスクが停止の握り（stop_gate）を取るまで待つ。
        while slot.stop_gate.try_lock().is_ok() {
            tokio::task::yield_now().await;
        }

        // 2 回目の終了は、前のタスクの stop_gate を自身の上限（予算の 4 分の 1）まで待ち、
        // 引き継げなければ「待ち切れなかった」と報告して進む（何も無いとして素通りしない）。
        let report = engine.shutdown(Duration::from_millis(800)).await;
        assert!(
            report.listener_stop_abandoned,
            "前の停止タスクを待たずに進んだ"
        );

        // 握りを放せば前のタスクが終わり、次の終了は時間切れにならず残りも無い。
        drop(held);
        previous.await.expect("前の停止タスク");
        assert!(!engine.shutdown(Duration::from_secs(10)).await.timed_out);
        assert_eq!(slot.lock().await.leftover_writes.count(), 0);
    }

    /// #1402 のオーナーのレビュー P2（3 回目）: 停止タスクが書き込みの終わりを待っている間も、
    /// slot の lock（状態の表示・適用が使う）と `local_addr` は待たされない。
    /// （サービスの形の `LanControl` を組む helper は無いので、slot の試験で確かめる。）
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_running_stop_task_does_not_hold_the_slot_lock() {
        let dir = TempDir::new();
        let engine = desktop_engine(&dir).await;
        apply_lan(&engine, "127.0.0.1", free_port(), true, false)
            .await
            .expect("A");
        let held = hold_lan_write(&engine).await;
        let slot = engine.server_slot();
        let task = tokio::spawn(stop_slot_until(
            Arc::clone(slot),
            tokio::time::Instant::now() + Duration::from_secs(60),
            "engine-test",
            "LAN",
        ));
        while slot.stop_gate.try_lock().is_ok() {
            tokio::task::yield_now().await;
        }
        // live を取り出して待ちに入るまで少し待つ。
        tokio::time::sleep(Duration::from_millis(200)).await;
        let one = Duration::from_secs(1);
        tokio::time::timeout(one, slot.local_addr())
            .await
            .expect("local_addr が停止タスクに待たされた");
        let _ = tokio::time::timeout(one, slot.lock())
            .await
            .expect("slot の lock が停止タスクに待たされた");

        drop(held);
        task.await.expect("停止タスク");
        assert!(!engine.shutdown(Duration::from_secs(10)).await.timed_out);
    }

    /// ADR-0035 §7: 適用で起こした LAN の listener は、起動時の listener と同じ書き込みの
    /// 枠を使う（止めた listener に残った書き込みも枠を使い続ける）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn every_lan_listener_generation_shares_one_write_budget() {
        let dir = TempDir::new();
        let engine = desktop_engine(&dir).await;
        apply_lan(&engine, "127.0.0.1", free_port(), true, false)
            .await
            .expect("A");
        let old_write = hold_lan_write(&engine).await;
        // 同等の変更: 断られて A が戻る（戻した listener も同じ枠）。
        assert!(apply_lan(&engine, "127.0.0.1", free_port(), true, false)
            .await
            .is_err());
        let try_hold = || async {
            engine
                .server_slot()
                .lock()
                .await
                .live
                .as_ref()
                .expect("LAN の listener")
                .hold_write_for_test("POST /api/tags")
        };
        let mut new_writes = Vec::new();
        for _ in 0..banto_server::MAX_DETACHED_WRITES - 1 {
            new_writes.push(try_hold().await.expect("枠が残っている"));
        }
        assert!(
            try_hold().await.is_none(),
            "古い世代の書き込みが枠を使っていない"
        );
        drop(old_write);
        new_writes.push(try_hold().await.expect("枠が戻った"));
        drop(new_writes);
        assert!(!engine.shutdown(Duration::from_secs(10)).await.timed_out);
    }

    /// ⑤ LAN の slot の listener を通った `PUT /api/settings/server` は、peer と Host が
    /// loopback でも `403`（IPv6 の bind `::1` などで `[::1]` から届く場合の代わりに、
    /// loopback に置いた LAN の listener で確かめる）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rest_put_through_the_lan_listener_is_forbidden() {
        let dir = TempDir::new();
        let opened = EngineRuntime::open(config(dir.path(), EngineListen::Disabled))
            .await
            .expect("open");
        require_login_with_admin(&opened, None).await;
        let engine = opened
            .with_loopback(loopback_any_port())
            .with_listen(EngineListen::BestEffort(loopback_any_port()))
            .with_loopback_local_access()
            .start()
            .await
            .expect("start");
        let lan = engine.server_slot().local_addr().await.expect("lan");
        let (status, body) = http(
            lan,
            "POST",
            "/api/auth/login",
            &lan.to_string(),
            None,
            Some(serde_json::json!({ "username": "testadmin", "password": "admin-pass-1" })),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let token = body["token"].as_str().expect("token").to_string();
        let saved = engine.services().settings.server_config().await.unwrap();
        let (status, body) = http(
            lan,
            "PUT",
            "/api/settings/server",
            &lan.to_string(),
            Some(&token),
            Some(serde_json::json!({
                "enabled": false,
                "bind": "127.0.0.1",
                "port": saved.port,
                "viewerPublic": false,
            })),
        )
        .await;
        assert_eq!(status, 403, "{body}");
        assert!(
            body["message"]
                .as_str()
                .is_some_and(|message| message.contains("常時の口")),
            "{body}"
        );
        assert_eq!(engine.server_slot().local_addr().await, Some(lan));
        assert!(rest_settings_changes(&engine).await.is_empty());
        assert!(!engine.shutdown(Duration::from_secs(10)).await.timed_out);
    }
}
