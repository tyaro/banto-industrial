//! タグの**実効の書込み可否**を求める、ただ 1 つの場所
//! （docs/simple-tag-setup-design.md §4.2・§4.3）。
//!
//! 書けるのは「グループが書込みを許可（`collection_groups.writable`）」かつ「タグに保存された
//! 印（`tags.writable`）が真」かつ「書ける種類」のときだけ。
//! catalog（`crate::hub`）・書込みの関門（`crate::write_path`）・公開の件数
//! （`crate::hub::publication`）・一括適用の差分（`crate::config_bundle`）は、どれも
//! [`effective_writable`] の答えを使う。DB の印を直接読むと、読み取り専用の番地に残った
//! 古い印を「書ける」と数えたり、catalog と DB の照合が食い違ったりするため、
//! `banto_tags::Tag` の欄は生の値と分かる名前（`stored_writable`）にしてある。
//!
//! - 「書ける種類」（[`write_capability`]）は人が設定しない。番地の種類は接続のドライバに
//!   尋ねる（`crate::read_path::parse_plc_address`。実際の書込みと同じ解釈）。ドライバが
//!   無い・番地を解釈できないタグは、読み取り専用と決めつけずに [`WriteCapability::Unknown`]
//!   とする（設定の移行で区別が要る。設計 §4.4）。実効の可否では書けない。
//!   番地が書ける領域でも、書込みの能力が無いドライバ（`capabilities.write` が偽。
//!   読み取り専用の WASM など）のタグも書けない（[`WriteCapability::DriverReadOnly`]。
//!   ドライバを替えれば書けうるので、番地そのものが読み取り専用のタグと分ける）。
//! - 種類の条件（`kind_reason`）と、設定の条件（`setting_reason`。グループの許可と印）は 1 つずつ。
//!   [`effective_writable`] と、書けない理由（[`not_writable_reason`]。管理の口の応答の
//!   `notWritableReason`）は、同じこの 2 つから求める。
//! - 許可を切り替える口と、印（0 は「以前の設定で読み取り専用」）を外す口は
//!   `crate::hub::group_write`、前の版の DB の値を決める移行は [`migration`]。
//! - ドライバのレジストリは起動の後に変わらないので、同じ行からは同じ答えになる。

use banto_collect::RegistrySnapshot;
use banto_core::{BantoError, FilterOp, FilterState, ListParams, ListResult};
use banto_driver_api::DriverRegistry;
use banto_tags::{CollectionGroup, PlcConnection, Tag, TagService};
use serde::Serialize;
use sqlx::{SqliteConnection, SqlitePool};
use std::collections::{HashMap, HashSet};

/// タグが書ける種類か（書込みの許可の設定とは別）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WriteCapability {
    Writable,
    /// 計算・DB・push のタグと、ドライバが読み取り専用と答えた番地。
    ReadOnly,
    /// 番地は書ける領域だが、ドライバに書込みの能力が無い。別のドライバなら書けうる。
    DriverReadOnly,
    /// ドライバが無い、または番地を解釈できない PLC タグ。
    Unknown,
}

/// 機器の番地を読むタグか。ほかは番地に関係なく、種類だけで可否が決まる。
fn has_plc_address(protocol: &str, tag: &Tag) -> bool {
    tag.tag_kind == banto_tags::PLC_TAG_KIND && protocol != banto_tags::PUSH_PROTOCOL
}

/// `protocol` の接続にある `tag` が書ける種類か。PLC タグだけ番地を 1 回解釈する。
pub(crate) fn write_capability(
    registry: &DriverRegistry,
    protocol: &str,
    tag: &Tag,
) -> WriteCapability {
    match tag.tag_kind.as_str() {
        banto_tags::INTERNAL_TAG_KIND => WriteCapability::Writable,
        _ if has_plc_address(protocol, tag) => {
            match crate::read_path::parse_plc_address(registry, protocol, &tag.address, tag) {
                Ok(spec) if !spec.address.writable_area => WriteCapability::ReadOnly,
                Ok(_)
                    if registry
                        .get(protocol)
                        .is_some_and(|d| d.base().descriptor().capabilities.write) =>
                {
                    WriteCapability::Writable
                }
                Ok(_) => WriteCapability::DriverReadOnly,
                Err(_) => WriteCapability::Unknown,
            }
        }
        _ => WriteCapability::ReadOnly,
    }
}

/// 書けない理由。複数当たるときは、上のもの（グループの設定を変えても直らないもの）を先に返す。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum NotWritableReason {
    /// 計算・DB・push のタグ。
    Kind,
    /// ドライバが読み取り専用と答えた番地。
    Address,
    /// ドライバに書込みの能力が無い。
    Driver,
    /// ドライバが無い、または番地を解釈できない。
    Unknown,
    /// グループが許可していない。
    Group,
    /// 「以前の設定で読み取り専用」の印がある。
    ReadOnlyMark,
}

/// 種類で書けない理由。番地を 1 回解釈する。
fn kind_reason(
    registry: &DriverRegistry,
    conn: &PlcConnection,
    tag: &Tag,
) -> Option<NotWritableReason> {
    match write_capability(registry, &conn.protocol, tag) {
        WriteCapability::Writable => None,
        WriteCapability::ReadOnly if has_plc_address(&conn.protocol, tag) => {
            Some(NotWritableReason::Address)
        }
        WriteCapability::ReadOnly => Some(NotWritableReason::Kind),
        WriteCapability::DriverReadOnly => Some(NotWritableReason::Driver),
        WriteCapability::Unknown => Some(NotWritableReason::Unknown),
    }
}

/// 設定（グループの許可と印）で書けない理由。
fn setting_reason(group: &CollectionGroup, tag: &Tag) -> Option<NotWritableReason> {
    if !group.writable {
        Some(NotWritableReason::Group)
    } else if !tag.stored_writable {
        Some(NotWritableReason::ReadOnlyMark)
    } else {
        None
    }
}

/// 書けない理由。書けるなら `None`（[`effective_writable`] が真）。グループの許可によらず
/// 番地を解釈する。
pub(crate) fn not_writable_reason(
    registry: &DriverRegistry,
    conn: &PlcConnection,
    group: &CollectionGroup,
    tag: &Tag,
) -> Option<NotWritableReason> {
    kind_reason(registry, conn, tag).or_else(|| setting_reason(group, tag))
}

/// 実効の書込み可否。グループが許可していないか、印のあるタグは番地を解釈しない。
pub(crate) fn effective_writable(
    registry: &DriverRegistry,
    conn: &PlcConnection,
    group: &CollectionGroup,
    tag: &Tag,
) -> bool {
    setting_reason(group, tag).is_none() && kind_reason(registry, conn, tag).is_none()
}

/// 「以前の設定で読み取り専用」の印だけが、タグの側の書けない理由か（グループの許可は見ない）。
/// 印を外す口（`crate::hub::group_write`）で外せるタグ。
pub(crate) fn blocked_only_by_mark(registry: &DriverRegistry, protocol: &str, tag: &Tag) -> bool {
    !tag.stored_writable && write_capability(registry, protocol, tag) == WriteCapability::Writable
}

/// 管理の口（REST・MCP）が返すタグ。JSON の `writable` は**実効の書込み可否**で、保存した印は
/// `readOnlyMark`（真は「以前の設定で読み取り専用」）に分ける。書けないときは、理由を
/// `notWritableReason` に入れる（書けるなら `null`）。
///
/// 中の `Tag::stored_writable` は実効値で上書きしてあり、保存値として読むと誤る。欄を
/// private にして、JSON にする以外の使い道を作らない。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TagResponse {
    #[serde(flatten)]
    tag: Tag,
    read_only_mark: bool,
    not_writable_reason: Option<NotWritableReason>,
}

/// `tags` を応答にする。`connections`・`groups` は `tags` と同じ読取り（または書込みの
/// transaction）で読んだ行を渡す。グループか接続が見つからないタグは書けない扱い
/// （理由は [`NotWritableReason::Unknown`]）。番地の解釈は 1 つのタグに 1 回。
pub(crate) fn tag_responses(
    registry: &DriverRegistry,
    connections: &[PlcConnection],
    groups: &[CollectionGroup],
    tags: Vec<Tag>,
) -> Vec<TagResponse> {
    let connections: HashMap<i64, &PlcConnection> = connections.iter().map(|c| (c.id, c)).collect();
    let groups: HashMap<i64, &CollectionGroup> = groups.iter().map(|g| (g.id, g)).collect();
    tags.into_iter()
        .map(|mut tag| {
            let read_only_mark = !tag.stored_writable;
            let owner = groups
                .get(&tag.collection_group_id)
                .and_then(|group| Some((connections.get(&group.plc_connection_id)?, group)));
            let not_writable_reason = match owner {
                Some((conn, group)) => not_writable_reason(registry, conn, group, &tag),
                None => Some(NotWritableReason::Unknown),
            };
            tag.stored_writable = not_writable_reason.is_none();
            TagResponse {
                tag,
                read_only_mark,
                not_writable_reason,
            }
        })
        .collect()
}

/// 1 件版の [`tag_responses`]。`snapshot` は `tag` を書いた transaction の中で読んだもの。
pub(crate) fn tag_response(
    registry: &DriverRegistry,
    snapshot: &RegistrySnapshot,
    tag: Tag,
) -> TagResponse {
    tag_responses(registry, &snapshot.connections, &snapshot.groups, vec![tag])
        .pop()
        .expect("one tag in, one response out")
}

/// `params` のタグの行を読み、同じ 1 つの読取り transaction でグループ・接続を読んで応答に
/// する。行・件数・実効値が 1 つの世代にそろう。接続の秘密の行は読まない。
pub(crate) async fn read_tag_list(
    pool: &SqlitePool,
    registry: &DriverRegistry,
    params: ListParams,
) -> Result<ListResult<TagResponse>, BantoError> {
    read_tag_list_between(pool, registry, params, || async {}).await
}

/// [`read_tag_list`]。`between` はタグを読んだ後・グループと接続を読む前に待つ
/// （試験がそこで書込みを commit する）。
async fn read_tag_list_between<F, Fut>(
    pool: &SqlitePool,
    registry: &DriverRegistry,
    params: ListParams,
    between: F,
) -> Result<ListResult<TagResponse>, BantoError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let storage = |err: sqlx::Error| BantoError::Storage(err.to_string());
    let mut tx = pool.begin().await.map_err(storage)?;
    let listed = TagService::list_tx(&mut tx, params).await?;
    between().await;
    let connections = sqlx::query_as::<_, PlcConnection>("SELECT * FROM plc_connections")
        .fetch_all(&mut *tx)
        .await
        .map_err(storage)?;
    let groups = sqlx::query_as::<_, CollectionGroup>("SELECT * FROM collection_groups")
        .fetch_all(&mut *tx)
        .await
        .map_err(storage)?;
    tx.rollback().await.map_err(storage)?;
    Ok(ListResult {
        rows: tag_responses(registry, &connections, &groups, listed.rows),
        total_count: listed.total_count,
    })
}

/// [`read_tag_list`] の 1 件版。無ければ `NotFound`。
pub(crate) async fn read_tag_response(
    pool: &SqlitePool,
    registry: &DriverRegistry,
    id: i64,
) -> Result<TagResponse, BantoError> {
    let params = ListParams {
        filters: vec![FilterState {
            field: "id".into(),
            op: FilterOp::Eq,
            value: id.into(),
        }],
        ..ListParams::default()
    };
    read_tag_list(pool, registry, params)
        .await?
        .rows
        .pop()
        .ok_or_else(|| BantoError::NotFound {
            resource: "tags".into(),
            id: id.to_string(),
        })
}

/// 変更の後に実効で書けない生存信号のタグのうち、この変更で**新しく生まれる**ものの外部名
/// （`接続.グループ.タグ`。設計 §4.5）。変更の前から書けなかった同じ ID の生存信号は数えない
/// （ドライバが無い接続などがある DB で、無関係な編集やそれを直す編集を止めないため）。
/// タグ・グループ・接続の `enabled` は見ない（専用の口と同じ）。番地を解釈するのは生存信号の
/// タグだけ。
pub(crate) fn new_unwritable_heartbeats(
    registry: &DriverRegistry,
    before: &RegistrySnapshot,
    after: &RegistrySnapshot,
) -> Vec<String> {
    let before = unwritable_heartbeats(registry, before);
    let mut names: Vec<_> = unwritable_heartbeats(registry, after)
        .into_iter()
        .filter(|(id, _)| !before.contains_key(id))
        .collect();
    names.sort_unstable();
    names.into_iter().map(|(_, name)| name).collect()
}

/// 実効で書けない生存信号のタグの（ID → 外部名）。
fn unwritable_heartbeats(
    registry: &DriverRegistry,
    snapshot: &RegistrySnapshot,
) -> HashMap<i64, String> {
    let connections: HashMap<i64, &PlcConnection> =
        snapshot.connections.iter().map(|c| (c.id, c)).collect();
    let groups: HashMap<i64, &CollectionGroup> =
        snapshot.groups.iter().map(|g| (g.id, g)).collect();
    snapshot
        .tags
        .iter()
        .filter(|tag| tag.write_kind == banto_tags::WRITE_KIND_HEARTBEAT)
        .filter_map(|tag| {
            let group = groups.get(&tag.collection_group_id)?;
            let conn = connections.get(&group.plc_connection_id)?;
            (!effective_writable(registry, conn, group, tag))
                .then(|| (tag.id, format!("{}.{}.{}", conn.name, group.name, tag.name)))
        })
        .collect()
}

/// 変更で新しくほかのアプリから書けるようになるタグと、変更の後の持ち主。
pub(crate) struct NewlyWritableTag<'a> {
    pub(crate) connection: &'a PlcConnection,
    pub(crate) group: &'a CollectionGroup,
    pub(crate) tag: &'a Tag,
    /// 変更の前に同じ ID のタグが無い。
    pub(crate) created: bool,
}

/// 変更の後に実効で書けるタグのうち、新しいタグ、変更の前に（同じ ID で）書けなかったもの、
/// 書込みに使える公開中の経路が増えるグループへ移ったもの（設計 §4.5）。前から書けるタグでも、
/// 公開を止めたグループから公開中のグループへ移せば、新しくほかのアプリから書ける。
///
/// `gains_route` は、前のグループの ID と後のグループの ID から、前に無い経路が後にあるかを
/// 答える。グループが変わったタグにだけ尋ねる。結果は `after` のタグの順（ID の順）。
/// 行・グループ・接続が前後で同じタグは番地を解釈しない。
pub(crate) fn newly_writable_tags<'a>(
    registry: &DriverRegistry,
    before: &RegistrySnapshot,
    after: &'a RegistrySnapshot,
    gains_route: impl Fn(i64, i64) -> bool,
) -> Vec<NewlyWritableTag<'a>> {
    let old_owners = group_owners(before);
    let owners = group_owners(after);
    let unchanged_groups: HashSet<i64> = owners
        .iter()
        .filter(|(id, owner)| old_owners.get(*id) == Some(*owner))
        .map(|(id, _)| *id)
        .collect();
    let old_tags: HashMap<i64, &Tag> = before.tags.iter().map(|t| (t.id, t)).collect();
    let writable = |(conn, group): (&PlcConnection, &CollectionGroup), tag: &Tag| {
        effective_writable(registry, conn, group, tag)
    };
    after
        .tags
        .iter()
        .filter_map(|tag| {
            let old = old_tags.get(&tag.id).copied();
            if old == Some(tag) && unchanged_groups.contains(&tag.collection_group_id) {
                return None;
            }
            let owner = *owners.get(&tag.collection_group_id)?;
            let was_writable = || {
                old.is_some_and(|old| {
                    old_owners
                        .get(&old.collection_group_id)
                        .is_some_and(|owner| writable(*owner, old))
                })
            };
            let moved_to_new_route = old.is_some_and(|old| {
                old.collection_group_id != tag.collection_group_id
                    && gains_route(old.collection_group_id, tag.collection_group_id)
            });
            (writable(owner, tag) && (moved_to_new_route || !was_writable())).then_some(
                NewlyWritableTag {
                    connection: owner.0,
                    group: owner.1,
                    tag,
                    created: old.is_none(),
                },
            )
        })
        .collect()
}

/// グループの ID → 接続とグループの行。接続の無いグループは入れない。
fn group_owners(snapshot: &RegistrySnapshot) -> HashMap<i64, (&PlcConnection, &CollectionGroup)> {
    let connections: HashMap<i64, &PlcConnection> =
        snapshot.connections.iter().map(|c| (c.id, c)).collect();
    snapshot
        .groups
        .iter()
        .filter_map(|group| {
            let conn = *connections.get(&group.plc_connection_id)?;
            Some((group.id, (conn, group)))
        })
        .collect()
}

/// 印の無いタグとして別の環境に作り直すと、書けるようになりうる理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum BlockedReason {
    /// 書ける種類。印を外す口で外せる。
    Clearable,
    /// ドライバが無い・番地を解釈できない・ドライバに書込みの能力が無い。
    Unknown,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BlockedReadOnlyTag {
    id: i64,
    name: String,
    group_id: i64,
    connection_name: String,
    group_name: String,
    reason: BlockedReason,
}

/// 「以前の設定で読み取り専用」の印が失われると困るタグ（構成パッケージの書き出しを断る。
/// 設計 §4.4）。どのドライバでも書けない [`WriteCapability::ReadOnly`] のタグは数えない。
/// 番地を解釈するのは印のあるタグだけ。
pub(crate) fn blocked_read_only_tags(
    registry: &DriverRegistry,
    snapshot: &RegistrySnapshot,
) -> Vec<BlockedReadOnlyTag> {
    let connections: HashMap<i64, &PlcConnection> =
        snapshot.connections.iter().map(|c| (c.id, c)).collect();
    let groups: HashMap<i64, &CollectionGroup> =
        snapshot.groups.iter().map(|g| (g.id, g)).collect();
    snapshot
        .tags
        .iter()
        .filter(|tag| !tag.stored_writable)
        .filter_map(|tag| {
            let group = groups.get(&tag.collection_group_id)?;
            let conn = connections.get(&group.plc_connection_id)?;
            let reason = match write_capability(registry, &conn.protocol, tag) {
                WriteCapability::Writable => BlockedReason::Clearable,
                WriteCapability::Unknown | WriteCapability::DriverReadOnly => {
                    BlockedReason::Unknown
                }
                WriteCapability::ReadOnly => return None,
            };
            Some(BlockedReadOnlyTag {
                id: tag.id,
                name: tag.name.clone(),
                group_id: group.id,
                connection_name: conn.name.clone(),
                group_name: group.name.clone(),
                reason,
            })
        })
        .collect()
}

/// `conn` の取引の中で読んだ行から、実効で書けるタグの ID を求める。`group` があれば
/// そのグループだけ。接続の秘密の表は読まない。
pub(crate) async fn effective_writable_tags(
    conn: &mut SqliteConnection,
    registry: &DriverRegistry,
    group: Option<i64>,
) -> Result<HashSet<i64>, sqlx::Error> {
    let (_, writable) = tags_with_effective_writable(conn, registry, group).await?;
    Ok(writable)
}

/// [`effective_writable_tags`] と、その判定に読んだタグの行。
pub(crate) async fn tags_with_effective_writable(
    conn: &mut SqliteConnection,
    registry: &DriverRegistry,
    group: Option<i64>,
) -> Result<(Vec<Tag>, HashSet<i64>), sqlx::Error> {
    let connections: HashMap<i64, PlcConnection> = sqlx::query_as::<_, PlcConnection>(
        "SELECT * FROM plc_connections WHERE ?1 IS NULL
         OR id = (SELECT plc_connection_id FROM collection_groups WHERE id = ?1)",
    )
    .bind(group)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|c| (c.id, c))
    .collect();
    let groups: HashMap<i64, CollectionGroup> = sqlx::query_as::<_, CollectionGroup>(
        "SELECT * FROM collection_groups WHERE ?1 IS NULL OR id = ?1",
    )
    .bind(group)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|g| (g.id, g))
    .collect();
    let tags =
        sqlx::query_as::<_, Tag>("SELECT * FROM tags WHERE ?1 IS NULL OR collection_group_id = ?1")
            .bind(group)
            .fetch_all(&mut *conn)
            .await?;
    let writable = tags
        .iter()
        .filter(|tag| {
            groups.get(&tag.collection_group_id).is_some_and(|group| {
                connections
                    .get(&group.plc_connection_id)
                    .is_some_and(|conn| effective_writable(registry, conn, group, tag))
            })
        })
        .map(|tag| tag.id)
        .collect();
    Ok((tags, writable))
}

pub(crate) mod migration;
#[cfg(test)]
mod tests;
