//! 種類ごとの表。経路どうしの一致は `crate::write_path` の試験（`admin_ui_target`）で見る。

use super::*;
use crate::test_support::{plc_conn, test_drivers, FakePlcDriver};
use banto_driver_api::DriverEntry;
use std::sync::Arc;
use WriteCapability::{DriverReadOnly, ReadOnly, Unknown, Writable};

fn group(writable: bool) -> CollectionGroup {
    CollectionGroup {
        id: 1,
        name: "g".into(),
        plc_connection_id: 1,
        period_ms: 1_000,
        enabled: true,
        writable,
        query_sql: None,
    }
}

fn tag(tag_kind: &str, address: &str, data_type: &str, stored_writable: bool) -> Tag {
    Tag {
        id: 1,
        name: "t".into(),
        comment: String::new(),
        collection_group_id: 1,
        address: address.into(),
        data_type: data_type.into(),
        string_length: None,
        string_encoding: "utf8".into(),
        raw_lo: None,
        raw_hi: None,
        eng_lo: None,
        eng_hi: None,
        unit: None,
        decimals: 0,
        enabled: true,
        stored_writable,
        write_kind: banto_tags::WRITE_KIND_NORMAL.into(),
        tag_kind: tag_kind.into(),
        expression: None,
        retain: false,
        revision: 1,
    }
}

#[test]
fn acceptance_4_a_tag_needs_the_group_the_flag_and_a_writable_kind() {
    let registry = test_drivers().registry;
    for (protocol, kind, address, data_type, capability) in [
        ("slmp", "plc", "D100", "i16", Writable),
        ("slmp", "plc", " D100 ", "i16", Writable),
        ("modbus-tcp", "plc", "40001", "i16", Writable),
        ("modbus-tcp", "plc", "00001", "bit", Writable),
        ("modbus-tcp", "plc", "10001", "bit", ReadOnly),
        ("modbus-tcp", "plc", "30001", "i16", ReadOnly),
        ("virtual", "internal", "", "f32", Writable),
        ("virtual", "computed", "", "f32", ReadOnly),
        ("postgres", "db", "col", "f32", ReadOnly),
        ("push", "plc", "line.temp", "f32", ReadOnly),
        // ドライバが無い・番地を解釈できない・番地を持たない接続の下の PLC タグ。
        ("no-driver", "plc", "D100", "i16", Unknown),
        ("modbus-tcp", "plc", "bogus", "i16", Unknown),
        ("modbus-tcp", "plc", "", "i16", Unknown),
        ("modbus-tcp", "plc", "40001", "no-type", Unknown),
        ("virtual", "plc", "40001", "i16", Unknown),
    ] {
        let conn = plc_conn(1, protocol, 1);
        for stored in [true, false] {
            let tag = tag(kind, address, data_type, stored);
            let case = format!("{protocol} {kind} {address:?} {data_type} stored={stored}");
            assert_eq!(
                write_capability(&registry, &conn.protocol, &tag),
                capability,
                "{case}"
            );
            for allowed in [true, false] {
                assert_eq!(
                    effective_writable(&registry, &conn, &group(allowed), &tag),
                    allowed && stored && capability == Writable,
                    "{case} group={allowed}"
                );
            }
        }
    }
}

#[test]
fn a_driver_without_the_write_capability_makes_a_writable_address_read_only() {
    for (driver, capability) in [
        (FakePlcDriver::new("modbus-tcp").read_only(), DriverReadOnly),
        (FakePlcDriver::new("modbus-tcp"), Writable),
    ] {
        let mut registry = DriverRegistry::new();
        registry
            .register(DriverEntry::session(Arc::new(driver)))
            .unwrap();
        let conn = plc_conn(1, "modbus-tcp", 1);
        let tag_at = |address| tag("plc", address, "i16", true);
        assert_eq!(
            write_capability(&registry, &conn.protocol, &tag_at("40001")),
            capability
        );
        assert_eq!(
            effective_writable(&registry, &conn, &group(true), &tag_at("40001")),
            capability == Writable
        );
        for (address, capability) in [("30001", ReadOnly), ("bogus", Unknown)] {
            assert_eq!(
                write_capability(&registry, &conn.protocol, &tag_at(address)),
                capability
            );
        }
    }
}

/// 理由は、種類（種類・番地・ドライバ・不明）、グループの許可、印の順。`writable` は理由が無い
/// ことと一致し、`effective_writable` とも食い違わない。理由が `group`・`readOnlyMark` の印の
/// あるタグが、印を外す口の対象（書ける種類で印のあるタグ）になる。
#[test]
fn the_reason_puts_what_the_group_cannot_fix_first() {
    // 書ける種類は、設定だけで決まる。
    let drivers = crate::test_support::drivers_with_read_only_slmp();
    for (protocol, kind, address, by_kind) in [
        ("modbus-tcp", "plc", "40001", None),
        ("virtual", "internal", "", None),
        ("virtual", "computed", "", Some("kind")),
        ("postgres", "db", "col", Some("kind")),
        ("push", "plc", "line.temp", Some("kind")),
        ("modbus-tcp", "plc", "30001", Some("address")),
        ("slmp", "plc", "D100", Some("driver")),
        ("no-driver", "plc", "D100", Some("unknown")),
        ("modbus-tcp", "plc", "bogus", Some("unknown")),
    ] {
        let conn = plc_conn(1, protocol, 1);
        for (allowed, stored, by_setting) in [
            (true, true, None),
            (false, true, Some("group")),
            (true, false, Some("readOnlyMark")),
            (false, false, Some("group")),
        ] {
            let case = format!("{protocol} {address:?} group={allowed} stored={stored}");
            let (group, tag) = (group(allowed), tag(kind, address, "i16", stored));
            let shown = tag_responses(
                &drivers.registry,
                std::slice::from_ref(&conn),
                std::slice::from_ref(&group),
                vec![tag.clone()],
            );
            let shown = serde_json::to_value(&shown[0]).unwrap();
            let reason = by_kind.or(by_setting);
            assert_eq!(shown["notWritableReason"].as_str(), reason, "{case}");
            assert_eq!(shown["writable"], reason.is_none(), "{case}");
            assert_eq!(
                effective_writable(&drivers.registry, &conn, &group, &tag),
                reason.is_none(),
                "{case}"
            );
            assert_eq!(
                shown["readOnlyMark"] == true && matches!(reason, Some("group" | "readOnlyMark")),
                !stored && write_capability(&drivers.registry, &conn.protocol, &tag) == Writable,
                "{case}"
            );
        }
    }
}

/// グループか接続の行が無いタグも、書けない理由を持つ。
#[test]
fn a_tag_without_its_group_or_connection_is_unknown() {
    let registry = test_drivers().registry;
    for groups in [vec![], vec![group(true)]] {
        let tags = vec![tag("internal", "", "f32", true)];
        let shown = tag_responses(&registry, &[], &groups, tags);
        let shown = serde_json::to_value(&shown[0]).unwrap();
        assert_eq!(shown["writable"], false);
        assert_eq!(shown["notWritableReason"], "unknown");
    }
}

/// 印が失われると困るタグだけを、理由を分けて数える。印の無いタグと、どのドライバでも書けない
/// 種類は数えない。
#[test]
fn only_marks_that_could_become_writable_elsewhere_are_blocked() {
    use BlockedReason::{Clearable, Unknown};
    let drivers = crate::test_support::drivers_with_read_only_slmp();
    let cases = [
        ("modbus-tcp", "plc", "40001", Some(Clearable)),
        ("virtual", "internal", "", Some(Clearable)),
        ("modbus-tcp", "plc", "30001", None),
        ("virtual", "computed", "", None),
        ("postgres", "db", "col", None),
        ("push", "plc", "line.temp", None),
        ("no-driver", "plc", "D100", Some(Unknown)),
        ("modbus-tcp", "plc", "bogus", Some(Unknown)),
        // ドライバに書込みの能力が無いだけ。
        ("slmp", "plc", "D100", Some(Unknown)),
    ];
    let mut snapshot = RegistrySnapshot::default();
    let mut expected = Vec::new();
    for (i, (protocol, kind, address, reason)) in (1_i64..).zip(cases) {
        let mut conn = plc_conn(i, protocol, 1);
        conn.name = format!("c{i}");
        snapshot.connections.push(conn);
        snapshot.groups.push(CollectionGroup {
            id: 10 * i,
            name: format!("g{i}"),
            plc_connection_id: i,
            // グループの許可は関係しない。
            ..group(i % 2 == 0)
        });
        for (id, stored) in [(100 * i, false), (100 * i + 1, true)] {
            snapshot.tags.push(Tag {
                id,
                name: format!("t{id}"),
                collection_group_id: 10 * i,
                ..tag(kind, address, "i16", stored)
            });
        }
        expected.extend(reason.map(|reason| BlockedReadOnlyTag {
            id: 100 * i,
            name: format!("t{}", 100 * i),
            group_id: 10 * i,
            connection_name: format!("c{i}"),
            group_name: format!("g{i}"),
            reason,
        }));
    }
    assert_eq!(
        blocked_read_only_tags(&drivers.registry, &snapshot),
        expected
    );
}

/// タグを読んだ後に、別の接続がタグの移動・改名とグループの許可の切り替えを commit しても、
/// 応答の行・件数・順・実効値は変更の前のままそろう。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tag_list_is_read_in_one_generation_of_tags_and_groups() {
    let registry = test_drivers().registry;
    let dir = tempfile::tempdir().unwrap();
    let pool = banto_storage::connect_sqlite(dir.path().join("list.sqlite3"))
        .await
        .unwrap();
    banto_tags::migrate(&pool).await.unwrap();
    for sql in [
        "INSERT INTO plc_connections (id, name, protocol, enabled, simulation, settings, \
         settings_version) VALUES (1, 'c', 'modbus-tcp', 1, 0, \
         '{\"host\":\"127.0.0.1\",\"port\":502,\"unit_id\":1,\"word_order\":\"high_low\"}', 1)",
        "INSERT INTO collection_groups (id, name, plc_connection_id, period_ms, writable) \
         VALUES (1, 'g1', 1, 1000, 1), (2, 'g2', 1, 1000, 0)",
        "INSERT INTO tags (id, name, collection_group_id, address, data_type, writable) \
         VALUES (1, 'a', 1, '40001', 'i16', 1), (2, 'b', 1, '40002', 'i16', 0), \
         (3, 'c', 1, '40003', 'i16', 1)",
    ] {
        sqlx::query(sql).execute(&pool).await.unwrap();
    }
    let params = || -> ListParams {
        serde_json::from_value(serde_json::json!({
            "sort": [{"field": "name", "direction": "asc"}],
            "filters": [{"field": "collectionGroupId", "op": "eq", "value": 1}],
        }))
        .unwrap()
    };
    let json = |listed: ListResult<TagResponse>| serde_json::to_value(listed).unwrap();
    let rows = |listed: &serde_json::Value| -> Vec<(String, i64, bool, bool)> {
        listed["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["name"].as_str().unwrap().to_string(),
                    row["collectionGroupId"].as_i64().unwrap(),
                    row["writable"].as_bool().unwrap(),
                    row["readOnlyMark"].as_bool().unwrap(),
                )
            })
            .collect()
    };
    let row = |name: &str, group, writable, mark| (name.to_string(), group, writable, mark);

    let writer = pool.clone();
    let listed = read_tag_list_between(&pool, &registry, params(), || async move {
        let mut tx = writer.begin().await.unwrap();
        for sql in [
            "UPDATE tags SET collection_group_id = 2, name = 'z' WHERE id = 1",
            "UPDATE collection_groups SET writable = 1 - writable",
        ] {
            sqlx::query(sql).execute(&mut *tx).await.unwrap();
        }
        tx.commit().await.unwrap();
    })
    .await
    .unwrap();
    let listed = json(listed);
    assert_eq!(listed["totalCount"], 3);
    assert_eq!(
        rows(&listed),
        [
            row("a", 1, true, false),
            row("b", 1, false, true),
            row("c", 1, true, false),
        ]
    );

    let after = json(read_tag_list(&pool, &registry, params()).await.unwrap());
    assert_eq!(after["totalCount"], 2);
    assert_eq!(
        rows(&after),
        [row("b", 1, false, true), row("c", 1, false, false)]
    );
    let moved = read_tag_response(&pool, &registry, 1).await.unwrap();
    let moved = serde_json::to_value(moved).unwrap();
    assert_eq!(
        (
            &moved["name"],
            &moved["collectionGroupId"],
            &moved["writable"]
        ),
        (&"z".into(), &2.into(), &true.into())
    );
    pool.close().await;
}

/// 設計 §4.5: 新しく書けるようになるのは、新しい書けるタグ、変更の前に同じ ID で書けなかった
/// タグ、書込みの経路が増えるグループへ移ったタグだけ。2 番のグループだけが不許可で、書込みの
/// 経路は [`ROUTES`]。
#[test]
fn only_tags_that_were_not_writable_before_are_newly_writable() {
    /// グループの ID と、公開中の書込みの経路。
    const ROUTES: [(i64, &[&str]); 6] = [
        (1, &["rest"]),
        (2, &["rest"]),
        (3, &[]),
        (4, &["rest", "mcp"]),
        (5, &["rest"]),
        (6, &["mcp"]),
    ];
    let routes = |id: i64| ROUTES.iter().find(|(group, _)| *group == id).unwrap().1;
    let gains_route = |old: i64, new: i64| {
        assert_ne!(old, new, "同じグループの変更では尋ねない");
        routes(new).iter().any(|route| !routes(old).contains(route))
    };
    let registry = test_drivers().registry;
    let at = |id: i64, group: i64, address: &str, stored: bool| Tag {
        id,
        name: format!("t{id}"),
        collection_group_id: group,
        ..tag("plc", address, "i16", stored)
    };
    let snapshot = |tags: Vec<Tag>| RegistrySnapshot {
        connections: vec![plc_conn(1, "modbus-tcp", 1)],
        groups: ROUTES
            .iter()
            .map(|(id, _)| CollectionGroup {
                id: *id,
                name: format!("g{id}"),
                ..group(*id != 2)
            })
            .collect(),
        tags,
        ..RegistrySnapshot::default()
    };
    let renamed = Tag {
        name: "renamed".into(),
        ..at(1, 1, "40001", true)
    };
    for (case, before, after, expected) in [
        ("追加", None, at(1, 1, "40001", true), Some(true)),
        (
            "書けないグループへの追加",
            None,
            at(1, 2, "40001", true),
            None,
        ),
        (
            "読み取り専用の番地の追加",
            None,
            at(1, 1, "30001", true),
            None,
        ),
        (
            "不許可から許可のグループへの移動",
            Some(at(1, 2, "40001", true)),
            at(1, 1, "40001", true),
            Some(false),
        ),
        (
            "読み取り専用から書ける番地",
            Some(at(1, 1, "30001", true)),
            at(1, 1, "40001", true),
            Some(false),
        ),
        (
            "印のあるタグの移動",
            Some(at(1, 2, "40001", false)),
            at(1, 1, "40001", false),
            None,
        ),
        (
            "書けるタグの改名",
            Some(at(1, 1, "40001", true)),
            renamed,
            None,
        ),
        (
            "変更なし",
            Some(at(1, 1, "40001", true)),
            at(1, 1, "40001", true),
            None,
        ),
        (
            "書けるタグの番地",
            Some(at(1, 1, "40001", true)),
            at(1, 1, "40002", true),
            None,
        ),
        (
            "書けるタグの移動: 経路なし→REST",
            Some(at(1, 3, "40001", true)),
            at(1, 1, "40001", true),
            Some(false),
        ),
        (
            "書けるタグの移動: REST→REST+MCP",
            Some(at(1, 1, "40001", true)),
            at(1, 4, "40001", true),
            Some(false),
        ),
        (
            "書けるタグの移動: 数は同じで REST→MCP",
            Some(at(1, 1, "40001", true)),
            at(1, 6, "40001", true),
            Some(false),
        ),
        (
            "書けるタグの移動: 同じ経路",
            Some(at(1, 1, "40001", true)),
            at(1, 5, "40001", true),
            None,
        ),
        (
            "書けるタグの移動: REST+MCP→REST",
            Some(at(1, 4, "40001", true)),
            at(1, 1, "40001", true),
            None,
        ),
        (
            "書けるタグの移動: REST→経路なし",
            Some(at(1, 1, "40001", true)),
            at(1, 3, "40001", true),
            None,
        ),
        (
            "経路の増える、書けない番地への移動",
            Some(at(1, 3, "40001", true)),
            at(1, 1, "30001", true),
            None,
        ),
    ] {
        let before = snapshot(before.into_iter().collect());
        let after = snapshot(vec![after]);
        let newly = newly_writable_tags(&registry, &before, &after, gains_route);
        let created: Vec<bool> = newly.iter().map(|row| row.created).collect();
        assert_eq!(created, Vec::from_iter(expected), "{case}");
    }

    // グループの許可や接続のドライバだけが変わっても、行の変わらないタグを数える。
    let before = snapshot(vec![at(1, 2, "40001", true), at(2, 1, "40002", true)]);
    let mut after = before.clone();
    after.groups[1].writable = true;
    let ids = |before: &RegistrySnapshot, after: &RegistrySnapshot| -> Vec<i64> {
        newly_writable_tags(&registry, before, after, gains_route)
            .iter()
            .map(|row| row.tag.id)
            .collect()
    };
    assert_eq!(ids(&before, &after), [1]);
    let mut no_driver = after.clone();
    no_driver.connections[0].protocol = "no-driver".into();
    assert_eq!(ids(&no_driver, &after), [1, 2]);
}
