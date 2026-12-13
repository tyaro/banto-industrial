//! 収集グループの経路別の公開設定（hub-access-simplification-design.md §5）。
//! 管理画面は従来どおり全タグを見る。外部の各経路への適用は段 1b〜1d。

use super::{CollectorManager, TagEntry, TagMap};
use banto_core::BantoError;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// REST は WebSocket と共通。MQTT は発行側。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, sqlx::Type)]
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

/// 取得時点の catalog・公開設定とその版をひと組で保持する。
#[derive(Clone)]
pub struct Published {
    map: Arc<TagMap>,
    stops: Arc<Stops>,
    route: Route,
    revision: u64,
}

impl Published {
    pub fn revision(&self) -> u64 {
        self.revision
    }

    fn visible(&self, tag: &TagEntry) -> bool {
        self.stops
            .get(&tag.ids.1)
            .is_some_and(|routes| !routes.contains(&self.route))
    }

    pub fn get(&self, name: &str) -> Option<&TagEntry> {
        self.map.get(name).filter(|tag| self.visible(tag))
    }

    pub fn iter(&self) -> impl Iterator<Item = &TagEntry> {
        self.map.iter().filter(|tag| self.visible(tag))
    }
}

impl CollectorManager {
    pub fn published(&self, route: Route) -> Published {
        let inner = self.inner.lock().expect("hub state lock poisoned");
        Published {
            map: inner.map.clone(),
            stops: inner.publication.clone(),
            route,
            revision: inner.revision,
        }
    }
}
