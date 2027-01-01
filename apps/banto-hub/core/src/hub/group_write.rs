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
//!   番地などが食い違うタグは、書込みの側の照合（[`SettingRows`]）が断る。
//! - **`applied` は、DB で書けるタグの全部が稼働中の catalog と一致するか**。設定の反映に
//!   失敗すると、catalog だけが前の構成に戻る。このときも許可の変更は受けて保存し（止める
//!   操作を断らないため）、`applied` を偽で返す。関門と同じ照合を使うので、偽のときに断られる
//!   タグは、設定を反映し直すと書ける。書けないタグの食い違いは見ない。接続先（ホストなど）
//!   だけの食い違いは catalog に無いので見えず、broker が送る直前に断る。
//! - **待機中の書込みは送らない**。外の経路の世代と、管理画面用の世代
//!   （`write_permission_epoch`）を進めるので、受け付け済みでも broker が送る直前に断る
//!   （まとめ書きは接続ごとのジョブの前、順番書きは 1 件ごと）。同じ経路のほかのグループの
//!   待機中の書込みも 409 になり、やり直しになる（公開の変更と同じ）。
//! - **確定したかどうか分からない失敗では止めたままにする**。確定（commit）が失敗を返しても
//!   DB には残っていることがある。このときはグループを `held_groups` に入れて全部のタグを
//!   書けなくし、失敗を返す。ほかの設定の反映で catalog が作り直されても、ここで外した
//!   可否は戻らない（`Inner::apply_held_groups`）。**解けるのは、同じ口でもう一度許可を
//!   決めて成功したとき**（DB と同じ値への PUT でもよい。監査に残る）と、Hub を起動し直した
//!   とき（DB の値で始まる）と、そのグループを宣言した一括適用の変更の反映が確定したとき
//!   （宣言が許可を決め直す。`release_held_groups`。反映に失敗した間は解けない）。止める前に読んだ確認の値では解けない。
//!   この間、GET の `held` は真、`applied` は偽。
//!   停止の識別に使う乱数を取れなかったときは、取り直せるまで PUT を断る（[`HoldId`]）。
//!
//! 「以前の設定で読み取り専用」の印（`tags.writable` が 0。§4.4）を外す操作も、同じ確認の値・
//! 同じ反映の道を通る（[`CollectorManager::clear_read_only`]）。印を付ける操作は、この口には無い。
//! 止めたままのグループは、許可を決め直すまで外せない。
//!
//! タグの追加・編集・移動で新しく書けるようになるタグの一覧と確認の値（[`NewlyWritable`]。
//! §4.5）もここで作る。書込みを受ける経路の求め方が同じため。

use super::publication::{self, Route, Settings};
use super::CollectorManager;
use crate::audit::{record_on_sqlite, AuditActor, AuditEntry};
use crate::config_bundle::{ownership::Carry, snapshot::Target};
use crate::write_path::SettingRows;
use crate::write_permission::{blocked_only_by_mark, effective_writable, newly_writable_tags};
use crate::write_target::TAG_EXCLUDED_FIELDS;
use banto_broker::{canonical_json, canonical_json_without};
use banto_collect::RegistrySnapshot;
use banto_core::{BantoError, FieldError};
use banto_storage::storage_error;
use banto_tags::{CollectionGroup, PlcConnection, Tag};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// 書込みを受ける外の経路。OPC UA と MQTT は読取りだけ。
const WRITE_ROUTES: [Route; 3] = [Route::Rest, Route::Grpc, Route::Mcp];

/// 書込みに使える公開中の経路。`stopped` はグループの公開を止めた経路か。
pub(crate) fn write_routes(stopped: impl Fn(&Route) -> bool) -> Vec<Route> {
    WRITE_ROUTES
        .into_iter()
        .filter(|route| !stopped(route))
        .collect()
}

/// 監査に残す、書けるようになるタグの数と、書込みを受ける経路（グループをまたいだ合併）。
/// `groups` はグループごとのタグの数と経路。
pub(crate) fn newly_writable_detail<'a>(
    groups: impl Iterator<Item = (usize, &'a [Route])>,
) -> serde_json::Value {
    let mut count = 0;
    let mut open = HashSet::<Route>::new();
    for (tags, routes) in groups {
        count += tags;
        open.extend(routes);
    }
    serde_json::json!({
        "tagCount": count,
        "writeRoutes": write_routes(|route| !open.contains(route)),
    })
}

/// 変更で新しくほかのアプリから書けるようになるタグと、その確認の値（設計 §4.5）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NewlyWritable {
    /// 保存のときに `x-banto-expected-write-permission` に渡す値。
    pub(crate) confirmation: String,
    groups: Vec<NewlyWritableGroup>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct NewlyWritableGroup {
    /// この変更で作るグループなら `None`（確認と保存で同じ ID とは限らない）。
    group_id: Option<i64>,
    connection_name: String,
    group_name: String,
    tags: Vec<String>,
    write_routes: Vec<Route>,
}

impl NewlyWritable {
    /// 新しく書けるようになるタグが無いとき。
    pub(crate) fn none() -> Self {
        Self::new(Vec::new(), &[])
    }

    /// `before` は変更の前、`after` は変更を当てた後の registry。公開の停止は `conn`（変更と
    /// 同じ取引）で 1 回読み、前後の両方に使う（タグの変更では変わらない）。
    pub(crate) async fn read(
        conn: &mut sqlx::SqliteConnection,
        registry: &banto_driver_api::DriverRegistry,
        before: &RegistrySnapshot,
        after: &RegistrySnapshot,
    ) -> Result<Self, BantoError> {
        let stops = publication::load(conn).await?;
        let routes = |group_id: i64| {
            write_routes(|route| stops.get(&group_id).is_some_and(|s| s.contains(route)))
        };
        let gains_route = |old: i64, new: i64| {
            let old = routes(old);
            routes(new).iter().any(|route| !old.contains(route))
        };
        let mut by_group: BTreeMap<i64, Vec<_>> = BTreeMap::new();
        for row in newly_writable_tags(registry, before, after, gains_route) {
            by_group.entry(row.group.id).or_default().push(row);
        }
        // この変更で作る接続・グループの ID も、確認と保存で同じとは限らないので、名前を材料にする
        // （構成パッケージの取り込みだけ。タグの変更では作らない）。
        let old_groups: HashSet<i64> = before.groups.iter().map(|g| g.id).collect();
        let old_connections: HashSet<i64> = before.connections.iter().map(|c| c.id).collect();
        let identity = |old: bool, id: i64, name: &str| match old {
            true => serde_json::json!(id),
            false => serde_json::json!({ "name": name }),
        };
        let mut groups = Vec::new();
        let mut contents = Vec::new();
        for (group_id, rows) in by_group {
            let write_routes = routes(group_id);
            let owner = &rows[0];
            let old_group = old_groups.contains(&group_id);
            // タグは、書くものと書き先を決める欄だけ（`crate::write_target` と同じ）。所属の
            // グループも入る。新しいタグの ID は、確認と保存で同じとは限らないので入れない。
            let mut tags: Vec<String> = rows
                .iter()
                .map(|row| {
                    let mut tag = serde_json::to_value(row.tag).expect("a tag row serializes");
                    if row.created {
                        tag["id"] = serde_json::Value::Null;
                    }
                    if !old_group {
                        tag["collectionGroupId"] = serde_json::Value::Null;
                    }
                    canonical_json_without(&tag, TAG_EXCLUDED_FIELDS)
                })
                .collect();
            tags.sort_unstable();
            // 接続の設定にある秘密は参照だけで、値は無い。接続名・グループ名・周期・有効かは
            // 書き先と無関係なので入れない（関係ない変更で断らないため）。
            contents.push(serde_json::json!({
                "groupId": identity(old_group, group_id, &owner.group.name),
                "connection": {
                    "id": identity(
                        old_connections.contains(&owner.connection.id),
                        owner.connection.id,
                        &owner.connection.name,
                    ),
                    "protocol": owner.connection.protocol,
                    "simulation": owner.connection.simulation,
                    "settings": owner.connection.settings,
                },
                "writeRoutes": write_routes,
                "tags": tags,
            }));
            groups.push(NewlyWritableGroup {
                group_id: old_group.then_some(group_id),
                connection_name: owner.connection.name.clone(),
                group_name: owner.group.name.clone(),
                tags: rows.iter().map(|row| row.tag.name.clone()).collect(),
                write_routes,
            });
        }
        Ok(Self::new(groups, &contents))
    }

    pub(crate) fn audit_detail(&self) -> serde_json::Value {
        let groups = self.groups.iter();
        newly_writable_detail(groups.map(|g| (g.tags.len(), g.write_routes.as_slice())))
    }

    fn new(groups: Vec<NewlyWritableGroup>, contents: &[serde_json::Value]) -> Self {
        let mut hash = Sha256::new();
        hash.update(b"banto-newly-writable/v1\n");
        hash.update(canonical_json(&serde_json::json!(contents)).as_bytes());
        Self {
            confirmation: hex::encode(hash.finalize()),
            groups,
        }
    }
}

/// 切り替えで可否が変わるタグ、または印のあるタグ。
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
    /// 止めておらず、DB で書けるタグが全部、稼働中の catalog と一致するか（モジュールの doc）。
    applied: bool,
    /// 確定の結果を確かめられず、このグループの書込みを止めているか（モジュールの doc）。
    held: bool,
    tag_count: usize,
    /// 切り替えると書けるようになる（今が許可なら、書けなくなる）タグ。
    switched_tags: Vec<SwitchedTag>,
    /// 「以前の設定で読み取り専用」の印があるタグ。印を外してもグループの許可が無ければ
    /// 書けない。番地などの種類で書けないタグと、番地を解釈できないタグは入れない。
    read_only_tags: Vec<SwitchedTag>,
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ClearRequest {
    tag_ids: HashSet<i64>,
}

/// 専用の口での変更。
#[derive(Debug)]
pub(crate) enum Change {
    Permission(Request),
    ClearReadOnly(ClearRequest),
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

fn conflict(message: &str) -> SwitchError {
    BantoError::Conflict {
        message: message.into(),
        current: None,
    }
    .into()
}

/// 1 回の停止の識別。catalog の版は Hub の起動ごとに 0 から始まるので、乱数も合わせて、前の
/// 起動の停止とも重ならないようにする（前の停止で読んだ確認の値で、今の停止を解かせない）。
///
/// 乱数が `None`（取れなかった）の停止は、解除できない。版だけの確認の値は、前の起動の停止と
/// 重なりうる。停止は保ち、GET・PUT のたびに取り直す（`CollectorManager::held_at`）。
pub(super) type HoldId = (u64, Option<[u8; 16]>);

/// 1 つのタグの、今の許可での可否と、切り替えた後の可否。
struct Row {
    tag: SwitchedTag,
    now: bool,
    switched: bool,
    /// 書ける種類なのに、印があって書けない。
    read_only: bool,
}

/// 1 つの取引で読んだグループの内容。
struct State {
    group_id: i64,
    writable: bool,
    rows: Vec<Row>,
    heartbeats: Vec<String>,
    stops: Vec<Route>,
    /// グループ（許可は偽にそろえる。許可は `writable`）・接続・タグの行。確認の値にだけ使う。
    content: (CollectionGroup, PlcConnection, Vec<Tag>),
    /// 止めたままなら、その停止の識別（`Inner::held_groups`）。
    held: Option<HoldId>,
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
        let unswitched = CollectionGroup {
            writable: false,
            ..group.clone()
        };
        let mut heartbeats = Vec::new();
        let rows = tags
            .iter()
            .map(|tag| {
                if tag.write_kind == banto_tags::WRITE_KIND_HEARTBEAT {
                    heartbeats.push(tag.name.clone());
                }
                Row {
                    // 許可の無い側と、印のあるタグの可否は番地を解釈しないので、1 つのタグの
                    // 解釈は 1 回。
                    now: effective_writable(registry, &owner, &group, tag),
                    switched: effective_writable(registry, &owner, &opposite, tag),
                    read_only: blocked_only_by_mark(registry, &owner.protocol, tag),
                    tag: SwitchedTag {
                        id: tag.id,
                        name: tag.name.clone(),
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
            content: (unswitched, owner, tags),
            held: None,
        })
    }

    fn switch(&mut self) {
        self.writable = !self.writable;
        for row in &mut self.rows {
            std::mem::swap(&mut row.now, &mut row.switched);
        }
    }

    /// 印を外した後の内容にする（DB の行の版も 1 つ進む）。
    fn clear_read_only(&mut self, ids: &HashSet<i64>) {
        for row in self.rows.iter_mut().filter(|r| ids.contains(&r.tag.id)) {
            row.read_only = false;
            row.now = self.writable;
            row.switched = !self.writable;
        }
        for tag in self.content.2.iter_mut().filter(|t| ids.contains(&t.id)) {
            tag.stored_writable = true;
            tag.revision += 1;
        }
    }

    fn writable_tags(&self) -> HashSet<i64> {
        self.rows
            .iter()
            .filter(|row| row.now)
            .map(|row| row.tag.id)
            .collect()
    }

    /// グループ・接続・タグの行の中身、切り替えの前後の可否、グループの許可、公開の設定、
    /// 止めた状態から作る値。件数や ID では、同じ ID のタグの名前・番地・送り先が変わっても
    /// 気づけない。止めた状態を含めるので、止める前に読んだ値では解けない。
    fn confirmation(&self) -> String {
        let tags: Vec<_> = self
            .rows
            .iter()
            .map(|row| (row.tag.id, row.now, row.switched, row.read_only))
            .collect();
        let bytes =
            serde_json::to_vec(&(&self.content, self.writable, &self.stops, self.held, tags))
                .expect("registry rows, flags and routes serialize");
        let mut hash = Sha256::new();
        hash.update(&bytes);
        hex::encode(hash.finalize())
    }

    /// 書けるタグが全部 `map` にあり、書込みの関門と同じ照合で一致するか。
    fn matches_applied(&self, map: &super::TagMap) -> bool {
        let entries: HashMap<i64, &super::TagEntry> = map
            .data
            .by_external
            .values()
            .filter(|entry| entry.ids.1 == self.group_id)
            .map(|entry| (entry.ids.2, entry))
            .collect();
        let (group, owner, tags) = &self.content;
        // `rows` は `tags` から同じ順で作っている。
        self.rows
            .iter()
            .zip(tags)
            .filter(|(row, _)| row.now)
            .all(|(_, tag_row)| {
                let rows = SettingRows {
                    owner,
                    group,
                    tag_row,
                    writable: true,
                };
                entries
                    .get(&tag_row.id)
                    .is_some_and(|entry| rows.matches_applied(entry, map))
            })
    }

    fn view(&self, applied: bool) -> GroupWritePermission {
        GroupWritePermission {
            group_id: self.group_id,
            writable: self.writable,
            applied,
            held: self.held.is_some(),
            tag_count: self.rows.len(),
            switched_tags: self
                .rows
                .iter()
                .filter(|row| row.now != row.switched)
                .map(|row| row.tag.clone())
                .collect(),
            read_only_tags: self
                .rows
                .iter()
                .filter(|row| row.read_only)
                .map(|row| row.tag.clone())
                .collect(),
            heartbeat_tags: self.heartbeats.clone(),
            write_routes: write_routes(|route| self.stops.contains(route)),
            confirmation: self.confirmation(),
        }
    }
}

/// 許可を保存する。呼び手は、新しく書けなくなる生存信号が無いことを同じ取引で確かめる。
pub(crate) async fn store_permission(
    conn: &mut sqlx::SqliteConnection,
    id: i64,
    writable: bool,
) -> Result<(), BantoError> {
    sqlx::query("UPDATE collection_groups SET writable = ? WHERE id = ?")
        .bind(writable)
        .bind(id)
        .execute(conn)
        .await
        .map_err(storage_error)?;
    Ok(())
}

/// `snapshot` のグループの許可とタグの印を、DB の今の値にしたもの。DB から消えたグループと
/// タグは不可。呼び手は `rebuild_lock` を握っている。
pub(super) async fn with_current_permissions<'a>(
    pool: &sqlx::SqlitePool,
    snapshot: &'a RegistrySnapshot,
) -> Result<Cow<'a, RegistrySnapshot>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let groups: HashMap<i64, bool> =
        sqlx::query_as::<_, (i64, bool)>("SELECT id, writable FROM collection_groups")
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .collect();
    let tags: HashMap<i64, bool> =
        sqlx::query_as::<_, (i64, bool)>("SELECT id, writable FROM tags")
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .collect();
    tx.commit().await?;
    let now = |rows: &HashMap<i64, bool>, id: i64| rows.get(&id).copied().unwrap_or(false);
    if snapshot
        .groups
        .iter()
        .all(|g| g.writable == now(&groups, g.id))
        && snapshot
            .tags
            .iter()
            .all(|t| t.stored_writable == now(&tags, t.id))
    {
        return Ok(Cow::Borrowed(snapshot));
    }
    let mut snapshot = snapshot.clone();
    for group in &mut snapshot.groups {
        group.writable = now(&groups, group.id);
    }
    for tag in &mut snapshot.tags {
        tag.stored_writable = now(&tags, tag.id);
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
        for &group in self.held_groups.keys() {
            self.map = Arc::new(self.map.with_group_writable(group, &HashSet::new()));
        }
    }
}

impl CollectorManager {
    /// 止めておらず、catalog にあるタグの可否が DB と同じか。ほかの設定の未反映は見ない
    /// （同じ値の PUT が、未反映があるだけで監査と公開をしないように）。
    fn write_permission_published(&self, state: &State) -> bool {
        let inner = self.inner.lock().expect("hub state lock poisoned");
        !inner.held_groups.contains_key(&state.group_id)
            && inner
                .map
                .group_writable_is(state.group_id, &state.writable_tags())
    }

    /// `state` を、今の `applied` を付けて返す。
    fn permission_view(&self, state: &State) -> GroupWritePermission {
        let applied =
            self.write_permission_published(state) && state.matches_applied(&self.tag_map());
        state.view(applied)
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
            inner.map = map;
            inner.revision += 1;
            let revision = inner.revision;
            if hold {
                inner
                    .held_groups
                    .insert(group, (revision, self.hold_nonce()));
            } else {
                inner.held_groups.remove(&group);
            }
            revision
        };
        self.revision_tx.send_replace(revision);
    }

    /// 止めたままなら、その停止の識別。乱数がまだ無ければここで取り直す。取り直しと読取りは
    /// 同じ lock の中なので、取り直しの後に前の値を返すことはない。
    fn held_at(&self, group: i64) -> Option<HoldId> {
        let mut inner = self.inner.lock().expect("hub state lock poisoned");
        let held = inner.held_groups.get_mut(&group)?;
        if held.1.is_none() {
            held.1 = self.hold_nonce();
        }
        Some(*held)
    }

    /// `groups` のうち止めたままのものの（グループ ID, 停止の版）。ID 順。停止の版は 1 回の
    /// 起動の中では重ならない。起動をまたいで比べるときは、起動の識別子と合わせて使う
    /// （乱数は要らない）。
    pub(crate) fn held_among(&self, groups: impl Iterator<Item = i64>) -> Vec<(i64, u64)> {
        let inner = self.inner.lock().expect("hub state lock poisoned");
        let mut held: Vec<_> = groups
            .filter_map(|id| {
                inner
                    .held_groups
                    .get(&id)
                    .map(|(revision, _)| (id, *revision))
            })
            .collect();
        held.sort_unstable();
        held
    }

    /// 一括適用の宣言が許可を決め直したグループの停止を解く。呼び手は `rebuild_lock` を握り、
    /// 反映の記録を確定した後に、反映待ち（`bundle_pending`）で外部利用を閉じたまま呼び、続けて
    /// （await なしで）DB の値の catalog を公開する。
    pub(crate) fn release_held_groups(&self, groups: &[i64]) {
        let mut inner = self.inner.lock().expect("hub state lock poisoned");
        for group in groups {
            inner.held_groups.remove(group);
        }
    }

    fn hold_nonce(&self) -> Option<[u8; 16]> {
        #[cfg(test)]
        if self.fail_hold_nonce.load(Ordering::SeqCst) {
            return None;
        }
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).ok().map(|()| nonce)
    }

    /// 停止の識別に使う乱数の取得を失敗させる（試験だけ）。
    #[cfg(test)]
    pub(crate) fn fail_hold_nonce_for_test(&self, fail: bool) {
        self.fail_hold_nonce.store(fail, Ordering::SeqCst);
    }

    /// 稼働中の catalog で書けるタグの数。
    fn running_writable_count(&self, group: i64) -> usize {
        self.tag_map()
            .data
            .by_external
            .values()
            .filter(|entry| entry.ids.1 == group && entry.writable)
            .count()
    }

    pub(crate) async fn group_write_permission(
        &self,
        id: i64,
    ) -> Result<GroupWritePermission, BantoError> {
        // DB より先に読む。読んでいる間に止まったら、古い値の確認になって PUT で断られる。
        let held = self.held_at(id);
        let mut tx = self.pool.begin().await.map_err(storage_error)?;
        let mut state = State::read(&mut tx, self.registry(), id).await?;
        state.held = held;
        tx.commit().await.map_err(storage_error)?;
        Ok(self.permission_view(&state))
    }

    /// 専用の口での変更。引数と戻り値は [`Self::replace_group_write_permission`] と同じ。
    pub(crate) async fn change_group_write(
        &self,
        id: i64,
        change: Change,
        expected: &str,
        actor: &AuditActor,
    ) -> Result<(GroupWritePermission, bool), SwitchError> {
        match change {
            Change::Permission(request) => {
                self.replace_group_write_permission(id, request, expected, actor)
                    .await
            }
            Change::ClearReadOnly(request) => self
                .clear_read_only(id, &request.tag_ids, expected, actor)
                .await
                .map(|permission| (permission, true)),
        }
    }

    /// 確認した内容（`expected`）のグループを、変更のために読む。`rebuild_lock` を握って呼ぶ。
    /// 反映待ちの間は断る。
    async fn read_confirmed(
        &self,
        tx: &mut sqlx::SqliteConnection,
        id: i64,
        expected: &str,
    ) -> Result<State, SwitchError> {
        // 入口の検査の後に鍵を待った操作は、反映が失敗して鍵が空いた後にここへ来る。
        if self.bundle_pending() {
            return Err(conflict("設定の再反映が必要です。再反映か是正が済んでから、最新の内容を確認してやり直してください。"));
        }
        let mut state = State::read(tx, self.registry(), id).await?;
        state.held = self.held_at(id);
        if state.confirmation() != expected {
            return Err(conflict("書込みの許可か、対象のタグ・公開の設定が変わりました。最新の内容を確認してからやり直してください。"));
        }
        Ok(state)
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
        let mut state = self.read_confirmed(&mut tx, id, expected).await?;
        if matches!(state.held, Some((_, None))) {
            return Err(conflict("停止の確認に使う値を作れないため、まだ解除できません。最新の内容を確認してからやり直してください。続くときは Hub を起動し直してください。"));
        }
        if state.writable == request.writable {
            // DB はもう同じ値。止めたままのグループなら、監査を残して DB の値に戻す。
            if self.write_permission_published(&state) {
                tx.commit().await.map_err(storage_error)?;
                return Ok((self.permission_view(&state), false));
            }
            let detail = serde_json::json!({
                "before": {
                    "writable": state.writable,
                    "writableTagCount": self.running_writable_count(id),
                },
                "after": {
                    "writable": state.writable,
                    "writableTagCount": state.writable_tags().len(),
                },
                "held": state.held.is_some(),
                "publication": Settings::from_stops(&state.stops.iter().copied().collect()),
            });
            self.commit_and_publish(tx, &mut state, detail, actor)
                .await?;
            return Ok((self.permission_view(&state), true));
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

        store_permission(&mut tx, id, request.writable).await?;
        let before = state.writable_tags().len();
        state.switch();
        let detail = serde_json::json!({
            "before": { "writable": !request.writable, "writableTagCount": before },
            "after": { "writable": request.writable, "writableTagCount": state.writable_tags().len() },
            "publication": Settings::from_stops(&state.stops.iter().copied().collect()),
        });
        self.commit_and_publish(tx, &mut state, detail, actor)
            .await?;
        Ok((self.permission_view(&state), true))
    }

    /// `ids` のタグの「以前の設定で読み取り専用」の印を外す。1 つでも対象でなければ何も
    /// 変えない。タグの行の版も進めるので、開いたままの編集の画面からの保存は断られる。
    async fn clear_read_only(
        &self,
        id: i64,
        ids: &HashSet<i64>,
        expected: &str,
        actor: &AuditActor,
    ) -> Result<GroupWritePermission, SwitchError> {
        let _guard = self.rebuild_lock.lock().await;
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(storage_error)?;
        let mut state = self.read_confirmed(&mut tx, id, expected).await?;
        if state.held.is_some() {
            return Err(conflict(
                "このグループの書込みを止めています。先に書込みの許可を設定し直してください。",
            ));
        }
        let cleared: Vec<SwitchedTag> = state
            .rows
            .iter()
            .filter(|row| row.read_only && ids.contains(&row.tag.id))
            .map(|row| row.tag.clone())
            .collect();
        if ids.is_empty() || cleared.len() != ids.len() {
            return Err(BantoError::Validation {
                field_errors: vec![FieldError {
                    field: "tagIds".into(),
                    message: if ids.is_empty() {
                        "タグを 1 つ以上指定してください。"
                    } else {
                        "「以前の設定で読み取り専用」でないタグ、番地などの種類で書けないタグ、またはこのグループに無いタグが含まれています。どのタグも変えていません。"
                    }
                    .into(),
                }],
            }
            .into());
        }
        // 印は前の版の名残で、外しても束の設定の手動の変更ではない。
        let carry = Carry::before(&mut tx, Target::tags(ids))
            .await
            .map_err(storage_error)?;
        sqlx::query(
            "UPDATE tags SET writable = 1, revision = revision + 1
             WHERE id IN (SELECT value FROM json_each(?))",
        )
        .bind(serde_json::to_string(ids).expect("ids serialize"))
        .execute(&mut *tx)
        .await
        .map_err(storage_error)?;
        carry.after(&mut tx).await.map_err(storage_error)?;
        let before = state.writable_tags().len();
        state.clear_read_only(ids);
        let detail = serde_json::json!({
            "before": { "writable": state.writable, "writableTagCount": before },
            "after": {
                "writable": state.writable,
                "writableTagCount": state.writable_tags().len(),
            },
            "clearedReadOnlyTags": cleared,
            "publication": Settings::from_stops(&state.stops.iter().copied().collect()),
        });
        self.commit_and_publish(tx, &mut state, detail, actor)
            .await?;
        Ok(self.permission_view(&state))
    }

    /// 監査を同じ取引で書いて確定し、`state` の可否を反映する。確定の失敗では止める。
    async fn commit_and_publish(
        &self,
        mut tx: sqlx::Transaction<'_, sqlx::Sqlite>,
        state: &mut State,
        detail: serde_json::Value,
        actor: &AuditActor,
    ) -> Result<(), SwitchError> {
        let id = state.group_id;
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
        #[cfg(not(test))]
        let committed = tx.commit().await;
        #[cfg(test)]
        let committed = self.commit_with_injected_failure(tx).await;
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
        state.held = None;
        Ok(())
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

    /// 今の内容を確認して、タグの印を外す（試験だけ）。
    #[cfg(test)]
    pub(crate) async fn clear_read_only_for_test(
        &self,
        id: i64,
        tag: i64,
    ) -> Result<GroupWritePermission, SwitchError> {
        let shown = self.group_write_permission(id).await?;
        self.clear_read_only(
            id,
            &HashSet::from([tag]),
            &shown.confirmation,
            &AuditActor::account("testadmin", 1, None, "admin"),
        )
        .await
    }

    /// 次の許可の切り替えを、DB の確定の後で失敗させる（試験だけ）。
    #[cfg(test)]
    pub(crate) fn fail_next_permission_for_test(&self) {
        self.fail_next_permission.store(1, Ordering::SeqCst);
    }

    /// 次の許可の切り替えを、DB に確定せずに失敗させる（試験だけ）。
    #[cfg(test)]
    pub(crate) fn roll_back_next_permission_for_test(&self) {
        self.fail_next_permission.store(2, Ordering::SeqCst);
    }

    #[cfg(test)]
    async fn commit_with_injected_failure(
        &self,
        tx: sqlx::Transaction<'_, sqlx::Sqlite>,
    ) -> Result<(), sqlx::Error> {
        match self.fail_next_permission.swap(0, Ordering::SeqCst) {
            0 => return tx.commit().await,
            1 => tx.commit().await?,
            _ => tx.rollback().await?,
        }
        Err(sqlx::Error::PoolTimedOut)
    }
}
