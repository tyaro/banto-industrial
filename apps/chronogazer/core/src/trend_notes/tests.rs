use super::*;
use crate::{revision::is_revision_conflict, test_support::TempDir};
use sqlx::sqlite::SqlitePoolOptions;

async fn setup(dir: &TempDir) -> TrendNoteService {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::raw_sql(
        "CREATE TABLE tags(id INTEGER PRIMARY KEY, name TEXT);
        INSERT INTO tags VALUES (1,'温度'), (2,'流量');
        CREATE TABLE users(id INTEGER PRIMARY KEY,account_uid TEXT);
        INSERT INTO users VALUES (1,'first'),(2,'second'),(3,'third');",
    )
    .execute(&pool)
    .await
    .unwrap();
    let store = EventStore::open(
        &banto_tstore::DataPlace::Path(dir.path().to_path_buf()),
        Arc::new(banto_tstore::SystemClock),
        "test",
    )
    .await
    .unwrap();
    TrendNoteService {
        pool,
        store: Some(Arc::new(store)),
    }
}

fn account(user_id: i64) -> FreeTrendActor {
    FreeTrendActor::Account {
        user_id,
        username: "viewer".into(),
        role: Role::Viewer,
    }
}
fn request(n: usize) -> String {
    format!("eca61677-d47b-43a4-a405-{n:012x}")
}
fn create() -> NoteCreate {
    NoteCreate {
        request_id: request(1),
        tag_id: 1,
        time_ms: 111,
        end_ms: Some(222),
        value: Some(12.5),
        text: " 元の記録 ".into(),
    }
}
fn query() -> NoteQuery {
    NoteQuery {
        from_ms: 222,
        to_ms: 222,
        tag_ids: vec![1],
        include_voided: false,
    }
}
#[tokio::test]
async fn only_owner_or_editor_can_change_and_retries_preserve_history() {
    let dir = TempDir::new();
    let s = setup(&dir).await;
    let user = account(1);
    let public = FreeTrendActor::ReadOnly;
    let editor = FreeTrendActor::Account {
        user_id: 3,
        username: "editor".into(),
        role: Role::Editor,
    };
    let local = FreeTrendActor::LocalDesktop { role: Role::Viewer };
    let note = s.create(&user, &create()).await.unwrap();
    assert!(note.can_edit);
    let id = &note.id;
    assert_eq!(&s.create(&user, &create()).await.unwrap().id, id);
    assert!(is_revision_conflict(
        &s.create(&account(2), &create()).await.unwrap_err()
    ));
    let edit = NoteEdit {
        request_id: request(2),
        base_revision: 1,
        text: "訂正後".into(),
    };
    let cancel = NoteVoid {
        request_id: request(3),
        base_revision: 2,
    };
    for other in [
        &account(2),
        &local,
        &public,
        &FreeTrendActor::from_subject("viewer", "viewer", Some("1")),
    ] {
        assert!(!s.list(other, &query()).await.unwrap().notes[0].can_edit);
        assert!(matches!(
            s.edit(other, id, &edit).await,
            Err(BantoError::Forbidden)
        ));
    }
    assert!(matches!(
        s.create(&public, &create()).await,
        Err(BantoError::Forbidden)
    ));
    assert!(!s.list(&public, &query()).await.unwrap().can_create);
    for _ in 0..2 {
        let revised = s.edit(&editor, id, &edit).await.unwrap();
        assert_eq!(revised.revision, 2);
        assert_eq!(revised.author, "editor");
        assert_eq!(revised.creator.as_deref(), Some("viewer"));
    }
    let listed = s.list(&user, &query()).await.unwrap();
    assert!(listed.notes[0].can_edit);
    assert_eq!(listed.notes[0].creator.as_deref(), Some("viewer"));
    assert_eq!(listed.notes[0].author, "editor");
    let stale = NoteEdit {
        request_id: request(4),
        ..edit
    };
    assert!(is_revision_conflict(
        &s.edit(&user, id, &stale).await.unwrap_err()
    ));
    assert!(matches!(
        s.void(&account(2), id, &cancel).await,
        Err(BantoError::Forbidden)
    ));
    for _ in 0..2 {
        let removed = s.void(&editor, id, &cancel).await.unwrap();
        assert!(removed.voided && !removed.can_edit);
    }
    assert!(s.list(&public, &query()).await.unwrap().notes.is_empty());
    let all = NoteQuery {
        include_voided: true,
        ..query()
    };
    assert_eq!(s.list(&public, &all).await.unwrap().notes[0].revision, 3);
    let h = s.history(&public, id).await.unwrap();
    assert_eq!(h.len(), 3);
    assert_eq!(h[0].text, "元の記録");
    assert_eq!(h[1].text, "訂正後");
    assert_eq!(h[2].author, "editor");
    for n in h {
        assert_eq!(n.creator.as_deref(), Some("viewer"));
        assert_eq!(n.tag_name, "温度");
        assert_eq!(n.value, Some(12.5));
        assert_eq!(n.end_ms, Some(222));
        assert!(!n.can_edit);
        assert!(serde_json::to_value(n).unwrap().get("owner").is_none());
    }
    // 旧形式の初版は記録者が作成者。以降の版の記録者を作成者と推測しない。
    for (revision, expected) in [(1, Some("viewer")), (2, None), (3, None)] {
        let mut legacy = s.version(id, revision).await.unwrap();
        legacy
            .payload
            .as_mut()
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("creator");
        let note = view(legacy, None).unwrap();
        assert_eq!(note.creator.as_deref(), expected);
    }
    s.store().unwrap().close().await.unwrap();
}

#[tokio::test]
async fn local_notes_are_filtered_by_tag_and_overlap_and_isolated_from_store_events() {
    let dir = TempDir::new();
    let s = setup(&dir).await;
    let local = FreeTrendActor::LocalDesktop { role: Role::Viewer };
    s.create(&local, &create()).await.unwrap();
    let point = NoteCreate {
        request_id: request(2),
        tag_id: 2,
        time_ms: 222,
        end_ms: None,
        value: None,
        ..create()
    };
    let note = s.create(&local, &point).await.unwrap();
    let edit = NoteEdit {
        request_id: request(3),
        base_revision: 1,
        text: "訂正".into(),
    };
    s.edit(&local, &note.id, &edit).await.unwrap();
    let q = NoteQuery {
        tag_ids: vec![1, 2, 1],
        ..query()
    };
    let rows = s.list(&local, &q).await.unwrap();
    assert_eq!(rows.notes.len(), 2);
    assert_eq!(rows.notes[0].id, note.id);
    assert_eq!(rows.notes[0].text, "訂正");
    assert_eq!(s.list(&local, &query()).await.unwrap().notes.len(), 1);
    let later = NoteQuery {
        from_ms: 223,
        to_ms: 333,
        ..query()
    };
    assert!(s.list(&local, &later).await.unwrap().notes.is_empty());
    let mut body = EventBody::new(EventCategory::Store, "archive_failed", 222);
    body.internal_detail = Some("private".into());
    let event = NewEvent {
        producer: LOCAL_PRODUCER.into(),
        producer_event_id: "other".into(),
        body,
    };
    let saved = s
        .store()
        .unwrap()
        .append(&[event])
        .await
        .unwrap()
        .pop()
        .unwrap()
        .unwrap();
    assert!(matches!(
        s.history(&local, &saved.event_id).await,
        Err(BantoError::NotFound { .. })
    ));
    assert!(matches!(
        s.edit(&local, &saved.event_id, &edit).await,
        Err(BantoError::NotFound { .. })
    ));
    s.store().unwrap().close().await.unwrap();
}

#[tokio::test]
async fn validate_actor_input_and_range() {
    let dir = TempDir::new();
    let s = setup(&dir).await;
    assert!(matches!(
        s.create(&account(4), &create()).await,
        Err(BantoError::Forbidden)
    ));
    for input in [
        NoteCreate {
            tag_id: 3,
            ..create()
        },
        NoteCreate {
            end_ms: Some(0),
            ..create()
        },
        NoteCreate {
            text: " ".into(),
            ..create()
        },
        NoteCreate {
            text: "あ".repeat(1001),
            ..create()
        },
        NoteCreate {
            value: Some(f64::NAN),
            ..create()
        },
        NoteCreate {
            request_id: "invalid".into(),
            ..create()
        },
    ] {
        assert!(matches!(
            s.create(&account(1), &input).await,
            Err(BantoError::Validation { .. })
        ));
    }
    for q in [
        NoteQuery {
            tag_ids: vec![],
            ..query()
        },
        NoteQuery {
            tag_ids: vec![1; 17],
            ..query()
        },
        NoteQuery {
            from_ms: 223,
            ..query()
        },
    ] {
        assert!(matches!(
            s.list(&account(1), &q).await,
            Err(BantoError::Validation { .. })
        ));
    }
    assert!(serde_json::from_value::<NoteCreate>(
        json!({"tagId":1,"text":"x","timeMs":0,"requestId":request(1),"author":"forged"})
    )
    .is_err());
    let note = s.create(&account(1), &create()).await.unwrap();
    sqlx::query("UPDATE users SET account_uid='replacement' WHERE id=1")
        .execute(&s.pool)
        .await
        .unwrap();
    assert!(!s.list(&account(1), &query()).await.unwrap().notes[0].can_edit);
    assert!(matches!(
        s.void(
            &account(1),
            &note.id,
            &NoteVoid {
                base_revision: 1,
                request_id: request(2)
            }
        )
        .await,
        Err(BantoError::Forbidden)
    ));
    s.store().unwrap().close().await.unwrap();
}
