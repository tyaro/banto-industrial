//! #1232 段 2b-1（docs/chronogazer/report-design.md §6.3、オーナー決定 2026-12-08）:
//! タグの**収集グループ**への所属の履歴 `tag_group_membership`（migration `0029`）。
//!
//! 帳票は、タグが収集グループを移った後も前の所属グループの旧い値を読む（tstore の鍵
//! `grp:{id}` の id は `collection_groups.id` = `tags.collection_group_id`、#1437）。
//! 表示グループ（`display_groups`）とは無関係。
//!
//! - **表**: 1 行 = あるタグがある収集グループに居た 1 区間 `[entered_at_ms, left_at_ms)`
//!   （UTC の ms）。`entered_at_ms` が NULL は「記録を始める前から」（`0029` が今の組を
//!   両端 NULL で入れる）、`left_at_ms` が NULL は「今も居る」。記録を始める前の移動は
//!   分からない（オーナー決定で受け入れる）。FK は張らない（タグ・グループが消えた後も
//!   履歴を残す。どちらの id も AUTOINCREMENT で使い回されない）。
//! - **TRIGGER**（[`MEMBERSHIP_TRIGGERS_SQL`] が唯一の定義）: `tags` の作成で開き、
//!   `collection_group_id`（と、ふつうは変えない `id`）の変更で古い組の開いた行を閉じて
//!   新しい組を開き、削除で開いた行を閉じる。TRIGGER は文の中で動くので、記録は必ず
//!   書き込みと同じトランザクションに入り、書き込みが戻れば記録も戻る。入口ごと
//!   （作成・更新・一括インポート・タグ / 収集グループ / 接続の削除の連鎖・手で流した
//!   SQL）に書かせると漏れるので表で拾う。連鎖の削除は FK の `ON DELETE CASCADE` では
//!   なく（FK は `RESTRICT`）、`cascade_delete_tx` が `DELETE FROM tags ...` を明示して
//!   流すので、ふつうの `AFTER DELETE` が動く（`recursive_triggers` は要らない）。
//!   `INSERT OR REPLACE INTO tags` は置き換えで消す行に DELETE の TRIGGER が動かない
//!   （`recursive_triggers` が無い既定）ので、`tags` には使わない。
//! - **張り直し**: TRIGGER は `0029` では張らず、[`crate::migrate`] が migration の後に
//!   毎回 [`install_membership_triggers`]（「DROP TRIGGER IF EXISTS → CREATE」を 1 つの
//!   トランザクションで。冪等）を流す。後の migration が `tags` を作り直す（DROP →
//!   RENAME）と `tags` の TRIGGER は消えるが、同じ `migrate` の最後に張り直される。
//!   試験（`triggers_are_back_after_a_tags_rebuild`）がこれを確かめる。
//! - **時刻**: `julianday('now')`（SQLite の `now` は ms の精度で、1 回の文の中では同じ値）
//!   から Unix の ms に丸める。
//! - **問い合わせ**: [`memberships_of`] が、そのタグが一度でも属した組をすべて返す。所属の
//!   時刻は壁の時計で、時計が戻ると値の時刻と順が合わないので、候補を時刻で絞らない
//!   （安全側。関係の無い古いグループの読めない元でも帳票全体が 422 になりうるが、#1467 の
//!   グループ単位の安全側と同じ考え）。

use banto_core::BantoError;
use sqlx::{SqliteConnection, SqlitePool};

/// SQLite の「今」を Unix の ms で（`julianday('now')` は ms の精度）。
macro_rules! now_ms_sql {
    () => {
        "CAST(ROUND((julianday('now') - 2440587.5) * 86400000.0) AS INTEGER)"
    };
}

/// 所属の履歴の TRIGGER の名前（張り直しで消す順）。
pub const MEMBERSHIP_TRIGGER_NAMES: [&str; 3] = [
    "tag_group_membership_on_tag_insert",
    "tag_group_membership_on_tag_move",
    "tag_group_membership_on_tag_delete",
];

/// 所属の履歴の TRIGGER の定義（唯一の定義。[`install_membership_triggers`] が張る）。
pub const MEMBERSHIP_TRIGGERS_SQL: [&str; 3] = [
    concat!(
        "CREATE TRIGGER tag_group_membership_on_tag_insert \
         AFTER INSERT ON tags \
         WHEN NEW.collection_group_id IS NOT NULL \
         BEGIN \
             INSERT INTO tag_group_membership (tag_id, group_id, entered_at_ms, left_at_ms) \
             VALUES (NEW.id, NEW.collection_group_id, ",
        now_ms_sql!(),
        ", NULL); \
         END"
    ),
    concat!(
        "CREATE TRIGGER tag_group_membership_on_tag_move \
         AFTER UPDATE OF id, collection_group_id ON tags \
         WHEN NEW.collection_group_id IS NOT OLD.collection_group_id OR NEW.id IS NOT OLD.id \
         BEGIN \
             UPDATE tag_group_membership SET left_at_ms = ",
        now_ms_sql!(),
        " WHERE tag_id = OLD.id AND group_id = OLD.collection_group_id AND left_at_ms IS NULL; \
             INSERT INTO tag_group_membership (tag_id, group_id, entered_at_ms, left_at_ms) \
             SELECT NEW.id, NEW.collection_group_id, ",
        now_ms_sql!(),
        ", NULL WHERE NEW.collection_group_id IS NOT NULL; \
         END"
    ),
    concat!(
        "CREATE TRIGGER tag_group_membership_on_tag_delete \
         AFTER DELETE ON tags \
         BEGIN \
             UPDATE tag_group_membership SET left_at_ms = ",
        now_ms_sql!(),
        " WHERE tag_id = OLD.id AND left_at_ms IS NULL; \
         END"
    ),
];

/// 所属の履歴の TRIGGER を張り直す（「DROP TRIGGER IF EXISTS → CREATE」を 1 つの
/// トランザクションで。冪等）。表 `tag_group_membership` がまだ無ければ（`0029` より前へ
/// の [`crate::migrate_to`]）何もしない。[`crate::migrate`] が毎回呼ぶ。
pub async fn install_membership_triggers(pool: &SqlitePool) -> Result<(), BantoError> {
    let mut tx = pool.begin().await.map_err(banto_storage::storage_error)?;
    let has_table: Option<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'tag_group_membership'",
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(banto_storage::storage_error)?;
    if has_table.is_none() {
        return Ok(());
    }
    for name in MEMBERSHIP_TRIGGER_NAMES {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DROP TRIGGER IF EXISTS {name}"
        )))
        .execute(&mut *tx)
        .await
        .map_err(banto_storage::storage_error)?;
    }
    for sql in MEMBERSHIP_TRIGGERS_SQL {
        sqlx::query(sql)
            .execute(&mut *tx)
            .await
            .map_err(banto_storage::storage_error)?;
    }
    tx.commit().await.map_err(banto_storage::storage_error)?;
    Ok(())
}

/// 1 回の問い合わせに入れるタグの数（SQLite の変数の上限より十分小さく）。
const TAG_CHUNK: usize = 500;

/// `tag_ids` のタグが**一度でも属した**収集グループの組 `(tag_id, group_id)` を返す
/// （tag_id・group_id の昇順、同じ組は 1 つ。`tag_ids` が空なら空）。
///
/// 時刻では絞らない。所属の時刻（`entered_at_ms`・`left_at_ms`）は壁の時計で、時計が戻ると
/// 値の時刻と順が合わない（例: 12:00 に g1 から g2 へ移した後に時計が 11:00 へ戻ると、g2 に
/// 11:00 台の値が書かれるが、g2 の `entered_at_ms` は 12:00。逆に g1 に居る間に時計が戻って
/// から移ると、g1 の値の時刻が `left_at_ms` を超えうる）。所属を変えた時刻では値の時刻の
/// 範囲を絞れないので、読み手のグループの候補は時刻で絞らない（安全側。関係の無い古い
/// グループの読めない元でも帳票全体が 422 になりうるが、#1467 のグループ単位の安全側と
/// 同じ考え）。時刻の列は記録として残す（注記・将来の絞り込み用）。
pub async fn memberships_of(
    conn: &mut SqliteConnection,
    tag_ids: &[i64],
) -> Result<Vec<(i64, i64)>, BantoError> {
    if tag_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut ids = tag_ids.to_vec();
    ids.sort_unstable();
    ids.dedup();

    let mut out = Vec::new();
    for chunk in ids.chunks(TAG_CHUNK) {
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let sql = format!(
            "SELECT DISTINCT tag_id, group_id FROM tag_group_membership              WHERE tag_id IN ({placeholders})              ORDER BY tag_id, group_id"
        );
        let mut query = sqlx::query_as::<_, (i64, i64)>(sqlx::AssertSqlSafe(sql));
        for id in chunk {
            query = query.bind(*id);
        }
        let rows = query
            .fetch_all(&mut *conn)
            .await
            .map_err(banto_storage::storage_error)?;
        out.extend(rows);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collection_group::{CollectionGroupInput, CollectionGroupService};
    use crate::migrate;
    use crate::plc_connection::{PlcConnectionInput, PlcConnectionService};
    use crate::tag::{TagInput, TagService, PLC_TAG_KIND};
    use sqlx::Acquire;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// `(tag_id, group_id, entered_at_ms, left_at_ms)`
    type Row = (i64, i64, Option<i64>, Option<i64>);

    fn now_ms() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
    }

    struct Env {
        pool: SqlitePool,
        conns: PlcConnectionService,
        groups: CollectionGroupService,
        tags: TagService,
        conn_id: i64,
    }

    fn conn_input(name: &str) -> PlcConnectionInput {
        PlcConnectionInput {
            name: name.to_string(),
            protocol: "modbus-tcp".to_string(),
            host: "10.0.0.1".to_string(),
            port: 502,
            unit_id: 1,
            enabled: true,
            simulation: false,
            word_order: "low_high".to_string(),
            cpu_type: None,
            database: None,
            username: None,
            secrets: Default::default(),
            settings: None,
        }
    }

    fn group_input(name: &str, plc_connection_id: i64) -> CollectionGroupInput {
        CollectionGroupInput {
            name: name.to_string(),
            plc_connection_id,
            period_ms: 1_000,
            enabled: true,
            writable: true,
            query_sql: None,
        }
    }

    fn tag_input(name: &str, collection_group_id: i64) -> TagInput {
        TagInput {
            comment: None,
            name: name.to_string(),
            collection_group_id,
            address: "40001".to_string(),
            data_type: "i16".to_string(),
            string_length: None,
            string_encoding: "utf8".to_string(),
            raw_lo: None,
            raw_hi: None,
            eng_lo: None,
            eng_hi: None,
            unit: None,
            decimals: 0,
            enabled: true,
            writable: Some(false),
            write_kind: None,
            tag_kind: PLC_TAG_KIND.to_string(),
            expression: None,
            retain: false,
            expected_revision: None,
        }
    }

    async fn env() -> Env {
        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("connect_sqlite_memory");
        migrate(&pool).await.expect("migrate");
        let conns = PlcConnectionService::new(pool.clone());
        let conn_id = conns.create(conn_input("PLC1")).await.unwrap().id;
        Env {
            groups: CollectionGroupService::new(pool.clone()),
            tags: TagService::new(pool.clone()),
            conns,
            pool,
            conn_id,
        }
    }

    impl Env {
        async fn group(&self, name: &str) -> i64 {
            self.groups
                .create(group_input(name, self.conn_id))
                .await
                .unwrap()
                .id
        }

        async fn rows(&self) -> Vec<Row> {
            sqlx::query_as(
                "SELECT tag_id, group_id, entered_at_ms, left_at_ms \
                 FROM tag_group_membership ORDER BY id",
            )
            .fetch_all(&self.pool)
            .await
            .unwrap()
        }

        async fn memberships(&self, tag_ids: &[i64]) -> Vec<(i64, i64)> {
            let mut conn = self.pool.acquire().await.unwrap();
            memberships_of(&mut conn, tag_ids).await.unwrap()
        }

        async fn trigger_names(&self) -> Vec<String> {
            sqlx::query_scalar(
                "SELECT name FROM sqlite_master WHERE type = 'trigger' \
                 AND name LIKE 'tag_group_membership_%' ORDER BY name",
            )
            .fetch_all(&self.pool)
            .await
            .unwrap()
        }
    }

    /// SQLite の `now` は Windows では粗い時計で読まれ、Rust の時計より数 ms 遅れて
    /// 見えることがあるので、前後の時刻にその分の余裕を持たせて挟む。
    const CLOCK_SLACK_MS: i64 = 100;

    fn assert_between(at: Option<i64>, before: i64, after: i64) {
        let at = at.expect("a time");
        assert!(
            before - CLOCK_SLACK_MS <= at && at <= after + CLOCK_SLACK_MS,
            "{before} <= {at} <= {after} (±{CLOCK_SLACK_MS})"
        );
    }

    #[tokio::test]
    async fn creating_a_tag_opens_a_membership() {
        let env = env().await;
        let g = env.group("G1").await;
        let before = now_ms();
        let tag = env.tags.create(tag_input("t1", g)).await.unwrap();
        let after = now_ms();
        let rows = env.rows().await;
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].0, rows[0].1, rows[0].3), (tag.id, g, None));
        assert_between(rows[0].2, before, after);
    }

    #[tokio::test]
    async fn moving_a_tag_closes_the_old_membership_and_opens_the_new_one() {
        let env = env().await;
        let g1 = env.group("G1").await;
        let g2 = env.group("G2").await;
        let tag = env.tags.create(tag_input("t1", g1)).await.unwrap();

        // 所属を変えない更新では何も起きない。
        let mut same = tag_input("t1", g1);
        same.unit = Some("kPa".to_string());
        env.tags.update(tag.id, same).await.unwrap();
        assert_eq!(env.rows().await.len(), 1);

        let before = now_ms();
        env.tags.update(tag.id, tag_input("t1", g2)).await.unwrap();
        let after = now_ms();
        let rows = env.rows().await;
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].0, rows[0].1), (tag.id, g1));
        assert_between(rows[0].3, before, after);
        assert_eq!((rows[1].0, rows[1].1, rows[1].3), (tag.id, g2, None));
        assert_between(rows[1].2, before, after);
        // 閉じた時刻と開いた時刻は同じ文の中なので同じ値。
        assert_eq!(rows[0].3, rows[1].2);

        // 戻ってもよい（同じ組の出入りは何行あってもよい）。
        env.tags.update(tag.id, tag_input("t1", g1)).await.unwrap();
        let rows = env.rows().await;
        assert_eq!(rows.len(), 3);
        assert!(rows[1].3.is_some());
        assert_eq!((rows[2].1, rows[2].3), (g1, None));
    }

    #[tokio::test]
    async fn deleting_a_tag_closes_its_membership() {
        let env = env().await;
        let g = env.group("G1").await;
        let tag = env.tags.create(tag_input("t1", g)).await.unwrap();
        let before = now_ms();
        env.tags.delete(tag.id).await.unwrap();
        let after = now_ms();
        let rows = env.rows().await;
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].0, rows[0].1), (tag.id, g));
        assert_between(rows[0].3, before, after);
    }

    /// 収集グループ・接続の削除の連鎖（`cascade_delete_tx`）でも閉じる。連鎖は FK の
    /// `ON DELETE CASCADE` ではなく（FK は RESTRICT）、明示の `DELETE FROM tags` なので
    /// ふつうの AFTER DELETE が動く。`PRAGMA foreign_keys` は有効のまま確かめる。
    #[tokio::test]
    async fn cascade_deletes_of_a_group_and_a_connection_close_memberships() {
        let env = env().await;
        let fk: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_one(&env.pool)
            .await
            .unwrap();
        assert_eq!(fk, 1, "the test pool enforces FKs");

        let g1 = env.group("G1").await;
        let g2 = env.group("G2").await;
        let other_conn = env.conns.create(conn_input("PLC2")).await.unwrap().id;
        let g3 = env
            .groups
            .create(group_input("G3", other_conn))
            .await
            .unwrap()
            .id;
        let a = env.tags.create(tag_input("a", g1)).await.unwrap().id;
        let b = env.tags.create(tag_input("b", g1)).await.unwrap().id;
        let c = env.tags.create(tag_input("c", g2)).await.unwrap().id;
        let d = env.tags.create(tag_input("d", g3)).await.unwrap().id;

        let before = now_ms();
        let mut conn = env.pool.acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        env.groups.cascade_delete_tx(&mut tx, g1).await.unwrap();
        tx.commit().await.unwrap();
        drop(conn);
        let after = now_ms();
        let rows = env.rows().await;
        for (tag, group, _, left) in &rows {
            if *tag == a || *tag == b {
                assert_eq!(*group, g1);
                assert_between(*left, before, after);
            } else {
                assert_eq!(*left, None, "tag {tag} is still a member");
            }
        }

        let before = now_ms();
        let mut conn = env.pool.acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        env.conns
            .cascade_delete_tx(&mut tx, other_conn)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        drop(conn);
        let after = now_ms();
        let rows = env.rows().await;
        let d_row = rows.iter().find(|r| r.0 == d).unwrap();
        assert_eq!(d_row.1, g3);
        assert_between(d_row.3, before, after);
        let c_row = rows.iter().find(|r| r.0 == c).unwrap();
        assert_eq!(c_row.3, None);
    }

    /// 一括インポート（`create_batch_tx`）の行も開く。
    #[tokio::test]
    async fn a_batch_import_opens_a_membership_per_tag() {
        let env = env().await;
        let g = env.group("G1").await;
        let mut conn = env.pool.acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        let mut second = tag_input("t2", g);
        second.address = "40002".to_string();
        env.tags
            .create_batch_tx(&mut tx, &[tag_input("t1", g), second])
            .await
            .unwrap();
        tx.commit().await.unwrap();
        drop(conn);
        let rows = env.rows().await;
        assert_eq!(rows.len(), 2);
        assert!(rows
            .iter()
            .all(|r| r.1 == g && r.2.is_some() && r.3.is_none()));
    }

    /// 戻したトランザクションでは履歴も残らない。
    #[tokio::test]
    async fn a_rolled_back_transaction_leaves_no_history() {
        let env = env().await;
        let g1 = env.group("G1").await;
        let g2 = env.group("G2").await;
        let tag = env.tags.create(tag_input("t1", g1)).await.unwrap();
        let snapshot = env.rows().await;

        let mut conn = env.pool.acquire().await.unwrap();
        {
            let mut tx = conn.begin().await.unwrap();
            env.tags
                .create_tx(&mut tx, tag_input("t2", g1))
                .await
                .unwrap();
            env.tags
                .update_tx(&mut tx, tag.id, tag_input("t1", g2))
                .await
                .unwrap();
            tx.rollback().await.unwrap();
        }
        {
            let mut tx = conn.begin().await.unwrap();
            env.tags.delete_tx(&mut tx, tag.id).await.unwrap();
            // 落として（commit せず）戻す。
            drop(tx);
        }
        drop(conn);
        assert_eq!(env.rows().await, snapshot);
    }

    /// 時刻によらず、一度でも属した組をすべて返す。時計が戻って値の時刻と所属の時刻の順が
    /// 合わなくなっても（Codex の例）、前後のグループの両方が候補に残る。
    #[tokio::test]
    async fn every_pair_ever_belonged_to_comes_back_regardless_of_time() {
        let env = env().await;
        let g1 = env.group("G1").await;
        let g2 = env.group("G2").await;
        let tag = env.tags.create(tag_input("t1", g1)).await.unwrap().id;
        let other = env.tags.create(tag_input("t2", g2)).await.unwrap().id;
        env.tags.update(tag, tag_input("t1", g2)).await.unwrap();
        // 時刻を手で入れる: g1 は [1000, 5000)、g2 は 12:00 相当の 5000 から。
        // 値の時刻が 11:00 相当（2000 の前後）へ戻っても、g2 は候補に残る。
        sqlx::query(
            "UPDATE tag_group_membership SET entered_at_ms = 1000, left_at_ms = 5000              WHERE tag_id = ? AND group_id = ?",
        )
        .bind(tag)
        .bind(g1)
        .execute(&env.pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE tag_group_membership SET entered_at_ms = 5000              WHERE tag_id = ? AND group_id = ?",
        )
        .bind(tag)
        .bind(g2)
        .execute(&env.pool)
        .await
        .unwrap();

        assert_eq!(env.memberships(&[tag]).await, vec![(tag, g1), (tag, g2)]);
        // 空の tag_ids。
        assert!(env.memberships(&[]).await.is_empty());
        // 複数のタグ・重複した tag_id。
        assert_eq!(
            env.memberships(&[other, tag, tag]).await,
            vec![(tag, g1), (tag, g2), (other, g2)]
        );
    }

    #[tokio::test]
    async fn repeated_entries_of_the_same_pair_come_back_once() {
        let env = env().await;
        let g1 = env.group("G1").await;
        let g2 = env.group("G2").await;
        let tag = env.tags.create(tag_input("t1", g1)).await.unwrap().id;
        env.tags.update(tag, tag_input("t1", g2)).await.unwrap();
        env.tags.update(tag, tag_input("t1", g1)).await.unwrap();
        assert_eq!(env.rows().await.len(), 3);
        assert_eq!(env.memberships(&[tag]).await, vec![(tag, g1), (tag, g2)]);
    }

    /// `0029` は今の組を両端 NULL で入れ、NULL の端は無限として問い合わせに掛かる。
    #[tokio::test]
    async fn the_migration_seeds_current_pairs_with_null_ends() {
        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("connect_sqlite_memory");
        crate::migrate_to(&pool, 28).await.unwrap();
        let conn_id = PlcConnectionService::new(pool.clone())
            .create(conn_input("PLC1"))
            .await
            .unwrap()
            .id;
        // 0028 の時点の列名（0031 より前）なので、グループもサービスを通さず直接入れる。
        let g: i64 = sqlx::query_scalar(
            "INSERT INTO collection_groups (name, plc_connection_id, period_ms) \
             VALUES ('G1', ?, 1000) RETURNING id",
        )
        .bind(conn_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        // 0028 の時点には `tags.write_kind`（0030）が無く、今の `TagService` は書けないので
        // 生の SQL で入れる。
        let mut ids = Vec::new();
        for (name, address) in [("a", "40001"), ("b", "40002")] {
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO tags (name, collection_group_id, address, data_type) \
                 VALUES (?, ?, ?, 'i16') RETURNING id",
            )
            .bind(name)
            .bind(g)
            .bind(address)
            .fetch_one(&pool)
            .await
            .unwrap();
            ids.push(id);
        }
        let (a, b) = (ids[0], ids[1]);

        migrate(&pool).await.unwrap();
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT tag_id, group_id, entered_at_ms, left_at_ms \
             FROM tag_group_membership ORDER BY id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(rows, vec![(a, g, None, None), (b, g, None, None)]);

        let mut conn = pool.acquire().await.unwrap();
        assert_eq!(
            memberships_of(&mut conn, &[a, b]).await.unwrap(),
            vec![(a, g), (b, g)]
        );
    }

    /// `migrate` の後には必ず TRIGGER が在る。後の migration が `tags` を作り直して
    /// （DROP → RENAME）TRIGGER が消えても、次の `migrate` が張り直す。作り直しの
    /// DROP は DELETE の TRIGGER を動かさない（開いた行は開いたまま）。
    #[tokio::test]
    async fn triggers_are_back_after_a_tags_rebuild() {
        let env = env().await;
        let mut expected: Vec<String> = MEMBERSHIP_TRIGGER_NAMES
            .iter()
            .map(|s| s.to_string())
            .collect();
        expected.sort();
        assert_eq!(env.trigger_names().await, expected);

        let g = env.group("G1").await;
        let tag = env.tags.create(tag_input("t1", g)).await.unwrap().id;

        // 作り直す migration の型（0018 と同じ: 新しい表 → 写す → DROP → RENAME）。
        let create_sql: String = sqlx::query_scalar(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'tags'",
        )
        .fetch_one(&env.pool)
        .await
        .unwrap();
        // 前の RENAME の後は `CREATE TABLE "tags"` と引用符付きで残るので、列の定義から先だけ使う。
        let columns = &create_sql[create_sql.find('(').unwrap()..];
        let create_new = format!("CREATE TABLE tags_new {columns}");
        let mut conn = env.pool.acquire().await.unwrap();
        // 他の表の TRIGGER（`collection_groups_push_key_unique_move`）が `tags` を読むので、
        // 作り直しの間の RENAME の検査を旧い型にする（この試験の写しだけ）。
        for pragma in [
            "PRAGMA foreign_keys = OFF",
            "PRAGMA legacy_alter_table = ON",
        ] {
            sqlx::query(pragma).execute(&mut *conn).await.unwrap();
        }
        {
            let mut tx = conn.begin().await.unwrap();
            sqlx::query(sqlx::AssertSqlSafe(create_new))
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query("INSERT INTO tags_new SELECT * FROM tags")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query("DROP TABLE tags")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query("ALTER TABLE tags_new RENAME TO tags")
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        for pragma in [
            "PRAGMA legacy_alter_table = OFF",
            "PRAGMA foreign_keys = ON",
        ] {
            sqlx::query(pragma).execute(&mut *conn).await.unwrap();
        }
        drop(conn);
        assert!(
            env.trigger_names().await.is_empty(),
            "the rebuild dropped them"
        );
        let rows = env.rows().await;
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].0, rows[0].1, rows[0].3), (tag, g, None));

        migrate(&env.pool).await.unwrap();
        assert_eq!(env.trigger_names().await, expected);
        // 張り直した TRIGGER が動く。
        env.tags.delete(tag).await.unwrap();
        assert!(env.rows().await[0].3.is_some());

        // 張り直しは冪等（何度でも同じ形）。
        install_membership_triggers(&env.pool).await.unwrap();
        install_membership_triggers(&env.pool).await.unwrap();
        assert_eq!(env.trigger_names().await, expected);
    }

    /// `0029` より前までの `migrate_to` は表が無いので TRIGGER を張らない（失敗もしない）。
    #[tokio::test]
    async fn migrate_to_before_0029_installs_nothing() {
        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("connect_sqlite_memory");
        crate::migrate_to(&pool, 28).await.unwrap();
        let n: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE name LIKE 'tag_group_membership%'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(n, 0);
    }
}
