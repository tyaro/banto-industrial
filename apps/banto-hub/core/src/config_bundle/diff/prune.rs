//! 子を含む削除対象を先に確定し、残る設定・追加する設定からの参照を照合する。
use super::*;

fn candidate<T: Resource>(
    snapshot: &Snapshot,
    desired: &Bundle,
    diff: &mut Diff,
    row: &T,
    mut refs: Vec<Value>,
) {
    let Some(id) = snapshot.ownership.removable(row, &desired.bundle) else {
        return;
    };
    if let Some(from) = snapshot.references.get(&(T::KIND, id)) {
        refs.extend_from_slice(from);
    }
    let (connection, group, name) = row.key();
    let mut entry = json!({"kind":T::KIND,"name":name,"before":row});
    if !connection.is_empty() {
        entry["connection"] = json!(connection);
    }
    if !group.is_empty() {
        entry["group"] = json!(group);
    }
    if !refs.is_empty() {
        entry["blockedBy"] = json!(refs);
    }
    diff.remove.push(entry);
    diff.deletions.entry(T::KIND).or_default().push(id);
}

pub(super) fn plan(
    snapshot: &Snapshot,
    desired: &Bundle,
    diff: &mut Diff,
) -> Result<(), FieldError> {
    let saved = &snapshot.saved;
    let mut from_tags = HashMap::<_, Vec<Value>>::new();
    let mut from_children = HashMap::<_, Vec<Value>>::new();
    let mut from_computed = HashMap::<String, Vec<Value>>::new();
    for (name, source) in &snapshot.expressions {
        let expr = banto_expr::compile(source)
            .map_err(|_| error("prune", "演算タグの参照を確認できません"))?;
        for target in expr.referenced_tags() {
            from_computed
                .entry(target.to_string())
                .or_default()
                .push(json!({"kind":"computed","name":name}));
        }
    }
    let tags = index(&desired.tags);
    for t in &saved.tags {
        if tags.contains_key(&t.key()) {
            continue;
        }
        if snapshot.ownership.removable(t, &desired.bundle).is_some() {
            let name = external_name(&t.connection, &t.group, &t.name);
            candidate(
                snapshot,
                desired,
                diff,
                t,
                from_computed.remove(&name).unwrap_or_default(),
            );
        } else {
            from_tags
                .entry((&t.connection, &t.group))
                .or_default()
                .push(json!({"kind":"tag","name":t.name}));
        }
    }
    for t in tags.values() {
        from_tags
            .entry((&t.connection, &t.group))
            .or_default()
            .push(json!({"kind":"tag","name":t.name}));
    }
    let groups = index(&desired.groups);
    for g in &saved.groups {
        if groups.contains_key(&g.key()) {
            continue;
        }
        if snapshot.ownership.removable(g, &desired.bundle).is_some() {
            candidate(
                snapshot,
                desired,
                diff,
                g,
                from_tags
                    .remove(&(&g.connection, &g.name))
                    .unwrap_or_default(),
            );
        } else {
            from_children
                .entry(&g.connection)
                .or_default()
                .push(json!({"kind":"group","name":g.name}));
        }
    }
    for g in groups.values() {
        from_children
            .entry(&g.connection)
            .or_default()
            .push(json!({"kind":"group","name":g.name}));
    }
    let blocks = index(&desired.word_blocks);
    for b in &saved.word_blocks {
        if blocks.contains_key(&b.key()) {
            continue;
        }
        if snapshot.ownership.removable(b, &desired.bundle).is_some() {
            candidate(snapshot, desired, diff, b, Vec::new());
        } else {
            from_children
                .entry(&b.connection)
                .or_default()
                .push(json!({"kind":"wordBlock","name":b.name}));
        }
    }
    for b in blocks.values() {
        from_children
            .entry(&b.connection)
            .or_default()
            .push(json!({"kind":"wordBlock","name":b.name}));
    }
    let connections = index(&desired.connections);
    for c in &saved.connections {
        if !connections.contains_key(&c.key()) {
            candidate(
                snapshot,
                desired,
                diff,
                c,
                from_children.remove(&c.name).unwrap_or_default(),
            );
        }
    }
    Ok(())
}
