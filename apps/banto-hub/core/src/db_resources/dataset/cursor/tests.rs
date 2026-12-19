use super::*;
use DatasetError::{CursorExpired, Invalid, TooLarge};
fn scope(key_id: i64) -> Scope {
    Scope {
        key_id,
        conditions: Box::new([1]),
    }
}
fn entry(key: i64, index: usize) -> Entry {
    Entry {
        token: index.to_string().into_boxed_str(),
        scope: scope(key),
        after: Box::new(*b"[1]"),
        until: Instant::now() + LIFETIME,
    }
}
#[test]
fn least_recently_read_is_evicted_per_key_then_globally() {
    let cursors = PageCursors::default();
    let insert = |key, n| {
        cursors
            .0
            .lock()
            .unwrap()
            .insert(entry(key, n), BYTES)
            .unwrap()
    };
    let read = |key, n: usize| cursors.read(&n.to_string(), &scope(key));
    for i in 0..PER_KEY {
        insert(1, i);
    }
    assert_eq!(read(2, 0), Err(Invalid));
    assert!(read(1, 0).is_ok());
    insert(1, PER_KEY);
    assert_eq!(read(1, 1), Err(CursorExpired));
    assert!(read(1, 0).is_ok());
    for i in PER_KEY + 1..=TOTAL + 1 {
        insert(i as i64, i);
    }
    assert_eq!(read(1, 2), Err(CursorExpired));
    assert!(read(1, 0).is_ok());
    assert_eq!(cursors.0.lock().unwrap().entries.len(), TOTAL);
    cursors.clear();
    assert_eq!(read(1, 0), Err(CursorExpired));
}
#[test]
fn byte_limit_and_fixed_expiry() {
    let cursors = PageCursors::default();
    let budget = entry(1, 1).bytes();
    {
        let mut cache = cursors.0.lock().unwrap();
        cache.insert(entry(1, 1), budget).unwrap();
        cache.insert(entry(2, 2), budget).unwrap();
        assert_eq!(cache.insert(entry(3, 33), budget), Err(TooLarge));
    }
    assert_eq!(cursors.read("1", &scope(1)), Err(CursorExpired));
    let expiry = cursors.0.lock().unwrap().entries[0].until;
    assert!(cursors.read("2", &scope(2)).is_ok());
    {
        let mut cache = cursors.0.lock().unwrap();
        assert_eq!(cache.entries[0].until, expiry);
        cache.entries[0].until = Instant::now();
    }
    assert_eq!(cursors.read("2", &scope(2)), Err(CursorExpired));
}
