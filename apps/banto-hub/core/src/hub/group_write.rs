//! 収集グループの書込みの許可（`collection_groups.writable`）の切り替え
//! （docs/simple-tag-setup-design.md §4.2・§4.5）。
//!
//! 経路ごとの公開（`super::publication`）と同じ形: 反映待ちを通さず、収集も止めず、
//! DB の確定に続けて（await なしで）稼働中の catalog を差し替える。成功を返したときには、
//! どの書込みの関門も新しい値を使っている。
//!
//! - **差し替えるのは書込みの可否だけ**。registry を読み直して catalog 全体を作り直すと、
//!   このグループと関係の無い設定の誤りで「止める」操作まで失敗する。可否は
//!   `crate::write_permission` の答えをそのまま写す。DB にあって catalog にまだ無いタグや、
//!   番地などが食い違うタグは、書込みの側の照合（`WriteSet::matches_catalog`）が断る。
//! - **待機中の書込みは送らない**。外の経路の世代と、管理画面用の世代
//!   （`write_permission_epoch`）を進めるので、受け付け済みでも broker が送る直前に断る
//!   （まとめ書きは接続ごとのジョブの前、順番書きは 1 件ごと）。同じ経路のほかのグループの
//!   待機中の書込みも 409 になり、やり直しになる（公開の変更と同じ）。
//! - **確定したかどうか分からない失敗では止めたままにする**。確定（commit）が失敗を返しても
//!   DB には残っていることがある。このときはグループを `held_groups` に入れて全部のタグを
//!   書けなくし、失敗を返す。ほかの設定の反映で catalog が作り直されても、ここで外した
//!   可否は戻らない（`Inner::apply_held_groups`）。**解けるのは、同じ口でもう一度許可を
//!   決めて成功したとき**（DB と同じ値への PUT でもよい）と、Hub を起動し直したとき
//!   （DB の値で始まる）。GET の `applied` が偽なら、この状態か反映の途中。

use super::publication::{Route, Settings};
use super::CollectorManager;
use crate::audit::{record_on_sqlite, AuditActor, AuditEntry};
use crate::write_permission::effective_writable;
use banto_collect::RegistrySnapshot;
use banto_core::{BantoError, FieldError};
use banto_storage::storage_error;
use banto_tags::{CollectionGroup, PlcConnection, Tag};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// 書込みを受ける外の経路。OPC UA と MQTT は読取りだけ。
const WRITE_ROUTES: [Route; 3] = [Route::Rest, Route::Grpc, Route::Mcp];

/// 切り替えで可否が変わるタグ。
#[derive(Clone, Debug, Serialize)]
pub(crate) struct SwitchedTag {
    id: i64,
    name: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GroupWritePermission {
    group_id: i64,
    /// DB の今の許可。
    writable: bool,
    /// 稼働中の関門が DB と同じ可否を使っているか（モジュールの doc）。
    applied: bool,
    tag_count: usize,
    /// 切り替えると書けるようになる（今が許可なら、書けなくなる）タグ。
    switched_tags: Vec<SwitchedTag>,
    /// 生存信号のタグの名前。1 つでもあれば許可を外せない。
    heartbeat_tags: Vec<String>,
    /// このグループを公開している、書込みを受ける経路。
    write_routes: Vec<Route>,
    /// 確認した内容の値。PUT の `x-banto-expected-write-permission` に渡す。
    confirmation: String,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    writable: bool,
}

#[derive(Debug)]
pub(crate) enum SwitchError {
    /// 何も変えずに断った（または確定の前に失敗した）。
    Banto(BantoError),
    /// 確定の結果が分からない。グループの書込みは止めた。
    NotApplied,
}

impl From<BantoError> for SwitchError {
    fn from(err: BantoError) -> Self {
        Self::Banto(err)
    }
}

/// 1 つのタグの、今の許可での可否と、切り替えた後の可否。
struct Row {
    tag: SwitchedTag,
    now: bool,
    switched: bool,
}

/// 1 つの取引で読んだグループの内容。
struct State {
    group_id: i64,
    writable: bool,
    rows: Vec<Row>,
    heartbeats: Vec<String>,
    stops: Vec<Route>,
}

impl State {
    async fn read(
        conn: &mut sqlx::SqliteConnection,
        registry: &banto_driver_api::DriverRegistry,
        id: i64,
    ) -> Result<Self, BantoError> {
        let group: CollectionGroup = sqlx::query_as("SELECT * FROM collection_groups WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(storage_error)?
            .ok_or_else(|| BantoError::NotFound {
                resource: "collection_groups".into(),
                id: id.to_string(),
            })?;
        let owner: PlcConnection = sqlx::query_as("SELECT * FROM plc_connections WHERE id = ?")
            .bind(group.plc_connection_id)
            .fetch_one(&mut *conn)
            .await
            .map_err(storage_error)?;
        let tags: Vec<Tag> =
            sqlx::query_as("SELECT * FROM tags WHERE collection_group_id = ? ORDER BY id")
                .bind(id)
                .fetch_all(&mut *conn)
                .await
                .map_err(storage_error)?;
        let mut stops: HashSet<Route> =
            sqlx::query_scalar("SELECT route FROM hub_group_publication WHERE group_id = ?")
                .bind(id)
                .fetch_all(&mut *conn)
                .await
                .map_err(storage_error)?
                .into_iter()
                .collect();
        let opposite = CollectionGroup {
            writable: !group.writable,
            ..group.clone()
        };
        let mut heartbeats = Vec::new();
        let rows = tags
            .into_iter()
            .map(|tag| {
                if tag.write_kind == banto_tags::WRITE_KIND_HEARTBEAT {
                    heartbeats.push(tag.name.clone());
                }
                Row {
                    // 許可の無い側は番地を解釈しないので、1 つのタグの解釈は 1 回。
                    now: effective_writable(registry, &owner, &group, &tag),
                    switched: effective_writable(registry, &owner, &opposite, &tag),
                    tag: SwitchedTag {
                        id: tag.id,
                        name: tag.name,
                    },
                }
            })
            .collect();
        Ok(Self {
            group_id: id,
            writable: group.writable,
            rows,
            heartbeats,
            stops: [
                Route::Opcua,
                Route::Rest,
                Route::Grpc,
                Route::Mcp,
                Route::Mqtt,
            ]
            .into_iter()
            .filter(|route| stops.remove(route))
            .collect(),
        })
    }

    fn switch(&mut self) {
        self.writable = !self.writable;
        for row in &mut self.rows {
            std::mem::swap(&mut row.now, &mut row.switched);
        }
    }

    fn writable_tags(&self) -> HashSet<i64> {
        self.rows
            .iter()
            .filter(|row| row.now)
            .map(|row| row.tag.id)
            .collect()
    }

    /// 対象のタグの ID・切り替えの前後の可否・グループの許可・公開の設定から作る値。
    /// 件数では、同じ数の別のタグに入れ替わっても気づけない。
    fn confirmation(&self) -> String {
        let tags: Vec<_> = self
            .rows
            .iter()
            .map(|row| (row.tag.id, row.now, row.switched))
            .collect();
        let bytes = serde_json::to_vec(&(self.group_id, self.writable, &self.stops, tags))
            .expect("ids, flags and routes serialize");
        hex::encode(Sha256::digest(bytes))
    }

    fn view(&self, applied: bool) -> GroupWritePermission {
        GroupWritePermission {
            group_id: self.group_id,
            writable: self.writable,
            applied,
            tag_count: self.rows.len(),
            switched_tags: self
                .rows
                .iter()
                .filter(|row| row.now != row.switched)
                .map(|row| row.tag.clone())
                .collect(),
            heartbeat_tags: self.heartbeats.clone(),
            write_routes: WRITE_ROUTES
                .into_iter()
                .filter(|route| !self.stops.contains(route))
                .collect(),
            confirmation: self.confirmation(),
        }
    }
}

/// `snapshot` のグループの許可を、DB の今の値にしたもの。DB から消えたグループは不可。
/// 呼び手は `rebuild_lock` を握っている。
pub(super) async fn with_current_permissions<'a>(
    pool: &sqlx::SqlitePool,
    snapshot: &'a RegistrySnapshot,
) -> Result<Cow<'a, RegistrySnapshot>, sqlx::Error> {
    let current: HashMap<i64, bool> =
        sqlx::query_as::<_, (i64, bool)>("SELECT id, writable FROM collection_groups")
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect();
    let now = |group: &CollectionGroup| current.get(&group.id).copied().unwrap_or(false);
    if snapshot.groups.iter().all(|g| g.writable == now(g)) {
        return Ok(Cow::Borrowed(snapshot));
    }
    let mut snapshot = snapshot.clone();
    for group in &mut snapshot.groups {
        group.writable = now(group);
    }
    Ok(Cow::Owned(snapshot))
}

impl super::TagMap {
    /// このグループの可否だけを差し替えた catalog。
    fn with_group_writable(&self, group: i64, writable: &HashSet<i64>) -> Self {
        let mut data = (*self.data).clone();
        for entry in data.by_external.values_mut() {
            if entry.ids.1 == group {
                entry.writable = writable.contains(&entry.ids.2);
            }
        }
        Self {
            data: Arc::new(data),
            visibility: self.visibility.clone(),
        }
    }

    /// catalog にあるこのグループのタグの可否が `writable` と同じか。
    fn group_writable_is(&self, group: i64, writable: &HashSet<i64>) -> bool {
        self.data
            .by_external
            .values()
            .filter(|entry| entry.ids.1 == group)
            .all(|entry| entry.writable == writable.contains(&entry.ids.2))
    }
}

impl super::Inner {
    /// 作り直した catalog でも、止めたままのグループは書けないままにする。タグが無くて
    /// catalog に出ないグループも忘れない（タグを移して戻しただけで解けないように。グループの
    /// ID は使い回されない）。
    pub(super) fn apply_held_groups(&mut self) {
        for &group in &self.held_groups {
            self.map = Arc::new(self.map.with_group_writable(group, &HashSet::new()));
        }
    }
}

impl CollectorManager {
    fn write_permission_applied(&self, state: &State) -> bool {
        let inner = self.inner.lock().expect("hub state lock poisoned");
        !inner.held_groups.contains(&state.group_id)
            && inner
                .map
                .group_writable_is(state.group_id, &state.writable_tags())
    }

    /// 書込みの可否を差し替え、待機中の書込みを古い世代にする。`rebuild_lock` を握って呼ぶ。
    fn publish_write_permission(&self, group: i64, writable: &HashSet<i64>, hold: bool) {
        // catalog を替えるのは rebuild_lock の持ち主だけなので、写しは inner の外で作れる。
        let map = Arc::new(self.tag_map().with_group_writable(group, writable));
        let revision = {
            let mut inner = self.inner.lock().expect("hub state lock poisoned");
            // 生存信号の履歴の世代（`write_target_epoch`）は進めない（公開の変更と同じ）。
            for epoch in self
                .dispatch_epochs
                .values()
                .chain([&self.write_permission_epoch])
            {
                epoch.fetch_add(1, Ordering::SeqCst);
            }
            if hold {
                inner.held_groups.insert(group);
            } else {
                inner.held_groups.remove(&group);
            }
            inner.map = map;
            inner.revision += 1;
            inner.revision
        };
        self.revision_tx.send_replace(revision);
    }

    pub(crate) async fn group_write_permission(
        &self,
        id: i64,
    ) -> Result<GroupWritePermission, BantoError> {
        let mut tx = self.pool.begin().await.map_err(storage_error)?;
        let state = State::read(&mut tx, self.registry(), id).await?;
        tx.commit().await.map_err(storage_error)?;
        Ok(state.view(self.write_permission_applied(&state)))
    }

    /// 許可を `request` にする。`expected` は確認のときの [`GroupWritePermission`] の
    /// `confirmation`。戻り値の 2 つ目は、DB か稼働中の可否を変えたか。
    /// 呼び手は切断されても処理が続くように DetachedTasks で実行する。
    pub(crate) async fn replace_group_write_permission(
        &self,
        id: i64,
        request: Request,
        expected: &str,
        actor: &AuditActor,
    ) -> Result<(GroupWritePermission, bool), SwitchError> {
        let _guard = self.rebuild_lock.lock().await;
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(storage_error)?;
        let mut state = State::read(&mut tx, self.registry(), id).await?;
        if state.confirmation() != expected {
            return Err(BantoError::Conflict {
                message: "書込みの許可か、対象のタグ・公開の設定が変わりました。最新の内容を確認してからやり直してください。".into(),
                current: None,
            }
            .into());
        }
        if state.writable == request.writable {
            // DB はもう同じ値。止めたままのグループなら、ここで DB の値に戻す。
            tx.commit().await.map_err(storage_error)?;
            let stale = !self.write_permission_applied(&state);
            if stale {
                self.publish_write_permission(id, &state.writable_tags(), false);
            }
            return Ok((state.view(true), stale));
        }
        if !request.writable && !state.heartbeats.is_empty() {
            return Err(BantoError::Validation {
                field_errors: vec![FieldError {
                    field: "writable".into(),
                    message: format!(
                        "生存信号のタグ（{}）があるため、書込みの許可を外せません。書込みが止まると、PLC が Hub の異常と判断します。先に生存信号のタグを別のグループへ移すか、生存信号の設定を外してください。",
                        state.heartbeats.join("、")
                    ),
                }],
            }
            .into());
        }

        sqlx::query("UPDATE collection_groups SET writable = ? WHERE id = ?")
            .bind(request.writable)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(storage_error)?;
        let before = state.writable_tags().len();
        state.switch();
        let detail = serde_json::json!({
            "before": { "writable": !request.writable, "writableTagCount": before },
            "after": { "writable": request.writable, "writableTagCount": state.writable_tags().len() },
            "publication": Settings::from_stops(&state.stops.iter().copied().collect()),
        });
        record_on_sqlite(
            &mut tx,
            &AuditEntry::by(
                Some(actor),
                "rest",
                "update",
                "group_write_permission",
                Some(&id.to_string()),
                Some(detail),
                "ok",
            ),
        )
        .await?;
        let committed = tx.commit().await;
        #[cfg(test)]
        let committed = self.take_injected_permission_failure(committed);
        if let Err(err) = committed {
            self.publish_write_permission(id, &HashSet::new(), true);
            let message = format!(
                "グループ {id} の書込みの許可を確定できませんでした。このグループの書込みを止めています: {err}"
            );
            self.diag_log.err_line(&format!("banto-hub: {message}"));
            self.set_last_error(message);
            return Err(SwitchError::NotApplied);
        }
        self.publish_write_permission(id, &state.writable_tags(), false);
        Ok((state.view(true), true))
    }

    /// 今の内容を確認して、許可を `writable` にする（試験だけ）。
    #[cfg(test)]
    pub(crate) async fn set_group_write_for_test(
        &self,
        id: i64,
        writable: bool,
    ) -> Result<(GroupWritePermission, bool), SwitchError> {
        let shown = self.group_write_permission(id).await?;
        self.replace_group_write_permission(
            id,
            Request { writable },
            &shown.confirmation,
            &AuditActor::account("testadmin", 1, None, "admin"),
        )
        .await
    }

    /// 次の許可の切り替えを、DB の確定の後で失敗させる（試験だけ）。
    #[cfg(test)]
    pub(crate) fn fail_next_permission_for_test(&self) {
        self.fail_next_permission.store(true, Ordering::SeqCst);
    }

    #[cfg(test)]
    fn take_injected_permission_failure(
        &self,
        committed: Result<(), sqlx::Error>,
    ) -> Result<(), sqlx::Error> {
        if self.fail_next_permission.swap(false, Ordering::SeqCst) {
            return Err(sqlx::Error::PoolTimedOut);
        }
        committed
    }
}
