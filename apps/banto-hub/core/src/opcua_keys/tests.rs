//! 照合の判定・断った記録のまとめ・点検。本物のサーバーでの確かめは
//! `crate::rest::tests::opcua_keys`。

use super::*;
use crate::api_keys::{ApiKeyCheck, ApiKeyLookup};
use banto_opcua_server::model::{MessageSecurityMode, Password, SecurityPolicy};

const KEY_IN_THE_NAME: &str = "bh_AbCdEfGh_secret-in-the-name-field";

fn context(mode: Option<ApiKeyMode>) -> ApiKeyContext {
    ApiKeyContext {
        id: 7,
        name: "line-a".to_owned(),
        prefix: "AbCdEfGh".to_owned(),
        mode,
        scopes: Vec::new(),
        last_used_at_ms: None,
    }
}

#[test]
fn only_a_published_key_with_its_own_name_is_accepted() {
    let answered = |lookup| api_key_verdict(ApiKeyCheck::Answered(lookup));
    let valid = |mode| answered(ApiKeyLookup::Valid(context(mode)));
    let named = || (7, "line-a".to_owned());
    let accepted = accept(valid(Some(ApiKeyMode::Published)), "line-a").unwrap();
    assert_eq!(accepted.id, 7);

    let unavailable = ApiKeyCheck::Unavailable(BantoError::Other("db".to_owned()));
    for (verdict, name, reason, key) in [
        (
            valid(Some(ApiKeyMode::Published)),
            "LINE-A",
            "name_mismatch",
            Some(named()),
        ),
        (
            valid(Some(ApiKeyMode::Published)),
            KEY_IN_THE_NAME,
            "name_mismatch",
            Some(named()),
        ),
        (
            valid(Some(ApiKeyMode::Legacy)),
            "line-a",
            "legacy_key",
            Some(named()),
        ),
        (valid(None), "line-a", "legacy_key", Some(named())),
        (
            answered(ApiKeyLookup::Revoked {
                id: 7,
                name: named().1,
            }),
            "line-a",
            "revoked",
            Some(named()),
        ),
        (
            answered(ApiKeyLookup::Tripped {
                id: 7,
                name: named().1,
            }),
            "line-a",
            "tripped",
            Some(named()),
        ),
        (
            answered(ApiKeyLookup::Expired {
                id: 7,
                name: named().1,
            }),
            "line-a",
            "expired",
            Some(named()),
        ),
        (
            answered(ApiKeyLookup::NotFound),
            KEY_IN_THE_NAME,
            "unknown_key",
            None,
        ),
        (api_key_verdict(unavailable), "line-a", "unavailable", None),
    ] {
        let refused = accept(verdict, name).unwrap_err();
        assert_eq!(refused.kind, DenialKind { reason, key }, "{name}");
        assert!(!format!("{refused:?}").contains(KEY_IN_THE_NAME));
    }
}

async fn keys() -> (Arc<OpcUaKeys>, SqlitePool) {
    let pool = crate::db::migrate_memory().await.unwrap();
    let keys = OpcUaKeys::new(pool.clone(), Arc::new(banto_tstore::SystemClock));
    (keys, pool)
}

/// 監査の、断った記録の行（対象と `detail`）。古い順。
async fn denied_rows(pool: &SqlitePool) -> Vec<(Option<String>, serde_json::Value)> {
    let rows: Vec<(Option<String>, String)> = sqlx::query_as(
        "SELECT entity_id, detail FROM audit_log WHERE action = 'denied' AND resource = 'api_keys' \
         AND origin = 'opcua' AND result = 'denied' ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    rows.into_iter()
        .map(|(id, detail)| (id, serde_json::from_str(&detail).unwrap()))
        .collect()
}

fn denial(reason: &'static str) -> DenialKind {
    DenialKind { reason, key: None }
}

/// 60 秒の窓では 1 行の件数を書き直し、明けたら新しい行にする。理由が違えば別の行。
#[tokio::test]
async fn denials_are_one_row_per_reason_and_window() {
    let (keys, pool) = keys().await;
    let named = DenialKind {
        reason: "revoked",
        key: Some((7, "line-a".to_owned())),
    };
    keys.note_denial(denial("unknown_key"));
    keys.flush_denials().await;
    for _ in 0..4 {
        keys.note_denial(denial("unknown_key"));
    }
    keys.note_denial(named.clone());
    keys.flush_denials().await;
    keys.flush_denials().await;
    let rows = denied_rows(&pool).await;
    assert_eq!(
        rows,
        [
            (
                None,
                json!({"reason": "unknown_key", "count": 5, "windowSeconds": 60})
            ),
            (
                Some("7".to_owned()),
                json!({"reason": "revoked", "count": 1, "windowSeconds": 60, "name": "line-a"})
            ),
        ]
    );

    let expire = || {
        for window in keys.denials().values_mut() {
            window.start -= DENIAL_WINDOW;
        }
    };
    expire();
    keys.note_denial(denial("unknown_key"));
    keys.flush_denials().await;
    let rows = denied_rows(&pool).await;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2].1["count"], 1);
    // 書き終えて窓の明けたものは、表に残さない。
    expire();
    keys.flush_denials().await;
    assert!(keys.denials().is_empty());
}

/// 監査に書けない間は窓が明けても件数を落とさず、書けるようになったら書く。消えた行は足し直す。
#[tokio::test]
async fn denials_wait_until_the_audit_can_be_written() {
    let (keys, pool) = keys().await;
    sqlx::query(
        "CREATE TRIGGER refuse BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT, 'x'); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    keys.note_denial(denial("unknown_key"));
    keys.flush_denials().await;
    for window in keys.denials().values_mut() {
        window.start -= DENIAL_WINDOW;
    }
    keys.note_denial(denial("unknown_key"));
    assert!(denied_rows(&pool).await.is_empty());
    assert_eq!(keys.left(), (0, 2));
    sqlx::query("DROP TRIGGER refuse")
        .execute(&pool)
        .await
        .unwrap();
    keys.flush_denials().await;
    assert_eq!(denied_rows(&pool).await[0].1["count"], 2);

    sqlx::query("DELETE FROM audit_log")
        .execute(&pool)
        .await
        .unwrap();
    keys.denials()
        .values_mut()
        .for_each(|w| w.start = Instant::now());
    keys.note_denial(denial("unknown_key"));
    keys.flush_denials().await;
    assert_eq!(denied_rows(&pool).await[0].1["count"], 3);
}

/// 書き出しのタスクは、止める合図の後も、残った照合の終わりを待ってから最後に書く。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_last_write_waits_for_logins_that_are_still_running() {
    let (keys, pool) = keys().await;
    let mut writer = keys.spawn_denial_writer(Duration::from_secs(3600));
    let turn = keys.used.lock().await;
    let authenticator = keys.authenticator(tokio::runtime::Handle::current());
    let answer = authenticator.authenticate(UserNameLogin::new(
        "nobody",
        Password::new(KEY_IN_THE_NAME),
        SecurityPolicy::Basic256Sha256,
        MessageSecurityMode::SignAndEncrypt,
    ));
    assert_eq!(keys.left(), (1, 0));
    assert!(!writer.stop_and_join(Duration::from_millis(200)).await);
    assert!(denied_rows(&pool).await.is_empty());
    drop(turn);
    assert!(answer.await.is_err());
    assert!(writer.stop_and_join(Duration::from_secs(30)).await);
    assert_eq!(keys.left(), (0, 0));
    assert_eq!(denied_rows(&pool).await[0].1["reason"], "unknown_key");
}
