//! 最初の管理者（P4a）。Hub・ChronoGazer の `create-admin` と同じ形で、実行ファイルの
//! サブコマンド `banto-alarm-server create-admin --username <名前> [--display-name <表示名>]`
//! （パスワードは標準入力）から呼ぶ。**ネットワーク越しには作らない**。
//!
//! 1 回の実行で、次を **1 つのトランザクション**で書く（どれかが失敗したら何も残らない）:
//!
//! 1. 管理者のアカウント（ユーザー管理と同じ検査。予約名 `admin` は作れない）。
//! 2. ログイン必須（banto の `auth.disabled = false`。上流の `0015` が新しい DB に `true` を
//!    入れるため。警報サーバーはログインなしの動きを持たないが、banto の設定と食い違わせない）。
//! 3. 監査の行（組み込みの `admin` が CLI（`actor_kind = cli`）で行った操作として）。
//!
//! 権限（`alarm.read` など）は付けない（banto#697: 管理者も既定では持たない）。管理者が
//! ユーザー管理で付ける（自分にも）。
//!
//! 警報サーバーを止めてから実行する。止まっていることは、起動と同じデータのフォルダの排他を
//! 取って確かめる（[`run_create_admin`]）。

use std::path::Path;

use banto_admin_services::audit::{record_on_sqlite, AuditEntry, ACTOR_KIND_CLI};
use banto_admin_services::users::{
    user_create_detail, Role, UserIdentity, UsersService, BUILTIN_ADMIN_USERNAME,
};
use banto_core::BantoError;
use banto_storage::Db;
use sqlx::SqlitePool;

/// 監査の行の `origin`。
const ORIGIN_CLI: &str = "cli";

/// 作るアカウント。パスワードはコマンドラインから受け取らない（プロセスの一覧と
/// シェルの履歴に残るため）。CLI は標準入力から読む。
#[derive(Clone, Copy)]
pub struct NewAdmin<'a> {
    pub username: &'a str,
    pub password: &'a str,
    pub display_name: &'a str,
}

/// migration を当て終えた DB に、管理者・ログイン必須・監査の行を 1 つのトランザクションで
/// 書く（モジュール doc）。管理者が既にいる DB でも動く（作り直しの復旧の用途）。
pub async fn create_admin_on(
    pool: &SqlitePool,
    admin: NewAdmin<'_>,
) -> Result<UserIdentity, BantoError> {
    let users = UsersService::new(Db::Sqlite(pool.clone()));
    // BEGIN IMMEDIATE: 最初の文から書き込みのロックを取る。
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(banto_storage::storage_error)?;
    let user = users
        .create_user_on_sqlite(
            &mut tx,
            admin.username,
            admin.password,
            admin.display_name,
            Role::Admin,
        )
        .await?;
    banto_admin_services::settings::require_login_on_sqlite(&mut tx).await?;
    // 組み込みの行は `kind` で引く（名前では引かない。Hub・ChronoGazer と同じ）。
    let builtin_admin_id: Option<i64> =
        sqlx::query_scalar("SELECT id FROM users WHERE kind = 'builtin' ORDER BY id LIMIT 1")
            .fetch_optional(&mut *tx)
            .await
            .map_err(banto_storage::storage_error)?;
    let entity_id = user.id.to_string();
    let entry = |action: &'static str, resource: &'static str| AuditEntry {
        actor_username: Some(BUILTIN_ADMIN_USERNAME),
        actor_id: builtin_admin_id,
        actor_uid: None,
        actor_role: Some(Role::Admin.as_str()),
        actor_kind: Some(ACTOR_KIND_CLI),
        action,
        resource,
        entity_id: None,
        detail: None,
        origin: ORIGIN_CLI,
        result: "ok",
    };
    record_on_sqlite(
        &mut tx,
        &AuditEntry {
            entity_id: Some(&entity_id),
            detail: Some(user_create_detail(&user)),
            ..entry("create", "users")
        },
    )
    .await?;
    record_on_sqlite(
        &mut tx,
        &AuditEntry {
            detail: Some(serde_json::json!({ "authDisabled": false, "via": "create-admin" })),
            ..entry("settings_change", "settings")
        },
    )
    .await?;
    tx.commit().await.map_err(banto_storage::storage_error)?;
    Ok(user)
}

/// CLI の `create-admin` の本体: データのフォルダの排他を取り（警報サーバーが動いていれば
/// 取れないので何も書かずに止める）→ DB を開いて migration → 起動の検査 →
/// [`create_admin_on`]。排他と DB は返る前に閉じて離す。
pub async fn run_create_admin(
    data_dir: &Path,
    admin: NewAdmin<'_>,
) -> Result<UserIdentity, BantoError> {
    std::fs::create_dir_all(data_dir).map_err(|err| {
        BantoError::Other(format!(
            "データのフォルダ {} を作れません: {err}",
            data_dir.display()
        ))
    })?;
    let _lock = crate::lock::acquire(data_dir, crate::lock::HOST_KIND_CONSOLE).map_err(|err| {
        BantoError::Other(format!(
            "データのフォルダを使えません（警報サーバーが動いているなら止めてから、もう一度\
             実行してください）。何も変更していません: {err}"
        ))
    })?;
    let pool = crate::store::open(data_dir)
        .await
        .map_err(|err| BantoError::Other(err.to_string()))?;
    let result = async {
        crate::auth::Auth::open(&pool).await?;
        create_admin_on(&pool, admin).await
    }
    .await;
    // Windows は開いた SQLite のファイルを握るので、排他を離す前に閉じる。
    pool.close().await;
    result
}

/// 失敗の理由を、利用者が読む 1 行にする（検査の誤りは欄ごとの理由を並べる）。
pub fn failure_reason(err: &BantoError) -> String {
    match err {
        BantoError::Validation { field_errors } if !field_errors.is_empty() => field_errors
            .iter()
            .map(|field| field.message.as_str())
            .collect::<Vec<_>>()
            .join(" / "),
        other => other.to_string(),
    }
}
