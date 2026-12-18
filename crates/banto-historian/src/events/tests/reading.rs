//! 読む口（`read.rs`）の試験。

use std::collections::{BTreeMap, HashSet};

use super::super::read::Selection;
use super::*;

const ORDERS: [EventOrder; 2] = [EventOrder::NewestFirst, EventOrder::OldestFirst];

fn period(from_ms: i64, to_ms: i64) -> EventPeriod {
    EventPeriod {
        from_ms: Some(from_ms),
        to_ms: Some(to_ms),
    }
}

fn during(from_ms: i64, to_ms: i64) -> EventFilter {
    EventFilter {
        period: period(from_ms, to_ms),
        ..EventFilter::default()
    }
}

fn text(text: &str) -> EventFilter {
    EventFilter {
        text: Some(text.into()),
        ..EventFilter::default()
    }
}

fn seqs(events: &[EventRecord]) -> Vec<i64> {
    events.iter().map(|e| e.seq).collect()
}

async fn list_all(store: &EventStore, filter: &EventFilter) -> EventList {
    store
        .list_events(filter, EventOrder::NewestFirst, 0, MAX_PAGE, None)
        .await
        .unwrap()
}

/// 新しい順に読んだ本文。
async fn texts(store: &EventStore, filter: &EventFilter) -> Vec<String> {
    let list = list_all(store, filter).await;
    assert_eq!(list.total_count, list.events.len() as u64);
    list.events.into_iter().filter_map(|e| e.text).collect()
}

/// カーソルで終わりまで読んだ `seq`。`after` は読み始めの位置。
async fn walk(
    store: &EventStore,
    filter: &EventFilter,
    order: EventOrder,
    limit: u32,
    mut after: Option<EventCursor>,
) -> Vec<i64> {
    let mut found = Vec::new();
    loop {
        let page = store
            .read_events(filter, order, limit, after)
            .await
            .unwrap();
        assert!(page.events.len() <= limit as usize);
        found.extend(seqs(&page.events));
        after = page.next;
        if after.is_none() {
            return found;
        }
    }
}

// ---- 素朴な読み方との突き合わせ ----

/// 全部の版を読み、Rust で絞った答え。
struct Model {
    rows: Vec<EventRecord>,
}

impl Model {
    async fn load(store: &EventStore) -> Self {
        let ids: Vec<String> = sqlx::query("SELECT DISTINCT event_id FROM events")
            .fetch_all(&store.pool)
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect();
        let mut rows = Vec::new();
        for id in ids {
            rows.extend(store.event_history(&id, 0, MAX_PAGE).await.unwrap());
        }
        Self { rows }
    }

    fn select(&self, filter: &EventFilter, order: EventOrder, as_of_seq: i64) -> Vec<i64> {
        let mut latest: BTreeMap<&str, &EventRecord> = BTreeMap::new();
        for row in self.rows.iter().filter(|r| r.seq <= as_of_seq) {
            let newest = latest.entry(&row.event_id).or_insert(row);
            if row.revision > newest.revision {
                *newest = row;
            }
        }
        let same =
            |want: &Option<String>, have: Option<&String>| want.is_none() || want.as_ref() == have;
        let has = |field: &Option<String>| {
            let want = filter.text.clone().unwrap_or_default().to_ascii_lowercase();
            want.is_empty()
                || field
                    .as_ref()
                    .is_some_and(|f| f.to_ascii_lowercase().contains(&want))
        };
        let mut found: Vec<(i64, i64)> = latest
            .into_values()
            .filter(|r| {
                let end = r.end_ms.unwrap_or(r.time_ms);
                filter
                    .period
                    .from_ms
                    .is_none_or(|f| r.time_ms.max(end) >= f)
                    && filter.period.to_ms.is_none_or(|t| r.time_ms.min(end) <= t)
                    && (filter.categories.is_empty() || filter.categories.contains(&r.category))
                    && (filter.kinds.is_empty() || filter.kinds.contains(&r.kind))
                    && same(&filter.producer, Some(&r.producer))
                    && same(&filter.tag_key, r.tag_key.as_ref())
                    && same(&filter.connection_key, r.connection_key.as_ref())
                    && (has(&r.text) || has(&r.tag_name) || has(&r.connection_name))
                    && (filter.include_voided || !r.voided)
            })
            .map(|r| (r.time_ms, r.seq))
            .collect();
        found.sort_unstable();
        if order == EventOrder::NewestFirst {
            found.reverse();
        }
        found.into_iter().map(|(_, seq)| seq).collect()
    }
}

/// 決まった並びの擬似乱数。
struct Dice(u64);

impl Dice {
    /// 0 以上 `n` 未満。
    fn roll(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 8) % n
    }

    fn one_in(&mut self, n: u64) -> bool {
        self.roll(n) == 0
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.roll(from.len() as u64) as usize]
    }
}

const KINDS: [&str; 3] = ["k0", "k1", "k2"];
const TEXTS: [&str; 5] = ["炉 100%", "炉 100", "a_b", "aXb", "back\\slash"];
const PRODUCERS: [&str; 3] = [LOCAL_PRODUCER, "alarm-1", "alarm-2"];

/// 時刻が重なる、期間つき・直した物・取り消した物の混ざった出来事。
async fn mixed(store: &EventStore, dice: &mut Dice) {
    for producer in &PRODUCERS[1..] {
        store.register_producer(producer, "設備").await.unwrap();
    }
    for n in 0..400 {
        let category = EventCategory::ALL[dice.roll(6) as usize];
        let time_ms = T0 + dice.roll(40) as i64;
        let mut body = EventBody::new(category, dice.pick(&KINDS), time_ms);
        if dice.one_in(3) {
            body.end_ms = Some(time_ms + dice.roll(30) as i64 - 10);
        }
        if dice.one_in(2) {
            body.tag_key = Some(dice.pick(&["1", "2"]).into());
            body.tag_name = Some(dice.pick(&["Temp_1", "Temp-1"]).into());
        }
        if dice.one_in(2) {
            body.connection_key = Some(dice.pick(&["7", "8"]).into());
        }
        if !dice.one_in(4) {
            body.text = Some(dice.pick(&TEXTS).into());
        }
        let new = NewEvent {
            producer: dice.pick(&PRODUCERS).into(),
            producer_event_id: format!("e{n}"),
            body: body.clone(),
        };
        let mut seen = append_ok(store, &new).await;
        for step in 0..dice.roll(6).saturating_sub(3) {
            body.kind = dice.pick(&KINDS).into();
            body.text = Some(dice.pick(&TEXTS).into());
            body.tag_key = Some(dice.pick(&["1", "2"]).into());
            let change = revision(&seen, &format!("r{n}-{step}"), &body);
            seen = store.revise(&change).await.unwrap();
        }
        if dice.one_in(8) {
            store.void(&void(&seen, &format!("v{n}"))).await.unwrap();
        }
    }
}

fn any_filter(dice: &mut Dice) -> EventFilter {
    let mut filter = EventFilter::default();
    let from = T0 - 15 + dice.roll(70) as i64;
    if dice.one_in(2) {
        filter.period.from_ms = Some(from);
    }
    if dice.one_in(2) {
        filter.period.to_ms = Some(from + dice.roll(20) as i64);
    }
    if dice.one_in(3) {
        let first = dice.roll(6) as usize;
        filter.categories = vec![
            EventCategory::ALL[first],
            EventCategory::ALL[(first + 2) % 6],
        ];
    }
    if dice.one_in(4) {
        filter.kinds = vec![dice.pick(&KINDS).into(), "none".into()];
    }
    if dice.one_in(4) {
        filter.producer = Some(dice.pick(&PRODUCERS).into());
    }
    if dice.one_in(4) {
        filter.tag_key = Some(dice.pick(&["1", "2"]).into());
    }
    if dice.one_in(4) {
        filter.connection_key = Some(dice.pick(&["7", "8"]).into());
    }
    if dice.one_in(4) {
        filter.text = Some(
            dice.pick(&["", "%", "_", "\\", "100%", "A_B", "temp", "炉"])
                .into(),
        );
    }
    filter.include_voided = dice.one_in(2);
    filter
}

#[tokio::test]
async fn every_way_of_reading_agrees_with_reading_all_the_rows() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    let mut dice = Dice(0x9E37_79B9_7F4A_7C15);
    mixed(&store, &mut dice).await;
    let model = Model::load(&store).await;
    let last = model.rows.iter().map(|r| r.seq).max().unwrap();
    assert!(model.rows.iter().any(|r| r.revision > 2));

    let mut not_empty = 0;
    for _ in 0..300 {
        let filter = any_filter(&mut dice);
        let as_of_seq = last - dice.roll(last as u64 / 2) as i64;
        for order in ORDERS {
            let expected = model.select(&filter, order, as_of_seq);
            not_empty += usize::from(!expected.is_empty());
            let start = dice.roll(expected.len() as u64 + 3);
            for offset in [0, start, (expected.len() as u64).saturating_sub(3)] {
                let list = store
                    .list_events(&filter, order, offset, 7, Some(as_of_seq))
                    .await
                    .unwrap();
                let page: Vec<i64> = expected
                    .iter()
                    .copied()
                    .skip(offset as usize)
                    .take(7)
                    .collect();
                assert_eq!(
                    (list.total_count, seqs(&list.events), list.as_of_seq),
                    (expected.len() as u64, page, as_of_seq),
                    "{filter:?} {order:?} offset {offset}"
                );
            }
            // 境界だけを持ち、どの行よりも前にあるカーソルから終わりまで。
            let before_all = EventCursor {
                as_of_seq,
                time_ms: match order {
                    EventOrder::NewestFirst => T0 + DAY,
                    EventOrder::OldestFirst => T0 - DAY,
                },
                seq: 0,
            };
            assert_eq!(
                walk(&store, &filter, order, 7, Some(before_all)).await,
                expected,
                "{filter:?} {order:?} as_of {as_of_seq}"
            );
        }
    }
    assert!(not_empty > 200, "当たりの無い絞り込みばかり: {not_empty}");
    store.close().await.unwrap();
}

// ---- 読んでいる途中の変更 ----

#[tokio::test]
async fn changes_while_paging_neither_skip_nor_repeat_anything() {
    for order in ORDERS {
        for by_cursor in [true, false] {
            let temp = tempfile::tempdir().unwrap();
            let store = open(temp.path(), &clock()).await;
            let mut seen = Vec::new();
            for n in 0..60 {
                // 5 件ずつ同じ時刻。
                let new = event(&format!("e{n}"), T0 + (n / 5) * MIN);
                seen.push(append_ok(&store, &new).await);
            }
            let filter = EventFilter::default();
            let expected = Model::load(&store).await.select(&filter, order, i64::MAX);
            assert_eq!(expected.len(), 60);

            let mut found = Vec::new();
            let mut after = None;
            let mut as_of_seq = None;
            for page in 0.. {
                let events = if by_cursor {
                    let read = store.read_events(&filter, order, 7, after).await.unwrap();
                    after = read.next;
                    read.events
                } else {
                    let list = store
                        .list_events(&filter, order, page * 7, 7, as_of_seq)
                        .await
                        .unwrap();
                    assert_eq!(list.total_count, 60);
                    as_of_seq = Some(list.as_of_seq);
                    list.events
                };
                found.extend(seqs(&events));
                if events.len() < 7 {
                    break;
                }
                // 読んだ所・まだの所を直し、取り消し、古い・同じ・新しい時刻の出来事を足す。
                let n = page as usize;
                for (at, undo) in [(n, false), (59 - n, false), (30 + n, true), (29 - n, true)] {
                    let op = format!("op{page}-{at}");
                    if undo {
                        store.void(&void(&seen[at], &op)).await.unwrap();
                    } else {
                        let mut body = event("x", T0 + (at as i64 / 5) * MIN).body;
                        body.text = Some("直した".into());
                        let change = revision(&seen[at], &op, &body);
                        store.revise(&change).await.unwrap();
                    }
                }
                for (i, time_ms) in [T0 - DAY, T0 + 6 * MIN, T0 + DAY].into_iter().enumerate() {
                    append_ok(&store, &event(&format!("late{page}-{i}"), time_ms)).await;
                }
            }
            assert_eq!(found, expected, "{order:?} cursor {by_cursor}");

            // 読み直すと、変わった後の集合になる。
            let now = Model::load(&store).await.select(&filter, order, i64::MAX);
            assert_eq!(walk(&store, &filter, order, 7, None).await, now);
            assert_ne!(now.len(), 60);
            store.close().await.unwrap();
        }
    }
}

#[tokio::test]
async fn many_events_at_one_time_are_read_in_written_order() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    let batch: Vec<NewEvent> = (0..1200).map(|n| event(&format!("e{n}"), T0)).collect();
    assert!(store
        .append(&batch)
        .await
        .unwrap()
        .iter()
        .all(Result::is_ok));
    let filter = during(T0, T0);
    let found = walk(&store, &filter, EventOrder::OldestFirst, MAX_PAGE, None).await;
    assert_eq!(found, (1..=1200).collect::<Vec<i64>>());
    let found = walk(&store, &filter, EventOrder::NewestFirst, 499, None).await;
    assert_eq!(found, (1..=1200).rev().collect::<Vec<i64>>());
    store.close().await.unwrap();
}

#[tokio::test]
async fn the_boundary_of_an_empty_store_is_zero_and_a_given_one_is_returned_as_is() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    let filter = EventFilter::default();
    let first = list_all(&store, &filter).await;
    assert_eq!((first.total_count, first.as_of_seq), (0, 0));
    append_ok(&store, &event("a", T0)).await;
    for (as_of_seq, total) in [(0, 0), (-1, 0), (1, 1), (100, 1)] {
        let list = store
            .list_events(&filter, EventOrder::NewestFirst, 0, 10, Some(as_of_seq))
            .await
            .unwrap();
        assert_eq!((list.total_count, list.as_of_seq), (total, as_of_seq));
    }
    store.close().await.unwrap();
}

#[tokio::test]
async fn counting_stops_at_the_limit_but_reading_goes_on() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    // 2 列の id は乱数、時刻は通番。
    sql(
        &store,
        "WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 100000) \
         INSERT INTO events (event_id, revision, producer, producer_event_id, category, kind, \
           time_ms, day, recorded_at_ms, voided) \
         SELECT 'e' || i, 1, 'local', 'p' || i, 'threshold', 'k', i, '19700101', 0, 0 FROM n",
    )
    .await
    .unwrap();
    let read = |offset| {
        let store = &store;
        async move {
            let list = store
                .list_events(
                    &EventFilter::default(),
                    EventOrder::OldestFirst,
                    offset,
                    10,
                    None,
                )
                .await
                .unwrap();
            (list.total_count, list.count_capped, seqs(&list.events))
        }
    };
    let limit = MAX_COUNT as u64;
    assert_eq!(read(limit).await, (limit, false, vec![]));
    append_ok(&store, &event("one more", T0)).await;
    assert_eq!(read(limit).await, (limit, true, vec![MAX_COUNT + 1]));
    store.close().await.unwrap();
}

#[tokio::test]
async fn reading_neither_waits_for_a_writer_nor_sees_what_is_not_committed() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    append_ok(&store, &event("a", T0)).await;
    let mut writer = store.begin().await.unwrap();
    let now = read_clock(store.clock.as_ref()).unwrap();
    write::append_one(&mut writer, &event("b", T0), now)
        .await
        .unwrap()
        .unwrap();
    // SQLite がロックを待つ上限（5 秒）より短く。
    let read = tokio::time::timeout(
        Duration::from_secs(4),
        list_all(&store, &EventFilter::default()),
    )
    .await
    .unwrap();
    assert_eq!(read.total_count, 1);
    writer.commit().await.unwrap();
    assert_eq!(
        list_all(&store, &EventFilter::default()).await.total_count,
        2
    );
    store.close().await.unwrap();
}

// ---- 絞り込み ----

#[tokio::test]
async fn a_filter_looks_at_the_newest_version_only() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    let mut new = event("a", T0);
    new.body.text = Some("炉 1 を清掃".into());
    new.body.tag_key = Some("1".into());
    let first = append_ok(&store, &new).await;
    let mut body = new.body.clone();
    body.text = Some("炉 2 を清掃".into());
    body.tag_key = Some("2".into());
    let second = store.revise(&revision(&first, "r", &body)).await.unwrap();

    let tag = |key: &str| EventFilter {
        tag_key: Some(key.into()),
        ..EventFilter::default()
    };
    for old in [text("炉 1"), tag("1")] {
        assert!(texts(&store, &old).await.is_empty(), "{old:?}");
        // 直す前の境界では、直す前の中身に当たる。
        let before = store
            .list_events(&old, EventOrder::NewestFirst, 0, 10, Some(first.seq))
            .await
            .unwrap();
        assert_eq!(seqs(&before.events), [first.seq]);
        assert_eq!(before.total_count, 1);
    }
    for new in [text("炉 2"), tag("2"), text("清掃")] {
        assert_eq!(texts(&store, &new).await, ["炉 2 を清掃"], "{new:?}");
    }

    store.void(&void(&second, "v")).await.unwrap();
    assert!(texts(&store, &text("炉 2")).await.is_empty());
    let with_voided = EventFilter {
        include_voided: true,
        ..text("炉 2")
    };
    let list = list_all(&store, &with_voided).await;
    assert_eq!(list.events.len(), 1);
    assert!(list.events[0].voided);
    assert_eq!(list.events[0].revision, 3);
    store.close().await.unwrap();
}

#[tokio::test]
async fn searched_characters_are_taken_literally() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    for (n, content) in ["負荷 100%", "負荷 100", "a_b", "aXb", "c:\\d"]
        .iter()
        .enumerate()
    {
        let mut new = event(&format!("e{n}"), T0 - n as i64);
        new.body.text = Some((*content).into());
        append_ok(&store, &new).await;
    }
    let mut named = event("named", T0 - 10);
    named.body.text = Some("本文".into());
    named.body.tag_name = Some("Temp%".into());
    named.body.connection_name = Some("PLC_1".into());
    append_ok(&store, &named).await;

    for (search, expected) in [
        ("%", vec!["負荷 100%", "本文"]),
        ("0%", vec!["負荷 100%"]),
        ("_", vec!["a_b", "本文"]),
        ("a_b", vec!["a_b"]),
        ("\\", vec!["c:\\d"]),
        ("temp", vec!["本文"]),
        ("plc_1", vec!["本文"]),
        ("無い", vec![]),
    ] {
        assert_eq!(texts(&store, &text(search)).await, expected, "{search}");
    }
    assert_eq!(texts(&store, &text("")).await.len(), 6);
    store.close().await.unwrap();
}

#[tokio::test]
async fn an_event_with_a_span_is_found_by_any_overlap() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    let spans = [
        ("span", 100, Some(200)),
        // 終わりが始まりより前（時計が戻った）。
        ("back", 400, Some(300)),
        ("point", 150, None),
    ];
    for (name, start, end) in spans {
        let mut new = event(name, T0 + start);
        new.body.end_ms = end.map(|ms| T0 + ms);
        new.body.text = Some(name.into());
        append_ok(&store, &new).await;
    }
    for (from, to, expected) in [
        (0, 99, vec![]),
        (0, 100, vec!["span"]),
        (120, 130, vec!["span"]),
        (150, 150, vec!["point", "span"]),
        (200, 299, vec!["span"]),
        (201, 299, vec![]),
        (200, 300, vec!["back", "span"]),
        (400, 500, vec!["back"]),
        (401, 500, vec![]),
        (0, 500, vec!["back", "point", "span"]),
    ] {
        assert_eq!(
            texts(&store, &during(T0 + from, T0 + to)).await,
            expected,
            "{from} から {to}"
        );
    }
    let open_ended = |from_ms, to_ms| EventFilter {
        period: EventPeriod { from_ms, to_ms },
        ..EventFilter::default()
    };
    let from = open_ended(Some(T0 + 160), None);
    assert_eq!(texts(&store, &from).await, ["back", "span"]);
    let to = open_ended(None, Some(T0 + 350));
    assert_eq!(texts(&store, &to).await, ["back", "point", "span"]);
    store.close().await.unwrap();
}

#[tokio::test]
async fn wrong_requests_are_refused_and_a_too_large_offset_is_empty() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    append_ok(&store, &event("a", T0)).await;
    let newest = EventOrder::NewestFirst;
    let invalid = |err| matches!(err, Some(EventStoreError::InvalidInput(_)));
    let bad_filters = [
        during(T0 + 1, T0),
        during(i64::MIN, T0),
        during(T0, i64::MAX),
        text(&"x".repeat(201)),
        EventFilter {
            kinds: vec!["k".into(); 101],
            ..EventFilter::default()
        },
    ];
    for filter in &bad_filters {
        assert!(invalid(
            store.read_events(filter, newest, 10, None).await.err()
        ));
        assert!(invalid(
            store.list_events(filter, newest, 0, 10, None).await.err()
        ));
    }
    for bad in [period(T0 + 1, T0), period(i64::MIN, T0)] {
        assert!(invalid(store.gaps_in_period(bad, None).await.err()));
    }
    let all = EventFilter::default();
    for limit in [0, MAX_PAGE + 1] {
        assert!(invalid(
            store.read_events(&all, newest, limit, None).await.err()
        ));
        assert!(invalid(
            store.list_events(&all, newest, 0, limit, None).await.err()
        ));
        assert!(invalid(store.event_history("x", 0, limit).await.err()));
    }
    let far = EventCursor {
        as_of_seq: 1,
        time_ms: i64::MAX,
        seq: 1,
    };
    assert!(invalid(
        store.read_events(&all, newest, 1, Some(far)).await.err()
    ));
    for (first, last) in [
        ("20261218", "20261217"),
        ("20261218", "20271219"),
        ("20260230", "20260301"),
    ] {
        assert!(invalid(
            store.day_records(day(first), day(last)).await.err()
        ));
    }
    for offset in [1, i64::MAX as u64, u64::MAX] {
        let list = store
            .list_events(&all, newest, offset, 10, None)
            .await
            .unwrap();
        assert_eq!((list.events.len(), list.total_count), (0, 1));
    }
    store.close().await.unwrap();
}

// ---- 版の履歴 ----

#[tokio::test]
async fn the_history_has_every_version_and_never_the_internal_detail() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    let mut new = event("a", T0);
    new.body.internal_detail = Some("192.0.2.1".into());
    new.body.payload = Some(serde_json::json!({"x": 1}));
    let first = append_ok(&store, &new).await;
    let mut body = new.body.clone();
    body.text = Some("直した".into());
    let second = store.revise(&revision(&first, "r", &body)).await.unwrap();
    store.void(&void(&second, "v")).await.unwrap();
    append_ok(&store, &event("other", T0)).await;

    let history = store.event_history(&first.event_id, 0, 10).await.unwrap();
    let seen: Vec<_> = history
        .iter()
        .map(|e| (e.revision, e.text.as_deref().unwrap(), e.voided))
        .collect();
    assert_eq!(
        seen,
        [
            (1, "text a", false),
            (2, "直した", false),
            (3, "直した", true)
        ]
    );
    assert_eq!(history[0].payload, new.body.payload);
    assert_eq!(history[2].actor_uid.as_deref(), Some("u2"));
    assert!(!format!("{history:?}").contains("192.0.2.1"));

    let rest = store.event_history(&first.event_id, 1, 1).await.unwrap();
    assert_eq!(rest, history[1..2]);
    let none = store.event_history(&first.event_id, 3, 10).await.unwrap();
    assert!(none.is_empty());
    assert!(matches!(
        store.event_history("nobody", 0, 10).await,
        Err(EventStoreError::NotFound(_))
    ));
    store.close().await.unwrap();
}

// ---- 欠けと日 ----

#[tokio::test]
async fn an_empty_period_with_a_gap_is_not_reported_as_quiet() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    store.register_producer("alarm-1", "炉").await.unwrap();
    let dropped = NewGap {
        producer: LOCAL_PRODUCER.into(),
        reason: GapReason::Dropped,
        range: GapRange::Time {
            from_ms: T0 + MIN,
            to_ms: T0 + 2 * MIN,
        },
        count: Some(3),
    };
    store.write_gap(&dropped).await.unwrap();
    let expired = days_gap("alarm-1", "20261220", "20261221", Some((5, 9)));
    store.write_gap(&expired).await.unwrap();

    let by = |producer: &str, from, to| EventFilter {
        producer: Some(producer.into()),
        ..during(from, to)
    };
    // 2026-12-20 00:00 JST。
    let midnight = T0 + DAY + 15 * 60 * MIN;
    for (filter, gap) in [
        (EventFilter::default(), true),
        (during(T0, T0 + MIN - 1), false),
        (during(T0, T0 + MIN), true),
        (during(T0 + 2 * MIN, T0 + 3 * MIN), true),
        (during(T0 + 2 * MIN + 1, T0 + 3 * MIN), false),
        (during(T0 + 3 * MIN, midnight - 1), false),
        (during(T0 + 3 * MIN, midnight), true),
        (during(midnight + 2 * DAY - 1, midnight + 2 * DAY), true),
        (during(midnight + 2 * DAY, midnight + 3 * DAY), false),
        (by("alarm-1", T0, T0 + MIN), false),
        (by(LOCAL_PRODUCER, T0, T0 + MIN), true),
    ] {
        let page = store
            .read_events(&filter, EventOrder::NewestFirst, 10, None)
            .await
            .unwrap();
        assert!(page.events.is_empty());
        assert_eq!(page.gap_in_period, gap, "{filter:?}");
        assert_eq!(list_all(&store, &filter).await.gap_in_period, gap);
        let gaps = store
            .gaps_in_period(filter.period, filter.producer.as_deref())
            .await
            .unwrap();
        assert_eq!(!gaps.gaps.is_empty(), gap);
    }

    let all = store
        .gaps_in_period(EventPeriod::default(), None)
        .await
        .unwrap();
    assert!(!all.more);
    let first = &all.gaps[0];
    assert_eq!(
        (first.reason, first.time_ms, first.seq, first.count),
        (
            GapReason::Dropped,
            Some((T0 + MIN, T0 + 2 * MIN)),
            None,
            Some(3)
        )
    );
    let second = &all.gaps[1];
    assert_eq!(
        (
            second.first_day,
            second.last_day,
            second.time_ms,
            second.seq
        ),
        (day("20261220"), day("20261221"), None, Some((5, 9)))
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn gaps_are_cut_at_the_page_size_but_the_days_still_know() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    let gap = |n: i64, first: &str| days_gap(LOCAL_PRODUCER, first, first, Some((n, n)));
    for n in 0..i64::from(MAX_PAGE) {
        store.write_gap(&gap(n, "20261201")).await.unwrap();
    }
    let all = EventPeriod::default();
    assert!(!store.gaps_in_period(all, None).await.unwrap().more);
    store.write_gap(&gap(0, "20261203")).await.unwrap();
    let gaps = store.gaps_in_period(all, None).await.unwrap();
    assert!(gaps.more);
    assert_eq!(gaps.gaps.len(), MAX_PAGE as usize);
    let records = store
        .day_records(day("20261201"), day("20261203"))
        .await
        .unwrap();
    let has_gap: Vec<bool> = records.days.iter().map(|d| d.has_gap).collect();
    assert_eq!(has_gap, [true, false, true]);
    assert!(records.gaps.more);
    // 印には一覧の上限を超えた欠けも含める。
    append_ok(&store, &event("late", T0 - 17 * DAY)).await;
    store
        .write_gap(&gap(i64::from(MAX_PAGE), "20261201"))
        .await
        .unwrap();
    let snapshot = store
        .archive_snapshot(day("20261201"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(snapshot.gaps.len(), MAX_PAGE as usize + 1);
    drop(snapshot);
    store.close().await.unwrap();
}

#[tokio::test]
async fn archive_snapshot_keeps_the_day_version_and_all_rows_together() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    let today = day("20261218");
    let first = append_ok(&store, &event("a", T0)).await;
    append_ok(&store, &event("later", T0 + 3 * DAY)).await;
    assert!(store
        .archive_snapshot(day("20261219"))
        .await
        .unwrap()
        .is_none());
    let mut before = store.archive_snapshot(today).await.unwrap().unwrap();
    assert_eq!(
        store.archive_days(day("20261221")).await.unwrap(),
        [(today, before.activity)]
    );
    let second = store
        .revise(&revision(&first, "rev", &event("fixed", T0).body))
        .await
        .unwrap();
    store.void(&void(&second, "cancel")).await.unwrap();
    let rows = before.next_chunk().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].is_latest);
    assert!(before.next_chunk().await.unwrap().is_empty());
    let version = before.activity.version;
    drop(before);

    let mut after = store.archive_snapshot(today).await.unwrap().unwrap();
    assert!(after.activity.version > version);
    let records = store.day_records(today, today).await.unwrap();
    assert_eq!(Some(after.activity), records.days[0].activity);
    assert_eq!(after.producers, records.days[0].producers);
    let rows = after.next_chunk().await.unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| (r.record.revision, r.record.voided, r.is_latest))
            .collect::<Vec<_>>(),
        [(1, false, false), (2, false, false), (3, true, true)]
    );
    drop(after);
    store.close().await.unwrap();
}

#[tokio::test]
async fn archive_snapshot_finds_a_revision_across_the_chunk_boundary() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    let first = append_ok(&store, &event("original", T0)).await;
    // 最初の塊を埋め、先頭の出来事の次の版だけを 2 つ目の塊に置く。
    sql(
        &store,
        "WITH RECURSIVE n (i) AS (SELECT 2 UNION ALL SELECT i + 1 FROM n WHERE i < 8192) \
         INSERT INTO events (event_id, revision, producer, producer_event_id, category, kind, \
           time_ms, day, recorded_at_ms, voided) \
         SELECT 'e' || i, 1, 'local', 'p' || i, 'threshold', 'k', \
           1797552000000, '20261218', 1797552000000, 0 FROM n",
    )
    .await
    .unwrap();
    store
        .revise(&revision(&first, "rev", &event("fixed", T0).body))
        .await
        .unwrap();
    let mut snapshot = store
        .archive_snapshot(day("20261218"))
        .await
        .unwrap()
        .unwrap();
    let rows = snapshot.next_chunk().await.unwrap();
    assert_eq!(rows.len(), 8192);
    for (seq, row) in (1..=8192).zip(rows) {
        assert_eq!((row.record.seq, row.is_latest), (seq, seq != 1));
    }
    let tail = snapshot.next_chunk().await.unwrap();
    assert_eq!(tail.len(), 1);
    assert_eq!(tail[0].record.seq, 8193);
    assert_eq!(tail[0].record.event_id, first.event_id);
    assert!(tail[0].is_latest);
    assert!(snapshot.next_chunk().await.unwrap().is_empty());
    drop(snapshot);
    store.close().await.unwrap();
}

#[tokio::test]
async fn each_day_tells_what_was_recorded_and_by_whom() {
    use DayCompletion::{ByGaps, Complete, Incomplete};
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    // 18 日: 動いた。19 日: 動かず、出来事だけ後から。20 日: 記録なし。21 日: 動いた。
    store.mark_alive(None).await.unwrap();
    store.register_producer("alarm-1", "炉").await.unwrap();
    clock.advance_ms(3 * DAY);
    store.register_producer("alarm-2", "窯").await.unwrap();
    store.mark_alive(None).await.unwrap();
    append_ok(&store, &event("late", T0 + DAY)).await;
    let old = store.start_feed("alarm-1", "h1", None).await.unwrap();
    complete_until(&store, old.feed_id, T0 + DAY).await;
    // 閉じた履歴で取り終えた日も数える。
    store
        .close_feed(old.feed_id, &FeedCommit::default(), "recreated")
        .await
        .unwrap();
    store.start_feed("alarm-1", "h2", None).await.unwrap();
    store
        .write_gap(&days_gap("alarm-1", "20261220", "20261221", None))
        .await
        .unwrap();
    clock.advance_ms(DAY);
    store.retire_producer("alarm-1").await.unwrap();

    let records = store
        .day_records(day("20261217"), day("20261223"))
        .await
        .unwrap();
    let days: Vec<_> = records
        .days
        .iter()
        .map(|d| {
            let who: Vec<_> = d
                .producers
                .iter()
                .map(|p| (p.producer.as_str(), p.completion))
                .collect();
            let minutes = d.activity.map(|a| a.alive_minutes);
            (d.day.day, minutes, who, d.has_gap)
        })
        .collect();
    let local = (LOCAL_PRODUCER, ByGaps);
    assert_eq!(
        days,
        [
            (17, None, vec![], false),
            (18, Some(1), vec![("alarm-1", Complete), local], false),
            (19, Some(0), vec![("alarm-1", Complete), local], false),
            (20, None, vec![("alarm-1", Incomplete), local], true),
            (
                21,
                Some(1),
                vec![("alarm-1", Incomplete), ("alarm-2", Incomplete), local],
                true
            ),
            (
                22,
                None,
                vec![("alarm-1", Incomplete), ("alarm-2", Incomplete), local],
                false
            ),
            (23, None, vec![("alarm-2", Incomplete), local], false),
        ]
    );
    assert_eq!(records.gaps.gaps.len(), 1);
    let activity = records.days[1].activity.unwrap();
    assert_eq!(
        (activity.first_alive_ms, activity.last_alive_ms),
        (Some(T0), Some(T0))
    );
    let late = records.days[2].activity.unwrap();
    assert_eq!((late.first_alive_ms, late.last_alive_ms), (None, None));
    assert!(store
        .day_records(day("20261218"), day("20271218"))
        .await
        .is_ok());
    store.close().await.unwrap();
}

#[tokio::test]
async fn a_complete_day_in_the_future_is_not_believed() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    store.register_producer("alarm-1", "炉").await.unwrap();
    let feed = store.start_feed("alarm-1", "h1", None).await.unwrap();
    clock.set_now_ms(FAR);
    complete_until(&store, feed.feed_id, FAR - DAY).await;
    clock.set_now_ms(T0 + DAY);
    let today = day("20261218");
    let records = store.day_records(today, today).await.unwrap();
    assert_eq!(
        records.days[0].producers[0].completion,
        DayCompletion::Incomplete
    );
    store.close().await.unwrap();
}

// ---- 時計が先へ飛んでいた間に書いた欠け ----

async fn gap_ranges(store: &EventStore) -> Vec<(String, String, Option<(i64, i64)>)> {
    store
        .gaps_in_period(EventPeriod::default(), None)
        .await
        .unwrap()
        .gaps
        .iter()
        .map(|g| {
            (
                g.first_day.to_yyyymmdd(),
                g.last_day.to_yyyymmdd(),
                g.time_ms,
            )
        })
        .collect()
}

#[tokio::test]
async fn a_gap_that_ran_into_the_future_ends_now_once_the_clock_is_right() {
    for by_mark in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let clock = clock();
        let store = open(temp.path(), &clock).await;
        append_ok(&store, &event("before", T0 - DAY)).await;
        append_ok(&store, &event("between", T0 + 2 * DAY)).await;
        append_ok(&store, &event("after", FAR + 10 * DAY)).await;
        store.mark_alive(Some(T0)).await.unwrap();
        store.close_without_mark().await;
        // 時計が先へ飛んだまま開く。観測不明の欠けは、飛んだ先まで延びる。
        clock.set_now_ms(FAR);
        let store = open(temp.path(), &clock).await;
        let far_day = day_of(FAR);
        assert_eq!(
            gap_ranges(&store).await,
            [("20261218".into(), far_day.clone(), Some((T0, FAR)))]
        );
        // 全体が今より先の欠けと、日しか分からない欠け。
        let ahead = NewGap {
            producer: LOCAL_PRODUCER.into(),
            reason: GapReason::Dropped,
            range: GapRange::Time {
                from_ms: FAR - MIN,
                to_ms: FAR,
            },
            count: Some(1),
        };
        store.write_gap(&ahead).await.unwrap();
        let by_day = days_gap(LOCAL_PRODUCER, "20261210", &far_day, None);
        store.write_gap(&by_day).await.unwrap();
        store.mark_alive(Some(FAR)).await.unwrap();

        let now = T0 + 60 * MIN;
        let before = days(&store).await;
        let store = if by_mark {
            clock.set_now_ms(now);
            store.mark_alive(Some(now)).await.unwrap();
            store
        } else {
            store.close().await.unwrap();
            clock.set_now_ms(now);
            open(temp.path(), &clock).await
        };
        let today = || String::from("20261218");
        let fixed = [
            ("20261210".into(), today(), None),
            (today(), today(), Some((T0, now))),
            (today(), today(), Some((now, now))),
        ];
        assert_eq!(gap_ranges(&store).await, fixed, "by_mark {by_mark}");
        // 3 件が掛かっていた日も、1 回だけ進む。
        let after = days(&store).await;
        assert_bumped(
            &before,
            &after,
            &["20261217", "20261218", "20261220", &far_day],
        );
        let later = during(T0 + DAY, T0 + 2 * DAY);
        assert!(!list_all(&store, &later).await.gap_in_period);

        // 2 回目は何も書かない。
        clock.advance_ms(MIN);
        store.mark_alive(None).await.unwrap();
        store.close().await.unwrap();
        let store = open(temp.path(), &clock).await;
        assert_eq!(gap_ranges(&store).await, fixed);
        assert_eq!(days(&store).await, after);
        store.close().await.unwrap();
    }
}

#[tokio::test]
async fn a_gap_wholly_in_the_future_moves_to_today_and_advances_today() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    store.mark_alive(None).await.unwrap();
    append_ok(&store, &event("between", T0 + 2 * DAY)).await;
    clock.set_now_ms(FAR);
    let ahead = days_gap(LOCAL_PRODUCER, &day_of(FAR), &day_of(FAR + DAY), None);
    store.write_gap(&ahead).await.unwrap();
    clock.set_now_ms(T0);
    let before = days(&store).await;
    store.mark_alive(None).await.unwrap();
    let today = || String::from("20261218");
    assert_eq!(gap_ranges(&store).await, [(today(), today(), None)]);
    // 間の日（20 日）は、直す前も後も掛からないので進まない。
    assert_bumped(&before, &days(&store).await, &["20261218"]);
    store.close().await.unwrap();
}

/// 時計が誤って過去へ戻った間は、正しく書いた欠けも縮むが、直れば元に戻る。
#[tokio::test]
async fn a_gap_shrunk_by_a_clock_gone_back_returns_when_the_clock_is_right() {
    // 2000-01-01 00:00 UTC（電池切れの時計）。
    const YEAR_2000: i64 = 946_684_800_000;
    for by_mark in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let clock = clock();
        let store = open(temp.path(), &clock).await;
        append_ok(&store, &event("between", T0 + 2 * DAY)).await;
        let given = days_gap(LOCAL_PRODUCER, "20261218", "20261221", None);
        store.write_gap(&given).await.unwrap();
        let right = gap_ranges(&store).await;
        assert_eq!(right, [("20261218".into(), "20261221".into(), None)]);

        let store = if by_mark {
            clock.set_now_ms(YEAR_2000);
            store.mark_alive(None).await.unwrap();
            store
        } else {
            store.close().await.unwrap();
            clock.set_now_ms(YEAR_2000);
            open(temp.path(), &clock).await
        };
        let old = || String::from("20000101");
        assert_eq!(
            gap_ranges(&store).await,
            [(old(), old(), None)],
            "by_mark {by_mark}"
        );
        // 縮んでいる間は、何度呼んでも変わらない。
        store.mark_alive(None).await.unwrap();
        let shrunk = days(&store).await;
        clock.advance_ms(MIN);
        store.mark_alive(None).await.unwrap();
        assert_eq!(days(&store).await, shrunk);

        // 時計が直る。
        let store = if by_mark {
            clock.set_now_ms(T0 + DAY);
            store.mark_alive(None).await.unwrap();
            store
        } else {
            store.close().await.unwrap();
            clock.set_now_ms(T0 + DAY);
            open(temp.path(), &clock).await
        };
        store.mark_alive(None).await.unwrap();
        assert_eq!(gap_ranges(&store).await, right, "by_mark {by_mark}");
        let original: Vec<Option<String>> =
            sqlx::query("SELECT original_first_day, original_last_day FROM event_gaps")
                .fetch_all(&store.pool)
                .await
                .unwrap()
                .iter()
                .flat_map(|row| [row.get(0), row.get(1)])
                .collect();
        assert_eq!(original, [None, None]);
        // 縮めた範囲と元の範囲のうち、行のある日だけが 1 回進む（今日の行は、このとき作る）。
        let after = days(&store).await;
        let kept: Vec<(String, i64)> = after
            .iter()
            .filter(|(d, _)| shrunk.iter().any(|(s, _)| s == d))
            .cloned()
            .collect();
        assert_bumped(&shrunk, &kept, &["20000101", "20261218", "20261220"]);

        // 2 回目は何も書かない。
        clock.advance_ms(MIN);
        store.mark_alive(None).await.unwrap();
        assert_eq!(gap_ranges(&store).await, right);
        assert_eq!(days(&store).await, after);
        store.close().await.unwrap();
    }
}

/// 縮めている間に元と同じ欠けを送り直しても、2 行目は入らず、日の版も進まない。
#[tokio::test]
async fn resending_a_gap_while_it_is_shrunk_adds_no_row() {
    const YEAR_2000: i64 = 946_684_800_000;
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    let by_days = NewGap {
        count: Some(3),
        ..days_gap(LOCAL_PRODUCER, "20261218", "20261221", Some((5, 7)))
    };
    let by_time = NewGap {
        producer: LOCAL_PRODUCER.into(),
        reason: GapReason::Dropped,
        range: GapRange::Time {
            from_ms: T0 + 2 * DAY,
            to_ms: T0 + 3 * DAY,
        },
        count: Some(2),
    };
    store.write_gap(&by_days).await.unwrap();
    store.write_gap(&by_time).await.unwrap();
    let mut right = gap_ranges(&store).await;
    right.sort();
    assert_eq!(right.len(), 2);

    clock.set_now_ms(YEAR_2000);
    store.mark_alive(None).await.unwrap();
    let shrunk_rows = count(&store, COUNT_SHRUNK).await;
    assert_eq!(shrunk_rows, 2);
    let shrunk = days(&store).await;
    store.write_gap(&by_days).await.unwrap();
    store.write_gap(&by_time).await.unwrap();
    assert_eq!(count(&store, COUNT_GAPS).await, 2);
    assert_eq!(days(&store).await, shrunk);

    clock.set_now_ms(T0 + DAY);
    store.mark_alive(None).await.unwrap();
    assert_eq!(count(&store, COUNT_GAPS).await, 2);
    let mut back = gap_ranges(&store).await;
    back.sort();
    assert_eq!(back, right);
    store.close().await.unwrap();
}

/// 先へ飛んだ時計で書いた欠けは、直った後に何日たっても、最初に縮めた終わりのまま。
#[tokio::test]
async fn a_gap_written_by_a_clock_gone_ahead_does_not_grow_each_day() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    clock.set_now_ms(FAR);
    let ahead = days_gap(LOCAL_PRODUCER, &day_of(FAR), &day_of(FAR + DAY), None);
    store.write_gap(&ahead).await.unwrap();
    clock.set_now_ms(T0);
    store.mark_alive(None).await.unwrap();
    let today = || String::from("20261218");
    let fixed = [(today(), today(), None)];
    assert_eq!(gap_ranges(&store).await, fixed);
    let after = days(&store).await;
    for _ in 0..3 {
        clock.advance_ms(DAY);
        store.mark_alive(None).await.unwrap();
        assert_eq!(gap_ranges(&store).await, fixed);
    }
    // 版が進んだのは、縮めたときの 1 回だけ。
    let kept: Vec<(String, i64)> = days(&store)
        .await
        .into_iter()
        .filter(|(d, _)| after.iter().any(|(a, _)| a == d))
        .collect();
    assert_eq!(kept, after);
    store.close().await.unwrap();
}

#[tokio::test]
async fn a_gap_written_with_a_right_clock_is_left_alone() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    // 呼ぶ側が渡した、今より先の日。
    let given = days_gap(LOCAL_PRODUCER, "20261218", "20261225", None);
    store.write_gap(&given).await.unwrap();
    // 時計が少し戻っても、今日までの欠けは変えない。
    let today = days_gap(LOCAL_PRODUCER, "20261217", "20261218", None);
    store.write_gap(&today).await.unwrap();
    store.mark_alive(None).await.unwrap();
    let before = (gap_ranges(&store).await, days(&store).await);
    clock.advance_ms(MIN);
    store.mark_alive(None).await.unwrap();
    assert_eq!((gap_ranges(&store).await, days(&store).await), before);
    assert_eq!(before.0.len(), 2);
    store.close().await.unwrap();
}

// ---- SQL の引き方 ----

/// `?1` の形と `?` の形のどちらも、値は入れずに引き方だけを見る。
async fn plan(store: &EventStore, statement: &str) -> Vec<String> {
    let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
        "EXPLAIN QUERY PLAN {statement}"
    )));
    for _ in statement.matches('?') {
        query = query.bind(None::<i64>);
    }
    query
        .fetch_all(&store.pool)
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(3))
        .collect()
}

#[tokio::test]
async fn no_query_scans_the_whole_table() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    let one = |name: &str| Some(String::from(name));
    let all = EventFilter::default;
    // (絞り込み、使うはずの索引、表の行を読まずに並べられるか)
    let cases = [
        (all(), vec!["events_by_time"], true),
        (
            EventFilter {
                categories: vec![EventCategory::Note, EventCategory::Store],
                ..all()
            },
            vec!["events_by_category"],
            true,
        ),
        (
            EventFilter {
                categories: vec![EventCategory::Note],
                ..text("x")
            },
            vec!["events_by_category"],
            false,
        ),
        (
            EventFilter {
                categories: vec![EventCategory::Collection, EventCategory::Threshold],
                ..text("x")
            },
            vec!["events_by_time"],
            false,
        ),
        (
            during(T0, T0 + DAY),
            vec!["events_by_time", "events_by_span"],
            false,
        ),
        (
            EventFilter {
                kinds: vec!["k".into()],
                categories: vec![EventCategory::Note],
                ..all()
            },
            vec!["events_by_time"],
            true,
        ),
        (
            EventFilter {
                tag_key: one("1"),
                ..all()
            },
            vec!["events_by_tag"],
            true,
        ),
        (
            EventFilter {
                connection_key: one("1"),
                ..all()
            },
            vec!["events_by_connection"],
            true,
        ),
        (
            EventFilter {
                producer: one("alarm-1"),
                ..all()
            },
            vec!["events_by_outside_producer"],
            true,
        ),
    ];
    for (filter, indexes, covering) in &cases {
        for order in ORDERS {
            for after in [None, Some((T0, 5))] {
                let selection = Selection {
                    filter,
                    order,
                    as_of_seq: 10,
                    after,
                };
                let mut queries = vec![selection.page_query(50, 100)];
                if after.is_none() {
                    queries.push(selection.count_query());
                }
                for query in queries {
                    let plan = plan(&store, query.sql().as_str()).await;
                    let text = plan.join("\n");
                    for index in indexes.iter().chain(&["events_replaced"]) {
                        assert!(text.contains(index), "{index} が無い: {text}");
                    }
                    for line in &plan {
                        // 端が無いときだけ、索引を時刻の順に端からたどる（`LIMIT` で止まる）。
                        let whole = line.starts_with("SCAN e ");
                        let lazy = line.contains("INDEX events_by_time") && after.is_none();
                        assert!(!whole || lazy, "全件の走査: {text}");
                        let arm = line.contains("INDEX events_by");
                        if arm && *covering {
                            assert!(line.contains("COVERING"), "表を読む: {text}");
                        }
                        // 続きは、その位置から読み始める。
                        if arm && after.is_some() && !line.contains("events_by_span") {
                            assert!(line.contains("time_ms"), "頭から読み飛ばす: {text}");
                        }
                        // 並べ替えるのは、期間つきの枝だけ。
                        let sorts = line.contains("TEMP B-TREE");
                        assert!(
                            !sorts || indexes.contains(&"events_by_span"),
                            "並べ替え: {text}"
                        );
                    }
                }
            }
        }
    }

    let gaps = format!(
        "SELECT EXISTS (SELECT 1 FROM event_gaps g WHERE {})",
        feed::FUTURE_GAPS
    );
    let gaps = plan(&store, &gaps).await.join("\n");
    assert!(gaps.contains("event_gaps_by_recorded"), "{gaps}");
    let restorable = format!(
        "SELECT EXISTS (SELECT 1 FROM event_gaps g WHERE {})",
        feed::RESTORABLE_GAPS
    );
    let restorable = plan(&store, &restorable).await.join("\n");
    assert!(restorable.contains("event_gaps_by_shrunk"), "{restorable}");
    store.close().await.unwrap();
}

/// 版 1 の形に、読む口が頼る決まり（前の版を必ず指す）が入っている。
#[tokio::test]
async fn every_later_version_points_at_the_one_before() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    let mut dice = Dice(7);
    mixed(&store, &mut dice).await;
    let wrong = count(
        &store,
        "SELECT COUNT(*) FROM events n LEFT JOIN events e ON e.seq = n.replaces_seq \
         WHERE n.revision > 1 AND (e.event_id IS NOT n.event_id \
           OR e.revision IS NOT n.revision - 1 OR e.time_ms IS NOT n.time_ms \
           OR e.category IS NOT n.category)",
    )
    .await;
    assert_eq!(wrong, 0);
    let pointed: Vec<i64> = sqlx::query("SELECT replaces_seq FROM events WHERE revision > 1")
        .fetch_all(&store.pool)
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    let distinct: HashSet<&i64> = pointed.iter().collect();
    assert!(!pointed.is_empty());
    assert_eq!(distinct.len(), pointed.len());
    store.close().await.unwrap();
}
