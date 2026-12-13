//! 同じ PC の発行元の公開鍵を固定する（共通の認証の設計 §4.2、I1）。
//!
//! 信頼の根は `<ProgramData>\BantoHub\identity\public-keys.json` の置き場の保護。
//! 自分の鍵で署名した一覧は誰でも作れるので、パスや任意のバイト列から一覧を受け取る
//! 入口は公開しない。置き場を確かめた後、署名で 3 欄が同じ発行元・鍵の組かを確かめる。
//!
//! ```no_run
//! # #[cfg(windows)]
//! # fn local_keys() -> Result<(), banto_identity_trust::PublicKeysError> {
//! use banto_hub_tls_trust::win::WindowsTlsTrustOps;
//! let list = banto_identity_trust::load_public_keys(&WindowsTlsTrustOps)?;
//! let keys = list.keys();
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]

#[cfg(feature = "remote")]
pub mod remote;

use banto_hub_tls_trust::{read_identity_public_keys, TlsTrustOps};
use banto_identity::{KeyList, VerifyingKey};
use serde::{Deserialize, Serialize};

/// ファイルの中身や、未知の欄名を含みうる JSON のエラーは返さない。
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PublicKeysError {
    #[error("発行元の公開鍵を保護された置き場から読み取れませんでした")]
    Unavailable,
    #[error("発行元の公開鍵の形式が正しくありません")]
    InvalidFormat,
    #[error("発行元の公開鍵の一覧を検証できませんでした")]
    VerificationFailed,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct PublicKeys {
    iss: String,
    key: VerifyingKey,
    key_list: String,
}

impl PublicKeys {
    fn verify(&self) -> Result<KeyList, PublicKeysError> {
        // 上流の署名の仕様では 16〜64 桁。ここでは発行元が生成する 128 ビットに限る。
        if self.iss.len() != 32
            || !self
                .iss
                .bytes()
                .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(PublicKeysError::InvalidFormat);
        }
        KeyList::verify(&self.key_list, &self.iss, &self.key)
            .map_err(|_| PublicKeysError::VerificationFailed)
    }
}

/// 同じ PC の発行元の、保護された公開鍵の一覧を読み、署名を確かめる。
/// 本番では既知のフォルダと所有者・DACL を確認する Windows の実装を使う。
pub fn load_public_keys<O: TlsTrustOps>(ops: &O) -> Result<KeyList, PublicKeysError> {
    let bytes = read_identity_public_keys(ops).map_err(|_| PublicKeysError::Unavailable)?;
    verify_file(&bytes)
}

fn verify_file(bytes: &[u8]) -> Result<KeyList, PublicKeysError> {
    // serde の構造体は欄の順に並べた配列も受け取る。ここではオブジェクトだけを許す。
    if !bytes.trim_ascii_start().starts_with(b"{") {
        return Err(PublicKeysError::InvalidFormat);
    }
    let file: PublicKeys =
        serde_json::from_slice(bytes).map_err(|_| PublicKeysError::InvalidFormat)?;
    file.verify()
}

/// 発行元が保護された置き場に書く JSON を作る。3 欄は必ず **1 回の**
/// `IssuerKeySnapshot` の `iss`・`key`・`key_list` を渡す。書く前にも組を確かめる。
pub fn encode_public_keys(
    iss: &str,
    key: &str,
    key_list: &str,
) -> Result<Vec<u8>, PublicKeysError> {
    let file = PublicKeys {
        iss: iss.to_owned(),
        key: VerifyingKey::from_hex(key).map_err(|_| PublicKeysError::InvalidFormat)?,
        key_list: key_list.to_owned(),
    };
    file.verify()?;
    serde_json::to_vec(&file).map_err(|_| PublicKeysError::InvalidFormat)
}

#[cfg(test)]
mod tests {
    use super::*;
    use banto_identity::SigningKey;
    use serde_json::json;

    const ISS: &str = "0123456789abcdef0123456789abcdef";

    fn signed(iss: &str, next: Option<VerifyingKey>) -> (KeyList, String) {
        let key = SigningKey::from_seed(&[1; 32]);
        let list = KeyList {
            iss: iss.to_owned(),
            current: key.verifying_key(),
            next,
        };
        let token = list.sign(&key).unwrap();
        (list, token)
    }

    #[test]
    fn round_trip_with_and_without_a_planned_rotation() {
        for next in [None, Some(SigningKey::from_seed(&[2; 32]).verifying_key())] {
            let (list, token) = signed(ISS, next);
            let key = list.current.to_hex();
            let bytes = encode_public_keys(ISS, &key, &token).unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
                json!({"iss": ISS, "key": key, "keyList": token})
            );
            assert_eq!(verify_file(&bytes), Ok(list));
        }
    }

    fn rejected(iss: &str, key: &str, token: &str, expected: PublicKeysError) {
        let bytes = serde_json::to_vec(&json!({"iss": iss, "key": key, "keyList": token})).unwrap();
        assert_eq!(verify_file(&bytes).unwrap_err(), expected);
        assert_eq!(encode_public_keys(iss, key, token).unwrap_err(), expected);
    }

    #[test]
    fn rejects_mixed_snapshots_and_a_corrupted_signature() {
        use PublicKeysError::VerificationFailed;
        let (list, mut token) = signed(ISS, None);
        let key = list.current.to_hex();
        let other = SigningKey::from_seed(&[2; 32]).verifying_key().to_hex();
        rejected(&"0".repeat(32), &key, &token, VerificationFailed);
        rejected(ISS, &other, &token, VerificationFailed);
        let start = token.rfind('.').unwrap() + 1;
        let replacement = if token.as_bytes()[start] == b'A' {
            "B"
        } else {
            "A"
        };
        token.replace_range(start..start + 1, replacement);
        rejected(ISS, &key, &token, VerificationFailed);
    }

    #[test]
    fn requires_the_local_issuer_and_key_formats_even_for_signed_lists() {
        use PublicKeysError::InvalidFormat;
        let (list, token) = signed(ISS, None);
        let key = list.current.to_hex();
        rejected(&ISS.to_uppercase(), &key, &token, InvalidFormat);
        rejected(ISS, &key.to_uppercase(), &token, InvalidFormat);
        rejected(ISS, &"0".repeat(64), &token, InvalidFormat);
        for iss in [&ISS[..16], &ISS.repeat(2)] {
            let (_, signed_token) = signed(iss, None);
            rejected(iss, &key, &signed_token, InvalidFormat);
        }
    }

    #[test]
    fn requires_exactly_three_named_fields_and_reports_no_input() {
        let (list, token) = signed(ISS, None);
        let key = list.current.to_hex();
        let valid = String::from_utf8(encode_public_keys(ISS, &key, &token).unwrap()).unwrap();
        for invalid in [
            format!(r#"{{"iss":"{ISS}",{}"#, &valid[1..]),
            format!(r#"{{"key":"{key}",{}"#, &valid[1..]),
            format!(r#"{{"keyList":"{token}",{}"#, &valid[1..]),
            format!(r#"{{"untrusted":"value",{}"#, &valid[1..]),
            json!({"iss": ISS, "key": key}).to_string(),
            json!([ISS, key, token]).to_string(),
            format!("{valid}{{}}"),
            valid[..valid.len() - 1].to_owned(),
        ] {
            let error = verify_file(invalid.as_bytes()).unwrap_err();
            assert_eq!(error, PublicKeysError::InvalidFormat);
            let message = format!("{error} {error:?}");
            for value in [ISS, &key, &token, "untrusted"] {
                assert!(!message.contains(value));
            }
        }
    }
}
