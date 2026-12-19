use super::*;
use serde_json::json;

pub(super) async fn pool() -> SqlitePool {
    let db = crate::db::init_db_memory().await.unwrap();
    sqlx::query("INSERT INTO plc_connections(id,name,protocol) VALUES (901,'test-db','postgres')")
        .execute(&db)
        .await
        .unwrap();
    db
}

pub(super) fn dataset() -> CreateResource {
    serde_json::from_value(json!({"kind":"dataset","name":"recipe","definition":{
        "connectionId":901,"schema":"public","table":"recipes","columns":[
            {"name":"rpm","column":"rpm","dataType":"int32","nullable":false,"role":"output"}
        ]
    }}))
    .unwrap()
}

pub(super) fn command() -> CreateResource {
    serde_json::from_value(json!({"kind":"command","name":"batch","definition":{
        "connectionId":901,"schema":"public","table":"batches","recordName":"result","uniqueConstraint":"batch_unique","columns":[
            {"name":"record","column":"record","dataType":"string","maxBytes":64,"nullable":false,"role":"recordName"},
            {"name":"batch","column":"batch","dataType":"int64","nullable":false,"role":"batchId"},
            {"name":"ts","column":"ts","dataType":"timestamp","nullable":false,"role":"triggeredAt"},
            {"name":"rpm","column":"rpm","dataType":"int32","nullable":false,"role":"value"}
        ]
    }})).unwrap()
}

// ここでは外部 DB に接続せず、検証結果の受取りから確認する。
pub(super) async fn publish(db: &SqlitePool, r: Resource) -> Resource {
    let r = store::finish_validation(db, "admin", r.id, r.generation, Ok(()))
        .await
        .unwrap();
    activate(db, "admin", r.id, r.generation).await.unwrap()
}

pub(super) fn grant(r: &Resource, op: &str) -> IssueKey {
    IssueKey {
        name: "line".into(),
        expires_at: "2099-01-01T00:00:00Z".into(),
        grants: vec![Grant {
            resource_id: r.id,
            contract_version: r.contract_version.clone().unwrap(),
            operations: vec![op.into()],
        }],
    }
}

#[tokio::test]
async fn active_connection_follows_published_version_independently_of_draft() {
    let db = pool().await;
    sqlx::query("INSERT INTO plc_connections(id,name,protocol) VALUES (902,'next-db','postgres')")
        .execute(&db)
        .await
        .unwrap();
    let r = create(&db, "admin", dataset()).await.unwrap();
    assert_eq!(r.active_connection_id, None);
    let r = publish(&db, r).await;
    let mut definition = r.draft;
    definition.connection_id = 902;
    let edited = update(
        &db,
        "admin",
        r.id,
        r.generation,
        EditResource { definition },
    )
    .await
    .unwrap();
    for row in [
        list(&db).await.unwrap().remove(0),
        get(&db, r.id).await.unwrap(),
    ] {
        assert_eq!(row.draft.connection_id, 902);
        assert_eq!(
            serde_json::to_value(row).unwrap()["activeConnectionId"],
            901
        );
    }
    let next = publish(&db, edited).await;
    assert_eq!(next.active_connection_id, Some(902));
    let disabled = disable(&db, "admin", next.id, next.generation)
        .await
        .unwrap();
    assert_eq!(disabled.active_connection_id, None);
}

#[tokio::test]
async fn grants_match_the_active_internal_id_version_and_operation() {
    use AuthorizationError::*;
    let db = pool().await;
    let r = publish(&db, create(&db, "admin", dataset()).await.unwrap()).await;
    let k = issue(&db, "admin", grant(&r, "rows")).await.unwrap();
    let ver = r.contract_version.as_deref();
    let rows = || authorize(&db, &k.secret, "recipe", "rows", ver);
    assert_eq!(rows().await.unwrap().key_id, k.key.id);
    assert_eq!(
        authorize(&db, &k.secret, "recipe", "schema", None)
            .await
            .unwrap_err(),
        Forbidden
    );
    assert_eq!(
        authorize(&db, &k.secret, "other", "rows", ver)
            .await
            .unwrap_err(),
        Forbidden
    );
    assert_eq!(
        authorize(&db, &k.secret, "recipe", "rows", Some("old"))
            .await
            .unwrap_err(),
        ContractChanged
    );
    assert_eq!(
        authorize(&db, "tag-key", "recipe", "rows", ver)
            .await
            .unwrap_err(),
        Unauthorized
    );
    let edited = update(
        &db,
        "admin",
        r.id,
        r.generation,
        EditResource {
            definition: r.draft.clone(),
        },
    )
    .await
    .unwrap();
    assert!(rows().await.is_ok());
    let next = publish(&db, edited).await;
    assert_eq!(rows().await.unwrap_err(), Forbidden);
    assert!(matches!(
        issue(&db, "admin", grant(&r, "rows")).await,
        Err(Error::Conflict)
    ));
    let next_key = issue(&db, "admin", grant(&next, "schema")).await.unwrap();
    let schema = || authorize(&db, &next_key.secret, "recipe", "schema", None);
    assert!(schema().await.is_ok());
    let disabled = disable(&db, "admin", next.id, next.generation)
        .await
        .unwrap();
    assert_eq!(schema().await.unwrap_err(), Forbidden);
    delete(&db, "admin", next.id, disabled.generation)
        .await
        .unwrap();
    let replacement = publish(&db, create(&db, "admin", dataset()).await.unwrap()).await;
    assert_ne!(replacement.id, r.id);
    assert_eq!(schema().await.unwrap_err(), Forbidden);
}

#[tokio::test]
async fn dedicated_keys_expire_revoke_and_never_return_secret_in_list() {
    let db = pool().await;
    let r = publish(&db, create(&db, "admin", command()).await.unwrap()).await;
    for op in ["*", "rows", "admin"] {
        assert!(matches!(
            issue(&db, "admin", grant(&r, op)).await,
            Err(Error::Invalid(_))
        ));
    }
    let mut expired = grant(&r, "execute");
    expired.expires_at = "2000-01-01T00:00:00Z".into();
    assert!(matches!(
        issue(&db, "admin", expired).await,
        Err(Error::Invalid(_))
    ));
    let k = issue(&db, "admin", grant(&r, "execute")).await.unwrap();
    let execute = || {
        authorize(
            &db,
            &k.secret,
            "batch",
            "execute",
            r.contract_version.as_deref(),
        )
    };
    assert!(execute().await.is_ok());
    let public = serde_json::to_string(&list_keys(&db).await.unwrap()).unwrap();
    assert!(!public.contains(&k.secret) && !public.contains("hash") && !public.contains("secret"));
    let hash: Vec<u8> = sqlx::query_scalar("SELECT secret_hash FROM hub_db_keys")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(hash.len(), 32);
    assert!(!public.contains(&hex::encode(hash)));
    revoke(&db, "admin", k.key.id).await.unwrap();
    assert_eq!(
        execute().await.unwrap_err(),
        AuthorizationError::Unauthorized
    );
    let other = issue(&db, "admin", grant(&r, "execute")).await.unwrap();
    sqlx::query("UPDATE hub_db_keys SET expires_at=0")
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(
        authorize(
            &db,
            &other.secret,
            "batch",
            "execute",
            r.contract_version.as_deref()
        )
        .await
        .unwrap_err(),
        AuthorizationError::Unauthorized
    );
}

#[tokio::test]
async fn rejected_validation_is_a_failure_in_the_audit_log() {
    let db = pool().await;
    let r = create(&db, "admin", dataset()).await.unwrap();
    let error = store::finish_validation(&db, "admin", r.id, r.generation, Err("型不一致".into()))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Invalid(_)));
    let result: String = sqlx::query_scalar(
        "SELECT result FROM hub_db_audit WHERE resource_id=? AND action='validate'",
    )
    .bind(r.id)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(result, "failed");
}

#[tokio::test]
async fn connection_changes_invalidate_in_flight_and_saved_checks() {
    let db = pool().await;
    let r = create(&db, "admin", dataset()).await.unwrap();
    assert_eq!(
        activate(&db, "admin", r.id, r.generation)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let validated = store::finish_validation(&db, "admin", r.id, r.generation, Ok(()))
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO pending_changes(state,source,payload,base_configured_revision)
        VALUES('pending','plc_connections.update','{\"id\":901}',0)",
    )
    .execute(&db)
    .await
    .unwrap();
    assert_eq!(
        activate(&db, "admin", r.id, validated.generation)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    sqlx::query("DELETE FROM pending_changes")
        .execute(&db)
        .await
        .unwrap();
    let change =
        || sqlx::query("UPDATE plc_connections SET name='changed' WHERE id=901").execute(&db);
    change().await.unwrap();
    assert_eq!(
        store::finish_validation(&db, "admin", r.id, validated.generation, Ok(()))
            .await
            .unwrap_err(),
        Error::Precondition
    );
    let draft = get(&db, r.id).await.unwrap();
    assert!(!draft.validated);
    let active = publish(&db, draft).await;
    assert!(change().await.is_err());
    assert!(sqlx::query("INSERT INTO plc_connection_secrets(ref,connection_id,key,scheme,blob) VALUES('0123456789abcdef0123456789abcdef',901,'password','plain-v1',X'00')").execute(&db).await.is_err());
    disable(&db, "admin", r.id, active.generation)
        .await
        .unwrap();
    assert!(sqlx::query("DELETE FROM plc_connections WHERE id=901")
        .execute(&db)
        .await
        .is_err());
    change().await.unwrap();
}

#[tokio::test]
async fn command_reservation_excludes_other_uses_in_both_directions() {
    let db = pool().await;
    let sink = || {
        sqlx::query("INSERT INTO hub_sink_groups(name,db_connection_id,mode,interval_ms,table_name) VALUES('sink',901,'interval',1000,'test')").execute(&db)
    };
    sink().await.unwrap();
    assert_eq!(
        create(&db, "admin", command()).await.unwrap_err(),
        Error::Conflict
    );
    sqlx::query("DELETE FROM hub_sink_groups")
        .execute(&db)
        .await
        .unwrap();
    let r = create(&db, "admin", command()).await.unwrap();
    delete(&db, "admin", r.id, r.generation).await.unwrap();
    assert!(sink().await.is_err());
    assert!(check_other_use(&db, std::iter::once(901)).await.is_err());
    assert_eq!(
        create(&db, "admin", dataset()).await.unwrap_err(),
        Error::Conflict
    );
    sqlx::query("DELETE FROM plc_connections WHERE id=901")
        .execute(&db)
        .await
        .unwrap();
    assert!(command_connections(&db).await.unwrap().is_empty());
}

#[tokio::test]
async fn failed_audit_rolls_back_resource_key_and_reservation() {
    let db = pool().await;
    let r = publish(&db, create(&db, "admin", dataset()).await.unwrap()).await;
    sqlx::query("CREATE TRIGGER stop_audit BEFORE INSERT ON hub_db_audit BEGIN SELECT RAISE(ABORT,'full'); END").execute(&db).await.unwrap();
    assert!(matches!(
        issue(&db, "admin", grant(&r, "schema")).await,
        Err(Error::Storage)
    ));
    assert!(list_keys(&db).await.unwrap().is_empty());
    assert_eq!(
        disable(&db, "admin", r.id, r.generation).await.unwrap_err(),
        Error::Storage
    );
    assert_eq!(
        get(&db, r.id).await.unwrap().contract_version,
        r.contract_version
    );
}
