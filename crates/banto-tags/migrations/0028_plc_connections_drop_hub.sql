-- #1324 段 5（docs/chronogazer/opcua-client-design.md §2.3・§7 の 6、2026-12-05
-- オーナー決定）: 接続の種別 `hub`（banto-hub をデータ源とする ChronoGazer の接続、
-- #383 段階3、0019 で許した）を消す。ChronoGazer は Hub を OPC UA で読む。
--
-- v0.3.0-alpha.6 までの DB には `hub` の接続と、その下の収集グループ・タグが残り
-- うる。互換は保たない（オーナー決定）: `hub` の接続を配下の収集グループ・タグごと
-- 消す。記録済みの履歴のファイルには触れない（この crate の表ではない。消した
-- タグの系列は画面から辿れなくなるだけ）。`tags.id`・`plc_connections.id` は
-- AUTOINCREMENT なので、消した id が新しい行に再び付くことは無い。
--
-- ChronoGazer の表でこのタグを指す行（表示グループ・自由トレンドのペン、記録計の
-- しきい値）は FK を張っていない（0101 の header）ので、この migration は見ない。
-- ChronoGazer は `banto_tags::migrate` の**前に**それらを消す
-- （`apps/chronogazer/core/src/db.rs` の `drop_hub_tag_references`）。この migration は
-- Hub の DB にも当たるが、Hub は `hub` の接続を作らせなかったので、ふつうは消す
-- 行が無い。
--
-- ## 消すもの
--
-- * 0019 の部分一意索引 `idx_plc_connections_single_hub`（`hub` は高々 1 行。0025 で
--   作り直した）。
-- * 0020 のトリガ 2 本 `tags_hub_external_name_unique_insert` / `_update`（Hub の
--   外部名の一意性。0022・0023・0025 で作り直した）。
-- * `hub` の接続の行を、子孫から順に（`tags` → `collection_groups` →
--   `plc_connections`。FK は ON DELETE RESTRICT なので浅い方からは消せない）。
--   秘密の表（0025、FK なし）の行も念のため消す（`hub` は秘密値を持たないので
--   ふつうは無い）。
--
-- `protocol` の SQL の `CHECK` は 0025 から DriverId の文法だけなので、表を作り
-- 直す必要は無い（`hub` を断るのはアプリの層: `ALLOWED_PROTOCOLS` とレジストリ）。
-- **後の migration で `tags`・`collection_groups`・`plc_connections` を作り直すときに
-- 作り直すトリガは、0024 の 4 本だけになる**（0025 の header の 6 本のうち 0020 の
-- 2 本はここで消えた）。
--
-- 検証は `banto_tags::plc_connection` 内の
-- `migration_0028_deletes_hub_connections_and_drops_their_index_and_triggers`。

DROP INDEX IF EXISTS idx_plc_connections_single_hub;
DROP TRIGGER IF EXISTS tags_hub_external_name_unique_insert;
DROP TRIGGER IF EXISTS tags_hub_external_name_unique_update;

DELETE FROM tags
 WHERE collection_group_id IN (
       SELECT g.id
         FROM collection_groups g
         JOIN plc_connections c ON c.id = g.plc_connection_id
        WHERE c.protocol = 'hub');

DELETE FROM collection_groups
 WHERE plc_connection_id IN (SELECT id FROM plc_connections WHERE protocol = 'hub');

DELETE FROM plc_connection_secrets
 WHERE connection_id IN (SELECT id FROM plc_connections WHERE protocol = 'hub');

DELETE FROM plc_connections WHERE protocol = 'hub';
