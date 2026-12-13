//! 収集グループの経路別の公開設定（hub-access-simplification-design.md §5）。
//! 管理画面は従来どおり全タグを見る。REST・WebSocket・gRPC・MCP・OPC UA に適用する。

use super::{CollectorManager, TagEntry, TagMap};
use crate::audit::{record_on_sqlite, AuditActor, AuditEntry};
use banto_core::BantoError;
use banto_storage::storage_error;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// REST は WebSocket と共通。MQTT は発行側。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "TEXT", rename_all = "lowercase")]
pub enum Route {
    Opcua,
    Rest,
    Grpc,
    Mcp,
    Mqtt,
}

/// 空の集合は全経路公開。グループそのものが DB から消えた場合は、
/// 適用失敗で catalog が削除前に戻っても、削除済みのタグを再公開しない。
pub(super) type Stops = HashMap<i64, HashSet<Route>>;

pub(super) async fn load(pool: &sqlx::SqlitePool) -> Result<Stops, BantoError> {
    let rows = sqlx::query_as::<_, (i64, Option<Route>)>(
        "SELECT g.id, p.route FROM collection_groups g
         LEFT JOIN hub_group_publication p ON p.group_id = g.id",
    )
    .fetch_all(pool)
    .await
    .map_err(banto_storage::storage_error)?;
    let mut stops = Stops::new();
    for (id, route) in rows {
        stops.entry(id).or_default().extend(route);
    }
    Ok(stops)
}

/// catalog の実体は共有し、購読の tick ごとに絞り込んだ全件を複製しない。
#[derive(Clone, Debug)]
pub(super) struct Visibility {
    stops: Arc<Stops>,
    route: Route,
}

impl TagMap {
    pub(super) fn project(&self, stops: &Arc<Stops>, route: Option<Route>) -> Self {
        Self {
            data: self.data.clone(),
            visibility: route.map(|route| Visibility {
                stops: stops.clone(),
                route,
            }),
        }
    }

    pub(crate) fn publication_route(&self) -> Option<Route> {
        self.visibility.as_ref().map(|v| v.route)
    }

    pub(crate) fn group_visible(&self, id: i64) -> bool {
        self.visibility.as_ref().is_none_or(|v| {
            v.stops
                .get(&id)
                .is_some_and(|routes| !routes.contains(&v.route))
        })
    }

    /// 内部の計算・シミュレーション判定は非公開の入力も使う。
    pub(crate) fn computation_input(&self, name: &str) -> Option<&TagEntry> {
        self.data.by_external.get(name)
    }

    /// 非公開と存在しないタグは応答で区別せず、拒否の監査だけで区別する。
    pub(crate) fn hidden_tag_id(&self, name: &str) -> Option<i64> {
        self.data
            .by_external
            .get(name)
            .filter(|t| !self.group_visible(t.ids.1))
            .map(|t| t.ids.2)
    }

    pub(crate) fn restricted(&self) -> bool {
        self.visibility.as_ref().is_some_and(|v| {
            v.stops.values().any(|routes| routes.contains(&v.route))
                || self.data.groups.iter().any(|id| !self.group_visible(*id))
        })
    }

    /// キーから逆引きできない過去のイベントは、非公開グループがあれば外に出さない。
    pub(crate) fn event_visible(&self, key: Option<&str>) -> bool {
        key.is_none_or(|key| {
            key.strip_prefix("tag:")
                .and_then(|id| id.parse::<i64>().ok())
                .and_then(|id| self.data.group_by_tag.get(&id))
                .is_some_and(|id| self.group_visible(*id))
        })
    }
}

/// 取得時点の catalog・公開設定とその版をひと組で保持する。
#[derive(Clone)]
pub struct Published {
    map: TagMap,
    revision: u64,
}

impl Published {
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn as_map(&self) -> &TagMap {
        &self.map
    }

    pub fn get(&self, name: &str) -> Option<&TagEntry> {
        self.map.get(name)
    }

    pub fn iter(&self) -> impl Iterator<Item = &TagEntry> {
        self.map.iter()
    }
}

impl CollectorManager {
    pub fn published(&self, route: Route) -> Published {
        self.project_catalog(Some(route))
    }

    pub(crate) fn rest_catalog(&self, api_key: bool) -> Published {
        self.project_catalog(api_key.then_some(Route::Rest))
    }

    /// MQTT の catalog と削除待ちを同じ切替点から読む。送信待ちはロック外で行う。
    pub(crate) async fn lock_publication_update(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.rebuild_lock.lock().await
    }

    /// MQTT の送信キューへ入れるとき、確認に用いた公開範囲がまだ現行か確かめる。
    pub(crate) fn if_publication_current<T>(
        &self,
        revision: u64,
        enqueue: impl FnOnce() -> T,
    ) -> Option<T> {
        let inner = self.inner.lock().expect("hub state lock poisoned");
        (inner.revision == revision).then(enqueue)
    }

    fn project_catalog(&self, route: Option<Route>) -> Published {
        let inner = self.inner.lock().expect("hub state lock poisoned");
        Published {
            map: inner.map.project(&inner.publication, route),
            revision: inner.revision,
        }
    }
}

/// PUT は全経路を指定する。省略や未知の経路を意図せず公開として扱わない。
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    opcua: bool,
    rest: bool,
    grpc: bool,
    mcp: bool,
    mqtt: bool,
}

impl Settings {
    // 読み取りを含めた経路全体への適用状況。
    pub(crate) const FILTERS_APPLIED: Self = Self {
        opcua: true,
        rest: true,
        grpc: true,
        mcp: true,
        mqtt: true,
    };

    fn from_stops(stops: &HashSet<Route>) -> Self {
        Self {
            opcua: !stops.contains(&Route::Opcua),
            rest: !stops.contains(&Route::Rest),
            grpc: !stops.contains(&Route::Grpc),
            mcp: !stops.contains(&Route::Mcp),
            mqtt: !stops.contains(&Route::Mqtt),
        }
    }

    fn routes(self) -> [(Route, bool); 5] {
        [
            (Route::Opcua, self.opcua),
            (Route::Rest, self.rest),
            (Route::Grpc, self.grpc),
            (Route::Mcp, self.mcp),
            (Route::Mqtt, self.mqtt),
        ]
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GroupPublication {
    group_id: i64,
    configured: Settings,
    tag_count: i64,
    writable_tag_count: i64,
    mqtt_retained_deletion_count: i64,
    mqtt_retained_unavailable_count: i64,
}

async fn read_group(
    conn: &mut sqlx::SqliteConnection,
    id: i64,
) -> Result<(GroupPublication, HashSet<Route>), BantoError> {
    let (tag_count, writable_tag_count) = sqlx::query_as::<_, (i64, i64)>(
        "SELECT COUNT(t.id), COUNT(CASE WHEN t.writable = 1 THEN t.id END)
         FROM collection_groups g LEFT JOIN tags t ON t.collection_group_id = g.id
         WHERE g.id = ? GROUP BY g.id",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(storage_error)?
    .ok_or_else(|| BantoError::NotFound {
        resource: "collection_groups".into(),
        id: id.to_string(),
    })?;
    let stops: HashSet<Route> =
        sqlx::query_scalar("SELECT route FROM hub_group_publication WHERE group_id = ?")
            .bind(id)
            .fetch_all(&mut *conn)
            .await
            .map_err(storage_error)?
            .into_iter()
            .collect();
    let (mqtt_retained_deletion_count, mqtt_retained_unavailable_count) =
        crate::mqtt::retained::group_counts(conn, id).await?;
    Ok((
        GroupPublication {
            group_id: id,
            configured: Settings::from_stops(&stops),
            tag_count,
            writable_tag_count,
            mqtt_retained_deletion_count,
            mqtt_retained_unavailable_count,
        },
        stops,
    ))
}

impl CollectorManager {
    pub(crate) async fn group_publication(&self, id: i64) -> Result<GroupPublication, BantoError> {
        let mut tx = self.pool.begin().await.map_err(storage_error)?;
        let (result, _) = read_group(&mut tx, id).await?;
        tx.commit().await.map_err(storage_error)?;
        Ok(result)
    }

    /// 保存と監査を一緒に確定し、その直後（await なし）に見え方を差し替える。
    /// 呼び手は切断されても処理が続くように DetachedTasks で実行する。
    pub(crate) async fn replace_group_publication(
        &self,
        id: i64,
        requested: Settings,
        actor: &AuditActor,
    ) -> Result<(GroupPublication, bool), BantoError> {
        // catalog の再読込と差し替えの順を揃える。グループ削除との競合は
        // DB の書き手を確保してから存在を確かめ、削除側のトリガーと直列化する。
        let _guard = self.rebuild_lock.lock().await;
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(storage_error)?;
        let (mut result, mut stops) = read_group(&mut tx, id).await?;
        let mut changed = Vec::new();
        for (route, publish) in requested.routes() {
            if publish && stops.remove(&route) {
                sqlx::query("DELETE FROM hub_group_publication WHERE group_id = ? AND route = ?")
                    .bind(id)
                    .bind(route)
                    .execute(&mut *tx)
                    .await
                    .map_err(storage_error)?;
            } else if !publish && stops.insert(route) {
                sqlx::query("INSERT INTO hub_group_publication(group_id, route) VALUES(?, ?)")
                    .bind(id)
                    .bind(route)
                    .execute(&mut *tx)
                    .await
                    .map_err(storage_error)?;
            } else {
                continue;
            }
            changed.push(route);
        }
        if changed.is_empty() {
            tx.commit().await.map_err(storage_error)?;
            return Ok((result, false));
        }

        let (new_publication, mqtt_catalog) = {
            let inner = self.inner.lock().expect("hub state lock poisoned");
            let mut updated = inner.publication.clone();
            Arc::make_mut(&mut updated).insert(id, stops);
            let mqtt_catalog = changed
                .contains(&Route::Mqtt)
                .then(|| inner.map.project(&updated, Some(Route::Mqtt)));
            (updated, mqtt_catalog)
        };
        if let Some(catalog) = mqtt_catalog {
            crate::mqtt::retained::reconcile(&mut tx, &catalog).await?;
            if requested.mqtt {
                crate::mqtt::retained::cancel_republished(&mut tx, &catalog, id).await?;
            }
            (
                result.mqtt_retained_deletion_count,
                result.mqtt_retained_unavailable_count,
            ) = crate::mqtt::retained::group_counts(&mut tx, id).await?;
        }

        let detail = serde_json::json!({
            "changedRoutes": changed, "before": result.configured, "after": requested,
            "tagCount": result.tag_count, "writableTagCount": result.writable_tag_count,
        });
        record_on_sqlite(
            &mut tx,
            &AuditEntry::by(
                Some(actor),
                "rest",
                "update",
                "group_publication",
                Some(&id.to_string()),
                Some(detail),
                "ok",
            ),
        )
        .await?;
        tx.commit().await.map_err(storage_error)?;

        let revision = {
            let mut inner = self.inner.lock().expect("hub state lock poisoned");
            // broker は inner を取らない。設定を差し替えるより先に、該当する経路の
            // 待機中の API キー書き込み（生存信号を含む）を旧世代にする。
            for route in changed {
                if let Some(epoch) = self.dispatch_epochs.get(&route) {
                    epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            }
            inner.publication = new_publication;
            inner.revision += 1;
            inner.revision
        };
        self.revision_tx.send_replace(revision);
        result.configured = requested;
        Ok((result, true))
    }
}
