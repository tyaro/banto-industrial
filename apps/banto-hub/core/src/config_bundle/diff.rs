//! 保存済みと宣言を名前で重ね、残る設定への影響も含めて比較する。
//! 他の束の定義は一致参照だけを許す。削除は管理範囲内の未変更行だけ。
mod prune;
#[cfg(test)]
mod tests;
use super::{
    error, external_name, snapshot::Snapshot, Bundle, FieldError, Resource, Serialize, Value,
    ALLOWED, DUPLICATE, MAX_COLLECTED_TAGS_PER_GROUP, SLMP,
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
    for t in &saved.tags {
        if new_tags.contains_key(&t.key())
            || (desired.prune && snapshot.ownership.removable(t, &desired.bundle).is_some())
        {
            continue;
        }
        external.insert(external_name(&t.connection, &t.group, &t.name));
        let writable = snapshot.effective_writable.contains(&(
            t.connection.clone(),
            t.group.clone(),
            t.name.clone(),
        ));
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
        // 生存信号を、書込みを許可していないグループへ新しく置くことはできない（設計 §4.5）。
        // 新しいグループは許可で作るので、今あるグループだけを見る。
        if t.write_kind == banto_tags::WRITE_KIND_HEARTBEAT
            && snapshot
                .denied_groups
                .contains(&(t.connection.clone(), t.group.clone()))
            && tags
                .get(&t.key())
                .is_none_or(|old| old.write_kind != banto_tags::WRITE_KIND_HEARTBEAT)
        {
            return Err(error(
                format!("tags[{i}].writeKind"),
                "このグループは書込みを許可していないため、生存信号を置けません。書込みを許可しているグループに置いてください",
            ));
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
