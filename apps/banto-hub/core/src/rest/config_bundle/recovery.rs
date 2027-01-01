//! #1584 保存の確定後に停止排他を保持したまま保存版全体を再検査する。
//! 反映完了の記録に失敗した場合も、永続行と外部利用の停止を残す。
use super::*;
use crate::config_bundle::Checked;
use crate::rest::{CollectionStatusResponse, RegistrySnapshot};
use sqlx::SqliteConnection;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Correction {
    pub(super) expected_saved_revision: String,
    pub(super) reason: String,
    pub(super) configuration: serde_json::Value,
}

/// 是正の前の保全に入れる設定。宣言で扱う項目と、宣言には無い「以前の設定で読み取り専用」の印。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Archived<'a> {
    #[serde(flatten)]
    saved: &'a Bundle,
    read_only_marks: Vec<diff::ReadOnlyTag>,
}

impl Correction {
    pub(super) fn decode(body: &[u8]) -> Result<Self, ApiError> {
        let bad = || {
            invalid(FieldError {
                field: "$".into(),
                message:
                    "保存版、秘密を含まない是正理由（1～512 文字）、修正後の宣言を指定してください"
                        .into(),
            })
        };
        let Checked(value) = serde_json::from_slice(body).map_err(|_| bad())?;
        if !value.is_object() {
            return Err(bad());
        }
        let c: Self = serde_json::from_value(value).map_err(|_| bad())?;
        if c.expected_saved_revision.trim().is_empty()
            || c.reason.trim().is_empty()
            || c.reason.chars().count() > 512
            || c.reason.chars().any(char::is_control)
        {
            return Err(bad());
        }
        Ok(c)
    }

    pub(super) async fn archive(
        &self,
        conn: &mut SqliteConnection,
        before: &snapshot::Snapshot,
    ) -> Result<(), ApiError> {
        // スナップショットは許可項目だけの投影。秘密表や生の settings は保存しない。
        let saved = serde_json::to_string(&Archived {
            saved: &before.saved,
            read_only_marks: diff::read_only_marks(before),
        })
        .map_err(|_| unavailable())?;
        // 是正で行が消えても ID と外部名を突き合わせられるように親名も残す。
        let result = sqlx::query(
            "WITH names(kind,id,connection,grp,name) AS (
                SELECT 'connection',id,'','',name FROM plc_connections
                UNION ALL SELECT 'group',g.id,c.name,'',g.name
                  FROM collection_groups g JOIN plc_connections c ON c.id=g.plc_connection_id
                UNION ALL SELECT 'tag',t.id,c.name,g.name,t.name
                  FROM tags t JOIN collection_groups g ON g.id=t.collection_group_id
                  JOIN plc_connections c ON c.id=g.plc_connection_id
                UNION ALL SELECT 'wordBlock',b.id,c.name,'',b.name
                  FROM hub_word_blocks b JOIN plc_connections c ON c.id=b.connection_id
            )
            INSERT INTO hub_config_bundle_backups
            (bundle,revision,applied_revision,saved_at,declaration,configuration,owners,reason)
            SELECT bundle,revision,applied_revision,saved_at,declaration,?,
            (SELECT json_group_array(json_object(
                'kind',o.kind,'id',o.resource_id,'bundle',o.bundle,'hash',o.definition_hash,
                'connection',n.connection,'group',n.grp,'name',n.name))
             FROM hub_config_bundle_owners o LEFT JOIN names n
             ON n.kind=o.kind AND n.id=o.resource_id),?
            FROM hub_config_bundle_pending WHERE revision=?",
        )
        .bind(saved)
        .bind(&self.reason)
        .bind(&self.expected_saved_revision)
        .execute(&mut *conn)
        .await
        .map_err(|_| unavailable())?;
        if result.rows_affected() != 1 {
            return Err(unavailable());
        }
        // 同一取引内だけ変更を許可する。後続の保存・監査が失敗すれば元に戻る。
        Pending::clear(conn, &self.expected_saved_revision).await
    }
}

#[derive(sqlx::FromRow)]
pub(super) struct Pending {
    bundle: String,
    revision: String,
    pub(super) applied_revision: Option<String>,
}

impl Pending {
    pub(super) async fn read(conn: &mut SqliteConnection) -> Result<Option<Self>, ApiError> {
        sqlx::query_as(
            "SELECT bundle,revision,applied_revision FROM hub_config_bundle_pending WHERE id=1",
        )
        .fetch_optional(conn)
        .await
        .map_err(|_| unavailable())
    }
    pub(super) async fn insert(
        conn: &mut SqliteConnection,
        desired: &Bundle,
        revision: &str,
        applied: Option<&str>,
    ) -> Result<(), ApiError> {
        let declaration = serde_json::to_string(desired).map_err(|_| unavailable())?;
        let result = sqlx::query(
            "INSERT INTO hub_config_bundle_pending(id,hub_version,bundle,revision,applied_revision,declaration)
            VALUES (1,?,?,?,?,?)",
        )
        .bind(env!("CARGO_PKG_VERSION"))
        .bind(&desired.bundle)
        .bind(revision)
        .bind(applied)
        .bind(declaration)
        .execute(conn)
        .await
        .map_err(|_| unavailable())?;
        if result.rows_affected() != 1 {
            return Err(unavailable());
        }
        Ok(())
    }
    async fn clear(conn: &mut SqliteConnection, revision: &str) -> Result<(), ApiError> {
        let result = sqlx::query("DELETE FROM hub_config_bundle_pending WHERE revision=?")
            .bind(revision)
            .execute(conn)
            .await
            .map_err(|_| unavailable())?;
        if result.rows_affected() != 1 {
            return Err(unavailable());
        }
        Ok(())
    }
}

pub(super) enum Reflection {
    Complete,
    AlreadyApplied,
    Refused(StatusCode),
}

impl Admin {
    pub(super) fn check_correction(
        &self,
        correction: Option<&Correction>,
        pending: Option<&Pending>,
        saved: &snapshot::Snapshot,
        desired: &Bundle,
    ) -> Result<(), StatusCode> {
        let Some(c) = correction else { return Ok(()) };
        if c.expected_saved_revision != saved.revision {
            return Err(StatusCode::PRECONDITION_FAILED);
        }
        if self.reflecting.try_lock().is_err()
            || !self.manager.bundle_pending()
            || pending.is_none_or(|p| p.bundle != desired.bundle || p.revision != saved.revision)
        {
            return Err(StatusCode::CONFLICT);
        }
        Ok(())
    }

    /// 呼出側で停止・公開更新・反映の排他を保持する。
    pub(super) async fn reflect(
        &self,
        revision: &str,
        actor: Option<&AuditActor>,
    ) -> Result<Reflection, ApiError> {
        let manager = &self.manager;
        let mut tx = manager
            .pool()
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| unavailable())?;
        let current = snapshot::load(&mut tx, manager.registry())
            .await
            .map_err(|_| unavailable())?;
        let pending = Pending::read(&mut tx).await?;
        if current.revision != revision || pending.as_ref().is_some_and(|p| p.revision != revision)
        {
            return Ok(Reflection::Refused(StatusCode::PRECONDITION_FAILED));
        }
        if current.pending || (pending.is_none() && actor.is_none()) {
            return Ok(Reflection::Refused(StatusCode::CONFLICT));
        }
        if pending.is_none()
            && !manager.bundle_pending()
            && self
                .applied
                .lock()
                .map_err(|_| unavailable())?
                .as_ref()
                .is_some_and(|(r, g)| r == revision && *g == manager.configured_revision())
        {
            return Ok(Reflection::AlreadyApplied);
        }
        let catalog = RegistrySnapshot::load_connection(&mut tx)
            .await
            .map_err(|_| unavailable())?;
        // MQTT の後処理予約は保存時に確定済み。現在の全体に対しても整合を確認する。
        let prepared = manager
            .prepare_bundle_catalog(&mut tx, &catalog, vec![])
            .await
            .map_err(|_| unavailable())?;
        if let Some(actor) = actor {
            record_on_sqlite(
                &mut tx,
                &AuditEntry::by(
                    Some(actor),
                    "rest",
                    "reapply",
                    "collection",
                    Some("1"),
                    Some(json!({"savedRevision":revision})),
                    "ok",
                ),
            )
            .await
            .map_err(|_| unavailable())?;
        }
        // 宣言したグループは、宣言が許可を決め直した。反映待ちが無ければ空。
        let declared: Vec<i64> = sqlx::query_scalar(
            "SELECT g.id FROM hub_config_bundle_pending p, json_each(p.declaration,'$.groups') d
             JOIN plc_connections c ON c.name=json_extract(d.value,'$.connection')
             JOIN collection_groups g ON g.plc_connection_id=c.id
               AND g.name=json_extract(d.value,'$.name')",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(|_| unavailable())?;
        if pending.is_some() {
            Pending::clear(&mut tx, revision).await?;
        }
        // 失敗を返したのに確定していたときは、反映待ちの行だけが消える。再反映は通るが、停止は
        // 解けずに残る（安全側。専用の口で許可を設定し直す）。
        tx.commit().await.map_err(|_| unavailable())?;
        // 停止は確定の後に解く（前に解くと、反映に失敗しても解けたままになる）。ここから
        // `set_bundle_pending(false)` までに、失敗しうる処理と await を入れない。
        manager.release_held_groups(&declared);
        manager.publish_catalog(&catalog, prepared);
        manager.set_bundle_pending(false);
        *self.applied.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((revision.to_owned(), manager.configured_revision()));
        self.controller.refresh_status();
        Ok(Reflection::Complete)
    }

    /// 版指定のない通常の live 再反映は既存経路に委ねる。
    pub(in crate::rest) async fn reapply(
        &self,
        headers: &HeaderMap,
        actor: &AuditActor,
    ) -> Option<Response> {
        let mut values = headers.get_all("x-banto-expected-saved-revision").iter();
        let Some(value) = values.next() else {
            return self
                .manager
                .bundle_pending()
                .then(|| StatusCode::PRECONDITION_REQUIRED.into_response());
        };
        let Ok(revision) = value.to_str() else {
            return Some(StatusCode::PRECONDITION_FAILED.into_response());
        };
        if values.next().is_some() {
            return Some(StatusCode::PRECONDITION_FAILED.into_response());
        }
        let task = self
            .manager
            .detached()
            .spawn(self.clone().recover(revision.to_owned(), actor.clone()));
        let Some(task) = task else {
            return Some(crate::rest::shutting_down_response());
        };
        Some(match task.await {
            Ok(Ok(response)) => response,
            _ => unavailable().into_response(),
        })
    }

    async fn recover(self, revision: String, actor: AuditActor) -> Result<Response, ApiError> {
        let Some(_stop) = self.controller.try_hold_stopped() else {
            return Ok(StatusCode::CONFLICT.into_response());
        };
        if self.controller.is_quitting() {
            return Ok(StatusCode::CONFLICT.into_response());
        }
        let _publication = self.manager.lock_publication_update().await;
        let _reflecting = self.reflecting.lock().await;
        match self.reflect(&revision, Some(&actor)).await? {
            Reflection::Refused(code) => return Ok(code.into_response()),
            Reflection::AlreadyApplied => {}
            Reflection::Complete => {
                let _ = self.events.send(ServerEvent::ResourceChanged {
                    resource: "collection".into(),
                });
            }
        }
        Ok(Json(CollectionStatusResponse::from(self.controller.status())).into_response())
    }
}
