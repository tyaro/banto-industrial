//! 参加のアカウントの証明とトークンは banto の AuthState が持つ。
//! 画面には照合の済んだ 1 組だけを返す。トークンは表示にも IPC にも出さない。

use super::{
    auth_disabled_login_result, install_login, read_slot, AppState, BantoError, DesktopSession,
    LoginResult, Role, UserIdentity,
};
use banto_server::{
    auth::{
        AuthState, LoginOutcome, IDENTITY_UNREACHABLE_KIND, IDENTITY_UNVERIFIED_KIND,
        LOGIN_IDENTITY_UNREACHABLE_MESSAGE, LOGIN_IDENTITY_UNVERIFIED_MESSAGE,
        LOGIN_PASSWORD_CHANGE_REQUIRED_MESSAGE, SESSION_IDENTITY_UNVERIFIED_MESSAGE,
    },
    identity::{ExternalRefusal, IdentityLink},
};
use std::{str::FromStr, sync::Arc};

// UserIdentity の既存の数値欄用。監査・個人の設定・自由トレンドではこの値を使わず sub を使う。
pub(super) const SUBJECT_ID: i64 = -1;

struct Token {
    auth: AuthState,
    value: String,
}

impl Drop for Token {
    fn drop(&mut self) {
        self.auth.logout(&self.value);
    }
}

#[derive(Clone)]
pub(super) struct Account {
    token: Arc<Token>,
    pub identity: UserIdentity,
    pub permissions: Vec<String>,
    pub link: IdentityLink,
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Account")
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

impl PartialEq for Account {
    fn eq(&self, other: &Self) -> bool {
        self.same_binding(other)
            && self.identity == other.identity
            && self.permissions == other.permissions
            && self.link == other.link
    }
}

impl Account {
    pub fn same_binding(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.token, &other.token)
            && self.identity.account_uid == other.identity.account_uid
    }

    pub async fn refresh(&self, state: &AppState) -> Result<Option<DesktopSession>, BantoError> {
        if state.services.joiner.is_none() {
            return Err(BantoError::Forbidden);
        }
        check(self.token.clone()).await
    }

    /// 今も使えるセッションか。[`Self::refresh`] と違い、無操作の期限を延ばさない
    /// （人の操作でない、イベントの受け渡しの確認に使う。LAN の SSE の確かめ直しと同じ）。
    pub async fn is_live(&self, state: &AppState) -> bool {
        state.services.joiner.is_some()
            && matches!(
                self.token.auth.revalidate(&self.token.value).await,
                Ok(Some(_))
            )
    }
}

async fn check(token: Arc<Token>) -> Result<Option<DesktopSession>, BantoError> {
    let Some((session, permissions, link)) = token
        .auth
        .authenticate_external_with_link(&token.value)
        .await
        .ok_or(BantoError::Forbidden)?
        .map_err(|refusal| match refusal {
            ExternalRefusal::Unverifiable => {
                BantoError::Other(SESSION_IDENTITY_UNVERIFIED_MESSAGE.into())
            }
            ExternalRefusal::Busy => refusal.into(),
        })?
    else {
        return Ok(None);
    };
    if session.grant.is_some() {
        return Err(BantoError::Forbidden);
    }
    let user = session.identity;
    let uid = user
        .account_id
        .filter(|uid| !uid.is_empty())
        .ok_or(BantoError::Unauthorized)?;
    Ok(Some(DesktopSession::Joined(Account {
        token,
        identity: UserIdentity {
            id: SUBJECT_ID,
            username: user.id,
            display_name: user.name,
            role: Role::from_str(&user.role).map_err(|_| BantoError::Forbidden)?,
            account_uid: Some(uid),
            auth_epoch: 0,
        },
        permissions: permissions
            .iter()
            .map(|key| key.as_str().to_owned())
            .collect(),
        link: link.ok_or(BantoError::Unauthorized)?,
    })))
}

pub(super) async fn login(
    state: &AppState,
    seq: u64,
    username: &str,
    password: &str,
) -> Result<LoginResult, BantoError> {
    let auth = &state.services.rest_auth;
    let (kind, message) = match auth
        .login_rate_limited(None, username, password, false)
        .await
    {
        LoginOutcome::Success(value) => {
            let token = Arc::new(Token {
                auth: auth.clone(),
                value,
            });
            let session = check(token).await?.ok_or(BantoError::Unauthorized)?;
            let _lock = state.auth_config_lock.lock().await;
            if state.services.settings.auth_config().await?.disabled {
                return Ok(auth_disabled_login_result(state));
            }
            return Ok(install_login(state, seq, session));
        }
        LoginOutcome::IdentityUnreachable => (
            Some(IDENTITY_UNREACHABLE_KIND),
            LOGIN_IDENTITY_UNREACHABLE_MESSAGE.to_owned(),
        ),
        LoginOutcome::IdentityUnverified => (
            Some(IDENTITY_UNVERIFIED_KIND),
            LOGIN_IDENTITY_UNVERIFIED_MESSAGE.to_owned(),
        ),
        LoginOutcome::LoginDisabled => return Ok(auth_disabled_login_result(state)),
        // LAN のログインの口と同じ: パスワード違いと同じ形で、発行元で変えるよう案内する
        // （kind は付けない。監査は banto の参加の側が理由つきで残す）。
        LoginOutcome::PasswordChangeRequired => {
            (None, LOGIN_PASSWORD_CHANGE_REQUIRED_MESSAGE.to_owned())
        }
        LoginOutcome::InvalidCredentials => (None, "ユーザー名またはパスワードが違います".into()),
        LoginOutcome::RateLimited { retry_after } => (
            None,
            format!(
                "ログイン試行の上限に達しました。{} 秒後にお試しください",
                retry_after.as_secs()
            ),
        ),
        LoginOutcome::Unavailable => (
            None,
            "ログインできませんでした。もう一度お試しください".into(),
        ),
    };
    Ok(LoginResult {
        success: false,
        error: Some(message),
        kind,
        superseded: false,
        seq: read_slot(state).1,
    })
}

pub(super) fn wire_error(err: BantoError) -> serde_json::Value {
    if matches!(&err, BantoError::Other(message) if message == SESSION_IDENTITY_UNVERIFIED_MESSAGE)
    {
        serde_json::json!({"kind": IDENTITY_UNVERIFIED_KIND, "message": SESSION_IDENTITY_UNVERIFIED_MESSAGE})
    } else {
        serde_json::json!(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{desktop_audit_actor, desktop_audit_actor_id, subject_owner, UiSettingsOwner};
    #[test]
    fn shared_account_uses_only_a_nonempty_subject() {
        let mut user = UserIdentity {
            id: SUBJECT_ID,
            username: "local".into(),
            display_name: "同名".into(),
            role: Role::Viewer,
            auth_epoch: 0,
            account_uid: None,
        };
        assert!(subject_owner(&user).is_err());
        user.account_uid = Some(String::new());
        assert!(subject_owner(&user).is_err());
        user.account_uid = Some("shared-subject".into());
        assert_eq!(
            subject_owner(&user).unwrap(),
            UiSettingsOwner::Subject("shared-subject".into())
        );
        assert_eq!(desktop_audit_actor_id(&user, None), None);
        let actor = desktop_audit_actor(&user, None);
        assert_eq!(actor.id, None);
        assert_eq!(actor.uid.as_deref(), Some("shared-subject"));
        let local = crate::local_identity(Role::Admin);

        assert_eq!(desktop_audit_actor(&local, None).id, None);
    }

    #[test]
    fn unverified_review_is_distinct_from_a_bad_password() {
        assert_eq!(
            wire_error(BantoError::Other(
                SESSION_IDENTITY_UNVERIFIED_MESSAGE.into()
            ))["kind"],
            IDENTITY_UNVERIFIED_KIND
        );
        assert_eq!(wire_error(BantoError::Unauthorized)["kind"], "unauthorized");
    }
}
