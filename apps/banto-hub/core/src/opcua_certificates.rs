//! OPC UA サーバーの、相手の証明書の信頼と自分の証明書の管理（#1017、
//! docs/hub/opcua-security-design.md §3.2・§3.4）。REST の口は `crate::rest` の
//! `opcua_certificates`、サーバーの停止・起動は [`crate::opcua`]。
//!
//! ## 2 つの記録と、食い違ったときの決まり
//!
//! - 証明書のファイル（置き場の `trusted/`・`rejected/`、banto-opcua の [`TrustList`]）: サーバーが
//!   接続のたびに見る。知らない相手もここの `rejected/` に入り、100 枚の上限で古いものから消える。
//! - DB の `hub_opcua_denied_certificates`: 管理者が明示して断った拇印。上限で消えない。
//!
//! **DB に断った記録があれば、ファイルがどうであっても断る。** サーバーの起動のたびに、開く前に
//! [`CertificateGate::enforce`] が、記録のある拇印を全部、信頼の側から外す（[`revoke`]）。
//! `trusted/<小文字の拇印>.der` が 1 つでも残るなら、拒否の側に写しがあっても起動しない（拒否の側は
//! 上限や手の操作で消えることがあり、消えると信頼に変わるため）。そこで、記録がある間は断ることを
//! 頼りに、途中で失敗しても落ちても信頼に倒れない順で書く:
//!
//! - 信頼をやめる: DB に断った記録 → ファイル → サーバーを起動し直して接続を切る。
//! - 信頼する・取り込む: DB に断った記録（前からあれば、そのまま）→ ファイル → **最後に** DB の
//!   記録を消す。まだ信頼していない相手は、断っていた・確認待ち・新規のどれでも同じ順にするので、
//!   途中で落ちても、断った扱いで残る。最初の記録を書けなければ、何も変えない。その後で失敗したら、
//!   ファイルを信頼の側から外し、外せたら、足した記録を消して元の状態に戻す（消せなければ断った扱いの
//!   まま）。外せなければ記録を残すので、外せるまで起動しない。信頼の側に置いたかもしれなければ、
//!   起動し直して接続を切る。元から信頼していた相手は、記録を足さず、失敗しても前のまま信頼する。
//! - 一覧から消す: 信頼の側にファイルがあれば、DB に断った記録 → 両方の側のファイル → DB の記録を
//!   消す → 起動し直し。
//!
//! 信頼の側にあるかは、一覧（[`TrustList`]）の状態でなく、サーバーが見るのと同じパスで確かめる。
//! 一覧は、両方の側にあるものを拒否として 1 回だけ返し、中身の壊れたファイルや、大文字の混じる名前の
//! ファイルを載せないため。大文字の混じる名前は、置き場を使う入口で小文字にそろえる
//! （[`settle_names`]）。
//!
//! 画面に出す状態は、`rejected/` にあって DB に記録が無いものを「確認待ち」、記録があるものを
//! （ファイルが消えていても）「拒否」とする。
//!
//! ## ロックの順序
//!
//! 1. 書込みの鍵（`crate::rest` の OPC UA 設定の PUT と共有）: 設定の保存・証明書の変更・作り直しを
//!    1 つずつにする。起動の**完了**は待たずに離す（作り直しだけは、組の置き換えが済むまで持つ）。
//! 2. [`CertificateGate`] の鍵: DB とファイルの組を 1 つの操作として読み書きする。起動タスクも
//!    [`CertificateGate::enforce`] で取るので、これを持ったまま起動・停止を待たない。
//!
//! ## 確かめた状態との照合
//!
//! 相手の証明書の変更は `expected`（呼び出し側が確かめた状態）を受け、2 つの鍵の中で、変える直前の
//! 状態と違えば何も変えずに断る。比べるのは一覧に出すのと同じ状態（[`previous_state`]）。状態を
//! 別の状態に変えるのは、この鍵を取る操作だけ。照合の後にも知らない相手の接続は割り込み、拒否の側に
//! ファイルを足す・上限で押し出すことがあるが、信頼の側と DB の記録は変えないので、照合した状態は
//! 別の状態にならない（確認待ちが一覧から消えることはある。`trust` は [`ChangeError::NotStored`] に
//! なり、`reject` は断った記録が残り、`delete` は消えたままで、どれも確かめた意味と同じ）。
//!
//! ファイルの操作は blocking 用のスレッドで行う。同じ置き場のファイルどうしの順番は banto-opcua
//! がプロセスの中で守るが、置き場を使う前の確かめ（[`crate::opcua_pki::open`]）は、サーバーが
//! 止まっているときも動いているときも、操作のたびに行う。

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use banto_opcua_server::model::CertificateInfo;
use banto_opcua_server::{
    regenerate_own_certificate, RegenerateError, TrustList, TrustState, TrustedCertificate,
};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tokio::sync::{Mutex, MutexGuard};
use utoipa::ToSchema;

use crate::hub_log::log_err_line;
use crate::opcua::{
    OpcUaPublisher, OpcUaRestartResult, RegenerateOutcome, Regeneration, Regenerator,
};
use crate::opcua_pki::PkiPlace;

/// 取り込む証明書の大きさの上限（DER）。拒否の一覧の 1 枚の上限と同じ。
pub(crate) const MAX_CERTIFICATE_BYTES: usize = 16 * 1024;

/// 起動し直しの結果を応答に載せるために待つ上限。超えたら「起動中」と返す。
pub(crate) const RESTART_WAIT: Duration = Duration::from_secs(30);

/// 応答・監査に出す Subject の長さの上限（文字）。
const SUBJECT_LIMIT: usize = 200;

/// 自分の証明書の期限が近いとみなす残り。
const EXPIRES_SOON: Duration = Duration::from_secs(90 * 24 * 60 * 60);

// --- 断った記録（DB） -----------------------------------------------------

/// 管理者が断った証明書 1 枚の記録。
#[derive(Debug, Clone, sqlx::FromRow)]
struct Denied {
    thumbprint: String,
    subject: String,
    sha256: Option<String>,
    not_before: Option<i64>,
    not_after: Option<i64>,
    denied_at: i64,
}

impl Denied {
    fn new(info: &CertificateInfo) -> Self {
        Self {
            thumbprint: info.thumbprint.clone(),
            subject: shown_subject(&info.subject),
            sha256: info.sha256.map(|sha256| sha256.to_string()),
            not_before: info.not_before.and_then(epoch_ms),
            not_after: info.not_after.and_then(epoch_ms),
            denied_at: epoch_ms(SystemTime::now()).unwrap_or_default(),
        }
    }
}

/// DB の断った記録と、それをファイルと合わせて読み書きするための鍵（モジュール doc）。
#[derive(Clone)]
pub(crate) struct CertificateGate {
    pool: SqlitePool,
    lock: Arc<Mutex<()>>,
}

impl CertificateGate {
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self {
            pool,
            lock: Arc::new(Mutex::new(())),
        }
    }

    async fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().await
    }

    /// 試験で、変更を DB とファイルの手前で止める。
    #[cfg(test)]
    pub(crate) async fn hold_for_test(&self) -> MutexGuard<'_, ()> {
        self.lock().await
    }

    async fn denied(&self) -> Result<Vec<Denied>, sqlx::Error> {
        sqlx::query_as(
            "SELECT thumbprint, subject, sha256, not_before, not_after, denied_at \
             FROM hub_opcua_denied_certificates ORDER BY thumbprint",
        )
        .fetch_all(&self.pool)
        .await
    }

    async fn denied_one(&self, thumbprint: &str) -> Result<Option<Denied>, sqlx::Error> {
        sqlx::query_as(
            "SELECT thumbprint, subject, sha256, not_before, not_after, denied_at \
             FROM hub_opcua_denied_certificates WHERE thumbprint = ?",
        )
        .bind(thumbprint)
        .fetch_optional(&self.pool)
        .await
    }

    /// 断った記録を残す。前からあれば、そのまま。
    async fn deny(&self, denied: &Denied) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO hub_opcua_denied_certificates \
             (thumbprint, subject, sha256, not_before, not_after, denied_at) \
             VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (thumbprint) DO NOTHING",
        )
        .bind(&denied.thumbprint)
        .bind(&denied.subject)
        .bind(&denied.sha256)
        .bind(denied.not_before)
        .bind(denied.not_after)
        .bind(denied.denied_at)
        .execute(&self.pool)
        .await
        .map(drop)
    }

    async fn forget(&self, thumbprint: &str) -> Result<(), sqlx::Error> {
        sqlx::query("DELETE FROM hub_opcua_denied_certificates WHERE thumbprint = ?")
            .bind(thumbprint)
            .execute(&self.pool)
            .await
            .map(drop)
    }

    /// サーバーを開く前に、断った証明書を信頼の一覧から外す（途中で落ちた操作の残り、控えから
    /// 戻したファイルなど）。記録を読めない・1 つでも外せないなら、起動しない理由を返す。`dir` は
    /// [`crate::opcua_pki::open`] で確かめた置き場。blocking 用のスレッドから `block_on` で呼ぶ。
    pub(crate) async fn enforce(&self, dir: &Path) -> Result<(), String> {
        const RETRY: &str = "原因を直してから、同じ設定でもう一度保存すると再試行します";
        let _guard = self.lock().await;
        let denied = self.denied().await.map_err(|err| {
            format!("断った証明書の記録を読めないため、OPC UA を起動しません: {err}")
        })?;
        settle_names(dir).map_err(|err| {
            format!(
                "証明書のファイルの名前を小文字にそろえられないため、OPC UA を起動しません: {}。{RETRY}",
                io_reason(&err)
            )
        })?;
        if denied.is_empty() {
            return Ok(());
        }
        // 旧い名前のファイルは、この後の起動で正規の名前に移る。先に移して、下で外す。
        let mut enforced = TrustList::new(dir).migrate().map(drop);
        if enforced.is_ok() {
            // 1 つに失敗しても、残りは外しておく。
            for denied in &denied {
                match revoke(dir, &denied.thumbprint) {
                    Ok(false) => {}
                    Ok(true) => log_err_line(&format!(
                        "[WARN] banto-hub: 断った OPC UA の証明書 {} が信頼の一覧に残っていたので外しました",
                        denied.thumbprint
                    )),
                    Err(err) => enforced = enforced.and(Err(err)),
                }
            }
        }
        enforced.map_err(|err| {
            format!(
                "断った証明書を信頼の一覧から外せないため、OPC UA を起動しません: {}。{RETRY}",
                io_reason(&err)
            )
        })
    }
}

// --- 応答の形 ---------------------------------------------------------------

/// 相手の証明書の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OpcUaPeerState {
    /// 知らない相手。断っていて、管理者の判断を待つ。
    Pending,
    /// 信頼している。
    Trusted,
    /// 管理者が断った。
    Rejected,
}

/// 証明書の期間と、Hub の時計との関係。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OpcUaCertificateValidity {
    Valid,
    /// 残り 90 日を切った。
    ExpiresSoon,
    Expired,
    NotYetValid,
    /// 期間を読めない。
    Unknown,
}

/// 証明書の要約。
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OpcUaCertificateSummary {
    /// 拇印（SHA-1、大文字の 16 進 40 桁）。相手の画面に出るものと見比べる。
    pub thumbprint: String,
    /// SHA-256（大文字の 16 進 64 桁）。
    pub sha256: Option<String>,
    /// Subject。**相手が決めた文字**で、本物の名前とは限らない。200 文字までに切る。
    pub subject: String,
    /// 有効期間の始まり（ミリ秒）。
    pub not_before: Option<i64>,
    /// 有効期間の終わり（ミリ秒）。
    pub not_after: Option<i64>,
    pub validity: OpcUaCertificateValidity,
}

/// 相手の証明書 1 枚。
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OpcUaPeerCertificate {
    #[serde(flatten)]
    pub certificate: OpcUaCertificateSummary,
    pub state: OpcUaPeerState,
    /// 証明書のファイルが一覧に残っているか。`false` は断った記録だけがあるもので、信頼するには
    /// 相手にもう一度つないでもらうか、証明書のファイルを取り込む。
    pub stored: bool,
    /// 管理者が断った時刻（ミリ秒）。
    pub denied_at: Option<i64>,
}

/// `GET /api/opcua-certificates` の応答。
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OpcUaCertificatesResponse {
    /// Hub 自身の証明書。まだ作っていないか、読めなければ `null`（作るのは最初の起動のとき）。
    pub own: Option<OpcUaCertificateSummary>,
    /// 相手の証明書。確認待ち・信頼・拒否の順。
    pub peers: Vec<OpcUaPeerCertificate>,
}

/// サーバーの起動し直しの結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OpcUaRestart {
    pub result: OpcUaRestartResult,
    /// `failed` のときの理由。
    pub error: Option<String>,
}

/// 相手の証明書を変えた結果。
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OpcUaCertificateChange {
    /// 変えた後の証明書。一覧から消したときは `null`。
    pub certificate: Option<OpcUaPeerCertificate>,
    /// 変える前の状態。一覧にも記録にも無かったなら `null`。
    pub previous_state: Option<OpcUaPeerState>,
    /// 信頼を外して、接続を切るためにサーバーを起動し直した結果。外していなければ `null`。
    pub restart: Option<OpcUaRestart>,
    /// 監査に残す名前（表示用に切ったもの）。
    #[serde(skip)]
    pub(crate) subject: String,
}

/// 自分の証明書を作り直した結果。
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OpcUaCertificateRegenerated {
    /// 前の証明書の拇印（無かった・読めなかったなら `null`）。
    pub previous_thumbprint: Option<String>,
    /// 新しい証明書。相手はすべて信頼し直しが要る。
    pub own: Option<OpcUaCertificateSummary>,
    pub restart: OpcUaRestart,
}

/// 変更の失敗。
#[derive(Debug)]
pub(crate) enum ChangeError {
    /// 一覧にも、断った記録にも無い。
    NotFound,
    /// 断った記録だけがあり、証明書のファイルが無い。
    NotStored,
    /// 呼び出し側が確かめた状態（`expectedState`）と違う。何も変えていない。
    StateChanged(OpcUaPeerState),
    /// DB を読み書きできない。何も変えていない。
    Database(String),
    /// 証明書のファイルを読み書きできない。
    Files(String),
    /// 途中まで進んで失敗した。断った記録があるか、確認待ちのままで、信頼はしていない。
    Incomplete {
        reason: String,
        previous_state: Option<OpcUaPeerState>,
        subject: String,
        restart: Option<OpcUaRestart>,
    },
}

/// 作り直しの失敗。
#[derive(Debug)]
pub(crate) enum RegenerateFailure {
    NotReady,
    InvalidSettings(String),
    /// 呼び出し側が確かめた拇印（`expectedThumbprint`）と違う。何も変えていない。
    ThumbprintChanged(Option<String>),
    /// 前の証明書のまま。
    Unchanged {
        reason: String,
        restart: OpcUaRestart,
    },
    /// 鍵と証明書の組の状態が分からない。OPC UA は止めたまま。
    Inconsistent {
        reason: String,
        previous_thumbprint: Option<String>,
        /// 今の証明書のファイルの拇印。
        current_thumbprint: Option<String>,
    },
}

// --- 操作 -------------------------------------------------------------------

/// 証明書の管理の操作。書込みの鍵は、OPC UA 設定の PUT と同じものを渡す。
///
/// どの変更も、呼び出し側が [`crate::detached::DetachedTasks`] で切り離したタスクの中で呼ぶ
/// （途中で捨てられると、信頼を外したのに接続を切らないまま終わる）。
#[derive(Clone)]
pub(crate) struct OpcUaCertificates {
    publisher: Arc<OpcUaPublisher>,
    write_lock: Arc<Mutex<()>>,
}

impl OpcUaCertificates {
    pub(crate) fn new(publisher: Arc<OpcUaPublisher>, write_lock: Arc<Mutex<()>>) -> Self {
        Self {
            publisher,
            write_lock,
        }
    }

    /// 自分の証明書と、相手の証明書の一覧。使ったことの無い Hub に置き場を作らない。
    pub(crate) async fn list(&self) -> Result<OpcUaCertificatesResponse, ChangeError> {
        let _guard = self.publisher.gate().lock().await;
        let denied = self.publisher.gate().denied().await.map_err(database)?;
        let (own, listed) = self
            .read_files(|dir| {
                settle_names(dir)?;
                Ok((read_own(dir)?, TrustList::new(dir).certificates()?))
            })
            .await?
            .unwrap_or_default();
        let now = SystemTime::now();
        let mut peers: Vec<_> = listed
            .iter()
            .map(|cert| {
                let denied = denied
                    .iter()
                    .find(|denied| denied.thumbprint == cert.info.thumbprint);
                peer(cert, denied, now)
            })
            .collect();
        peers.extend(
            denied
                .iter()
                .filter(|denied| {
                    !listed
                        .iter()
                        .any(|cert| cert.info.thumbprint == denied.thumbprint)
                })
                .map(|denied| denied_peer(denied, now)),
        );
        peers.sort_by(|a, b| {
            (a.state, &a.certificate.subject, &a.certificate.thumbprint).cmp(&(
                b.state,
                &b.certificate.subject,
                &b.certificate.thumbprint,
            ))
        });
        Ok(OpcUaCertificatesResponse {
            own: own.map(|own| own_summary(&own.info, now)),
            peers,
        })
    }

    /// 自分の証明書のファイル（DER）と拇印。まだ無ければ `None`。
    pub(crate) async fn own_der(&self) -> Result<Option<(String, Vec<u8>)>, ChangeError> {
        let own = self.read_files(read_own).await?.flatten();
        Ok(own.map(|own| (own.info.thumbprint, own.der)))
    }

    /// 一覧にある証明書を信頼する。次の接続から通る（起動し直さない）。
    pub(crate) async fn trust(
        &self,
        thumbprint: &str,
        expected: Option<OpcUaPeerState>,
    ) -> Result<OpcUaCertificateChange, ChangeError> {
        let write = self.write_lock.lock().await;
        let guard = self.publisher.gate().lock().await;
        let (listed, denied) = self.find(thumbprint).await?;
        let previous = previous_state(listed.as_ref(), denied.as_ref());
        check_state(previous, expected)?;
        let Some(cert) = &listed else {
            return Err(if denied.is_some() {
                ChangeError::NotStored
            } else {
                ChangeError::NotFound
            });
        };
        let record = Denied::new(&cert.info);
        let wanted = thumbprint.to_owned();
        self.grant((write, guard), record, previous, move |list| {
            list.trust(&wanted)
        })
        .await
    }

    /// 証明書のファイル（`der`、拇印は `thumbprint`）を取り込んで信頼する。断った証明書でも、
    /// 管理者の明示の操作として信頼に変える。
    pub(crate) async fn import(
        &self,
        thumbprint: &str,
        der: Vec<u8>,
    ) -> Result<OpcUaCertificateChange, ChangeError> {
        let record = banto_opcua_pki::certificate_info(&der)
            .map(|info| Denied::new(&info))
            .map_err(|err| ChangeError::Files(io_reason(&err)))?;
        let write = self.write_lock.lock().await;
        let guard = self.publisher.gate().lock().await;
        let (listed, denied) = self.find(thumbprint).await?;
        let previous = previous_state(listed.as_ref(), denied.as_ref());
        self.grant((write, guard), record, previous, move |list| {
            list.add_trusted(&der)
        })
        .await
    }

    /// 断った記録を置いてから `place` で信頼の一覧に置き、最後に記録を消す（モジュール doc）。途中で
    /// 失敗したら、置きかけた信頼を外して元の状態に戻し、外せなければ断った記録を残す。最初の引数は、
    /// 書込みの鍵と [`CertificateGate`] の鍵（起動し直す前に離す）。
    async fn grant(
        &self,
        (write, guard): (MutexGuard<'_, ()>, MutexGuard<'_, ()>),
        record: Denied,
        previous_state: Option<OpcUaPeerState>,
        place: impl FnOnce(&TrustList) -> io::Result<CertificateInfo> + Send + 'static,
    ) -> Result<OpcUaCertificateChange, ChangeError> {
        let gate = self.publisher.gate();
        let thumbprint = &record.thumbprint;
        let was_trusted = previous_state == Some(OpcUaPeerState::Trusted);
        let was_denied = previous_state == Some(OpcUaPeerState::Rejected);
        // ここで失敗したら何も変わっていない。成功したら、最後に消すまで断った扱いになる。
        if !was_trusted {
            gate.deny(&record).await.map_err(database)?;
        }
        let mut granted = self.files(move |dir| place(&TrustList::new(dir))).await;
        if granted.is_ok() && !was_trusted {
            if let Err(err) = gate.forget(thumbprint).await {
                granted = Err(FilesError::Failed(format!("断った記録を消せません: {err}")));
            }
        }
        let err = match granted {
            Ok(info) => {
                return Ok(OpcUaCertificateChange {
                    certificate: Some(OpcUaPeerCertificate {
                        certificate: summary(&info, SystemTime::now()),
                        state: OpcUaPeerState::Trusted,
                        stored: true,
                        denied_at: None,
                    }),
                    previous_state,
                    restart: None,
                    subject: shown_subject(&info.subject),
                })
            }
            Err(err) => err,
        };
        // 元から信頼していたものは、前のまま信頼している。
        let revoked = if was_trusted {
            Ok(false)
        } else {
            self.revoke_files(thumbprint).await
        };
        // ファイルは外せたのに、足した記録が残った。
        let mut left_denied = false;
        match &revoked {
            Err(reason) => {
                log_err_line(&format!(
                    "banto-hub: 信頼の途中で失敗した OPC UA の証明書 {thumbprint} を、信頼の一覧から外せませんでした。断った扱いにします: {reason}"
                ));
            }
            Ok(_) if !was_trusted && !was_denied => {
                if let Err(err) = gate.forget(thumbprint).await {
                    left_denied = true;
                    log_err_line(&format!(
                        "banto-hub: 信頼の途中で失敗した OPC UA の証明書 {thumbprint} を、元の状態に戻せませんでした。断った扱いにします: {err}"
                    ));
                }
            }
            Ok(_) => {}
        }
        let placed = revoked != Ok(false);
        let reason = match err {
            // 確かめた後に、一覧の上限で消えた。信頼の側には何も置いていない。
            FilesError::NotFound if !placed && !left_denied => return Err(ChangeError::NotStored),
            FilesError::Failed(reason) if !placed && !left_denied && !was_denied => {
                return Err(ChangeError::Files(reason))
            }
            FilesError::NotFound => io_reason(&io::Error::from(io::ErrorKind::NotFound)),
            FilesError::Failed(reason) => reason,
        };
        drop(guard);
        // 信頼の側に置いた間に、つながったかもしれない。
        let restart = self.cut(write, placed).await;
        Err(ChangeError::Incomplete {
            reason,
            previous_state,
            subject: record.subject,
            restart,
        })
    }

    /// 断る（信頼をやめる）。信頼していたなら、保存した後にサーバーを起動し直して全部の接続を
    /// 切る。
    pub(crate) async fn reject(
        &self,
        thumbprint: &str,
        expected: Option<OpcUaPeerState>,
    ) -> Result<OpcUaCertificateChange, ChangeError> {
        let write = self.write_lock.lock().await;
        let guard = self.publisher.gate().lock().await;
        let gate = self.publisher.gate();
        let (listed, denied) = self.find(thumbprint).await?;
        let previous_state = previous_state(listed.as_ref(), denied.as_ref());
        check_state(previous_state, expected)?;
        let record = match (&listed, denied) {
            (_, Some(denied)) => denied,
            (Some(cert), None) => Denied::new(&cert.info),
            (None, None) => return Err(ChangeError::NotFound),
        };
        // ここで失敗したら何も変わっていない。成功したら、この後で何が起きても信頼に戻らない。
        gate.deny(&record).await.map_err(database)?;
        let revoked = self.revoke_files(thumbprint).await;
        drop(guard);
        let stored = listed.is_some();
        // 一覧では拒否でも、信頼の側にファイルがあった（あるか分からない）なら切る。
        let trusted =
            listed.is_some_and(|cert| cert.state == TrustState::Trusted) || revoked != Ok(false);
        let failed = revoked.err();
        let restart = self.cut(write, trusted).await;
        // ファイルを移せなくても、起動し直しが通ったなら、起動の前の確かめが外している。
        let enforced = restart
            .as_ref()
            .is_some_and(|restart| restart.result == OpcUaRestartResult::Running);
        let subject = record.subject.clone();
        match failed {
            Some(reason) if !enforced => Err(ChangeError::Incomplete {
                reason,
                previous_state,
                subject,
                restart,
            }),
            _ => Ok(OpcUaCertificateChange {
                certificate: Some(OpcUaPeerCertificate {
                    stored,
                    ..denied_peer(&record, SystemTime::now())
                }),
                previous_state,
                restart,
                subject,
            }),
        }
    }

    /// 一覧と、断った記録から消す。次に来たら、知らない相手として確認待ちになる。信頼していた
    /// なら、[`Self::reject`] と同じく接続を切る。
    pub(crate) async fn delete(
        &self,
        thumbprint: &str,
        expected: Option<OpcUaPeerState>,
    ) -> Result<OpcUaCertificateChange, ChangeError> {
        let write = self.write_lock.lock().await;
        let guard = self.publisher.gate().lock().await;
        let gate = self.publisher.gate();
        let (listed, denied) = self.find(thumbprint).await?;
        let previous_state = previous_state(listed.as_ref(), denied.as_ref());
        check_state(previous_state, expected)?;
        let subject = match (&listed, &denied) {
            (Some(cert), _) => shown_subject(&cert.info.subject),
            (None, Some(denied)) => denied.subject.clone(),
            (None, None) => return Err(ChangeError::NotFound),
        };
        let wanted = thumbprint.to_owned();
        let trusted = listed
            .as_ref()
            .is_some_and(|cert| cert.state == TrustState::Trusted)
            || self
                .read_files(move |dir| exists(&server_path(dir, TRUSTED_DIR, &wanted)))
                .await?
                .unwrap_or(false);
        // 途中で落ちても信頼に戻らないように、消し終えるまで断った記録を置く。
        if let (true, Some(cert)) = (trusted, &listed) {
            gate.deny(&Denied::new(&cert.info))
                .await
                .map_err(database)?;
        }
        let wanted = thumbprint.to_owned();
        let failed = match self.change_files(move |dir| erase(dir, &wanted)).await {
            Ok(()) => gate
                .forget(thumbprint)
                .await
                .err()
                .map(|err| format!("断った記録を消せません: {err}")),
            Err(reason) => Some(reason),
        };
        drop(guard);
        let restart = self.cut(write, trusted).await;
        match failed {
            // 信頼していなかったものは、前のまま断っている。
            Some(reason) => Err(ChangeError::Incomplete {
                reason,
                previous_state,
                subject,
                restart,
            }),
            None => Ok(OpcUaCertificateChange {
                certificate: None,
                previous_state,
                restart,
                subject,
            }),
        }
    }

    /// 信頼を外したことを保存した後に、サーバーを起動し直して全部の接続を切り、結果を待つ。
    /// `write` は、起動を始めるまで（その間に別の設定で起動しないように）持ってから離す。
    async fn cut(&self, write: MutexGuard<'_, ()>, needed: bool) -> Option<OpcUaRestart> {
        if !needed {
            return None;
        }
        let generation = self.publisher.restart().await;
        drop(write);
        Some(self.wait(generation).await)
    }

    async fn wait(&self, generation: Option<u64>) -> OpcUaRestart {
        let (result, error) = self.publisher.wait_restart(generation, RESTART_WAIT).await;
        OpcUaRestart { result, error }
    }

    /// 自分の鍵と証明書を作り直し、続けてサーバーを起動し直す。`expected` は、呼び出し側が
    /// 確かめた今の拇印（内側の `None` は、無い・読めない）。違えば、何も変えずに断る。
    pub(crate) async fn regenerate(
        &self,
        expected: Option<Option<String>>,
    ) -> Result<OpcUaCertificateRegenerated, RegenerateFailure> {
        let write = self.write_lock.lock().await;
        // 途中の起動が、照合の後に証明書を作り直すことがある。新しい起動は書込みの鍵が止めるので、
        // 始まっている分の終わりを待ってから照合する。
        if expected.is_some() && !self.publisher.wait_starts(RESTART_WAIT).await {
            return Err(RegenerateFailure::NotReady);
        }
        let previous_thumbprint = self.own_thumbprint().await;
        if expected.is_some_and(|expected| expected != previous_thumbprint) {
            return Err(RegenerateFailure::ThumbprintChanged(previous_thumbprint));
        }
        let (outcome, generation) = match self.publisher.regenerate().await {
            Regeneration::Started {
                outcome,
                generation,
            } => (outcome.await, generation),
            Regeneration::NotReady => return Err(RegenerateFailure::NotReady),
            Regeneration::InvalidSettings(reason) => {
                return Err(RegenerateFailure::InvalidSettings(reason))
            }
        };
        let outcome = outcome.unwrap_or_else(|_| {
            // 送り手が落ちるのは、作り直しのタスクの異常終了だけ。
            RegenerateOutcome::Inconsistent("鍵と証明書の作り直しが途中で終わりました".to_owned())
        });
        let own = self.read_files(read_own).await.ok().flatten().flatten();
        drop(write);
        match outcome {
            RegenerateOutcome::Regenerated => Ok(OpcUaCertificateRegenerated {
                previous_thumbprint,
                own: own.map(|own| own_summary(&own.info, SystemTime::now())),
                restart: self.wait(generation).await,
            }),
            RegenerateOutcome::Unchanged(reason) => Err(RegenerateFailure::Unchanged {
                reason,
                restart: self.wait(generation).await,
            }),
            RegenerateOutcome::Inconsistent(reason) => Err(RegenerateFailure::Inconsistent {
                reason,
                previous_thumbprint,
                current_thumbprint: own.map(|own| own.info.thumbprint),
            }),
        }
    }

    async fn own_thumbprint(&self) -> Option<String> {
        let own = self.read_files(read_own).await.ok().flatten().flatten()?;
        Some(own.info.thumbprint)
    }

    /// 一覧の証明書と、断った記録。[`CertificateGate`] の鍵を持って呼ぶ。
    async fn find(
        &self,
        thumbprint: &str,
    ) -> Result<(Option<TrustedCertificate>, Option<Denied>), ChangeError> {
        let denied = self
            .publisher
            .gate()
            .denied_one(thumbprint)
            .await
            .map_err(database)?;
        let wanted = thumbprint.to_owned();
        let listed = self
            .read_files(move |dir| {
                settle_names(dir)?;
                Ok(TrustList::new(dir)
                    .certificates()?
                    .into_iter()
                    .find(|cert| cert.info.thumbprint == wanted))
            })
            .await?
            .flatten();
        Ok((listed, denied))
    }

    /// 信頼の側から外す（[`revoke`]）。失敗は理由だけを返す。
    async fn revoke_files(&self, thumbprint: &str) -> Result<bool, String> {
        let thumbprint = thumbprint.to_owned();
        self.change_files(move |dir| revoke(dir, &thumbprint)).await
    }

    /// [`Self::read_files`] で、ファイルを外す・消す。置き場がまだ無ければ、することは無い。
    async fn change_files<T: Default + Send + 'static>(
        &self,
        work: impl FnOnce(&Path) -> io::Result<T> + Send + 'static,
    ) -> Result<T, String> {
        match self.read_files(work).await {
            Ok(done) => Ok(done.unwrap_or_default()),
            Err(ChangeError::Files(reason)) => Err(reason),
            Err(_) => Err(io_reason(&io::Error::from(io::ErrorKind::NotFound))),
        }
    }

    /// [`Self::files`] と同じ。置き場がまだ無ければ、作らずに `None`。
    async fn read_files<T: Send + 'static>(
        &self,
        read: impl FnOnce(&Path) -> io::Result<T> + Send + 'static,
    ) -> Result<Option<T>, ChangeError> {
        let place = self.place().map_err(ChangeError::Files)?;
        let read = move |place: &PkiPlace| match place.exists() {
            Ok(true) => use_place(place, read).map(Some),
            Ok(false) => Ok(None),
            Err(err) => Err(FilesError::Failed(io_reason(&err))),
        };
        run_blocking(place, read).await.map_err(|err| match err {
            FilesError::NotFound => ChangeError::NotFound,
            FilesError::Failed(reason) => ChangeError::Files(reason),
        })
    }

    /// 置き場を用意して確かめてから（サービスでは握って）、`work` に置き場のパスを渡す。
    async fn files<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Path) -> io::Result<T> + Send + 'static,
    ) -> Result<T, FilesError> {
        let place = self.place().map_err(FilesError::Failed)?;
        run_blocking(place, move |place| use_place(place, work)).await
    }

    fn place(&self) -> Result<PkiPlace, String> {
        self.publisher
            .place()
            .cloned()
            .ok_or_else(|| "鍵と証明書の置き場がありません".to_owned())
    }
}

// --- ファイル ---------------------------------------------------------------

enum FilesError {
    NotFound,
    /// 理由（絶対パスを除いたもの）。
    Failed(String),
}

async fn run_blocking<T: Send + 'static>(
    place: PkiPlace,
    work: impl FnOnce(&PkiPlace) -> Result<T, FilesError> + Send + 'static,
) -> Result<T, FilesError> {
    tokio::task::spawn_blocking(move || work(&place))
        .await
        .unwrap_or_else(|_| {
            Err(FilesError::Failed(
                "証明書のファイルの処理が異常終了しました".to_owned(),
            ))
        })
}

fn use_place<T>(
    place: &PkiPlace,
    work: impl FnOnce(&Path) -> io::Result<T>,
) -> Result<T, FilesError> {
    // サービスでは、`opened` を持つ間だけ置き場の木を握る。
    let opened = place
        .open()
        .map_err(|reason| FilesError::Failed(place.redact(&reason)))?;
    work(opened.dir()).map_err(|err| match err.kind() {
        io::ErrorKind::NotFound => FilesError::NotFound,
        _ => FilesError::Failed(io_reason(&err)),
    })
}

const TRUSTED_DIR: &str = "trusted";
const REJECTED_DIR: &str = "rejected";

/// サーバーが接続のときに見る、証明書のファイルのパス。
fn server_path(dir: &Path, folder: &str, thumbprint: &str) -> PathBuf {
    dir.join(folder)
        .join(format!("{}.der", thumbprint.to_ascii_lowercase()))
}

/// 証明書を信頼の側から外し（写しを拒否の側に残す）、サーバーが見るパスに無いことを確かめる。
/// 返すのは、信頼の側にファイルがあったか。旧い名前のファイルは先に移しておく（一覧を読めば移る）。
fn revoke(dir: &Path, thumbprint: &str) -> io::Result<bool> {
    let trusted = server_path(dir, TRUSTED_DIR, thumbprint);
    if !exists(&trusted)? {
        return Ok(false);
    }
    match TrustList::new(dir).reject(thumbprint) {
        // 証明書として読めないファイルは、一覧に無い。下で消す。
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        other => drop(other?),
    }
    discard(&trusted)?;
    Ok(true)
}

/// 両方の側から消す。信頼の側が先。
fn erase(dir: &Path, thumbprint: &str) -> io::Result<()> {
    match TrustList::new(dir).remove(thumbprint) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        other => other?,
    }
    // 証明書として読めず、一覧に無かったもの。
    discard(&server_path(dir, TRUSTED_DIR, thumbprint))?;
    discard(&server_path(dir, REJECTED_DIR, thumbprint))
}

/// ファイルがあれば消し、無くなったことを確かめる。
fn discard(path: &Path) -> io::Result<()> {
    if !exists(path)? {
        return Ok(());
    }
    match retry_shared(|| std::fs::remove_file(path)) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        other => other?,
    }
    if exists(path)? {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    Ok(())
}

/// `path` に何かあるか（切れたリンクも「ある」とする）。確かめられなければ `Err`。
fn exists(path: &Path) -> io::Result<bool> {
    match retry_shared(|| std::fs::symlink_metadata(path)) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// `trusted/`・`rejected/` の、大文字の混じる名前の証明書のファイルを、正規の名前（小文字）に
/// 改名する。
///
/// Windows のように大文字・小文字を区別しない置き場では、サーバーは小文字のパスで大文字の名前の
/// ファイルも見つけて信頼に使うのに、一覧（[`TrustList`]）には出ない。区別する置き場ではサーバーも
/// 見ないので、触らない（改名すると信頼が増える）。どちらかは、小文字のパスが同じファイルを
/// 指すかで決める。
fn settle_names(dir: &Path) -> io::Result<()> {
    for folder in [TRUSTED_DIR, REJECTED_DIR] {
        let folder = dir.join(folder);
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        };
        let mut found = Vec::new();
        for entry in entries {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            let is_certificate = lower
                .strip_suffix(".der")
                .is_some_and(|thumbprint| normalize_thumbprint(thumbprint).is_some());
            if lower != name && is_certificate && entry.file_type()?.is_file() {
                found.push((entry.path(), folder.join(lower)));
            }
        }
        for (from, to) in found {
            if !same_file(&from, &to)? {
                continue;
            }
            match retry_shared(|| std::fs::rename(&from, &to)) {
                // 並行する保存・削除が先に消した。
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                other => other?,
            }
        }
    }
    Ok(())
}

/// 2 つのパスが同じファイルを指すか。片方が無ければ違うとする。
fn same_file(a: &Path, b: &Path) -> io::Result<bool> {
    let canonical = |path: &Path| match retry_shared(|| std::fs::canonicalize(path)) {
        Ok(path) => Ok(Some(path)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    };
    Ok(match (canonical(a)?, canonical(b)?) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    })
}

/// Windows では、接続を確かめるサーバーなどが開いている間の改名・削除が、一時的に
/// `PermissionDenied` になる。その間だけ試し直す（banto-opcua の一覧の操作と同じ）。
fn retry_shared<T>(mut operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    const ATTEMPTS: u32 = if cfg!(windows) { 50 } else { 1 };
    let mut attempt = 1;
    loop {
        match operation() {
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied && attempt < ATTEMPTS => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(10));
            }
            other => return other,
        }
    }
}

/// 自分の証明書のファイル。秘密鍵は読まない。
struct OwnCertificate {
    info: CertificateInfo,
    der: Vec<u8>,
}

/// 無い・証明書として読めないときは `None`（次の起動で作り直される）。
fn read_own(dir: &Path) -> io::Result<Option<OwnCertificate>> {
    let der = match std::fs::read(dir.join("own").join("cert.der")) {
        Ok(der) => der,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    Ok(banto_opcua_pki::certificate_info(&der)
        .ok()
        .map(|info| OwnCertificate { info, der }))
}

/// 本番の作り直し（[`Regenerator`]）。サーバーを止めた後、起動タスクの鎖の中で呼ばれる。
pub(crate) fn regenerator(place: PkiPlace) -> Regenerator {
    Arc::new(move |config| {
        let place = place.clone();
        Box::pin(async move {
            let identity = config.application_identity();
            tokio::task::spawn_blocking(move || {
                let opened = match place.open() {
                    Ok(opened) => opened,
                    Err(reason) => return RegenerateOutcome::Unchanged(place.redact(&reason)),
                };
                match regenerate_own_certificate(opened.dir(), &identity) {
                    Ok(_) => RegenerateOutcome::Regenerated,
                    Err(err) => failed_outcome(&err, opened.dir()),
                }
            })
            .await
            .unwrap_or_else(|_| {
                RegenerateOutcome::Inconsistent("鍵と証明書の作り直しが異常終了しました".to_owned())
            })
        })
    })
}

fn failed_outcome(err: &RegenerateError, dir: &Path) -> RegenerateOutcome {
    match err {
        RegenerateError::Unchanged(err) => RegenerateOutcome::Unchanged(io_reason(err)),
        RegenerateError::Inconsistent { source, restore } => {
            RegenerateOutcome::Inconsistent(format!(
                "鍵と証明書を置き換えられず（{}）、元にも戻せませんでした（{}）。{}",
                io_reason(source),
                io_reason(restore),
                describe_pair(check_pair(dir))
            ))
        }
        // 土台が失敗の種類を足したら、確かめるまで起動しない側に倒す。
        _ => RegenerateOutcome::Inconsistent(format!(
            "鍵と証明書を作り直せませんでした。{}",
            describe_pair(check_pair(dir))
        )),
    }
}

/// 鍵と証明書が組になっているか。確かめられなければ `None`。
fn check_pair(dir: &Path) -> Option<bool> {
    use tokio_rustls::rustls::{
        pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer},
        sign::CertifiedKey,
        Error, InconsistentKeys,
    };
    let cert = std::fs::read(dir.join("own").join("cert.der")).ok()?;
    let key = zeroize::Zeroizing::new(std::fs::read(dir.join("private").join("private.pem")).ok()?);
    let key = PrivateKeyDer::from_pem_slice(&key).ok()?;
    let checked = CertifiedKey::from_der(
        vec![CertificateDer::from(cert)],
        key,
        &banto_tls_provider::ring_provider(),
    )
    .and_then(|pair| pair.keys_match());
    match checked {
        Ok(()) => Some(true),
        Err(Error::InconsistentKeys(InconsistentKeys::KeyMismatch)) => Some(false),
        Err(_) => None,
    }
}

fn describe_pair(matched: Option<bool>) -> &'static str {
    match matched {
        Some(true) => {
            "今ある鍵と証明書は組になっています。拇印が変わっていないかを確かめてから、OPC UA の設定をもう一度保存して起動してください"
        }
        Some(false) => {
            "今ある鍵と証明書は組になっていません。このまま起動すると作り直されて、拇印が変わります"
        }
        None => {
            "鍵と証明書が組になっているかを確かめられません。このまま起動すると、作り直されて拇印が変わることがあります"
        }
    }
}

// --- 表示 -------------------------------------------------------------------

fn database(err: sqlx::Error) -> ChangeError {
    ChangeError::Database(err.to_string())
}

/// 応答・ログに出す I/O の失敗の理由。`io::Error` の文は、土台が絶対パスを入れることがあるので
/// 使わない。
fn io_reason(err: &io::Error) -> String {
    let what = match err.kind() {
        io::ErrorKind::PermissionDenied => {
            "ファイルへのアクセスが拒否されました（権限か、ほかのプログラムが開いているため）"
        }
        io::ErrorKind::NotFound => "ファイルがありません",
        io::ErrorKind::StorageFull => "ディスクの空きがありません",
        io::ErrorKind::InvalidData => "ファイルの中身を読めません",
        _ => "ファイルを読み書きできません",
    };
    match err.raw_os_error() {
        Some(code) => format!("{what}（OS のエラー {code}）"),
        None => what.to_owned(),
    }
}

fn epoch_ms(time: SystemTime) -> Option<i64> {
    i64::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_millis()).ok()
}

/// 相手が決めた文字を、制御文字と文字の向きの指定を除いて、長さを切る。
fn shown_subject(subject: &str) -> String {
    let mut chars = subject.chars().map(|c| match c {
        c if c.is_control() => '\u{FFFD}',
        '\u{200B}'..='\u{200F}'
        | '\u{2028}'..='\u{202E}'
        | '\u{2060}'..='\u{2069}'
        | '\u{FEFF}' => '\u{FFFD}',
        c => c,
    });
    let mut shown: String = chars.by_ref().take(SUBJECT_LIMIT).collect();
    if chars.next().is_some() {
        shown.pop();
        shown.push('…');
    }
    shown
}

fn validity(
    not_before: Option<i64>,
    not_after: Option<i64>,
    now: SystemTime,
) -> OpcUaCertificateValidity {
    match (not_before, not_after, epoch_ms(now)) {
        (Some(start), _, Some(now)) if now < start => OpcUaCertificateValidity::NotYetValid,
        (_, Some(end), Some(now)) if now > end => OpcUaCertificateValidity::Expired,
        (Some(_), Some(_), Some(_)) => OpcUaCertificateValidity::Valid,
        _ => OpcUaCertificateValidity::Unknown,
    }
}

fn summary(info: &CertificateInfo, now: SystemTime) -> OpcUaCertificateSummary {
    let not_before = info.not_before.and_then(epoch_ms);
    let not_after = info.not_after.and_then(epoch_ms);
    OpcUaCertificateSummary {
        thumbprint: info.thumbprint.clone(),
        sha256: info.sha256.map(|sha256| sha256.to_string()),
        subject: shown_subject(&info.subject),
        not_before,
        not_after,
        validity: validity(not_before, not_after, now),
    }
}

/// 自分の証明書は、期限が近いことも知らせる。
fn own_summary(info: &CertificateInfo, now: SystemTime) -> OpcUaCertificateSummary {
    let mut own = summary(info, now);
    let soon = info.not_after.is_some_and(|end| {
        end.duration_since(now)
            .is_ok_and(|left| left < EXPIRES_SOON)
    });
    if own.validity == OpcUaCertificateValidity::Valid && soon {
        own.validity = OpcUaCertificateValidity::ExpiresSoon;
    }
    own
}

fn state_for(listed: TrustState, denied: Option<&Denied>) -> OpcUaPeerState {
    match (denied, listed) {
        (Some(_), _) => OpcUaPeerState::Rejected,
        (None, TrustState::Trusted) => OpcUaPeerState::Trusted,
        (None, _) => OpcUaPeerState::Pending,
    }
}

fn previous_state(
    listed: Option<&TrustedCertificate>,
    denied: Option<&Denied>,
) -> Option<OpcUaPeerState> {
    match listed {
        Some(cert) => Some(state_for(cert.state, denied)),
        None => denied.map(|_| OpcUaPeerState::Rejected),
    }
}

/// 一覧にも記録にも無い（`None`）ときは、呼び出し側が `NotFound` にする。
fn check_state(
    current: Option<OpcUaPeerState>,
    expected: Option<OpcUaPeerState>,
) -> Result<(), ChangeError> {
    match (current, expected) {
        (Some(current), Some(expected)) if current != expected => {
            Err(ChangeError::StateChanged(current))
        }
        _ => Ok(()),
    }
}

fn peer(
    cert: &TrustedCertificate,
    denied: Option<&Denied>,
    now: SystemTime,
) -> OpcUaPeerCertificate {
    OpcUaPeerCertificate {
        certificate: summary(&cert.info, now),
        state: state_for(cert.state, denied),
        stored: true,
        denied_at: denied.map(|denied| denied.denied_at),
    }
}

fn denied_peer(denied: &Denied, now: SystemTime) -> OpcUaPeerCertificate {
    OpcUaPeerCertificate {
        certificate: OpcUaCertificateSummary {
            thumbprint: denied.thumbprint.clone(),
            sha256: denied.sha256.clone(),
            subject: denied.subject.clone(),
            not_before: denied.not_before,
            not_after: denied.not_after,
            validity: validity(denied.not_before, denied.not_after, now),
        },
        state: OpcUaPeerState::Rejected,
        stored: false,
        denied_at: Some(denied.denied_at),
    }
}

/// 拇印の形（16 進 40 桁）を確かめ、大文字にそろえる。
pub(crate) fn normalize_thumbprint(thumbprint: &str) -> Option<String> {
    (thumbprint.len() == 40 && thumbprint.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| thumbprint.to_ascii_uppercase())
}

#[cfg(test)]
mod tests;
