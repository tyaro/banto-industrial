use super::*;

fn declaration(input: Value) -> Bundle {
    let drivers = crate::test_support::test_drivers();
    let mut body = json!({"version":2,"bundle":"project"});
    for (k, v) in input.as_object().unwrap() {
        body[k] = v.clone();
    }
    crate::config_bundle::parse(&drivers.registry, &serde_json::to_vec(&body).unwrap()).unwrap()
}

fn connection() -> Value {
    json!({"name":"line","enabled":true,"simulation":false,"protocol":"slmp","settings":{"host":"192.0.2.1","port":5007}})
}
fn group() -> Value {
    json!({"connection":"line","name":"status","periodMs":500,"enabled":true,"writable":true,
        "publication":{"rest":false,"mcp":false,"grpc":false,"opcua":false,"mqtt":false}})
}
fn tag(name: &str) -> Value {
    json!({"connection":"line","group":"status","name":name,"enabled":true,
        "writeKind":"normal","address":"D10","dataType":"i16"})
}
fn block() -> Value {
    json!({"name":"line.plan.rows","connection":"line","address":"ZR100","writable":true,"wordCount":32})
}
fn snapshot() -> Snapshot {
    Snapshot {
        references: Default::default(),
        expressions: Default::default(),
        ownership: Default::default(),
        saved: declaration(
            json!({"connections":[connection()],"groups":[group()],"tags":[tag("a"),tag("b")],"wordBlocks":[block()]}),
        ),
        non_plc: HashSet::new(),
        effective_writable: [("line".into(), "status".into(), "a".into())].into(),
        marked: Default::default(),
        connection_rows: Default::default(),
        pending: false,
        revision: "41".into(),
    }
}

#[test]
fn manual_rows_are_not_pruned_and_period_diff_counts_undeclared_tags() {
    let snapshot = snapshot();
    let unchanged = declaration(
        json!({"prune":true,"connections":[],"groups":[group()],"tags":[tag("b")],"wordBlocks":[]}),
    );
    let diff = compare(&snapshot, &unchanged).unwrap();
    assert_eq!(json!(diff), json!({"add":[],"change":[],"remove":[]}));
    let mut changed = unchanged;
    changed.groups[0].period_ms = 1000;
    let diff = compare(&snapshot, &changed).unwrap();
    assert_eq!(
        diff.change,
        vec![
            json!({"kind":"group","connection":"line","name":"status","field":"periodMs",
        "before":500,"after":1000,"manual":true,"undeclaredTagCount":1,"undeclaredWritableTagCount":1})
        ]
    );
    assert!(!diff.word_block_in_use());
}

#[test]
fn stable_field_diffs_do_not_copy_saved_secrets_or_internal_ids() {
    let mut snapshot = snapshot();
    snapshot.saved.connections[0]
        .settings
        .insert("password".into(), json!("secret"));
    let mut c = connection();
    c["settings"]["port"] = json!(5009);
    let mut g = group();
    g["publication"]["rest"] = json!(true);
    let desired = declaration(json!({"connections":[c],"groups":[g],"tags":[tag("z"),tag("c")]}));
    let diff = compare(&snapshot, &desired).unwrap();
    assert_eq!(diff.add[0]["name"], "c");
    assert_eq!(diff.add[1]["name"], "z");
    assert_eq!(diff.change.len(), 2);
    assert_eq!(diff.change[0]["field"], "settings.port");
    assert_eq!(diff.change[0]["wordBlockCount"], 1);
    assert_eq!(diff.change[0]["blockedBy"], "wordBlockInUse");
    assert_eq!(diff.change[1]["field"], "publication.rest");
    assert_eq!(diff.change[1]["undeclaredTagCount"], 2);
    assert_eq!(diff.change[1]["undeclaredWritableTagCount"], 1);
    assert!(diff.word_block_in_use());
    let serialized = serde_json::to_string(&diff).unwrap();
    for banned in ["secret", "password", "connectionId", "groupId", "tagId"] {
        assert!(!serialized.contains(banned));
    }
}

#[test]
fn reference_errors_use_input_indices_and_check_saved_namespace() {
    let mut saved = snapshot();
    let mut bad = tag("c");
    bad["group"] = json!("missing");
    let tags = declaration(json!({"tags":[tag("z"),bad]}));
    assert_eq!(compare(&saved, &tags).unwrap_err().field, "tags[1].group");
    let mut conflict = block();
    conflict["name"] = json!("line.status.a");
    let blocks = declaration(json!({"wordBlocks":[conflict]}));
    assert_eq!(
        compare(&saved, &blocks).unwrap_err().field,
        "wordBlocks[0].name"
    );
    saved.non_plc.insert("line.status.a".into());
    let desired = declaration(json!({"tags":[tag("a")]}));
    assert_eq!(compare(&saved, &desired).unwrap_err().field, "tags[0].name");
    saved.saved.connections[0].protocol = "modbus-tcp".into();
    assert_eq!(
        compare(&saved, &desired).unwrap_err().field,
        "tags[0].connection"
    );
    let desired = declaration(json!({"connections":[connection()]}));
    assert_eq!(
        compare(&saved, &desired).unwrap_err().field,
        "connections[0].protocol"
    );
}

#[test]
fn timing_of_other_blocks_and_immutable_definitions_are_respected() {
    let saved = snapshot();
    let mut b = block();
    b["wordCount"] = json!(64);
    let desired = declaration(json!({"wordBlocks":[b]}));
    let diff = compare(&saved, &desired).unwrap();
    assert!(diff.word_block_in_use());
    assert_eq!(diff.change[0]["field"], "wordCount");
    let mut extra = block();
    extra["name"] = json!("line.other.rows");
    let added = declaration(json!({"wordBlocks":[extra]}));
    assert_eq!(
        compare(&saved, &added).unwrap().add[0]["restPublished"],
        true
    );
    extra["timing"] = json!({"deadlineMs":100,"stepMs":10,"reserveMs":20});
    let desired = declaration(json!({"wordBlocks":[extra]}));
    assert_eq!(
        compare(&saved, &desired).unwrap_err().field,
        "wordBlocks[0].timing"
    );
}

#[test]
fn group_capacity_counts_retained_tags_and_replaces_updated_rows() {
    let mut saved = snapshot();
    let tags = (0..MAX_COLLECTED_TAGS_PER_GROUP)
        .map(|i| tag(&format!("t{i}")))
        .collect::<Vec<_>>();
    saved.saved.tags = declaration(json!({"tags":tags})).tags;
    let mut add = declaration(json!({"tags":[tag("new")]}));
    assert_eq!(compare(&saved, &add).unwrap_err().field, "tags[0].group");
    let mut disabled = declaration(json!({"tags":[tag("t0")]}));
    disabled.tags[0].enabled = false;
    add.tags.extend(disabled.tags);
    assert_eq!(compare(&saved, &add).unwrap().add.len(), 1);
}

fn heartbeat(name: &str) -> Value {
    let mut row = tag(name);
    row["writeKind"] = json!("heartbeat");
    row
}

fn group_with(writable: bool) -> Value {
    let mut row = group();
    row["writable"] = json!(writable);
    row
}

/// 生存信号は、保存済みでなく、適用した後の許可と印で見る（設計 §4.5）。
#[test]
fn heartbeats_are_judged_by_the_permission_after_the_bundle() {
    let field = |snapshot: &Snapshot, body: Value| {
        compare(snapshot, &declaration(body))
            .err()
            .map(|err| err.field)
    };
    let refused = Some("tags[0].writeKind".to_owned());
    let mut off = snapshot();
    off.saved.groups[0].writable = false;
    off.effective_writable.clear();
    // 保存済みは不許可。宣言が許可すれば置ける。グループが宣言に無ければ保存済みの値で見る。
    let on = json!({"groups":[group_with(true)],"tags":[heartbeat("new")]});
    assert_eq!(field(&off, on), None);
    assert_eq!(field(&off, json!({"tags":[heartbeat("new")]})), refused);
    // 保存済みは許可。宣言が不許可にするなら、新しいものも、今ある書けるものも断る。
    let on = snapshot();
    for name in ["new", "a"] {
        let body = json!({"groups":[group_with(false)],"tags":[heartbeat(name)]});
        assert_eq!(field(&on, body), refused, "{name}");
    }
    // 新しいグループも、宣言の値で見る。
    let mut new_group = group_with(false);
    new_group["name"] = json!("extra");
    let mut row = heartbeat("new");
    row["group"] = json!("extra");
    let body = json!({"groups":[new_group],"tags":[row]});
    assert_eq!(field(&on, body), refused);

    // 許可しても印が残るタグ（`b`）は、生存信号にできない。印の無いタグはできる。
    let mut marked = snapshot();
    let row = marked_row("b");
    marked
        .marked
        .insert(("line".into(), "status".into(), "b".into()), row);
    let body = |name| json!({"groups":[group_with(true)],"tags":[heartbeat(name)]});
    assert_eq!(field(&marked, body("b")), refused);
    assert_eq!(field(&marked, body("a")), None);
    // 前から生存信号で、前から書けないものは、不許可でも印があっても断らない。
    marked.saved.tags[1].write_kind = "heartbeat".into();
    assert_eq!(field(&marked, body("b")), None);
    let body = json!({"groups":[group_with(false)],"tags":[heartbeat("b")]});
    assert_eq!(field(&marked, body), None);
}

#[test]
fn a_group_cannot_be_turned_off_under_an_undeclared_working_heartbeat() {
    let mut saved = snapshot();
    saved.saved.tags[0].write_kind = "heartbeat".into();
    saved.saved.tags[1].write_kind = "heartbeat".into();
    let mut other = group_with(true);
    other["name"] = json!("other");
    // `b` は前から書けないので、名前を出さない。
    let off = declaration(json!({"groups":[other, group_with(false)]}));
    let err = compare(&saved, &off).unwrap_err();
    assert_eq!(err.field, "groups[1].writable");
    assert!(err.message.contains("（a）"), "{}", err.message);
    // 通常のタグに替える宣言と、書けない生存信号だけのグループは通す。
    let normal = declaration(json!({"groups":[group_with(false)],"tags":[tag("a")]}));
    compare(&saved, &normal).unwrap();
    saved.effective_writable.clear();
    compare(&saved, &off).unwrap();
}

/// 印のある `name` の行。
fn marked_row(name: &str) -> banto_tags::Tag {
    serde_json::from_value(json!({
        "id":2,"name":name,"collectionGroupId":1,"address":"D10","dataType":"i16","enabled":true,
        "writable":false,"writeKind":"heartbeat","tagKind":"plc","expression":null,"retain":false,
        "stringLength":null,"stringEncoding":"utf8","rawLo":null,"rawHi":null,"engLo":null,
        "engHi":null,"unit":null,"decimals":0,"comment":"","revision":1
    }))
    .unwrap()
}
