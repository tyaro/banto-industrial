//! `/api/opcua-certificates`（#1017、段 1 の 2 本目）。本物の OPC UA サーバーとクライアントで
//! 確かめる。

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::super::*;
use super::common::{admin_delete, admin_get, admin_post, issue_api_key, put_opcua_settings};
use super::common::{test_env, TestEnv, CLIENT_HEADER};
use crate::opcua::tests::{client_config, free_port, secure_only, trust_server};
use crate::opcua::{start_gate, OpcUaPublisher, OpcUaState};
use crate::settings::OpcUaSettings;
use crate::test_support::TempDir;
use axum::body::Body;
use axum::http::Request as HttpRequest;
use banto_opcua_client::{ClientConfig, ConnectedClient, Error as ClientError, OpcUaClient};
use banto_opcua_server::model::{MessageSecurityMode, SecurityPolicy};
use banto_opcua_server::{ApplicationIdentity, TrustList, TrustState};
use tokio::sync::broadcast as tokio_broadcast;
use tower::ServiceExt;

const LIST: &str = "/api/opcua-certificates";

pub(super) struct Env {
    pub(super) hub: TestEnv,
    pub(super) router: Router,
    pub(super) publisher: Arc<OpcUaPublisher>,
    pub(super) token: String,
    pub(super) pki: PathBuf,
    pub(super) port: u16,
    _root: TempDir,
}

impl Env {
    pub(super) async fn new(tag: &str) -> Self {
        let hub = test_env().await;
        let root = TempDir::new(tag);
        let pki = crate::opcua_pki::pki_dir(&root.path().join("data"));
        let publisher = OpcUaPublisher::new(hub.manager.clone(), pki.clone(), None);
        let users = UsersService::new(Db::Sqlite(hub.pool.clone()));
        users
            .create_user("editor1", "password123", "編集者", Role::Editor)
            .await
            .unwrap();
        let audit = AuditLogService::new(Db::Sqlite(hub.pool.clone()));
        let auth = user_auth_state(users, audit.clone());
        let token = auth.login("testadmin", "password123").await.unwrap();
        let (tx, _rx) = tokio_broadcast::channel(16);
        let router = opcua_settings_router(hub.manager.clone(), publisher.clone(), audit, auth, tx);
        Self {
            hub,
            router,
            publisher,
            token,
            pki,
            port: free_port(),
            _root: root,
        }
    }

    /// 暗号化だけの設定で起動したもの。
    async fn running(tag: &str) -> Self {
        let env = Self::new(tag).await;
        env.save_settings(&secure_only(env.port)).await;
        env.wait(OpcUaState::Running).await;
        env
    }

    pub(super) async fn save_settings(&self, settings: &OpcUaSettings) {
        let body = serde_json::to_value(settings).unwrap();
        let (status, current) = admin_get(&self.router, "/api/opcua-settings", &self.token).await;
        assert_eq!(status, StatusCode::OK, "{current}");
        let current = format!("\"{}\"", current["revision"].as_str().unwrap());
        let (status, _, body) =
            put_opcua_settings(&self.router, &self.token, Some(&current), &body).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    pub(super) async fn wait(&self, state: OpcUaState) {
        let reached = tokio::time::timeout(Duration::from_secs(60), async {
            while self.publisher.status().state != state {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(reached.is_ok(), "{:?}", self.publisher.status());
    }

    async fn get(&self) -> serde_json::Value {
        let (status, body) = admin_get(&self.router, LIST, &self.token).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    /// 一覧の `thumbprint` の行。
    async fn peer(&self, thumbprint: &str) -> Option<serde_json::Value> {
        self.get().await["peers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|peer| peer["thumbprint"] == thumbprint)
            .cloned()
    }

    async fn state_of(&self, thumbprint: &str) -> Option<String> {
        self.peer(thumbprint)
            .await
            .map(|peer| peer["state"].as_str().unwrap().to_owned())
    }

    async fn post(&self, thumbprint: &str, action: &str) -> (StatusCode, serde_json::Value) {
        let path = format!("{LIST}/{thumbprint}/{action}");
        admin_post(&self.router, &path, &self.token, json!(null)).await
    }

    async fn delete(&self, thumbprint: &str) -> (StatusCode, serde_json::Value) {
        let path = format!("{LIST}/{thumbprint}");
        admin_delete(&self.router, &path, &self.token).await
    }

    pub(super) async fn import(&self, der: Vec<u8>) -> (StatusCode, serde_json::Value) {
        let response = self
            .router
            .clone()
            .oneshot(
                HttpRequest::post(LIST)
                    .header("Authorization", format!("Bearer {}", self.token))
                    .header(CLIENT_HEADER.0, CLIENT_HEADER.1)
                    .header("content-type", "application/octet-stream")
                    .body(Body::from(der))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// 監査の (action, result, detail)。古い順。
    async fn audited(&self) -> Vec<(String, String, serde_json::Value)> {
        let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT action, result, detail FROM audit_log \
             WHERE resource = 'opcua_certificates' ORDER BY id",
        )
        .fetch_all(&self.hub.pool)
        .await
        .unwrap();
        rows.into_iter()
            .map(|(action, result, detail)| {
                let detail = detail.map_or(json!(null), |d| serde_json::from_str(&d).unwrap());
                (action, result, detail)
            })
            .collect()
    }

    fn file(&self, folder: &str, thumbprint: &str) -> PathBuf {
        self.pki
            .join(folder)
            .join(format!("{}.der", thumbprint.to_ascii_lowercase()))
    }

    /// 大文字の混じる名前。サーバーは、大文字・小文字を区別しない置き場でだけ見つける。
    #[cfg(windows)]
    fn upper_file(&self, folder: &str, thumbprint: &str) -> PathBuf {
        self.pki.join(folder).join(format!("{thumbprint}.DER"))
    }

    pub(super) async fn stop(&self) {
        self.save_settings(&OpcUaSettings {
            enabled: false,
            ..secure_only(self.port)
        })
        .await;
    }

    /// この口を使えない呼び手（未ログイン・API キー・編集者・閲覧者）のトークンと、返る状態。
    /// ログインを覚えている router と一緒に返す。
    pub(super) async fn refused_callers(&self) -> (Router, Vec<(Option<String>, StatusCode)>) {
        let audit = AuditLogService::new(Db::Sqlite(self.hub.pool.clone()));
        let users = UsersService::new(Db::Sqlite(self.hub.pool.clone()));
        let auth = user_auth_state(users, audit.clone());
        let editor = auth.login("editor1", "password123").await.unwrap();
        let viewer = auth.login("viewer1", "password123").await.unwrap();
        let (tx, _rx) = tokio_broadcast::channel(16);
        let router = opcua_settings_router(
            self.hub.manager.clone(),
            self.publisher.clone(),
            audit,
            auth,
            tx,
        );
        let (status, issued) =
            issue_api_key(&self.hub.router, &self.hub.admin_token, "opcua-key", &[]).await;
        assert_eq!(status, StatusCode::CREATED);
        let key = issued["key"].as_str().unwrap().to_owned();
        let callers = vec![
            (None, StatusCode::UNAUTHORIZED),
            (Some(key), StatusCode::UNAUTHORIZED),
            (Some(editor), StatusCode::FORBIDDEN),
            (Some(viewer), StatusCode::FORBIDDEN),
        ];
        (router, callers)
    }

    pub(super) async fn sql(&self, sql: &'static str) {
        sqlx::query(sql).execute(&self.hub.pool).await.unwrap();
    }

    async fn denied_rows(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM hub_opcua_denied_certificates")
            .fetch_one(&self.hub.pool)
            .await
            .unwrap()
    }
}

/// 相手のクライアント（鍵と証明書を自分の置き場に持つ）。
pub(super) struct Peer {
    pki: tempfile::TempDir,
    thumbprint: String,
}

impl Peer {
    /// 証明書を作り、（あれば）置き場 `server_pki` のサーバーの証明書を信頼する。
    pub(super) fn new(server_pki: &Path) -> Self {
        let pki = tempfile::tempdir().unwrap();
        let thumbprint = make_certificate(pki.path());
        if server_pki.join("own").join("cert.der").exists() {
            trust_server(pki.path(), server_pki);
        }
        Self { pki, thumbprint }
    }

    pub(super) fn der(&self) -> Vec<u8> {
        std::fs::read(self.pki.path().join("own").join("cert.der")).unwrap()
    }

    pub(super) async fn connect(&self, port: u16) -> Result<ConnectedClient, ClientError> {
        OpcUaClient::connect_with(self.config(port, MessageSecurityMode::SignAndEncrypt)).await
    }

    pub(super) fn config(&self, port: u16, mode: MessageSecurityMode) -> ClientConfig {
        client_config(
            &format!("opc.tcp://127.0.0.1:{port}/"),
            self.pki.path(),
            SecurityPolicy::Basic256Sha256,
            mode,
        )
    }

    async fn is_refused(&self, port: u16) -> bool {
        matches!(
            self.connect(port).await,
            Err(ClientError::ClientCertificateRejected(_))
        )
    }
}

/// `dir` に鍵と証明書を作り、拇印を返す。[`client_config`] の名乗りに合わせる（違うと
/// クライアントが作り直す）。
fn make_certificate(dir: &Path) -> String {
    banto_opcua_server::regenerate_own_certificate(
        dir,
        &ApplicationIdentity::new("banto-hub-opcua-secure-test", "urn:banto:hub:opcua:secure"),
    )
    .unwrap()
    .thumbprint
}

/// 断った記録を消せなくする（`DROP TRIGGER keep` で戻す）。
const KEEP_RECORDS: &str = "CREATE TRIGGER keep BEFORE DELETE ON hub_opcua_denied_certificates \
                            BEGIN SELECT RAISE(ABORT, 'refused'); END";

/// 断った記録を足すことだけを失敗させる。
const REFUSE_RECORDS: &str =
    "CREATE TRIGGER refuse BEFORE INSERT ON hub_opcua_denied_certificates \
                              BEGIN SELECT RAISE(ABORT, 'refused'); END";

/// ファイルを、読む・書くは許し、消すことだけを断って開く。
#[cfg(windows)]
fn lock_against_deletion(path: PathBuf) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;

    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0x3)
        .open(path)
        .unwrap()
}

/// つながっていた接続が、サーバーの側から切られているか。
pub(super) async fn is_cut(client: &ConnectedClient) -> bool {
    match tokio::time::timeout(Duration::from_secs(10), client.read_server_state()).await {
        Ok(read) => read.is_err(),
        Err(_) => panic!("切れたことが分からないまま待ち続けた"),
    }
}

/// 受入 2: 知らない相手は確認待ちに出る → 信頼すると通る → 信頼をやめると、つながっていた相手が
/// 切れて戻れない。無関係の相手は戻れる。監査に残る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_is_pending_then_trusted_then_cut_by_the_rejection() {
    let env = Env::running("opcua-cert-flow").await;
    let peer = Peer::new(&env.pki);
    let other = Peer::new(&env.pki);
    let (status, imported) = env.import(other.der()).await;
    assert_eq!(status, StatusCode::OK, "{imported}");
    assert_eq!(imported["certificate"]["thumbprint"], other.thumbprint);
    assert_eq!(imported["previousState"], json!(null));
    assert_eq!(imported["restart"], json!(null));

    assert!(peer.is_refused(env.port).await);
    let pending = env.peer(&peer.thumbprint).await.expect("listed");
    assert_eq!(pending["state"], "pending");
    assert_eq!(pending["stored"], true);
    assert_eq!(pending["validity"], "valid");
    assert_eq!(pending["sha256"].as_str().unwrap().len(), 64);
    let listed = env.get().await;
    assert_eq!(listed["own"]["validity"], "valid", "{listed}");
    assert_eq!(listed["peers"][0]["state"], "pending", "確認待ちが先");

    // 小文字の拇印でも指せる。
    let (status, trusted) = env
        .post(&peer.thumbprint.to_ascii_lowercase(), "trust")
        .await;
    assert_eq!(status, StatusCode::OK, "{trusted}");
    assert_eq!(trusted["certificate"]["state"], "trusted");
    assert_eq!(trusted["previousState"], "pending");
    let generation = env.publisher.status().generation;
    let client = peer.connect(env.port).await.expect("trusted");
    let bystander = other.connect(env.port).await.expect("trusted");
    assert_eq!(client.read_server_state().await.unwrap(), 0);

    let (status, rejected) = env.post(&peer.thumbprint, "reject").await;
    assert_eq!(status, StatusCode::OK, "{rejected}");
    assert_eq!(rejected["certificate"]["state"], "rejected");
    assert_eq!(rejected["previousState"], "trusted");
    assert_eq!(rejected["restart"]["result"], "running", "{rejected}");
    assert!(env.publisher.status().generation > generation);
    assert!(is_cut(&client).await, "信頼をやめた相手は切れる");
    assert!(is_cut(&bystander).await, "全部の接続が切れる");
    assert!(peer.is_refused(env.port).await, "戻れない");
    let back = other.connect(env.port).await.expect("ほかの相手は戻れる");
    assert_eq!(back.read_server_state().await.unwrap(), 0);

    // もう断ってあるものを断っても、接続は切らない。
    let generation = env.publisher.status().generation;
    let (status, again) = env.post(&peer.thumbprint, "reject").await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["restart"], json!(null));
    assert_eq!(env.publisher.status().generation, generation);
    assert_eq!(back.read_server_state().await.unwrap(), 0);

    // 信頼していたものを一覧から消しても切れ、次は確認待ちになる。
    let (status, deleted) = env.delete(&other.thumbprint).await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert_eq!(deleted["certificate"], json!(null));
    assert_eq!(deleted["restart"]["result"], "running");
    assert!(is_cut(&back).await);
    assert_eq!(env.state_of(&other.thumbprint).await, None);
    assert_eq!(env.delete(&other.thumbprint).await.0, StatusCode::NOT_FOUND);
    // 自動の保存は 1 秒に 1 枚まで。
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(other.is_refused(env.port).await);
    assert_eq!(
        env.state_of(&other.thumbprint).await.as_deref(),
        Some("pending")
    );

    let audited = env.audited().await;
    let actions: Vec<_> = audited
        .iter()
        .map(|(action, result, _)| (action.as_str(), result.as_str()))
        .collect();
    assert_eq!(
        actions,
        [
            ("import", "ok"),
            ("trust", "ok"),
            ("reject", "ok"),
            ("reject", "ok"),
            ("delete", "ok")
        ]
    );
    assert_eq!(audited[2].2["restart"]["result"], "running");
    assert_eq!(audited[2].2["previousState"], "trusted");
    assert!(!audited[2].2["subject"].as_str().unwrap().is_empty());
    env.publisher.shutdown().await;
}

/// 断った証明書は、ファイルが一覧の上限で消えても、サーバーと Hub を起動し直しても拒否のまま。
/// ファイルが無ければ信頼できず、再び来れば「拒否」と出て、明示して信頼すると通る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rejection_survives_the_eviction_and_restarts() {
    let env = Env::running("opcua-cert-evicted").await;
    let peer = Peer::new(&env.pki);
    assert!(peer.is_refused(env.port).await);
    assert_eq!(env.post(&peer.thumbprint, "reject").await.0, StatusCode::OK);

    // 上限で押し出されたのと同じ状態。
    let file = env.file("rejected", &peer.thumbprint);
    std::fs::remove_file(&file).unwrap();
    let listed = env.peer(&peer.thumbprint).await.expect("記録は残る");
    assert_eq!(listed["state"], "rejected");
    assert_eq!(listed["stored"], false);
    assert_eq!(listed["validity"], "valid");
    let (status, body) = env.post(&peer.thumbprint, "trust").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "certificate_not_stored");
    assert_eq!(env.denied_rows().await, 1, "信頼できなければ記録も残る");

    // 控えから戻したなどで信頼の一覧に入っていても、起動の前に外す。
    let list = TrustList::new(&env.pki);
    env.save_settings(&OpcUaSettings {
        enabled: false,
        ..secure_only(env.port)
    })
    .await;
    list.add_trusted(&peer.der()).unwrap();
    assert_eq!(
        env.state_of(&peer.thumbprint).await.as_deref(),
        Some("rejected")
    );
    let restarted = OpcUaPublisher::new(env.hub.manager.clone(), env.pki.clone(), None);
    restarted.initialize(&secure_only(env.port)).await;
    assert_eq!(restarted.status().state, OpcUaState::Running);
    assert_eq!(
        list.state_of(&peer.thumbprint).unwrap(),
        Some(TrustState::Rejected)
    );
    assert!(peer.is_refused(env.port).await);
    assert_eq!(
        env.state_of(&peer.thumbprint).await.as_deref(),
        Some("rejected"),
        "再び来ても確認待ちに戻さない"
    );

    assert_eq!(env.post(&peer.thumbprint, "trust").await.0, StatusCode::OK);
    assert_eq!(env.denied_rows().await, 0);
    drop(peer.connect(env.port).await.expect("明示して信頼した"));
    restarted.shutdown().await;
}

/// 起動し直しに失敗したら、信頼は外れたまま、サーバーも止まったまま。応答と状態で分かる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_restart_leaves_the_server_stopped() {
    let env = Env::running("opcua-cert-restart-fails").await;
    let peer = Peer::new(&env.pki);
    assert_eq!(env.import(peer.der()).await.0, StatusCode::OK);
    let client = peer.connect(env.port).await.expect("trusted");

    let gate = start_gate::hold(env.port);
    let router = env.router.clone();
    let path = format!("{LIST}/{}/reject", peer.thumbprint);
    let token = env.token.clone();
    let call = tokio::spawn(async move { admin_post(&router, &path, &token, json!(null)).await });
    env.wait(OpcUaState::Starting).await;
    // 前の listener は閉じている。次の起動の前に、ほかのプログラムがポートを取る。
    let taken = std::net::TcpListener::bind(("127.0.0.1", env.port)).expect("port is free");
    drop(gate);
    let (status, body) = call.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["certificate"]["state"], "rejected");
    assert_eq!(body["restart"]["result"], "failed", "{body}");
    assert!(body["restart"]["error"].is_string());
    let now = env.publisher.status();
    assert_eq!(now.state, OpcUaState::Failed);
    assert!(is_cut(&client).await);
    assert_eq!(
        env.audited().await.last().unwrap().2["restart"]["result"],
        "failed"
    );

    // 止まっている間も、証明書は管理できる（起動はしない）。
    let (status, body) = env.delete(&peer.thumbprint).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["restart"], json!(null));
    assert_eq!(env.publisher.status(), now);
    drop(taken);
    env.save_settings(&secure_only(env.port)).await;
    env.wait(OpcUaState::Running).await;
    env.publisher.shutdown().await;
}

/// 要求が切れても、保存の後の切断と監査まで進む。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_rejection_still_cuts_and_audits() {
    let env = Env::running("opcua-cert-dropped").await;
    let peer = Peer::new(&env.pki);
    assert_eq!(env.import(peer.der()).await.0, StatusCode::OK);
    let client = peer.connect(env.port).await.expect("trusted");

    // 書込みの前（記録の鍵の手前）で止め、要求を捨ててから進める。
    let held = env.publisher.gate().hold_for_test().await;
    let router = env.router.clone();
    let path = format!("{LIST}/{}/reject", peer.thumbprint);
    let token = env.token.clone();
    let call = tokio::spawn(async move { admin_post(&router, &path, &token, json!(null)).await });
    let tasks = env.hub.manager.detached().clone();
    while tasks.pending() == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    call.abort();
    assert!(call.await.unwrap_err().is_cancelled());
    assert_eq!(client.read_server_state().await.unwrap(), 0);
    drop(held);
    assert!(tasks.wait(Duration::from_secs(60)).await);
    assert!(is_cut(&client).await);
    assert!(peer.is_refused(env.port).await);
    assert_eq!(env.audited().await.last().unwrap().0, "reject");

    // Hub の終了中は、何も変えずに 503。
    tasks.close();
    let before = env.get().await;
    for (status, _) in [
        env.post(&peer.thumbprint, "trust").await,
        env.delete(&peer.thumbprint).await,
        env.import(peer.der()).await,
        env.post("own", "regenerate").await,
    ] {
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }
    assert_eq!(env.get().await, before);
    env.publisher.shutdown().await;
}

/// 信頼の側のファイルを消せない間は、拒否の側に置けていても、サーバーを動かさない。その間に
/// 信頼の操作まで失敗しても、信頼に倒れない。
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rejection_holds_while_the_trusted_file_is_locked() {
    let env = Env::running("opcua-cert-locked").await;
    let peer = Peer::new(&env.pki);
    assert_eq!(env.import(peer.der()).await.0, StatusCode::OK);
    let client = peer.connect(env.port).await.expect("trusted");
    let trusted = env.file("trusted", &peer.thumbprint);
    let lock = lock_against_deletion(trusted.clone());
    let (status, body) = env.post(&peer.thumbprint, "reject").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(body["error"], "certificate_change_incomplete", "{body}");
    assert_eq!(body["restart"]["result"], "failed", "{body}");
    assert!(is_cut(&client).await);
    assert!(env.file("rejected", &peer.thumbprint).exists());
    assert_eq!(
        env.state_of(&peer.thumbprint).await.as_deref(),
        Some("rejected")
    );

    // 拒否の側だけが消え、記録を消せず、信頼の側から外すこともできない。
    env.sql(KEEP_RECORDS).await;
    let (status, body) = env.post(&peer.thumbprint, "trust").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(body["error"], "certificate_change_incomplete", "{body}");
    assert_eq!(body["restart"]["result"], "not_running", "{body}");
    assert!(trusted.exists());
    env.save_settings(&secure_only(env.port)).await;
    env.wait(OpcUaState::Failed).await;
    // 消す操作も、信頼の側が残る間は記録を消さない。
    env.sql("DROP TRIGGER keep").await;
    let (status, body) = env.delete(&peer.thumbprint).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(env.denied_rows().await, 1);

    drop(lock);
    env.save_settings(&secure_only(env.port)).await;
    env.wait(OpcUaState::Running).await;
    assert!(!trusted.exists());
    assert!(peer.is_refused(env.port).await);
    assert_eq!(
        env.state_of(&peer.thumbprint).await.as_deref(),
        Some("rejected")
    );
    env.publisher.shutdown().await;
}

/// 断った記録があれば、信頼の側にファイルがどう残っていても（両方の側にある・信頼の途中で
/// 止まった・証明書として読めない・名前に大文字が混じる）、起動の前に外して断る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recorded_rejection_removes_every_trusted_file_before_the_start() {
    let env = Env::running("opcua-cert-enforce").await;
    let peer = Peer::new(&env.pki);
    assert_eq!(env.import(peer.der()).await.0, StatusCode::OK);
    assert_eq!(env.post(&peer.thumbprint, "reject").await.0, StatusCode::OK);
    let trusted = env.file("trusted", &peer.thumbprint);
    let rejected = env.file("rejected", &peer.thumbprint);
    let both = || std::fs::write(&trusted, peer.der()).unwrap();
    let interrupted = || {
        TrustList::new(&env.pki).trust(&peer.thumbprint).unwrap();
        assert!(!rejected.exists());
    };
    let broken = || std::fs::write(&trusted, "broken").unwrap();
    #[cfg(windows)]
    let upper = || {
        let path = env.upper_file("trusted", &peer.thumbprint);
        std::fs::write(path, peer.der()).unwrap();
    };
    #[cfg(windows)]
    let upper_only = || {
        upper();
        std::fs::remove_file(&rejected).unwrap();
    };
    let cases: &[(&str, &dyn Fn())] = &[
        ("both", &both),
        ("interrupted", &interrupted),
        ("broken", &broken),
        #[cfg(windows)]
        ("upper", &upper),
        #[cfg(windows)]
        ("upper only", &upper_only),
    ];
    for (case, leave) in cases {
        env.stop().await;
        leave();
        assert!(trusted.exists(), "{case}");
        env.save_settings(&secure_only(env.port)).await;
        env.wait(OpcUaState::Running).await;
        assert!(!trusted.exists(), "{case}");
        assert!(peer.is_refused(env.port).await, "{case}");
        // 拒否の側が上限などで消えても、信頼に変わらない。
        std::fs::remove_file(&rejected).unwrap();
        assert!(peer.is_refused(env.port).await, "{case}");
        assert_eq!(
            env.state_of(&peer.thumbprint).await.as_deref(),
            Some("rejected"),
            "{case}"
        );
        // 自動の保存は 1 秒に 1 枚まで。次の場面の前に、拒否の側へ戻す。
        std::fs::write(&rejected, peer.der()).unwrap();
    }

    // 動いている間に両方の側にあるものを断る・消すときも、信頼の側から外して起動し直す。
    for action in ["reject", "delete"] {
        both();
        let (status, body) = match action {
            "reject" => env.post(&peer.thumbprint, action).await,
            _ => env.delete(&peer.thumbprint).await,
        };
        assert_eq!(status, StatusCode::OK, "{action}: {body}");
        assert_eq!(body["restart"]["result"], "running", "{action}: {body}");
        assert!(!trusted.exists(), "{action}");
        assert!(peer.is_refused(env.port).await, "{action}");
    }
    assert_eq!(env.denied_rows().await, 0);
    env.publisher.shutdown().await;
}

/// 名前に大文字の混じる信頼のファイルは、サーバーが使うので、一覧にも信頼として出て、断れる。
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_trusted_file_with_an_uppercase_name_is_listed_and_rejected() {
    let env = Env::running("opcua-cert-upper").await;
    let peers = [Peer::new(&env.pki), Peer::new(&env.pki)];
    for (peer, listed_first) in peers.iter().zip([true, false]) {
        let upper = env.upper_file("trusted", &peer.thumbprint);
        std::fs::write(upper, peer.der()).unwrap();
        let client = peer.connect(env.port).await.expect("サーバーは信頼に使う");
        if listed_first {
            assert_eq!(
                env.state_of(&peer.thumbprint).await.as_deref(),
                Some("trusted")
            );
        }
        let (status, body) = env.post(&peer.thumbprint, "reject").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["previousState"], "trusted", "{body}");
        assert_eq!(body["restart"]["result"], "running", "{body}");
        assert!(is_cut(&client).await);
        assert!(!env.file("trusted", &peer.thumbprint).exists());
        assert!(peer.is_refused(env.port).await);
    }
    env.publisher.shutdown().await;
}

/// 断った相手を信頼する途中で失敗したら、信頼の側から外し、起動し直して切る。記録は残る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_grant_falls_back_to_the_rejection() {
    let env = Env::running("opcua-cert-grant-fails").await;
    let peer = Peer::new(&env.pki);
    assert!(peer.is_refused(env.port).await);
    assert_eq!(env.post(&peer.thumbprint, "reject").await.0, StatusCode::OK);
    let trusted = env.file("trusted", &peer.thumbprint);
    env.sql(KEEP_RECORDS).await;
    for import in [false, true] {
        let (status, body) = if import {
            env.import(peer.der()).await
        } else {
            env.post(&peer.thumbprint, "trust").await
        };
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert_eq!(body["error"], "certificate_change_incomplete", "{body}");
        assert_eq!(body["restart"]["result"], "running", "{body}");
        assert!(!trusted.exists());
        assert_eq!(env.denied_rows().await, 1);
        assert!(peer.is_refused(env.port).await);
        let (_, result, detail) = env.audited().await.pop().unwrap();
        assert_eq!(result, "failed");
        assert_eq!(detail["previousState"], "rejected", "{detail}");
    }
    // 記録の無かった相手は、足した記録を消せなければ、断った扱いのまま残る。
    let new = Peer::new(&env.pki);
    let (status, body) = env.import(new.der()).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(body["error"], "certificate_change_incomplete", "{body}");
    assert_eq!(body["restart"]["result"], "running", "{body}");
    assert!(!env.file("trusted", &new.thumbprint).exists());
    assert!(new.is_refused(env.port).await);
    assert_eq!(
        env.state_of(&new.thumbprint).await.as_deref(),
        Some("rejected")
    );
    env.sql("DROP TRIGGER keep").await;
    assert_eq!(env.delete(&new.thumbprint).await.0, StatusCode::OK);

    // ファイルの操作の失敗（拒否の側を消せない）でも同じ。記録の無いものは確認待ちに戻り、
    // 置いた間につながったかもしれないので切る。
    #[cfg(windows)]
    {
        let rejected = env.file("rejected", &peer.thumbprint);
        let lock = lock_against_deletion(rejected.clone());
        let (status, body) = env.post(&peer.thumbprint, "trust").await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert_eq!(body["error"], "certificate_change_incomplete", "{body}");
        assert!(!trusted.exists());
        assert_eq!(env.denied_rows().await, 1);
        drop(lock);

        assert_eq!(env.delete(&peer.thumbprint).await.0, StatusCode::OK);
        std::fs::write(&rejected, peer.der()).unwrap();
        let lock = lock_against_deletion(rejected);
        let generation = env.publisher.status().generation;
        let (status, body) = env.post(&peer.thumbprint, "trust").await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert_eq!(body["error"], "certificate_change_incomplete", "{body}");
        assert_eq!(body["restart"]["result"], "running", "{body}");
        assert!(!trusted.exists());
        assert_ne!(env.publisher.status().generation, generation);
        assert_eq!(env.denied_rows().await, 0);
        let (_, _, detail) = env.audited().await.pop().unwrap();
        assert_eq!(detail["previousState"], "pending", "{detail}");
        assert_ne!(detail["subject"], "", "{detail}");
        assert_eq!(
            env.state_of(&peer.thumbprint).await.as_deref(),
            Some("pending")
        );
        drop(lock);
    }
    assert_eq!(env.post(&peer.thumbprint, "trust").await.0, StatusCode::OK);
    drop(peer.connect(env.port).await.expect("trusted"));
    env.publisher.shutdown().await;
}

/// 記録の無い相手の取り込みに失敗し、信頼の側からも外せなければ、断った記録を残して、外せるまで
/// サーバーを動かさない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_grant_that_cannot_be_undone_is_recorded_as_a_rejection() {
    let env = Env::running("opcua-cert-grant-stuck").await;
    let peer = Peer::new(&env.pki);
    let other = Peer::new(&env.pki);
    assert_eq!(env.import(other.der()).await.0, StatusCode::OK);
    let client = other.connect(env.port).await.expect("trusted");
    // 空でないディレクトリは、置き換えることも消すこともできない。
    let trusted = env.file("trusted", &peer.thumbprint);
    std::fs::create_dir(&trusted).unwrap();
    std::fs::write(trusted.join("keep"), "x").unwrap();

    let (status, body) = env.import(peer.der()).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(body["error"], "certificate_change_incomplete", "{body}");
    assert_eq!(body["restart"]["result"], "failed", "{body}");
    assert!(is_cut(&client).await);
    assert_eq!(env.denied_rows().await, 1);
    assert_eq!(env.publisher.status().state, OpcUaState::Failed);
    assert!(peer.connect(env.port).await.is_err());
    assert_eq!(
        env.state_of(&peer.thumbprint).await.as_deref(),
        Some("rejected")
    );
    let (_, result, detail) = env.audited().await.pop().unwrap();
    assert_eq!(result, "failed");
    assert_eq!(detail["previousState"], json!(null), "{detail}");
    assert_ne!(detail["subject"], "", "{detail}");

    // 原因を除いて保存し直すと起動し、断ったまま。
    std::fs::remove_dir_all(&trusted).unwrap();
    env.save_settings(&secure_only(env.port)).await;
    env.wait(OpcUaState::Running).await;
    assert!(peer.is_refused(env.port).await);
    assert_eq!(env.denied_rows().await, 1);
    assert_eq!(
        env.state_of(&peer.thumbprint).await.as_deref(),
        Some("rejected")
    );
    drop(other.connect(env.port).await.expect("trusted"));
    env.publisher.shutdown().await;
}

/// 有効な証明書が信頼の側に残って外せないときも、断った扱いにして、外せるまでサーバーを動かさない。
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_grant_that_leaves_a_valid_file_keeps_the_server_stopped() {
    let env = Env::running("opcua-cert-grant-left").await;
    let peer = Peer::new(&env.pki);
    // 両方の側にあって記録が無いものは、確認待ち。信頼の側の写しは、消せないようにしておく。
    let trusted = env.file("trusted", &peer.thumbprint);
    let rejected = env.file("rejected", &peer.thumbprint);
    std::fs::write(&rejected, peer.der()).unwrap();
    std::fs::write(&trusted, peer.der()).unwrap();
    let lock = lock_against_deletion(trusted.clone());
    assert_eq!(
        env.state_of(&peer.thumbprint).await.as_deref(),
        Some("pending")
    );
    env.sql(KEEP_RECORDS).await;
    let (status, body) = env.post(&peer.thumbprint, "trust").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(body["error"], "certificate_change_incomplete", "{body}");
    assert_eq!(body["restart"]["result"], "failed", "{body}");
    env.sql("DROP TRIGGER keep").await;
    assert_eq!(env.denied_rows().await, 1);
    assert_eq!(std::fs::read(&trusted).unwrap(), peer.der());
    assert_eq!(env.publisher.status().state, OpcUaState::Failed);
    assert!(peer.connect(env.port).await.is_err());
    let (_, result, detail) = env.audited().await.pop().unwrap();
    assert_eq!(result, "failed");
    assert_eq!(detail["previousState"], "pending", "{detail}");

    // 拒否の側の写しが消えて、信頼の側だけになっても、起動しない。
    std::fs::remove_file(&rejected).unwrap();
    env.save_settings(&secure_only(env.port)).await;
    env.wait(OpcUaState::Failed).await;
    assert!(peer.connect(env.port).await.is_err());

    // 原因を除いて保存し直すと起動し、断ったまま。
    drop(lock);
    env.save_settings(&secure_only(env.port)).await;
    env.wait(OpcUaState::Running).await;
    assert!(!trusted.exists());
    assert!(peer.is_refused(env.port).await);
    assert_eq!(
        env.state_of(&peer.thumbprint).await.as_deref(),
        Some("rejected")
    );
    // もう一度信頼すれば、つながる。
    assert_eq!(env.post(&peer.thumbprint, "trust").await.0, StatusCode::OK);
    drop(peer.connect(env.port).await.expect("trusted"));
    env.publisher.shutdown().await;
}

/// 断った記録を先に置けなければ、信頼する・取り込む操作は何も変えずに失敗する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grant_that_cannot_be_recorded_changes_nothing() {
    let env = Env::running("opcua-cert-grant-db").await;
    let other = Peer::new(&env.pki);
    assert_eq!(env.import(other.der()).await.0, StatusCode::OK);
    let client = other.connect(env.port).await.expect("trusted");
    let new = Peer::new(&env.pki);
    let pending = Peer::new(&env.pki);
    std::fs::write(env.file("rejected", &pending.thumbprint), pending.der()).unwrap();
    env.sql(REFUSE_RECORDS).await;
    let generation = env.publisher.status().generation;
    for (status, body) in [
        env.import(new.der()).await,
        env.post(&pending.thumbprint, "trust").await,
    ] {
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert_eq!(body["error"], "database_failed", "{body}");
    }
    for folder in ["trusted", "rejected"] {
        assert!(!env.file(folder, &new.thumbprint).exists(), "{folder}");
    }
    assert!(!env.file("trusted", &pending.thumbprint).exists());
    assert_eq!(
        std::fs::read(env.file("rejected", &pending.thumbprint)).unwrap(),
        pending.der()
    );
    assert_eq!(env.state_of(&new.thumbprint).await, None);
    assert_eq!(
        env.state_of(&pending.thumbprint).await.as_deref(),
        Some("pending")
    );
    assert_eq!(env.denied_rows().await, 0);
    // 元から信頼していた相手は、記録を足さないので通る。
    assert_eq!(env.post(&other.thumbprint, "trust").await.0, StatusCode::OK);
    assert_eq!(env.import(other.der()).await.0, StatusCode::OK);
    assert_eq!(env.publisher.status().generation, generation);
    assert_eq!(env.publisher.status().state, OpcUaState::Running);
    assert_eq!(client.read_server_state().await.unwrap(), 0);
    assert!(new.is_refused(env.port).await);
    assert!(pending.is_refused(env.port).await);
    env.publisher.shutdown().await;
}

/// 記録の無かった相手の信頼が、記録とファイルを置いた後で止まったら、次の起動が断る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_interrupted_grant_starts_as_a_rejection() {
    let env = Env::running("opcua-cert-grant-stopped").await;
    let new = Peer::new(&env.pki);
    let pending = Peer::new(&env.pki);
    env.stop().await;
    // 拒否の側の写しは、信頼の側に置いた後で消える。消える前に止まったものは両方に残る。
    std::fs::write(env.file("rejected", &pending.thumbprint), pending.der()).unwrap();
    for peer in [&new, &pending] {
        std::fs::write(env.file("trusted", &peer.thumbprint), peer.der()).unwrap();
        sqlx::query(
            "INSERT INTO hub_opcua_denied_certificates (thumbprint, subject, denied_at) \
             VALUES (?, 'CN=peer', 1)",
        )
        .bind(&peer.thumbprint)
        .execute(&env.hub.pool)
        .await
        .unwrap();
    }
    env.save_settings(&secure_only(env.port)).await;
    env.wait(OpcUaState::Running).await;
    for peer in [&new, &pending] {
        assert!(!env.file("trusted", &peer.thumbprint).exists());
        assert!(peer.is_refused(env.port).await);
        assert_eq!(
            env.state_of(&peer.thumbprint).await.as_deref(),
            Some("rejected")
        );
    }
    // もう一度信頼すれば、つながる。
    assert_eq!(env.post(&new.thumbprint, "trust").await.0, StatusCode::OK);
    drop(new.connect(env.port).await.expect("trusted"));
    env.publisher.shutdown().await;
}

/// 拒否の側へ置けないときは、断った記録を残し、置けるようになるまでサーバーを動かさない。
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rejection_that_cannot_be_stored_stops_the_server() {
    let env = Env::running("opcua-cert-unwritable").await;
    let peer = Peer::new(&env.pki);
    assert_eq!(env.import(peer.der()).await.0, StatusCode::OK);
    let client = peer.connect(env.port).await.expect("trusted");
    let icacls = |args: &[&str]| {
        let done = std::process::Command::new("icacls")
            .arg(env.pki.join("rejected"))
            .args(args)
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
    };
    // *S-1-1-0 は Everyone。ファイルを足すことだけを断る。
    icacls(&["/deny", "*S-1-1-0:(WD)"]);

    let (status, body) = env.post(&peer.thumbprint, "reject").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(body["error"], "certificate_change_incomplete", "{body}");
    assert_eq!(body["restart"]["result"], "failed", "{body}");
    assert!(
        !body.to_string().contains("opcua-cert-unwritable"),
        "{body}"
    );
    assert!(is_cut(&client).await);
    assert_eq!(env.publisher.status().state, OpcUaState::Failed);
    assert_eq!(env.denied_rows().await, 1);
    let (action, result, detail) = env.audited().await.pop().unwrap();
    assert_eq!((action.as_str(), result.as_str()), ("reject", "failed"));
    assert_eq!(detail["restart"]["result"], "failed", "{detail}");
    // 同じ設定で保存し直しても、直るまでは起動しない。
    env.save_settings(&secure_only(env.port)).await;
    env.wait(OpcUaState::Failed).await;

    icacls(&["/remove:d", "*S-1-1-0"]);
    env.save_settings(&secure_only(env.port)).await;
    env.wait(OpcUaState::Running).await;
    assert!(peer.is_refused(env.port).await);
    assert_eq!(
        TrustList::new(&env.pki).state_of(&peer.thumbprint).unwrap(),
        Some(TrustState::Rejected)
    );
    env.publisher.shutdown().await;
}

/// 記録（DB）を書けないなら、信頼をやめる操作は失敗し、何も変えない。読めない間は起動しない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unusable_record_changes_nothing_and_blocks_the_start() {
    let env = Env::running("opcua-cert-db").await;
    let peer = Peer::new(&env.pki);
    assert_eq!(env.import(peer.der()).await.0, StatusCode::OK);
    let client = peer.connect(env.port).await.expect("trusted");
    env.sql(REFUSE_RECORDS).await;
    for (status, body) in [
        env.post(&peer.thumbprint, "reject").await,
        env.delete(&peer.thumbprint).await,
    ] {
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body["error"], "database_failed", "{body}");
    }
    assert_eq!(client.read_server_state().await.unwrap(), 0);
    assert_eq!(
        env.state_of(&peer.thumbprint).await.as_deref(),
        Some("trusted")
    );

    sqlx::query("ALTER TABLE hub_opcua_denied_certificates RENAME TO gone")
        .execute(&env.hub.pool)
        .await
        .unwrap();
    env.save_settings(&OpcUaSettings {
        sign_only_endpoint: true,
        ..secure_only(env.port)
    })
    .await;
    env.wait(OpcUaState::Failed).await;
    let reason = env.publisher.status().error.unwrap();
    assert!(reason.contains("断った証明書の記録"), "{reason}");
    env.publisher.shutdown().await;
}

/// OPC UA が止まっていても、証明書を管理できる。使ったことの無い Hub の一覧は空で、読むだけでは
/// 置き場を作らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn certificates_are_managed_while_the_server_is_stopped() {
    let env = Env::new("opcua-cert-stopped").await;
    assert_eq!(env.get().await, json!({ "own": null, "peers": [] }));
    let unknown = "AB".repeat(20);
    assert_eq!(env.post(&unknown, "trust").await.0, StatusCode::NOT_FOUND);
    assert_eq!(env.post(&unknown, "reject").await.0, StatusCode::NOT_FOUND);
    assert_eq!(env.delete(&unknown).await.0, StatusCode::NOT_FOUND);
    let own = format!("{LIST}/own");
    assert_eq!(
        admin_get(&env.router, &own, &env.token).await.0,
        StatusCode::NOT_FOUND
    );
    // 起動時の設定を読む前は、作り直しを受けない。
    assert_eq!(
        env.post("own", "regenerate").await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(!env.pki.exists());
    assert!(env.audited().await.is_empty(), "変えていないので残さない");

    let peer = Peer::new(&env.pki);
    assert_eq!(env.import(peer.der()).await.0, StatusCode::OK);
    let (status, body) = env.post(&peer.thumbprint, "reject").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["restart"]["result"], "not_running");
    assert_eq!(body["previousState"], "trusted");
    // 断った相手でも、管理者が取り込めば信頼に変わる。
    let (status, body) = env.import(peer.der()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["previousState"], "rejected");

    // 無効のままでも作り直せる（起動はしない）。
    let disabled = OpcUaSettings {
        enabled: false,
        ..secure_only(env.port)
    };
    env.publisher.initialize(&disabled).await;
    let (status, made) = env.post("own", "regenerate").await;
    assert_eq!(status, StatusCode::OK, "{made}");
    assert_eq!(made["previousThumbprint"], json!(null));
    assert_eq!(made["restart"]["result"], "not_running");
    assert_eq!(env.publisher.status().state, OpcUaState::Stopped);

    // 起動しても、作り直した証明書と、止まっている間の信頼をそのまま使う。
    env.save_settings(&secure_only(env.port)).await;
    env.wait(OpcUaState::Running).await;
    assert_eq!(
        env.get().await["own"]["thumbprint"],
        made["own"]["thumbprint"]
    );
    trust_server(peer.pki.path(), &env.pki);
    drop(peer.connect(env.port).await.expect("trusted while stopped"));
    env.publisher.shutdown().await;
}

/// 自分の証明書のダウンロードと作り直し。成功すると起動し直し、相手は信頼し直しが要る。
/// 置き換えられなければ、前の証明書のまま動く。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_own_certificate_is_downloaded_and_regenerated() {
    let env = Env::running("opcua-cert-own").await;
    let peer = Peer::new(&env.pki);
    assert_eq!(env.import(peer.der()).await.0, StatusCode::OK);
    let client = peer.connect(env.port).await.expect("trusted");
    let before = env.get().await["own"]["thumbprint"].clone();

    let response = env
        .router
        .clone()
        .oneshot(
            HttpRequest::get(format!("{LIST}/own"))
                .header("Authorization", format!("Bearer {}", env.token))
                .header(CLIENT_HEADER.0, CLIENT_HEADER.1)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "application/pkix-cert");
    let der = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let info = banto_opcua_pki::certificate_info(&der).unwrap();
    assert_eq!(before, info.thumbprint);

    let (status, done) = env.post("own", "regenerate").await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["previousThumbprint"], before);
    assert_ne!(done["own"]["thumbprint"], before);
    assert_eq!(done["restart"]["result"], "running", "{done}");
    assert!(is_cut(&client).await);
    let refused = peer.connect(env.port).await;
    assert!(refused.is_err(), "サーバーの新しい証明書は信頼していない");
    trust_server(peer.pki.path(), &env.pki);
    let client = peer.connect(env.port).await.expect("trusted again");
    let after = done["own"]["thumbprint"].clone();

    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        // 置き換えだけを断る。前の証明書のまま起動し直す。
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0x3)
            .open(env.pki.join("own").join("cert.der"))
            .unwrap();
        let (status, body) = env.post("own", "regenerate").await;
        drop(lock);
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert_eq!(body["error"], "regenerate_unchanged");
        assert_eq!(body["restart"]["result"], "running", "{body}");
        assert!(!body.to_string().contains("opcua-cert-own"), "{body}");
        assert!(is_cut(&client).await);
        drop(peer.connect(env.port).await.expect("the same certificate"));
    }
    assert_eq!(env.get().await["own"]["thumbprint"], after);
    let audited = env.audited().await;
    assert_eq!(audited[1].0, "regenerate");
    assert_eq!(audited[1].2["own"]["thumbprint"], after);
    drop(client);
    env.publisher.shutdown().await;
}

/// 未ログイン・編集者・API キーはどの口も使えない（本文を見る前に断る）。拒否は監査に残る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_admin_session_may_use_the_certificates() {
    let env = Env::new("opcua-cert-roles").await;
    let peer = Peer::new(&env.pki);
    assert_eq!(env.import(peer.der()).await.0, StatusCode::OK);
    let (router, callers) = env.refused_callers().await;

    let one = format!("{LIST}/{}", peer.thumbprint);
    let routes = [
        ("GET", LIST.to_owned()),
        ("POST", LIST.to_owned()),
        ("GET", format!("{LIST}/own")),
        ("POST", format!("{LIST}/own/regenerate")),
        ("POST", format!("{one}/trust")),
        ("POST", format!("{one}/reject")),
        ("DELETE", one),
    ];
    for (token, expected) in &callers {
        for (method, path) in &routes {
            let mut request = HttpRequest::builder()
                .method(*method)
                .uri(path)
                .header(CLIENT_HEADER.0, CLIENT_HEADER.1);
            if let Some(token) = token {
                request = request.header("Authorization", format!("Bearer {token}"));
            }
            let response = router
                .clone()
                .oneshot(request.body(Body::from(peer.der())).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), *expected, "{method} {path}");
        }
    }
    assert_eq!(
        env.state_of(&peer.thumbprint).await.as_deref(),
        Some("trusted")
    );
    let denied = env
        .audited()
        .await
        .iter()
        .filter(|(action, ..)| action == "denied")
        .count();
    assert_eq!(denied, routes.len() * 2);
}

/// 大きすぎる・壊れた・PEM の本文と、形の違う拇印は、何も変えずに断る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unusable_bodies_and_thumbprints_change_nothing() {
    let env = Env::new("opcua-cert-bodies").await;
    let max = crate::opcua_certificates::MAX_CERTIFICATE_BYTES;
    let (status, body) = env.import(vec![0x30; max + 1]).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
    assert_eq!(body["error"], "certificate_too_large");
    let peer = Peer::new(&env.pki);
    let half = peer.der()[..peer.der().len() / 2].to_vec();
    let pem = std::fs::read(peer.pki.path().join("private").join("private.pem")).unwrap();
    for der in [Vec::new(), vec![0x30; max], half, pem] {
        let (status, body) = env.import(der).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["error"], "invalid_certificate");
    }
    for bad in ["12", &"G".repeat(40), &"A".repeat(41), "..%5C..%5Cown"] {
        for (status, body) in [
            env.post(bad, "trust").await,
            env.post(bad, "reject").await,
            env.delete(bad).await,
        ] {
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}: {body}");
            assert_eq!(body["error"], "invalid_thumbprint");
        }
    }
    assert!(!env.pki.exists());
    assert!(env.audited().await.is_empty());
}

/// 信頼をやめる操作が、設定の保存・ほかの証明書の操作・一覧の読取りと重なっても、最後は
/// やめた相手が切れて戻れず、サーバーは最後に保存した設定で動く。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn overlapping_changes_never_leave_a_revoked_connection() {
    let env = Env::running("opcua-cert-overlap").await;
    let peer = Peer::new(&env.pki);
    let other = Peer::new(&env.pki);
    for round in 0..3 {
        assert_eq!(env.import(peer.der()).await.0, StatusCode::OK);
        let client = peer.connect(env.port).await.expect("trusted");
        let settings = OpcUaSettings {
            sign_only_endpoint: round % 2 == 0,
            ..secure_only(env.port)
        };
        let ((rejected, body), (imported, _), (), _) = tokio::join!(
            env.post(&peer.thumbprint, "reject"),
            env.import(other.der()),
            env.save_settings(&settings),
            env.get(),
        );
        assert_eq!(rejected, StatusCode::OK, "{body}");
        assert_eq!(imported, StatusCode::OK);
        env.wait(OpcUaState::Running).await;
        assert!(is_cut(&client).await, "round {round}: {body}");
        assert!(peer.is_refused(env.port).await, "round {round}");
        drop(other.connect(env.port).await.expect("other stays trusted"));
        assert_eq!(
            env.state_of(&peer.thumbprint).await.as_deref(),
            Some("rejected")
        );
    }
    env.publisher.shutdown().await;
}

/// 確かめた状態と違えば 409 で、一覧・断った記録・接続・監査のどれも変えない。一致すれば通る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_with_another_expected_state_changes_nothing() {
    let env = Env::running("opcua-cert-expected").await;
    let peer = Peer::new(&env.pki);
    let trusted = Peer::new(&env.pki);
    let pending = |action: &str| format!("{action}?expectedState=pending");
    assert!(peer.is_refused(env.port).await);

    // 「確認待ち」を見ている間に、別の管理者が信頼した。
    let (status, body) = env.post(&peer.thumbprint, &pending("trust")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(env.import(trusted.der()).await.0, StatusCode::OK);
    let client = peer.connect(env.port).await.expect("trusted");
    let before = (env.get().await, env.audited().await.len());
    let generation = env.publisher.status().generation;
    let delete = format!("{}?expectedState=pending", peer.thumbprint);
    for (status, body) in [
        env.delete(&delete).await,
        env.post(&peer.thumbprint, &pending("reject")).await,
        env.post(&peer.thumbprint, "trust?expectedState=rejected")
            .await,
    ] {
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"], "certificate_state_changed");
        assert_eq!(body["currentState"], "trusted");
    }
    // 形の違う値と、名前の書き間違いも、照合なしでは通さない。
    for query in [
        "expectedState=other",
        "expectedState=",
        "expectedSate=trusted",
    ] {
        for (status, body) in [
            env.delete(&format!("{}?{query}", peer.thumbprint)).await,
            env.post(&peer.thumbprint, &format!("reject?{query}")).await,
            env.post(&peer.thumbprint, &format!("trust?{query}")).await,
        ] {
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}: {body}");
            assert_eq!(body["error"], "invalid_expected_state");
        }
    }
    assert_eq!((env.get().await, env.audited().await.len()), before);
    assert_eq!(env.denied_rows().await, 0);
    assert_eq!(env.publisher.status().generation, generation);
    assert_eq!(client.read_server_state().await.unwrap(), 0, "切れない");

    let (status, body) = env
        .post(&peer.thumbprint, "reject?expectedState=trusted")
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(is_cut(&client).await);
    // 断った後に、「確認待ち」のつもりの信頼は通さない。
    let (status, body) = env.post(&peer.thumbprint, &pending("trust")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["currentState"], "rejected");
    assert_eq!(env.denied_rows().await, 1);
    let (status, body) = env
        .delete(&format!("{}?expectedState=rejected", peer.thumbprint))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // もう無いものは、今までどおり 404。
    assert_eq!(env.delete(&delete).await.0, StatusCode::NOT_FOUND);
    env.publisher.shutdown().await;
}

/// 照合は、待たされた後の、変える直前の状態で行う。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_expected_state_is_checked_after_the_wait() {
    let env = Env::new("opcua-cert-expected-wait").await;
    let peer = Peer::new(&env.pki);
    assert_eq!(env.import(peer.der()).await.0, StatusCode::OK);
    let held = env.publisher.gate().hold_for_test().await;
    let reject = env.post(&peer.thumbprint, "reject?expectedState=trusted");
    let delete = format!("{}?expectedState=trusted", peer.thumbprint);
    let (first, second, ()) = tokio::join!(reject, env.delete(&delete), async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(held);
    });
    // 先に通った 1 つだけが変え、もう一方は変わった後の状態で断られるか、もう無い。
    let mut statuses = [first.0.as_u16(), second.0.as_u16()];
    statuses.sort_unstable();
    assert!(
        matches!(statuses, [200, 409] | [200, 404]),
        "{first:?} {second:?}"
    );
}

/// 確かめた拇印と違えば、作り直しも起動し直しもしない。途中の起動が作る証明書も見て決める。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_regeneration_with_another_expected_thumbprint_changes_nothing() {
    let env = Env::new("opcua-cert-expected-own").await;
    let release = start_gate::hold(env.port);
    env.save_settings(&secure_only(env.port)).await;
    let ((status, body), ()) = tokio::join!(
        env.post("own", "regenerate?expectedThumbprint=none"),
        async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            drop(release);
        }
    );
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "certificate_state_changed");
    let first = env.get().await["own"]["thumbprint"].clone();
    assert_eq!(body["currentThumbprint"], first);
    assert_eq!(env.publisher.status().state, OpcUaState::Running);

    let peer = Peer::new(&env.pki);
    assert_eq!(env.import(peer.der()).await.0, StatusCode::OK);
    let client = peer.connect(env.port).await.expect("trusted");
    let expected = format!(
        "regenerate?expectedThumbprint={}",
        first.as_str().unwrap().to_ascii_lowercase()
    );
    let generation = env.publisher.status().generation;
    let audited = env.audited().await.len();
    let other = format!("regenerate?expectedThumbprint={}", peer.thumbprint);
    let (status, body) = env.post("own", &other).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    for bad in [
        "expectedThumbprint=12",
        "expectedThumbprint=",
        "expected=none",
    ] {
        let (status, body) = env.post("own", &format!("regenerate?{bad}")).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}: {body}");
        assert_eq!(body["error"], "invalid_expected_thumbprint");
    }
    assert_eq!(env.get().await["own"]["thumbprint"], first);
    assert_eq!(env.audited().await.len(), audited);
    assert_eq!(env.publisher.status().generation, generation);
    assert_eq!(client.read_server_state().await.unwrap(), 0, "切れない");

    let (status, made) = env.post("own", &expected).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    // 同じ確認でもう一度送っても、続けて作り直さない。
    let (status, body) = env.post("own", &expected).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["currentThumbprint"], made["own"]["thumbprint"]);
    env.publisher.shutdown().await;
}
