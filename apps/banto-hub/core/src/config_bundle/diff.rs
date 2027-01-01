//! 保存済みと宣言を名前で重ね、残る設定への影響も含めて比較する。
//! 他の束の定義は一致参照だけを許す。削除は管理範囲内の未変更行だけ。
mod prune;
#[cfg(test)]
mod tests;
use super::{
    error, external_name,
    snapshot::{tag_key, Snapshot},
    Bundle, FieldError, Resource, Serialize, Value, ALLOWED, DUPLICATE,
    MAX_COLLECTED_TAGS_PER_GROUP, SLMP, WRITE_KIND_HEARTBEAT,
};
use serde_json::json;
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Default, Serialize, Debug)]
pub(crate) struct Diff {
    pub(crate) add: Vec<Value>,
    pub(crate) change: Vec<Value>,
    pub(crate) remove: Vec<Value>,
    #[serde(skip)]
    in_use: bool,
    #[serde(skip)]
    pub(super) deletions: BTreeMap<&'static str, Vec<i64>>,
}

#[derive(Default)]
struct Impact {
    undeclared: usize,
    writable: usize,
    blocks: usize,
}

type Key<'a> = (&'a str, &'a str, &'a str);
fn index<T: Resource>(items: &[T]) -> BTreeMap<Key<'_>, &T> {
    items.iter().map(|r| (r.key(), r)).collect()
}

// 設定と公開は変更された欄だけを示す。保存済み接続からは宣言対象の値だけを取り出す。
fn fields(row: &impl Resource) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    let Value::Object(values) = json!(row) else {
        unreachable!("設定行はオブジェクト")
    };
    for (key, value) in values {
        match (key.as_str(), value) {
            ("settings" | "publication", Value::Object(map)) => {
                for (name, v) in map {
                    if key == "settings"
                        && (!ALLOWED.contains(&name.as_str()) || !(v.is_string() || v.is_u64()))
                    {
                        continue;
                    }
                    out.insert(format!("{key}.{name}"), v);
                }
            }
            (_, v) => {
                out.insert(key, v);
            }
        }
    }
    out
}

impl Diff {
    pub(crate) fn prune_blocked(&self) -> bool {
        self.remove.iter().any(|v| v.get("blockedBy").is_some())
    }

    /// 書込みの許可が変わる今あるグループと、前後の値（監査に残す）。
    pub(crate) fn group_permission_changes(&self) -> Vec<Value> {
        self.change
            .iter()
            .filter(|v| v["kind"] == "group" && v["field"] == "writable")
            .map(|v| {
                json!({"connection":v["connection"],"group":v["name"],
                    "before":v["before"],"after":v["after"]})
            })
            .collect()
    }

    pub(crate) fn word_block_in_use(&self) -> bool {
        self.in_use
    }

    fn record<T: Resource>(
        &mut self,
        new: &T,
        old: Option<&T>,
        impact: Option<&Impact>,
        owner: Option<&str>,
        bundle: &str,
    ) -> Result<(), FieldError> {
        let (connection, group, name) = new.key();
        let mut entry = json!({"kind":T::KIND,"name":name});
        if !connection.is_empty() {
            entry["connection"] = json!(connection)
        }
        if !group.is_empty() {
            entry["group"] = json!(group)
        }
        if T::KIND == "wordBlock" {
            entry["restPublished"] = json!(true)
        }
        if let Some(impact) = impact {
            entry["undeclaredTagCount"] = json!(impact.undeclared);
            entry["undeclaredWritableTagCount"] = json!(impact.writable);
            if T::KIND == "connection" {
                entry["wordBlockCount"] = json!(impact.blocks)
            }
        }
        let Some(old) = old else {
            entry["after"] = json!(new);
            self.add.push(entry);
            return Ok(());
        };
        let mut before = fields(old);
        let mut after = fields(new);
        // timing の省略は既存の時間指定を外す変更。
        if T::KIND == "wordBlock" && before.contains_key("timing") {
            after.entry("timing".into()).or_insert(Value::Null);
        }
        for (field, v) in after {
            let prior = before.remove(&field).unwrap_or(Value::Null);
            if prior == v {
                continue;
            }
            if owner.is_some_and(|name| name != bundle) {
                return Err(error(
                    "bundle",
                    "別の束が管理する定義は同一内容でのみ参照できます",
                ));
            }
            let mut change = entry.clone();
            // #1583 の不変・参照保護トリガー。手動登録の削除・再作成は行わない。
            if T::KIND == "wordBlock"
                || (impact.is_some_and(|i| i.blocks != 0)
                    && (field == "simulation" || field.starts_with("settings.")))
            {
                self.in_use = true;
                change["blockedBy"] = json!("wordBlockInUse");
            }
            change["manual"] = json!(owner.is_none());
            change["field"] = json!(field);
            change["before"] = prior;
            change["after"] = v;
            self.change.push(change);
        }
        Ok(())
    }
}

fn new_name(key: &str, exists: bool, path: String) -> Result<(), FieldError> {
    if !exists && key.contains('.') {
        return Err(error(
            path,
            "新規の接続名・グループ名にはドットを使用できません",
        ));
    }
    Ok(())
}

/// 「以前の設定で読み取り専用」の印があるタグの名前。
#[derive(Serialize, Debug)]
pub(crate) struct ReadOnlyTag {
    connection: String,
    group: String,
    name: String,
}

/// 保存済みの、印があるすべてのタグを、名前の順で返す（番地の種類とグループの許可によらない）。
pub(crate) fn read_only_marks(snapshot: &Snapshot) -> Vec<ReadOnlyTag> {
    snapshot
        .marked
        .keys()
        .cloned()
        .map(|(connection, group, name)| ReadOnlyTag {
            connection,
            group,
            name,
        })
        .collect()
}

/// 適用した後に書込みを許可しているグループの中の、印だけが理由で書けないタグを、名前の順で返す。
/// 宣言にあるグループは宣言の許可を見て、宣言に無いタグも含む。
/// 宣言に無いグループは保存済みの許可を見て、宣言したタグだけを含む。
/// 束は印を外せないので、許可しても書けないままのタグとして示す。
pub(crate) fn read_only_tags(
    registry: &banto_driver_api::DriverRegistry,
    snapshot: &Snapshot,
    desired: &Bundle,
) -> Vec<ReadOnlyTag> {
    let groups = index(&desired.groups);
    let declared = index(&desired.tags);
    let saved_groups = index(&snapshot.saved.groups);
    let saved = index(&snapshot.saved.tags);
    snapshot
        .marked
        .iter()
        .filter(|((connection, group, name), stored)| {
            let key = (connection.as_str(), group.as_str(), name.as_str());
            let group_key = (key.0, "", key.1);
            let writable = match groups.get(&group_key) {
                Some(g) => g.writable,
                None => {
                    declared.contains_key(&key)
                        && saved_groups.get(&group_key).is_some_and(|g| g.writable)
                }
            };
            if !writable {
                return false;
            }
            let Some(conn) = snapshot.connection_rows.get(connection) else {
                return false;
            };
            let blocked = |row| crate::write_permission::blocked_only_by_mark(registry, conn, row);
            match declared.get(&key) {
                Some(t) => blocked(&banto_tags::Tag {
                    address: t.address.clone(),
                    data_type: t.data_type.clone(),
                    ..(*stored).clone()
                }),
                None => {
                    let removed = desired.prune
                        && saved.get(&key).is_some_and(|t| {
                            snapshot.ownership.removable(*t, &desired.bundle).is_some()
                        });
                    !removed && blocked(stored)
                }
            }
        })
        .map(|((connection, group, name), _)| ReadOnlyTag {
            connection: connection.clone(),
            group: group.clone(),
            name: name.clone(),
        })
        .collect()
}

pub(crate) fn compare(snapshot: &Snapshot, desired: &Bundle) -> Result<Diff, FieldError> {
    let saved = &snapshot.saved;
    let connections = index(&saved.connections);
    let groups = index(&saved.groups);
    let tags = index(&saved.tags);
    let mut blocks = index(&saved.word_blocks);
    let new_connections = index(&desired.connections);
    let new_groups = index(&desired.groups);
    let new_tags = index(&desired.tags);
    let new_blocks = index(&desired.word_blocks);
    let mut diff = Diff::default();
    if desired.prune {
        prune::plan(snapshot, desired, &mut diff)?;
        // 外部名の衝突・時間設定・親の保護は全て削除後に残るワード列で判定する。
        // 削除を妨げる未完了の書込みは plan が remove[].blockedBy に残す。
        blocks.retain(|key, w| {
            new_blocks.contains_key(key)
                || snapshot.ownership.removable(*w, &desired.bundle).is_none()
        });
    }
    let resolve = |name: &str| {
        new_connections
            .get(&("", "", name))
            .or_else(|| connections.get(&("", "", name)))
            .copied()
            .filter(|c| c.protocol == SLMP)
    };
    const PARENT: &str = "参照先の SLMP 接続がありません";
    for (i, c) in desired.connections.iter().enumerate() {
        let old = connections.get(&c.key());
        if old.is_some_and(|row| row.protocol != SLMP) {
            return Err(error(
                format!("connections[{i}].protocol"),
                "他方式の接続を置き換えることはできません",
            ));
        }
        new_name(&c.name, old.is_some(), format!("connections[{i}].name"))?;
    }
    for (i, g) in desired.groups.iter().enumerate() {
        if resolve(&g.connection).is_none() {
            return Err(error(format!("groups[{i}].connection"), PARENT));
        }
        new_name(
            &g.name,
            groups.contains_key(&g.key()),
            format!("groups[{i}].name"),
        )?;
    }

    let mut effects = HashMap::<(&str, &str), Impact>::new();
    let mut counts = HashMap::new();
    let mut external = HashSet::new();
    // グループを不許可にすると書けなくなる、宣言に無い生存信号（設計 §4.5）。
    let mut stopped = HashMap::<_, Vec<&str>>::new();
    for t in &saved.tags {
        if new_tags.contains_key(&t.key())
            || (desired.prune && snapshot.ownership.removable(t, &desired.bundle).is_some())
        {
            continue;
        }
        external.insert(external_name(&t.connection, &t.group, &t.name));
        let writable = snapshot.effective_writable.contains(&tag_key(t));
        if writable && t.write_kind == WRITE_KIND_HEARTBEAT {
            let group = (t.connection.as_str(), "", t.group.as_str());
            stopped.entry(group).or_default().push(&t.name);
        }
        for parent in [
            (t.connection.as_str(), ""),
            (t.connection.as_str(), t.group.as_str()),
        ] {
            let effect = effects.entry(parent).or_default();
            effect.undeclared += 1;
            effect.writable += usize::from(writable);
        }
        if t.enabled && t.data_type != banto_tags::STRING_DATA_TYPE {
            *counts.entry((&t.connection, &t.group)).or_insert(0usize) += 1;
        }
    }
    for (i, g) in desired.groups.iter().enumerate() {
        if let Some(names) = stopped.get(&g.key()).filter(|_| !g.writable) {
            return Err(FieldError {
                field: format!("groups[{i}].writable"),
                message: format!(
                    "生存信号のタグ（{}）が書けなくなるため、このグループの書込みを不許可にできません。先に生存信号のタグを別のグループへ移すか、生存信号の設定を外してください",
                    names.join("、")
                ),
            });
        }
    }
    for (i, t) in desired.tags.iter().enumerate() {
        if resolve(&t.connection).is_none() {
            return Err(error(format!("tags[{i}].connection"), PARENT));
        }
        let parent = (t.connection.as_str(), "", t.group.as_str());
        if !groups.contains_key(&parent) && !new_groups.contains_key(&parent) {
            return Err(error(
                format!("tags[{i}].group"),
                "参照先の収集グループがありません",
            ));
        }
        // 適用した後のグループの許可と印で、書けない生存信号が新しく生まれないかを見る（設計
        // §4.5）。前から書けない生存信号は、断る理由にしない。
        let key = tag_key(t);
        if t.write_kind == WRITE_KIND_HEARTBEAT
            && !(tags
                .get(&t.key())
                .is_some_and(|old| old.write_kind == WRITE_KIND_HEARTBEAT)
                && !snapshot.effective_writable.contains(&key))
        {
            let allowed = new_groups
                .get(&parent)
                .or_else(|| groups.get(&parent))
                .is_some_and(|g| g.writable);
            let refusal = if !allowed {
                Some("このグループは書込みを許可しないため、生存信号を置けません。書込みを許可するグループに置いてください")
            } else if snapshot.marked.contains_key(&key) {
                Some("このタグは「以前の設定で読み取り専用」のため、生存信号にできません。先に画面で「グループの設定に合わせる」を実行してください")
            } else {
                None
            };
            if let Some(message) = refusal {
                return Err(error(format!("tags[{i}].writeKind"), message));
            }
        }
        let name = external_name(&t.connection, &t.group, &t.name);
        if snapshot.non_plc.contains(&name)
            || tags
                .get(&t.key())
                .is_some_and(|old| old.data_type == banto_tags::STRING_DATA_TYPE)
        {
            return Err(error(
                format!("tags[{i}].name"),
                "PLC の数値・ビット以外のタグは変更できません",
            ));
        }
        if blocks.contains_key(&("", "", name.as_str())) || !external.insert(name) {
            return Err(error(format!("tags[{i}].name"), DUPLICATE));
        }
        if t.enabled {
            let count = counts.entry((&t.connection, &t.group)).or_default();
            *count += 1;
            if *count > MAX_COLLECTED_TAGS_PER_GROUP {
                return Err(error(
                    format!("tags[{i}].group"),
                    "既存タグを含めると収集タグ数が上限を超えます",
                ));
            }
        }
    }
    let mut timings = HashMap::new();
    for w in blocks.values() {
        effects
            .entry((w.connection.as_str(), ""))
            .or_default()
            .blocks += 1;
        if !new_blocks.contains_key(&w.key()) {
            timings.insert(&w.connection, w.timing);
        }
    }
    for (i, w) in desired.word_blocks.iter().enumerate() {
        if !resolve(&w.connection).is_some_and(|c| c.enabled && !c.simulation) {
            return Err(error(
                format!("wordBlocks[{i}].connection"),
                "有効な非模擬 SLMP 接続が必要です",
            ));
        }
        if external.contains(&w.name) || snapshot.non_plc.contains(&w.name) {
            return Err(error(format!("wordBlocks[{i}].name"), DUPLICATE));
        }
        if timings.get(&w.connection).is_some_and(|t| *t != w.timing) {
            return Err(error(
                format!("wordBlocks[{i}].timing"),
                "保存済みのワード列と時間設定が異なります",
            ));
        }
    }
    let zero = Impact::default();
    for (key, c) in new_connections {
        diff.record(
            c,
            connections.get(&key).copied(),
            Some(effects.get(&(c.name.as_str(), "")).unwrap_or(&zero)),
            snapshot.ownership.owner(c),
            &desired.bundle,
        )?;
    }
    for (key, g) in new_groups {
        diff.record(
            g,
            groups.get(&key).copied(),
            Some(
                effects
                    .get(&(g.connection.as_str(), g.name.as_str()))
                    .unwrap_or(&zero),
            ),
            snapshot.ownership.owner(g),
            &desired.bundle,
        )?;
    }
    for (key, t) in new_tags {
        diff.record(
            t,
            tags.get(&key).copied(),
            None,
            snapshot.ownership.owner(t),
            &desired.bundle,
        )?;
    }
    for (key, w) in new_blocks {
        diff.record(
            w,
            blocks.get(&key).copied(),
            None,
            snapshot.ownership.owner(w),
            &desired.bundle,
        )?;
    }
    Ok(diff)
}
