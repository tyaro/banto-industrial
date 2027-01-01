//! OPC UA の利用者の照合（#1017、docs/hub/opcua-security-design.md §3.3）。
//!
//! 利用者名は API キーの名前、パスワードはキーの文字列。REST・gRPC と同じ
//! [`api_key_verdict`] で照合し、名前も一致した新しい方式のキーだけを通す。
//! `requireApiKey` が無効でも照合は常にサーバーへ渡す（匿名は通るが、送られてきた名前と
//! キーが違えば断る）。
//!
//! ## 失効と重なっても漏らさない
//!
//! 照合は接続のときにしか行わないので、使われたキーが使えなくなったら、サーバーを起動し直して
//! 全部の接続を切る（[`crate::opcua::OpcUaPublisher::cut_key`]）。使われていないキーでは切らない
//! ように、通したキーの id を覚える（[`OpcUaKeys::used`]）。
//! - 照合は、`used` のロックの中で DB を見て、通すなら id を覚えてから返す。失効は、DB に保存した
//!   **後に**同じロックの中で覚えを見る。照合が先なら覚えがあるので起動し直しで切れ、失効が先なら
//!   照合が DB を見て断る。
//! - 覚えを消すのは、起動タスクが次のサーバーを開く直前だけ（[`OpcUaKeys::forget_used`]）。前の
//!   サーバーは全部止まり、次はまだ照合を始めていない。起動の途中で世代が古くなったサーバーが
//!   通したキーも、そのサーバーが止まるまで覚えに残る。余分に残っても、余分に起動し直すだけ。
//!
//! ## ロックの順序
//!
//! `used` はいちばん内側。持ったまま待つのは DB の読み取り（上限つき）だけで、`OpcUaPublisher` の
//! `inner`・証明書の gate・設定の書込みの鍵を取らず、サーバーの起動・停止も待たない（停止は接続の
//! 終わりを待ち、接続は照合の中かもしれない）。`inner` を持ったまま `used` を取ることもしない。
//!
//! ## 照合は Hub の runtime で行う
//!
//! OPC UA の runtime は、止めるときにタスクごと捨てる。DB の接続を持ったまま捨てないよう、照合は
//! Hub の runtime のタスクで行い、サーバーは結果だけを待つ。待つ側が先に消えても、覚えが余分に
//! 残るだけ。
//!
//! サーバーを止めた後もタスクは残りうるので、数えておき（[`OpcUaKeys::logins`]）、Hub の終了では
//! 終わりを待ってから、断った記録を最後に書く。
//!
//! ## 断った記録
//!
//! 監査（`action: denied`・`origin: opcua`）に、理由（分かればキー）ごとに [`DENIAL_WINDOW`] で
//! 1 行にまとめる。照合はメモリの表に足すだけで、専用のタスク（[`OpcUaKeys::spawn_denial_writer`]）が
//! DB へ書く（書込みの拒否と同じ形）。使われたキーの点検とは分ける。監査の書込みが詰まっても、
//! 使えなくなったキーの切断を遅らせないため。
//! **相手が送った利用者名とパスワードは、どこにも書かない**（名前の欄にキーを入れる
//! 相手がいる）。書くのは、文字列が一致したキーの id と、DB にある名前だけ。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, PoisonError};
use std::time::Duration;

use banto_core::BantoError;
use banto_opcua_server::model::{AcceptedUser, UserNameLogin, UserRejection};
use banto_opcua_server::{AuthenticateFuture, UserAuthenticator};
use banto_tstore::Clock;
use serde_json::json;
use sqlx::SqlitePool;
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::api_keys::{
    api_key_verdict, is_expired, ApiKeyContext, ApiKeyMode, ApiKeyRejection, ApiKeysService,
    API_KEY_CHECK_TIMEOUT,
};
use crate::audit::{record_on_sqlite, AuditEntry};
use crate::background_task::{sleep_or_stop, SignalledTask};
use crate::detached::DetachedTasks;
use crate::hub_log::log_err_line;

/// 照合の順番を待つ上限。DB の照合の上限（5 秒）と足しても、土台が照合を打ち切る 10 秒より前に
/// 答える。
const TURN_TIMEOUT: Duration = Duration::from_secs(4);

/// 照合 1 回の上限（順番待ちと DB）。終了のとき、残った照合を待つ上限でもある。
pub(crate) const LOGIN_LIMIT: Duration = TURN_TIMEOUT.saturating_add(API_KEY_CHECK_TIMEOUT);

/// 断った記録を 1 行にまとめる窓。
pub(crate) const DENIAL_WINDOW: Duration = Duration::from_secs(60);

pub(crate) struct OpcUaKeys {
    keys: ApiKeysService,
    pool: SqlitePool,
    clock: Arc<dyn Clock>,
    /// 今のサーバーと、止めきっていない前のサーバーが通したかもしれないキーの id。
    used: Mutex<HashSet<i64>>,
    /// Hub の runtime で動いている照合の数え。
    logins: DetachedTasks,
    denials: StdMutex<HashMap<DenialKind, DenialWindow>>,
    /// 断った記録を DB へ書く番（同じ行を二重に作らない）。
    flush: Mutex<()>,
    flush_failing: AtomicBool,
    check_failing: AtomicBool,
    #[cfg(test)]
    stops: StdMutex<HashMap<StopPoint, test_stop::Gate>>,
}

/// 断った理由と、文字列が一致したキー（id と、DB にある名前）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct DenialKind {
    reason: &'static str,
    key: Option<(i64, String)>,
}

#[derive(Debug, Clone, Copy)]
struct DenialWindow {
    start: Instant,
    count: u64,
    written: u64,
    row_id: Option<i64>,
}

/// 試験で照合を止める所。
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum StopPoint {
    /// DB を見た後、覚える前（`used` のロックの中）。
    BeforeRemember,
    /// 覚えた後、サーバーへ答える前（ロックの外）。
    BeforeReply,
}

impl OpcUaKeys {
    pub(crate) fn new(pool: SqlitePool, clock: Arc<dyn Clock>) -> Arc<Self> {
        Arc::new(Self {
            keys: ApiKeysService::new(pool.clone()),
            pool,
            clock,
            used: Mutex::default(),
            logins: DetachedTasks::new(),
            denials: StdMutex::default(),
            flush: Mutex::default(),
            flush_failing: AtomicBool::new(false),
            check_failing: AtomicBool::new(false),
            #[cfg(test)]
            stops: StdMutex::default(),
        })
    }

    /// サーバーへ渡す照合。`handle` は Hub の runtime（モジュール doc）。
    pub(crate) fn authenticator(
        self: &Arc<Self>,
        handle: tokio::runtime::Handle,
    ) -> Arc<dyn UserAuthenticator> {
        Arc::new(KeyAuthenticator {
            keys: self.clone(),
            handle,
        })
    }

    /// 1 回の照合。通したら、答える前に id を覚える。
    async fn check(&self, login: &UserNameLogin, now_ms: i64) -> Result<ApiKeyContext, Refused> {
        let Ok(mut used) = tokio::time::timeout(TURN_TIMEOUT, self.used.lock()).await else {
            return Err(Refused::unavailable());
        };
        let checked = self.keys.check(login.password.expose(), now_ms).await;
        let ctx = accept(api_key_verdict(checked), &login.user_name)?;
        #[cfg(test)]
        self.pass(StopPoint::BeforeRemember).await;
        used.insert(ctx.id);
        drop(used);
        #[cfg(test)]
        self.pass(StopPoint::BeforeReply).await;
        Ok(ctx)
    }

    /// `ids` のうち、OPC UA で使われたもの。
    pub(crate) async fn used_among(&self, ids: &[i64]) -> Vec<i64> {
        let used = self.used.lock().await;
        ids.iter().copied().filter(|id| used.contains(id)).collect()
    }

    /// 覚えを全部消す。呼んでよいのは、前のサーバーが全部止まり、次をまだ開いていない間だけ
    /// （モジュール doc）。
    pub(crate) async fn forget_used(&self) {
        self.used.lock().await.clear();
    }

    /// 使われたキーのうち、もう使えないもの（失効・削除・一時停止・期限切れ）。DB を読めなければ
    /// 空（今の接続を続け、次の回にまた見る）。
    pub(crate) async fn unusable(&self) -> Vec<i64> {
        let used: Vec<i64> = self.used.lock().await.iter().copied().collect();
        if used.is_empty() {
            return Vec::new();
        }
        let usable = tokio::time::timeout(API_KEY_CHECK_TIMEOUT, self.usable()).await;
        let failure = match usable {
            Ok(Ok(usable)) => {
                if self.check_failing.swap(false, Ordering::Relaxed) {
                    log_err_line("banto-hub: OPC UA で使われているキーの点検が戻りました");
                }
                return used.into_iter().filter(|id| !usable.contains(id)).collect();
            }
            Ok(Err(err)) => err.to_string(),
            Err(_) => "DB が応答しません".to_owned(),
        };
        if !self.check_failing.swap(true, Ordering::Relaxed) {
            log_err_line(&format!(
                "[WARN] banto-hub: OPC UA で使われているキーを点検できません。今の接続は続けます: {failure}"
            ));
        }
        Vec::new()
    }

    async fn usable(&self) -> Result<HashSet<i64>, sqlx::Error> {
        let now_ms = self.clock.now_ms();
        let rows: Vec<(i64, Option<String>)> = sqlx::query_as(
            "SELECT id, expires_at FROM api_keys \
             WHERE revoked_at IS NULL AND tripped_at IS NULL AND mode = 'published'",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter(|(_, expires_at)| {
                // 期限の読み方は照合（`ApiKeysService::lookup`）と同じ。
                !is_expired(now_ms, expires_at.as_deref().and_then(|v| v.parse().ok()))
            })
            .map(|(id, _)| id)
            .collect())
    }

    fn denials(&self) -> MutexGuard<'_, HashMap<DenialKind, DenialWindow>> {
        self.denials.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 断ったことをメモリの表に足す。表の大きさは、理由の数と DB にあるキーの数で決まる。
    fn note_denial(&self, kind: DenialKind) {
        let now = Instant::now();
        let mut denials = self.denials();
        let window = denials.entry(kind).or_insert(DenialWindow {
            start: now,
            count: 0,
            written: 0,
            row_id: None,
        });
        // 書けていない件数は落とさず、書けるまで同じ行に足し続ける。
        if now.duration_since(window.start) >= DENIAL_WINDOW && window.written == window.count {
            *window = DenialWindow {
                start: now,
                count: 0,
                written: 0,
                row_id: None,
            };
        }
        window.count += 1;
    }

    /// 断った記録を `period` ごとに監査へ書くタスク。止めるのは合図（DB を触るので abort しない）。
    /// 合図は、新しい照合が来なくなってから出す。残った照合の終わりを待って、最後に書く。
    pub(crate) fn spawn_denial_writer(self: &Arc<Self>, period: Duration) -> SignalledTask {
        let keys = self.clone();
        SignalledTask::spawn(move |stop| async move {
            while !sleep_or_stop(&stop, period).await {
                keys.flush_denials().await;
            }
            keys.logins.wait(LOGIN_LIMIT).await;
            keys.flush_denials().await;
        })
    }

    /// 終わっていない照合と、監査に書けていない断りの件数。
    pub(crate) fn left(&self) -> (usize, u64) {
        let unwritten = self
            .denials()
            .values()
            .map(|window| window.count - window.written)
            .sum();
        (self.logins.pending(), unwritten)
    }

    /// 書き出しの番を握り、監査の書込みだけが詰まった状態を作る。
    #[cfg(test)]
    pub(crate) async fn stall_denial_writes(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.flush.lock().await
    }

    /// 断った記録を監査に書く。書けなければ残し、次の回にまた書く。
    pub(crate) async fn flush_denials(&self) {
        let _turn = self.flush.lock().await;
        let pending: Vec<(DenialKind, DenialWindow)> = {
            let now = Instant::now();
            let mut denials = self.denials();
            denials.retain(|_, window| {
                window.written != window.count || now.duration_since(window.start) < DENIAL_WINDOW
            });
            denials
                .iter()
                .filter(|(_, window)| window.written != window.count)
                .map(|(kind, window)| (kind.clone(), *window))
                .collect()
        };
        for (kind, window) in pending {
            match self.write_denial(&kind, window).await {
                Ok(row_id) => {
                    self.flush_failing.store(false, Ordering::Relaxed);
                    // 書き終えていない窓は入れ替わらないので、同じ窓に戻る。
                    if let Some(current) = self.denials().get_mut(&kind) {
                        current.row_id = Some(row_id);
                        current.written = window.count;
                    }
                }
                Err(err) => {
                    if !self.flush_failing.swap(true, Ordering::Relaxed) {
                        log_err_line(&format!(
                            "[WARN] banto-hub: OPC UA の利用者を断った記録を監査に書けません（書けるまで試します）: {err}"
                        ));
                    }
                    return;
                }
            }
        }
    }

    /// 1 行を書き、その id を返す。まだ無いか、剪定で消えていれば足し、あれば件数を書き直す。
    async fn write_denial(
        &self,
        kind: &DenialKind,
        window: DenialWindow,
    ) -> Result<i64, BantoError> {
        let mut detail = json!({
            "reason": kind.reason,
            "count": window.count,
            "windowSeconds": DENIAL_WINDOW.as_secs(),
        });
        if let Some((_, name)) = &kind.key {
            detail["name"] = json!(name);
        }
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(banto_storage::storage_error)?;
        if let Some(row_id) = window.row_id {
            let updated = sqlx::query("UPDATE audit_log SET detail = ? WHERE id = ?")
                .bind(detail.to_string())
                .bind(row_id)
                .execute(&mut *conn)
                .await
                .map_err(banto_storage::storage_error)?;
            if updated.rows_affected() == 1 {
                return Ok(row_id);
            }
        }
        let entity_id = kind.key.as_ref().map(|(id, _)| id.to_string());
        record_on_sqlite(
            &mut conn,
            &AuditEntry {
                actor_username: None,
                actor_role: None,
                actor_id: None,
                actor_uid: None,
                actor_kind: None,
                action: "denied",
                resource: "api_keys",
                entity_id: entity_id.as_deref(),
                detail: Some(detail),
                origin: "opcua",
                result: "denied",
            },
        )
        .await?;
        sqlx::query_scalar("SELECT last_insert_rowid()")
            .fetch_one(&mut *conn)
            .await
            .map_err(banto_storage::storage_error)
    }

    /// 次に `point` を通る照合を止める。
    #[cfg(test)]
    pub(crate) fn stop_at(&self, point: StopPoint) -> test_stop::Stopped {
        let (gate, stopped) = test_stop::pair();
        self.stops.lock().expect("stops").insert(point, gate);
        stopped
    }

    #[cfg(test)]
    async fn pass(&self, point: StopPoint) {
        let gate = self.stops.lock().expect("stops").remove(&point);
        if let Some(gate) = gate {
            gate.wait().await;
        }
    }
}

/// 断る理由。サーバーへ返すもの（接続の記録に符号で出る）と、監査に残すもの。
#[derive(Debug, PartialEq, Eq)]
struct Refused {
    rejection: UserRejection,
    kind: DenialKind,
}

impl Refused {
    fn unavailable() -> Self {
        Self {
            rejection: UserRejection::Internal("API キーを照合できません".to_owned()),
            kind: DenialKind {
                reason: "unavailable",
                key: None,
            },
        }
    }
}

/// 照合の結果から、通すかを決める。
fn accept(
    verdict: Result<ApiKeyContext, (ApiKeyRejection, Option<crate::api_keys::DeniedKey>)>,
    user_name: &str,
) -> Result<ApiKeyContext, Refused> {
    let refused = |rejection, reason, key| Refused {
        rejection,
        kind: DenialKind { reason, key },
    };
    match verdict {
        Ok(ctx) if ctx.mode != Some(ApiKeyMode::Published) => Err(refused(
            UserRejection::NotPermitted,
            "legacy_key",
            Some((ctx.id, ctx.name)),
        )),
        Ok(ctx) if ctx.name != user_name => Err(refused(
            UserRejection::UnknownUser,
            "name_mismatch",
            Some((ctx.id, ctx.name)),
        )),
        Ok(ctx) => Ok(ctx),
        // 失効・一時停止・期限切れ。
        Err((_, Some(denied))) => Err(refused(
            UserRejection::NotPermitted,
            denied.reason,
            Some((denied.id, denied.name)),
        )),
        Err((ApiKeyRejection::Unavailable(_), None)) => Err(Refused::unavailable()),
        Err((_, None)) => Err(refused(UserRejection::WrongPassword, "unknown_key", None)),
    }
}

struct KeyAuthenticator {
    keys: Arc<OpcUaKeys>,
    handle: tokio::runtime::Handle,
}

impl UserAuthenticator for KeyAuthenticator {
    fn authenticate(&self, login: UserNameLogin) -> AuthenticateFuture {
        let keys = self.keys.clone();
        let (reply, answer) = tokio::sync::oneshot::channel();
        // 呼ばれるのは OPC UA の runtime の中。Hub の runtime に出す。
        let _hub = self.handle.enter();
        self.keys.logins.spawn_always(async move {
            let now_ms = keys.clock.now_ms();
            let checked = keys.check(&login, now_ms).await;
            drop(login);
            match checked {
                Ok(ctx) => {
                    let _ = reply.send(Ok(AcceptedUser::new()));
                    // 表示用の時刻なので、答えを待たせずに書く。
                    if let Err(err) = keys
                        .keys
                        .touch_last_used(ctx.id, now_ms, ctx.last_used_at_ms)
                        .await
                    {
                        log_err_line(&format!(
                            "banto-hub: OPC UA の API キーの last_used_at 更新に失敗しました: {err}"
                        ));
                    }
                }
                Err(refused) => {
                    keys.note_denial(refused.kind);
                    let _ = reply.send(Err(refused.rejection));
                }
            }
        });
        Box::pin(async move {
            // 照合のタスクが答えずに終わったら断る。
            answer
                .await
                .unwrap_or_else(|_| Err(Refused::unavailable().rejection))
        })
    }
}

/// 試験だけの、照合を途中で止める門。
#[cfg(test)]
pub(crate) mod test_stop {
    use std::time::Duration;
    use tokio::sync::oneshot;

    pub(crate) struct Gate {
        reached: oneshot::Sender<()>,
        release: oneshot::Receiver<()>,
    }

    pub(crate) struct Stopped {
        reached: oneshot::Receiver<()>,
        release: oneshot::Sender<()>,
    }

    pub(super) fn pair() -> (Gate, Stopped) {
        let (reached, on_reached) = oneshot::channel();
        let (release, on_release) = oneshot::channel();
        (
            Gate {
                reached,
                release: on_release,
            },
            Stopped {
                reached: on_reached,
                release,
            },
        )
    }

    impl Gate {
        pub(super) async fn wait(self) {
            let _ = self.reached.send(());
            let _ = self.release.await;
        }
    }

    impl Stopped {
        /// 照合が止まるまで待ち、続けさせる送り手を返す。
        pub(crate) async fn reached(self) -> oneshot::Sender<()> {
            tokio::time::timeout(Duration::from_secs(30), self.reached)
                .await
                .expect("照合が止まる所に来ない")
                .expect("照合が始まる");
            self.release
        }
    }
}

#[cfg(test)]
mod tests;
