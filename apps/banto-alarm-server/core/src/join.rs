//! 同じ PC または指紋を照合した別の PC の Hub への参加（共通認証 I3・I7）。サービス停止中だけ、発行元の管理者の
//! 新規ログインを確認した後に参加の資格を保存する。アプリの秘密は DB・控え・ログに
//! 入れない。DB には資格ファイルの SHA-256 だけを置き、復元・途中停止で組が違えば
//! 利用者のログインを閉じる。API キーの照合は発行元やこのファイルに依存しない。

use std::path::Path;

use banto_admin_services::audit::{record_on_sqlite, AuditEntry, ACTOR_KIND_CLI};
use banto_core::BantoError;
pub use banto_identity_trust::remote;
use remote::RemoteTrust;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use zeroize::{Zeroize, Zeroizing};

use crate::identity::{validate_credentials, HubIdentity};

pub(crate) const FILE: &str = "identity.json";
const BINDING: &str = "alarm.identity.sha256";
const MAX_BYTES: usize = 64 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Credential {
    iss: String,
    aud: String,
    secret: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remote: Option<RemoteTrust>,
}

impl Drop for Credential {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

fn failed() -> BantoError {
    BantoError::Other(
        "共通認証の参加設定を確認できません。保護された置き場と発行元を確認してください".into(),
    )
}

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// 参加の設定を有効にできるのは管理者を確認した DB と、そのときの資格の組だけ。
async fn checked_credential(pool: &SqlitePool, bytes: &[u8]) -> Result<Credential, BantoError> {
    if bytes.len() > MAX_BYTES || !bytes.starts_with(b"{") {
        return Err(failed());
    }
    let matches: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM settings WHERE key = 'auth.disabled' AND value = 'false') \
         AND EXISTS(SELECT 1 FROM settings WHERE key = ? AND value = ?)",
    )
    .bind(BINDING)
    .bind(digest(bytes))
    .fetch_one(pool)
    .await
    .map_err(|_| failed())?;
    if !matches {
        return Err(failed());
    }
    let file: Credential = serde_json::from_slice(bytes).map_err(|_| failed())?;
    validate_credentials(&file.aud, &file.secret).map_err(|_| failed())?;
    Ok(file)
}

async fn read_identity(dir: &Path, pool: &SqlitePool) -> Result<HubIdentity, BantoError> {
    let bytes = protected::read(dir)?.ok_or_else(failed)?;
    identity_from_bytes(pool, &bytes).await
}

async fn identity_from_bytes(pool: &SqlitePool, bytes: &[u8]) -> Result<HubIdentity, BantoError> {
    let file = checked_credential(pool, bytes).await?;
    let identity =
        HubIdentity::from_trust(file.aud.clone(), file.secret.clone(), file.remote.as_ref())?;
    if identity.issuer_id() != file.iss {
        return Err(failed());
    }
    Ok(identity)
}

pub(crate) async fn load(dir: &Path, pool: &SqlitePool) -> Option<HubIdentity> {
    match read_identity(dir, pool).await {
        Ok(identity) => Some(identity),
        Err(_) => {
            eprintln!("banto-alarm-server: 共通認証の参加設定または発行元の鍵を確認できません。利用者のログインは停止し、API キーの照合を続けます");
            None
        }
    }
}

/// CLI の参加処理。データフォルダの排他を DB を閉じるまで持つ。
/// パスワードは管理者の確認にだけ使い、設定には含めない。
pub async fn join_identity(
    dir: &Path,
    aud: String,
    secret: String,
    username: &str,
    password: String,
    remote: Option<RemoteTrust>,
) -> Result<(), BantoError> {
    let password = Zeroizing::new(password);
    let secret = Zeroizing::new(secret);
    validate_credentials(&aud, &secret).map_err(|_| failed())?;
    let target = protected::target(dir)?;
    let _lock = crate::lock::acquire(dir, crate::lock::HOST_KIND_CONSOLE)
        .map_err(|_| BantoError::Other("警報サーバーを停止してから参加してください".into()))?;
    // 既存の資格を上書きする場合も保護と名前を確かめる。内容が壊れていても再登録はできる。
    let _ = protected::read(dir)?;
    let identity = HubIdentity::from_trust(aud.clone(), secret.to_string(), remote.as_ref())
        .map_err(|_| failed())?;
    let credential = Credential {
        iss: identity.issuer_id().to_owned(),
        aud,
        secret: secret.to_string(),
        remote,
    };
    let bytes = Zeroizing::new(serde_json::to_vec(&credential).map_err(|_| failed())?);
    if bytes.len() > MAX_BYTES {
        return Err(failed());
    }
    let pool = crate::store::open(dir).await.map_err(|_| failed())?;
    let result = async {
        identity
            .require_login(&pool, username, &password)
            .await
            .map_err(|_| {
                BantoError::Other(
                    "発行元で管理者としてログインできることを確認できませんでした".into(),
                )
            })?;
        publish(&pool, &credential, &bytes, || {
            target
                .write_atomic_service_only(FILE, &bytes)
                .map_err(|_| failed())
        })
        .await
    }
    .await;
    pool.close().await;
    result
}

// DB の組の変更と参加の監査は資格を書けたときだけ確定。書き込み直後の停止で DB だけが
// 旧い場合も次の起動で一致検査を通らず、再登録するまでログインできない。
async fn publish(
    pool: &SqlitePool,
    credential: &Credential,
    bytes: &[u8],
    write: impl FnOnce() -> Result<(), BantoError>,
) -> Result<(), BantoError> {
    let mut tx = pool.begin().await.map_err(|_| failed())?;
    sqlx::query(
        "INSERT INTO settings (key, value) VALUES (?, ?) \
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )
    .bind(BINDING)
    .bind(digest(bytes))
    .execute(&mut *tx)
    .await
    .map_err(|_| failed())?;
    let mut detail = serde_json::json!({"iss": credential.iss, "via": "join-identity"});
    if let Some(trust) = &credential.remote {
        detail["issuer"] = trust.origin().into();
        detail["tlsSha256"] = trust.tls_sha256().into();
        detail["keySha256"] = trust.key_sha256().into();
    }
    record_on_sqlite(
        &mut tx,
        &AuditEntry {
            actor_username: None,
            actor_id: None,
            actor_uid: None,
            actor_role: None,
            actor_kind: Some(ACTOR_KIND_CLI),
            action: "update",
            resource: "identity",
            entity_id: Some(&credential.aud),
            detail: Some(detail),
            origin: "cli",
            result: "ok",
        },
    )
    .await
    .map_err(|_| failed())?;
    write()?;
    tx.commit().await.map_err(|_| failed())
}

#[cfg(windows)]
mod protected {
    use super::*;
    use crate::place::{handle_problems, Expect};
    use banto_safe_root::{acl::pin_dir_read_only, ManagedDir};

    pub(super) fn target(dir: &Path) -> Result<ManagedDir, BantoError> {
        let pinned = pin_dir_read_only(dir)
            .map_err(|_| failed())?
            .ok_or_else(failed)?;
        let security = pinned.security().map_err(|_| failed())?;
        if !handle_problems(dir, pinned.final_path(), &security, Expect::Dir).is_empty() {
            return Err(failed());
        }
        Ok(ManagedDir::from_pinned(pinned))
    }

    pub(super) fn read(dir: &Path) -> Result<Option<Zeroizing<Vec<u8>>>, BantoError> {
        let target = target(dir)?;
        let parent = target.pinned().ok_or_else(failed)?;
        let Some(mut file) = parent.open_child_file(FILE).map_err(|_| failed())? else {
            return Ok(None);
        };
        let security = file.security();
        if !security.dacl.protected
            || security.links != 1
            || !handle_problems(&dir.join(FILE), file.final_path(), security, Expect::File)
                .is_empty()
        {
            return Err(failed());
        }
        file.read_to_end(MAX_BYTES)
            .map(|data| Some(Zeroizing::new(data)))
            .map_err(|_| failed())
    }
}

#[cfg(not(windows))]
mod protected {
    use super::*;

    pub(super) fn target(_: &Path) -> Result<banto_safe_root::ManagedDir, BantoError> {
        Err(failed())
    }

    pub(super) fn read(_: &Path) -> Result<Option<Zeroizing<Vec<u8>>>, BantoError> {
        Err(failed())
    }
}

/// 実際の TLS とログインを通した後、発行元を止めたまま再読込・改変を確かめる。
#[cfg(test)]
pub(crate) async fn assert_remote_storage(
    pool: &SqlitePool,
    trust: RemoteTrust,
    aud: String,
    secret: String,
) {
    let file = Credential {
        iss: trust.iss().to_owned(),
        aud,
        secret,
        remote: Some(trust.clone()),
    };
    let original = serde_json::to_vec(&file).unwrap();
    publish(pool, &file, &original, || Ok(())).await.unwrap();
    let loaded = identity_from_bytes(pool, &original).await.unwrap();
    assert_eq!(loaded.issuer_id(), trust.iss());
    let detail: String = sqlx::query_scalar(
        "SELECT detail FROM audit_log WHERE resource='identity' AND action='update' ORDER BY id DESC LIMIT 1"
    ).fetch_one(pool).await.unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&detail).unwrap(),
        serde_json::json!({
            "via": "join-identity",
            "iss": trust.iss(),
            "issuer": trust.origin(),
            "tlsSha256": trust.tls_sha256(),
            "keySha256": trust.key_sha256()
        })
    );
    let mut changed = serde_json::to_value(&file).unwrap();
    changed.as_object_mut().unwrap().remove("remote");
    assert!(
        identity_from_bytes(pool, &serde_json::to_vec(&changed).unwrap())
            .await
            .is_err()
    );
    for field in ["origin", "leaf", "checksum"] {
        let mut changed = serde_json::to_value(&file).unwrap();
        changed["remote"][field] = "invalid".into();
        let bytes = serde_json::to_vec(&changed).unwrap();
        assert!(identity_from_bytes(pool, &bytes).await.is_err());
        // digest が一致していても、不正な固定情報は使用できない。
        let tampered: Credential = serde_json::from_value(changed).unwrap();
        assert!(HubIdentity::from_trust(
            tampered.aud.clone(),
            tampered.secret.clone(),
            tampered.remote.as_ref()
        )
        .is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_committed_pair_allows_login_and_records_join() {
        let dir = tempfile::tempdir().unwrap();
        let pool = crate::store::open(dir.path()).await.unwrap();
        let mut file = Credential {
            iss: "a".repeat(32),
            aud: "alarm:0011223344556677".into(),
            secret: format!("bis1_{}", "b".repeat(64)),
            remote: None,
        };
        let original = serde_json::to_vec(&file).unwrap();
        assert!(!serde_json::from_slice::<serde_json::Value>(&original)
            .unwrap()
            .as_object()
            .unwrap()
            .contains_key("remote"));
        publish(&pool, &file, &original, || Ok(())).await.unwrap();
        // 参加前の設定を戻した DB では利用者のログインを開かない。
        assert!(checked_credential(&pool, &original).await.is_err());
        sqlx::query("UPDATE settings SET value = 'false' WHERE key = 'auth.disabled'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(checked_credential(&pool, &original).await.is_ok());

        // 資格の更新失敗では元の組を維持。新しい資格に古い DB を戻した場合も拒否する。
        file.secret = format!("bis1_{}", "c".repeat(64));
        let replacement = serde_json::to_vec(&file).unwrap();
        assert!(publish(&pool, &file, &replacement, || Err(failed()))
            .await
            .is_err());
        assert!(checked_credential(&pool, &original).await.is_ok());
        assert!(checked_credential(&pool, &replacement).await.is_err());
        let entries: Vec<String> =
            sqlx::query_scalar("SELECT detail FROM audit_log WHERE resource = 'identity'")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(entries.len(), 1);
        assert!(!entries[0].contains("bis1_"));
        let secrets: i64 =
            sqlx::query_scalar("SELECT count(*) FROM settings WHERE instr(value, 'bis1_') > 0")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(secrets, 0);
        pool.close().await;
    }
}
