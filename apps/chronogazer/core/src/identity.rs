//! 共通認証 I4。共通認証の資格は機械用の API キーと独立している。
//! 同じ PC はサービス用 TLS、別 PC は参加時に固定した LAN TLS。証明とセッションの検証は banto が行う。

use std::sync::Arc;
use std::time::Duration;

use banto_admin_services::audit::{AuditEntry, AuditLogService};
use banto_admin_services::settings::SettingsService;
use banto_core::BantoError;
use banto_identity::{Audience, KeyList};
use banto_identity_trust::remote::RemoteTrust;
use banto_server::identity::{
    IssuerMethod, IssuerReply, IssuerRequest, IssuerResponse, IssuerTransport, JoinerConfig,
    JoinerRole, UserManagement,
};
use banto_storage::Db;
use banto_tagclient::PinnedHubTls;
use reqwest::{Client, Method};
use serde_json::json;
use sqlx::SqlitePool;
use zeroize::Zeroizing;

use crate::instance_lock::ChronoGazerHost;
use crate::paths::{DataLayout, DirAccessSource};
use crate::permission_catalog;
use banto_storage::storage_error;
use sha2::{Digest, Sha256};
use std::path::Path;

fn audience(aud: &str) -> Result<Audience, BantoError> {
    Audience::parse(aud)
        .ok()
        .filter(|a| a.kind() == "cg")
        .ok_or_else(|| BantoError::BadRequest("ChronoGazer のアプリ ID の形式が不正です".into()))
}

/// エラーに資格や入力値を載せない。秘密の形式は上流の app_secret_hash と同じ。
pub fn validate_credentials(aud: &str, secret: &str) -> Result<(), BantoError> {
    audience(aud)?;
    if !secret.strip_prefix("bis1_").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) {
        return Err(BantoError::BadRequest("アプリ資格の形式が不正です".into()));
    }
    Ok(())
}

#[cfg(windows)]
fn load_trust() -> Result<(KeyList, Vec<u8>), BantoError> {
    let ops = banto_hub_tls_trust::win::WindowsTlsTrustOps;
    let keys = banto_identity_trust::load_public_keys(&ops)
        .map_err(|_| BantoError::Other("Hub の公開鍵一覧を確認できません".into()))?;
    let pin = banto_hub_tls_trust::load_pinned_hub_cert(&ops)
        .map_err(|_| BantoError::Other("Hub の TLS 証明書を確認できません".into()))?;
    Ok((keys, pin.cert_pem))
}

#[cfg(not(windows))]
fn load_trust() -> Result<(KeyList, Vec<u8>), BantoError> {
    Err(BantoError::Other("Hub への参加は Windows 専用です".into()))
}

/// 通信先を引数で差し替えない。資格はログや Debug に出さない。
#[derive(Clone)]
pub struct HubIdentity {
    keys: KeyList,
    aud: Audience,
    transport: IssuerTransport,
    hub: Option<Arc<HubClient>>,
}

impl HubIdentity {
    /// 保護された公開鍵と TLS 証明書を読むだけで、起動時に Hub の応答を必要としない。
    pub fn new(aud: String, secret: String) -> Result<Self, BantoError> {
        Self::from_trust(aud, secret, None)
    }

    fn from_trust(
        aud: String,
        secret: String,
        remote: Option<&RemoteTrust>,
    ) -> Result<Self, BantoError> {
        let secret = Zeroizing::new(secret);
        validate_credentials(&aud, &secret)?;
        let (origin, keys, pem) = match remote {
            Some(trust) => trust
                .verified()
                .map_err(|_| BantoError::Other("参加時に固定した発行元を確認できません".into()))?,
            None => {
                let (keys, pem) = load_trust()?;
                (
                    format!(
                        "https://127.0.0.1:{}",
                        banto_hub_tls_trust::DEFAULT_TLS_PORT
                    ),
                    keys,
                    String::from_utf8(pem).map_err(|_| {
                        BantoError::Other("Hub の TLS 証明書を確認できません".into())
                    })?,
                )
            }
        };
        Ok(Self::from_client(
            keys,
            audience(&aud)?,
            HubClient::pinned(origin, pem, secret)?,
        ))
    }

    fn from_client(keys: KeyList, aud: Audience, client: HubClient) -> Self {
        let hub = Arc::new(client);
        let sender = hub.clone();
        let transport: IssuerTransport = Arc::new(move |req| {
            let sender = sender.clone();
            Box::pin(async move { sender.exchange(req).await })
        });
        Self {
            keys,
            aud,
            transport,
            hub: Some(hub),
        }
    }

    /// 結合試験用。通信とアプリ資格は呼び出し側が持ち、権限一覧は試験の準備で届ける。
    pub fn with_transport(keys: KeyList, aud: Audience, transport: IssuerTransport) -> Self {
        assert_eq!(aud.kind(), "cg");
        Self {
            keys,
            aud,
            transport,
            hub: None,
        }
    }

    pub fn issuer_id(&self) -> &str {
        &self.keys.iss
    }

    pub fn joiner(&self, audit: AuditLogService) -> JoinerRole {
        let mut config = JoinerConfig::new(
            self.keys.clone(),
            self.aud.clone(),
            ["admin", "editor", "viewer"],
            permission_catalog(),
            audit,
        );
        config.user_management = Some(UserManagement::new("Banto Hub").expect("fixed name"));
        let transport = self.transport.clone();
        JoinerRole::open(config, move |request| transport(request))
    }

    /// 起動時の届け直しで Hub が止まっていても、記録と機械用の API は起動する。
    pub(crate) async fn publish_at_startup(&self) {
        if let Some(hub) = &self.hub {
            if !matches!(
                tokio::time::timeout(Duration::from_secs(2), hub.publish()).await,
                Ok(Ok(()))
            ) {
                eprintln!("ChronoGazer: Hub に権限の一覧を届けられませんでした");
            }
        }
    }

    /// CLI の参加時にだけ呼ぶ。権限の一覧を届け、運用の管理者が実際にログインできてから保存。
    pub async fn require_login(
        &self,
        pool: &SqlitePool,
        username: &str,
        password: &str,
    ) -> Result<(), BantoError> {
        if let Some(hub) = &self.hub {
            hub.publish().await?;
        }
        let db = Db::Sqlite(pool.clone());
        let settings = SettingsService::new(db.clone()).without_local_accounts();
        let mut config = settings.auth_config().await?;
        config.disabled = false;
        let audit = AuditLogService::new(db);
        // 管理者の判定はロールだけで行う。
        self.joiner(audit.clone())
            .admin_login_probe(vec![], "cli")
            .require_login(&settings, &config, None, None, username, password)
            .await?;
        audit
            .record(AuditEntry {
                actor_username: None,
                actor_role: None,
                actor_id: None,
                actor_uid: None,
                actor_kind: Some(crate::audit::ACTOR_KIND_CLI),
                action: "settings_change",
                resource: "auth",
                entity_id: None,
                origin: "cli",
                result: "ok",
                detail: Some(json!({ "disabled": false })),
            })
            .await;
        Ok(())
    }
}

struct HubClient {
    client: Client,
    secret: Zeroizing<String>,
    origin: String,
}

impl HubClient {
    fn pinned(origin: String, pem: String, secret: Zeroizing<String>) -> Result<Self, BantoError> {
        let bad_tls = || BantoError::Other("Hub の TLS を準備できません".into());
        let pins = PinnedHubTls::from_pem(&[pem]).map_err(|_| bad_tls())?;
        let client = pins
            .configure_reqwest(Client::builder())
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| bad_tls())?;
        Ok(Self {
            client,
            secret,
            origin,
        })
    }

    async fn exchange(&self, req: IssuerRequest) -> IssuerReply {
        let method = match req.method {
            IssuerMethod::Get => Method::GET,
            IssuerMethod::Post => Method::POST,
        };
        self.send(method, &req.path, req.credential, req.body).await
    }

    async fn publish(&self) -> Result<(), BantoError> {
        let body = json!({ "permissions": permission_catalog().entries() });
        let reply = self
            .send(
                Method::PUT,
                "/api/identity/permissions",
                true,
                body.to_string().into_bytes(),
            )
            .await;
        if let IssuerReply::Response(response) = reply {
            if response.status == 200
                && serde_json::from_slice::<serde_json::Value>(&response.body)
                    .is_ok_and(|value| value["changed"].is_boolean())
            {
                return Ok(());
            }
        }
        Err(BantoError::Other(
            "Hub に ChronoGazer の権限一覧を届けられません".into(),
        ))
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        credential: bool,
        body: Vec<u8>,
    ) -> IssuerReply {
        if !path.starts_with('/') {
            return unverified();
        }
        let url = format!("{}{path}", self.origin);
        let mut request = self.client.request(method, url);
        if credential {
            request = request.bearer_auth(self.secret.as_str());
        }
        if !body.is_empty() {
            request = request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body);
        }
        let mut response = match request.send().await {
            Ok(response) => response,
            Err(error) => return transport_error(&error),
        };
        let mut reply = IssuerResponse {
            status: response.status().as_u16(),
            retry_after: response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|h| h.to_str().ok())
                .and_then(|s| s.parse().ok())
                .map(Duration::from_secs),
            body: Vec::new(),
        };
        // 200 以外の本文は不要。途中の拒否を「届かない」に変えない。
        if reply.status == 200 {
            loop {
                match response.chunk().await {
                    Ok(None) => break,
                    Ok(Some(chunk)) if reply.body.len() + chunk.len() <= 1024 * 1024 => {
                        reply.body.extend_from_slice(&chunk)
                    }
                    _ => return unverified(),
                }
            }
        }
        IssuerReply::Response(reply)
    }
}

fn unverified() -> IssuerReply {
    IssuerReply::Response(IssuerResponse {
        status: 495,
        body: Vec::new(),
        retry_after: None,
    })
}

/// TLS の不一致も reqwest では is_connect() になり得る。到達不能と確定できる場合だけ
/// 既存の証明の猶予を認め、それ以外は上流の「確かめられない」にする（ADR-0042 §6）。
fn transport_error(error: &reqwest::Error) -> IssuerReply {
    use std::error::Error;
    use std::io::ErrorKind;
    if error.is_timeout() {
        return IssuerReply::Unreachable;
    }
    let mut cause = error.source();
    while let Some(err) = cause {
        if let Some(io) = err.downcast_ref::<std::io::Error>() {
            if matches!(
                io.kind(),
                ErrorKind::ConnectionRefused
                    | ErrorKind::HostUnreachable
                    | ErrorKind::NetworkUnreachable
                    | ErrorKind::TimedOut
            ) {
                return IssuerReply::Unreachable;
            }
        }
        cause = err.source();
    }
    unverified()
}

fn unavailable() -> BantoError {
    BantoError::Other(
        "共通認証の参加資格を確認できません。該当する起動方式で join-identity を実行してください"
            .into(),
    )
}

const MAX_REMOTE_BYTES: usize = 64 * 1024;

// 同じ PC の資格は従来の照合値・スロットのまま。別 PC は形式を検査した固定長の
// 資格と保存した JSON そのものをまとめる。再シリアライズしてから比べない。
fn binding_digest(secret: &str, remote: Option<&str>) -> String {
    let mut hash = Sha256::new();
    if remote.is_some() {
        hash.update(b"chronogazer/remote-identity/v1\0");
    }
    hash.update(secret.as_bytes());
    if let Some(remote) = remote {
        hash.update(remote.as_bytes());
    }
    hex(&hash.finalize())
}

#[derive(sqlx::FromRow)]
struct Binding {
    iss: String,
    aud: String,
    digest: String,
    active: bool,
    remote: Option<String>,
}

impl Binding {
    async fn read(pool: &SqlitePool) -> Result<Option<Self>, BantoError> {
        let row = sqlx::query_as::<_, Self>(
            "SELECT iss, aud, digest, active, CASE WHEN remote IS NULL OR \
             length(CAST(remote AS BLOB)) BETWEEN 1 AND ? THEN remote ELSE '' END AS remote \
             FROM cg_identity_binding WHERE id = 1",
        )
        .bind(MAX_REMOTE_BYTES as i64)
        .fetch_optional(pool)
        .await
        .map_err(storage_error)?;
        if row
            .as_ref()
            .is_some_and(|row| row.remote.as_deref() == Some(""))
        {
            return Err(unavailable());
        }
        Ok(row)
    }

    fn identity(&self, secret: Zeroizing<String>) -> Result<HubIdentity, BantoError> {
        validate_credentials(&self.aud, &secret)?;
        if !self.active || binding_digest(&secret, self.remote.as_deref()) != self.digest {
            return Err(unavailable());
        }
        let remote = self
            .remote
            .as_deref()
            .map(serde_json::from_str::<RemoteTrust>)
            .transpose()
            .map_err(|_| unavailable())?;
        let identity =
            HubIdentity::from_trust(self.aud.clone(), secret.to_string(), remote.as_ref())?;
        self.check_owner(identity.issuer_id(), &self.aud)?;
        Ok(identity)
    }

    fn check_owner(&self, iss: &str, aud: &str) -> Result<(), BantoError> {
        if self.iss != iss || self.aud != aud {
            return Err(BantoError::Other(
                "この DB は別の発行元またはアプリ ID で参加済みです。参加先を変更するには新しいデータフォルダを使ってください".into(),
            ));
        }
        Ok(())
    }

    // パスと登録をまとめて固定する。DB の値を資格のファイル名として使わない。
    fn slot(&self, db_path: &Path) -> Result<String, BantoError> {
        let path = std::fs::canonicalize(db_path).map_err(|_| unavailable())?;
        let mut hash = Sha256::new();
        for field in [
            path.as_os_str().as_encoded_bytes(),
            self.iss.as_bytes(),
            self.aud.as_bytes(),
            self.digest.as_bytes(),
        ] {
            hash.update((field.len() as u64).to_le_bytes());
            hash.update(field);
        }
        Ok(hex(&hash.finalize()))
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(windows)]
pub(crate) mod credential {
    use super::*;
    use banto_safe_root::{
        acl,
        guard::{win::RegistryMachineEnvironment, MachineEnvironment},
        DirAccess, Mode, RootSpec, SafeRoot,
    };
    use std::io::Read;

    // 操作モード変更で ACL を書き直すデータの木の外に置く。
    // 環境変数で指定された場所や、既存の保護が弱いフォルダには書かない。
    fn service(create: bool) -> Result<SafeRoot, BantoError> {
        let env = RegistryMachineEnvironment;
        let access = DirAccess::service_only();
        let root = banto_safe_root::open_root(&RootSpec {
            expected: env
                .program_data()
                .map_err(|_| unavailable())?
                .join("ChronoGazerIdentity"),
            known: env.known_folders().map_err(|_| unavailable())?,
            create,
            create_access: Some(access.clone()),
            owners: vec![],
            mode: Mode::Guarded,
        })
        .map_err(|_| unavailable())?;
        let dacl = root
            .pinned()
            .ok_or_else(unavailable)?
            .read_dacl()
            .map_err(|_| unavailable())?;
        acl::check_dacl(&dacl, &access).map_err(|_| unavailable())?;
        Ok(root)
    }

    fn entry(slot: &str) -> Result<keyring::Entry, BantoError> {
        keyring::Entry::new("ChronoGazer-Identity", slot).map_err(|_| unavailable())
    }

    pub(crate) fn store(slot: &str, desktop: bool, secret: &str) -> Result<(), BantoError> {
        if desktop {
            entry(slot)?
                .set_password(secret)
                .map_err(|_| unavailable())?;
        } else {
            service(true)?
                .as_dir()
                .write_atomic_service_only(slot, secret.as_bytes())
                .map_err(|_| unavailable())?;
        }
        if load(slot, desktop)?.as_str() != secret {
            return Err(unavailable());
        }
        Ok(())
    }

    pub(crate) fn load(slot: &str, desktop: bool) -> Result<Zeroizing<String>, BantoError> {
        if desktop {
            return entry(slot)?
                .get_password()
                .map(Zeroizing::new)
                .map_err(|_| unavailable());
        }
        let dir = service(false)?;
        let file = dir
            .as_dir()
            .open_read(slot)
            .map_err(|_| unavailable())?
            .ok_or_else(unavailable)?;
        let security = acl::security_of_file(&file).map_err(|_| unavailable())?;
        if security.is_dir || security.is_reparse_point || security.links != 1 {
            return Err(unavailable());
        }
        acl::check_file_dacl(&security.dacl, &DirAccess::service_only())
            .map_err(|_| unavailable())?;
        let mut secret = Zeroizing::new(String::new());
        file.take(70)
            .read_to_string(&mut secret)
            .map_err(|_| unavailable())?;
        Ok(secret)
    }

    pub(crate) fn remove(slot: &str, desktop: bool) -> Result<(), BantoError> {
        if desktop {
            match entry(slot)?.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(_) => Err(unavailable()),
            }
        } else {
            service(false)?
                .as_dir()
                .remove(slot)
                .map(|_| ())
                .map_err(|_| unavailable())
        }
    }
}

#[cfg(not(windows))]
pub(crate) mod credential {
    use super::*;
    pub(crate) fn store(_: &str, _: bool, _: &str) -> Result<(), BantoError> {
        Err(unavailable())
    }
    pub(crate) fn load(_: &str, _: bool) -> Result<Zeroizing<String>, BantoError> {
        Err(unavailable())
    }
    pub(crate) fn remove(_: &str, _: bool) -> Result<(), BantoError> {
        Err(unavailable())
    }
}

/// 起動時にこのプロファイルの資格を再検査する。別のホストの資格には切り替えない。
pub async fn open(
    db_path: &Path,
    pool: &SqlitePool,
    audit: AuditLogService,
    host: ChronoGazerHost,
) -> Result<JoinerRole, BantoError> {
    let binding = Binding::read(pool)
        .await?
        .filter(|row| row.active)
        .ok_or_else(unavailable)?;
    let desktop = matches!(host, ChronoGazerHost::Desktop | ChronoGazerHost::Serve);
    let secret = credential::load(&binding.slot(db_path)?, desktop)?;
    let identity = binding.identity(secret)?;
    identity.publish_at_startup().await;
    Ok(identity.joiner(audit))
}

/// 参加の状態と監査は 1 回で確定する。離脱しても作成者を別の発行元に引き継がせない。
async fn persist(
    pool: &SqlitePool,
    binding: &Binding,
    desktop: bool,
    remote: Option<&RemoteTrust>,
    save: impl FnOnce() -> Result<(), BantoError>,
) -> Result<(), BantoError> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(storage_error)?;
    let result = sqlx::query(
        "INSERT INTO cg_identity_binding(id,iss,aud,digest,active,remote) VALUES (1,?,?,?,?,?) \
         ON CONFLICT(id) DO UPDATE SET digest=excluded.digest, active=excluded.active, remote=excluded.remote \
         WHERE iss=excluded.iss AND aud=excluded.aud",
    )
    .bind(&binding.iss)
    .bind(&binding.aud)
    .bind(&binding.digest)
    .bind(binding.active)
    .bind(&binding.remote)
    .execute(&mut *tx)
    .await
    .map_err(storage_error)?;
    if result.rows_affected() != 1 {
        return Err(unavailable());
    }
    let via = if binding.active {
        "join-identity"
    } else {
        "leave-identity"
    };
    let mut detail = json!({"iss": binding.iss, "via":via, "desktop":desktop});
    if let Some(trust) = remote {
        detail["issuer"] = trust.origin().into();
        detail["tlsSha256"] = trust.tls_sha256().into();
        detail["keySha256"] = trust.key_sha256().into();
    }
    crate::audit::record_on_sqlite(
        &mut tx,
        &AuditEntry {
            actor_username: None,
            actor_role: None,
            actor_id: None,
            actor_uid: None,
            actor_kind: Some(crate::audit::ACTOR_KIND_CLI),
            action: "update",
            resource: "identity",
            entity_id: Some(&binding.aud),
            detail: Some(detail),
            origin: "cli",
            result: "ok",
        },
    )
    .await?;
    save()?;
    tx.commit().await.map_err(storage_error)
}

pub enum Change<'a> {
    Join {
        aud: &'a str,
        secret: &'a str,
        username: &'a str,
        password: &'a str,
        remote: Option<&'a RemoteTrust>,
    },
    Leave,
}

#[cfg(windows)]
fn pin_profile(
    layout: &DataLayout,
    desktop: bool,
) -> Result<banto_safe_root::ManagedDir, BantoError> {
    use banto_safe_root::{
        acl,
        guard::{self, win::RegistryMachineEnvironment, MachineEnvironment},
    };
    let access = crate::paths::current_process_dir_access().map_err(|_| unavailable())?;
    let env = RegistryMachineEnvironment;
    let mut known = env.known_folders().map_err(|_| unavailable())?;
    known.forbidden_inside.push(
        env.program_data()
            .map_err(|_| unavailable())?
            .join("ChronoGazerIdentity"),
    );
    let bad = || BantoError::Other("データフォルダを安全に開けません".into());
    guard::reject_well_known_root(layout.root(), &known).map_err(|_| bad())?;
    // 非昇格のデスクトップでは、設定モードのルートに対する WRITE_DAC がなくても
    // 使えるようにする。サービスの資格は一切開かない。
    let _root = if desktop {
        crate::paths::create_root_dir_with(layout, &access).map_err(|_| bad())?;
        None
    } else {
        Some(
            banto_safe_root::open_root(&banto_safe_root::RootSpec {
                expected: layout.root().to_owned(),
                known: known.clone(),
                owners: access.install_users().to_vec(),
                create_access: Some(access.clone()),
                create: true,
                mode: banto_safe_root::Mode::Guarded,
            })
            .map_err(|_| bad())?,
        )
    };
    let pinned = acl::pin_dir_read_only(layout.root())
        .map_err(|_| bad())?
        .ok_or_else(bad)?;
    let info = pinned.info();
    if info.is_reparse_point
        || !info.is_dir
        || !banto_safe_root::root::owner_allowed(&info.owner, access.install_users())
    {
        return Err(bad());
    }
    guard::check_real_path(pinned.final_path(), layout.root(), &known).map_err(|_| bad())?;
    Ok(banto_safe_root::ManagedDir::from_pinned(pinned))
}

#[cfg(not(windows))]
fn pin_profile(_: &DataLayout, _: bool) -> Result<banto_safe_root::ManagedDir, BantoError> {
    Err(BantoError::Other("Hub への参加は Windows 専用です".into()))
}

/// 排他を取ったまま両方の起動を止めてから、指定された側の資格を取り除く。
/// もう一方の削除や削除失敗の再試行では、参加の状態も離脱の監査も書き直さない。
async fn leave(
    pool: &SqlitePool,
    path: &Path,
    desktop: bool,
    remove: impl FnOnce(&str, bool) -> Result<(), BantoError>,
) -> Result<String, BantoError> {
    let mut binding = Binding::read(pool).await?.ok_or_else(unavailable)?;
    let slot = binding.slot(path)?;
    let mut line = if binding.active {
        binding.active = false;
        persist(pool, &binding, desktop, None, || Ok(())).await?;
        "この DB の共通認証を両方の起動方式で無効にしました。再利用には join-identity が必要です。自前の認証に戻るには元の CHRONOGAZER_ROOT を指定してください。Hub 側でも参加資格を失効させてください。".to_owned()
    } else {
        "この DB の共通認証は無効のままです。".to_owned()
    };
    if remove(&slot, desktop).is_err() {
        line.push_str("選択した保存先の資格は削除できませんでした。同じ leave-identity コマンドで再試行してください。");
        return Err(BantoError::Other(line));
    }
    line.push_str("選択した保存先に参加資格は残っていません。");
    Ok(line)
}

/// CLI の変更。普通の起動と同じ排他を取り、予約があれば DB を開かない。
pub async fn change(
    layout: DataLayout,
    desktop: bool,
    request: Change<'_>,
) -> Result<String, BantoError> {
    let root = pin_profile(&layout, desktop)?;
    let _lock = crate::server_host::lock(
        layout.clone(),
        ChronoGazerHost::Server,
        &DirAccessSource::CurrentProcess,
    )
    .map_err(|failure| BantoError::Other(failure.message))?;
    let path = layout.db_path();
    crate::first_admin::refuse_a_pending_restore(&path)?;
    if !crate::db::is_joiner_profile(&path).await? {
        if matches!(request, Change::Leave) {
            return Err(BantoError::Other("参加中の DB ではありません".into()));
        }
        if path.exists() {
            return Err(BantoError::Other(
                "既存の DB は参加用に変換できません。新しい CHRONOGAZER_ROOT を指定してください"
                    .into(),
            ));
        }
    }
    let identity = match request {
        Change::Join {
            aud,
            secret,
            remote,
            ..
        } => Some(HubIdentity::from_trust(
            aud.to_owned(),
            secret.to_owned(),
            remote,
        )?),
        Change::Leave => None,
    };
    let pinned = root
        .pin_sqlite(crate::paths::DB_FILE_NAME)
        .map_err(|_| unavailable())?;
    let pool = crate::db::init_db_pinned_joiner(&pinned, &root, None).await?;
    let result = async {
        match request {
            Change::Join {
                aud,
                secret,
                username,
                password,
                remote,
            } => {
                let current = Binding::read(&pool).await?;
                let identity = identity.ok_or_else(unavailable)?;
                if let Some(previous) = &current {
                    previous.check_owner(identity.issuer_id(), aud)?;
                }
                let record = remote
                    .map(serde_json::to_string)
                    .transpose()
                    .map_err(|_| unavailable())?;
                if record
                    .as_ref()
                    .is_some_and(|json| json.len() > MAX_REMOTE_BYTES)
                {
                    return Err(BantoError::Other(
                        "発行元の公開情報が 64 KiB を超えています".into(),
                    ));
                }
                let binding = Binding {
                    iss: identity.issuer_id().to_owned(),
                    aud: aud.to_owned(),
                    digest: binding_digest(secret, record.as_deref()),
                    remote: record,
                    active: true,
                };
                let slot = binding.slot(&path)?;
                identity
                    .require_login(&pool, username, password)
                    .await
                    .map_err(|_| {
                        BantoError::Other(
                            "Hub で管理者としてログインできることを確認できませんでした".into(),
                        )
                    })?;
                persist(&pool, &binding, desktop, remote, || {
                    credential::store(&slot, desktop, secret)
                })
                .await?;
                if let Some(old) = current.filter(|old| old.digest != binding.digest) {
                    if let Ok(slot) = old.slot(&path) {
                        let _ = credential::remove(&slot, desktop);
                    }
                }
                Ok("共通認証に参加し、ログインを必須にしました。".to_owned())
            }
            Change::Leave => leave(&pool, &path, desktop, credential::remove).await,
        }
    }
    .await;
    pool.close().await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    // 実際の自己署名証明書と署名済み一覧を使い、通信せずに起動時と同じ再検証を行う。
    fn remote_trust() -> RemoteTrust {
        let origin = "https://hub.test:8727";
        let cert = rcgen::generate_simple_self_signed(vec!["hub.test".into()]).unwrap();
        let leaf = cert
            .cert
            .pem()
            .lines()
            .filter(|line| !line.starts_with('-'))
            .collect::<String>();
        let signing = banto_identity::SigningKey::from_seed(&[22; 32]);
        let keys = KeyList {
            iss: "0123456789abcdef0123456789abcdef".into(),
            current: signing.verifying_key(),
            next: None,
        };
        let encoded = banto_identity_trust::encode_public_keys(
            &keys.iss,
            &keys.current.to_hex(),
            &keys.sign(&signing).unwrap(),
        )
        .unwrap();
        let keys = String::from_utf8(encoded).unwrap();
        let payload = format!(r#"["{origin}","{leaf}",{keys}]"#);
        let checksum = hex(&Sha256::digest(payload.as_bytes()));
        serde_json::from_value(json!({
            "origin":origin, "leaf":leaf, "keys":serde_json::from_str::<serde_json::Value>(&keys).unwrap(), "checksum":checksum
        })).unwrap()
    }

    #[tokio::test]
    async fn remote_record_and_protected_secret_must_both_match() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cg.sqlite3");
        let pool = crate::db::init_db_joiner(&path).await.unwrap();
        let secret = format!("bis1_{}", "a".repeat(64));
        let trust = remote_trust();
        let record = serde_json::to_string(&trust).unwrap();
        let digest = binding_digest(&secret, Some(&record));
        assert_eq!(
            binding_digest(&secret, None),
            hex(&Sha256::digest(secret.as_bytes()))
        );
        assert_ne!(binding_digest(&secret, None), digest);
        let row = Binding {
            iss: trust.iss().into(),
            aud: "cg:0123456789abcdef".into(),
            active: true,
            digest,
            remote: Some(record.clone()),
        };
        persist(&pool, &row, true, Some(&trust), || Ok(()))
            .await
            .unwrap();
        let mut binding = Binding::read(&pool).await.unwrap().unwrap();
        let read = |binding: &Binding| binding.identity(Zeroizing::new(secret.clone()));
        assert_eq!(read(&binding).unwrap().hub.unwrap().origin, trust.origin());
        assert!(binding
            .identity(Zeroizing::new(format!("bis1_{}", "b".repeat(64))))
            .is_err());
        let slot = binding.slot(&path).unwrap();
        for bad in [
            None,
            Some(format!("{record} ")),
            Some(record.replace("hub.test", "other.test")),
        ] {
            binding.remote = bad;
            assert!(read(&binding).is_err());
        }
        // 変更後の照合値は別スロット。仮に資格が得られても公開情報の不整合で拒否。
        binding.digest = binding_digest(&secret, binding.remote.as_deref());
        assert_ne!(binding.slot(&path).unwrap(), slot);
        assert!(read(&binding).is_err());
        binding.remote = Some(record);
        binding.digest = row.digest;
        binding.iss = "other".into();
        assert!(read(&binding).is_err());
        let detail: String =
            sqlx::query_scalar("SELECT detail FROM audit_log WHERE resource='identity'")
                .fetch_one(&pool)
                .await
                .unwrap();
        let data: serde_json::Value = serde_json::from_str(&detail).unwrap();
        assert_eq!(data["issuer"], trust.origin());
        assert_eq!(data["keySha256"], trust.key_sha256());
        assert_eq!(data["tlsSha256"], trust.tls_sha256());
        assert!(
            !detail.contains(&secret) && !detail.contains("leaf") && !detail.contains("keyList")
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn join_requires_a_stored_secret_and_leaving_keeps_the_issuer_and_owners() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cg.sqlite3");
        let pool = crate::db::init_db_joiner(&path).await.unwrap();
        let audit = AuditLogService::new(Db::Sqlite(pool.clone()));
        assert!(open(&path, &pool, audit.clone(), ChronoGazerHost::Desktop)
            .await
            .is_err());
        let mut binding = Binding {
            iss: "issuer".into(),
            aud: "app".into(),
            digest: "digest".into(),
            remote: None,
            active: true,
        };
        assert!(persist(&pool, &binding, true, None, || Err(unavailable()))
            .await
            .is_err());
        assert!(Binding::read(&pool).await.unwrap().is_none());
        persist(&pool, &binding, true, None, || Ok(()))
            .await
            .unwrap();
        assert!(open(&path, &pool, audit.clone(), ChronoGazerHost::Desktop)
            .await
            .is_err());
        sqlx::query("INSERT INTO cg_subjects(sub) VALUES ('subject')")
            .execute(&pool)
            .await
            .unwrap();
        let slot = binding.slot(&path).unwrap();
        let err = leave(&pool, &path, true, |key, desktop| {
            assert_eq!(key, slot);
            assert!(desktop);
            Err(unavailable())
        })
        .await
        .unwrap_err();
        assert!(err.to_string().contains("再試行"));
        assert!(!Binding::read(&pool).await.unwrap().unwrap().active);
        for mode in [true, false] {
            leave(&pool, &path, mode, |key, desktop| {
                assert_eq!(key, slot);
                assert_eq!(desktop, mode);
                Ok(())
            })
            .await
            .unwrap();
            let saved = Binding::read(&pool).await.unwrap().unwrap();
            assert!(!saved.active);
            assert_eq!(saved.iss, binding.iss);
            assert_eq!(saved.aud, binding.aud);
            assert_eq!(saved.digest, binding.digest);
        }
        assert!(open(&path, &pool, audit, ChronoGazerHost::Service)
            .await
            .is_err());
        binding.iss = "other".into();
        binding.active = true;
        assert!(persist(&pool, &binding, true, None, || Ok(()))
            .await
            .is_err());
        let row = Binding::read(&pool).await.unwrap().unwrap();
        assert!(!row.active);
        assert_eq!(row.iss, "issuer");
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE resource = 'identity'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count, 2);
        let subject: String = sqlx::query_scalar("SELECT sub FROM cg_subjects")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(subject, "subject");
        pool.close().await;
    }
}
