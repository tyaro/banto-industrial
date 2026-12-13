//! 秘密と公開一覧の切り替え。別々のファイルを同時には置き換えられないので、
//! 秘密は通常 1 行、鍵を替える間だけ旧・新の 2 行の JSON にする。署名済み公開一覧の
//! 原子的な置換が確定点。中断しても一覧に一致する 1 行だけを使い、どちらかを推測しない。
//! 公開一覧が変わらない世代だけの更新では、秘密 1 行の原子的な置換が確定点。

use std::sync::{Arc, Mutex};

use banto_admin_services::identity::{
    IssuerConfig, IssuerKeyStore, IssuerSecrets, IssuerService, MemoryIssuerKeyStore,
};
use banto_core::BantoError;
use zeroize::Zeroizing;

use super::error;
use crate::{db::Db, users::UsersService};

// 引き継ぎの鎖を含めて 1 世代 4 MiB。2 行が必ず読み戻せる大きさで止める。
const MAX_ROW: usize = 4 * 1024 * 1024;
pub(super) const MAX_SECRET: usize = MAX_ROW * 2 + 1;
pub(super) const MAX_PUBLIC: usize = 64 * 1024;

pub(super) type Secret = Zeroizing<Vec<u8>>;

/// 排他中の置き場。write は失敗時に元のファイルを残す。
pub(super) trait Storage: Send + Sync + 'static {
    fn secret(&self) -> Result<Option<Secret>, BantoError>;
    fn public(&self) -> Result<Option<Vec<u8>>, BantoError>;
    fn write_secret(&self, data: &[u8]) -> Result<(), BantoError>;
    fn write_public(&self, data: &[u8]) -> Result<(), BantoError>;
}

/// 署名と置換には上流の公開 API を使う。これらの同期操作は DB を読まない。
/// 実際の Hub のプールを保持せず、未接続のインメモリ用プールを渡す。
fn issuer(store: Arc<dyn IssuerKeyStore>) -> Result<IssuerService, BantoError> {
    // CLI からは Tokio の外でも呼ぶ。SQLx の遅延プールの構築にだけ必要。
    let runtime = if tokio::runtime::Handle::try_current().is_err() {
        Some(
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .map_err(|_| error("鍵の確認を開始できませんでした"))?,
        )
    } else {
        None
    };
    let _entered = runtime.as_ref().map(|rt| rt.enter());
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .connect_lazy_with(sqlx::sqlite::SqliteConnectOptions::new().in_memory(true));
    let db = Db::Sqlite(pool);
    IssuerService::open(
        db.clone(),
        UsersService::new(db),
        store,
        IssuerConfig::default(),
    )
}

fn signed(secrets: &IssuerSecrets) -> Result<Vec<u8>, BantoError> {
    let snapshot = issuer(Arc::new(MemoryIssuerKeyStore::with(secrets.clone())))?.key_snapshot()?;
    let bytes =
        banto_identity_trust::encode_public_keys(&snapshot.iss, &snapshot.key, &snapshot.key_list)
            .map_err(|_| error("公開鍵の一覧を検証できませんでした"))?;
    if bytes.len() > MAX_PUBLIC {
        return Err(error("公開鍵の一覧が大きすぎます"));
    }
    Ok(bytes)
}

pub(super) fn fingerprint(iss: &str, key: &[u8; 32]) -> String {
    format!(
        "発行元 (iss): {iss}\n公開鍵の指紋 (SHA-256): {}",
        crate::hub_tls_prepare::fingerprint_text(key)
    )
}

fn describe(secrets: &IssuerSecrets) -> String {
    fingerprint(secrets.iss(), &secrets.current_key().to_bytes())
}

fn invalid() -> BantoError {
    error("発行元の秘密と公開鍵の一覧を確認できません。自動では作り直しません")
}

fn row(secrets: &IssuerSecrets) -> Result<Secret, BantoError> {
    let data = Zeroizing::new(secrets.encode());
    if data.len() > MAX_ROW {
        return Err(error("発行元の鍵の履歴が大きすぎます"));
    }
    Ok(data)
}

fn current(files: &impl Storage) -> Result<IssuerSecrets, BantoError> {
    let bytes = files.secret()?.ok_or_else(invalid)?;
    let public = files.public()?.ok_or_else(invalid)?;
    let mut selected = None;
    for (index, line) in bytes.split(|&byte| byte == b'\n').enumerate() {
        if index > 1 || line.len() > MAX_ROW {
            return Err(invalid());
        }
        let secrets = IssuerSecrets::decode(line).map_err(|_| invalid())?;
        // 自分が書いた署名済みの一覧と完全一致を要求する。署名は決定的。
        if signed(&secrets)? == public && selected.replace(secrets).is_some() {
            return Err(invalid());
        }
    }
    selected.ok_or_else(invalid)
}

pub(super) struct Store<S> {
    files: S,
    access: Mutex<()>,
}

impl<S: Storage> Store<S> {
    pub(super) fn new(files: S) -> Self {
        Self {
            files,
            access: Mutex::new(()),
        }
    }
}

impl<S: Storage> IssuerKeyStore for Store<S> {
    fn load(&self) -> Result<Option<IssuerSecrets>, BantoError> {
        let _guard = self.access.lock().map_err(|_| invalid())?;
        current(&self.files).map(Some)
    }

    fn save(&self, next: &IssuerSecrets) -> Result<(), BantoError> {
        let _guard = self.access.lock().map_err(|_| invalid())?;
        let old = current(&self.files)?;
        if old.iss() != next.iss() || old.igen() > next.igen() {
            return Err(invalid());
        }
        let new_row = row(next)?;
        let new_public = signed(next)?;
        if old.current_key() == next.current_key() && old.next_key() == next.next_key() {
            return self.files.write_secret(&new_row);
        }
        let old_row = row(&old)?;
        let mut both = Zeroizing::new(Vec::with_capacity(old_row.len() + 1 + new_row.len()));
        both.extend_from_slice(&old_row);
        both.push(b'\n');
        both.extend_from_slice(&new_row);
        self.files.write_secret(&both)?;
        let result = self.files.write_public(&new_public);
        // 確定後に掃除の失敗を返すと IssuerService がメモリを旧いままにする。
        // 掃除できなくても 2 行から確定した方を一意に読み直せる。
        let _ = self
            .files
            .write_secret(if result.is_ok() { &new_row } else { &old_row });
        result
    }
}

pub(super) fn prepare(
    files: impl Storage,
    fresh: bool,
    replace: bool,
) -> Result<String, BantoError> {
    if fresh {
        if replace || files.secret()?.is_some() || files.public()?.is_some() {
            return Err(invalid());
        }
        let initial = IssuerSecrets::generate();
        let public = signed(&initial)?;
        files.write_secret(&row(&initial)?)?;
        files.write_public(&public)?;
    }
    let previous = current(&files)?;
    if !replace {
        return Ok(describe(&previous));
    }
    let service = issuer(Arc::new(Store::new(files)))?;
    let _ = service.replace_key_state()?;
    Ok(format!(
        "変更前\n{}\n変更後\n{}",
        describe(&previous),
        fingerprint(previous.iss(), &service.current_key().to_bytes())
    ))
}

#[cfg(test)]
mod tests;
