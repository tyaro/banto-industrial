//! 共通認証の発行元の鍵（設計 §4.2、I2）。ProgramData の固定の置き場だけを使う。
//! 発行元を新しく作るのは管理者が `prepare-identity` で置き場を新設したときだけ。
//! 通常の起動は鍵を作らず、鍵を失った既存の置き場や不整合を見逃さない。

use std::sync::Arc;

use banto_admin_services::identity::IssuerKeyStore;
use banto_core::BantoError;

#[cfg(any(windows, test))]
mod store;
#[cfg(windows)]
mod win;

fn error(reason: &str) -> BantoError {
    BantoError::Other(format!("共通認証の鍵: {reason}"))
}

/// サービス用。置き場が無ければ発行元の役を持たない。あれば排他を取り、
/// [`IssuerKeyStore`] が破棄されるまで保持する。この戻り値は発行元 1 つにだけ渡す。
pub fn open_if_prepared() -> Result<Option<Arc<dyn IssuerKeyStore>>, BantoError> {
    #[cfg(windows)]
    {
        let Some((files, _)) = win::Files::open(false)? else {
            return Ok(None);
        };
        let store = store::Store::new(files);
        store.load()?;
        Ok(Some(Arc::new(store)))
    }
    #[cfg(not(windows))]
    Ok(None)
}

/// 管理者の明示的な準備。既存の鍵は `--replace` のときだけ、発行元の id を維持して作り直す。
/// 自分では昇格しない。返すのは表示用の発行元 id と公開鍵の指紋。
pub fn prepare_identity(replace: bool) -> Result<String, BantoError> {
    #[cfg(windows)]
    {
        if !matches!(
            crate::service_operators::is_current_process_admin(),
            Ok(true)
        ) {
            return Err(error("管理者として実行してください"));
        }
        let (files, fresh) =
            win::Files::open(!replace)?.ok_or_else(|| error("発行元がまだ準備されていません"))?;
        store::prepare(files, fresh, replace)
    }
    #[cfg(not(windows))]
    {
        let _ = replace;
        Err(error("Windows だけで使えます"))
    }
}

/// サービスの起動中も一般の利用者が読める。秘密ファイルには触れない。
pub fn identity_fingerprint() -> Result<String, BantoError> {
    #[cfg(windows)]
    {
        let list =
            banto_identity_trust::load_public_keys(&banto_hub_tls_trust::win::WindowsTlsTrustOps)
                .map_err(|_| error("保護された公開鍵の一覧を確認できませんでした"))?;
        Ok(store::fingerprint(&list.iss, &list.current.to_bytes()))
    }
    #[cfg(not(windows))]
    Err(error("Windows だけで使えます"))
}
