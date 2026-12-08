-- #1232 段 2b-1（docs/chronogazer/report-design.md §6.3、オーナー決定 2026-12-08）:
-- タグの**収集グループ**への所属の履歴。帳票はタグが収集グループを移った後も、
-- 前の所属グループ（tstore の鍵 `grp:{collection_groups.id}`、#1437）の旧い値を
-- 読む。表示グループ（`display_groups`）とは無関係。
--
-- 1 行 = あるタグがある収集グループに居た 1 区間 `[entered_at_ms, left_at_ms)`
-- （UTC の ms）。
--
-- * `entered_at_ms` が NULL: 記録を始める前から居た（この migration の初期行）。
--   記録を始める前の移動は分からない（オーナー決定で受け入れる）。
-- * `left_at_ms` が NULL: 今も居る。
-- * 同じ組の出入りは何行あってもよい。tag_id・group_id に FK は張らない（タグや
--   グループが消えた後も履歴は残す。tags・collection_groups の id は AUTOINCREMENT
--   なので使い回されない）。
--
-- 記録は `tags` の TRIGGER（作成で開く・`collection_group_id` の変更で閉じて開く・
-- 削除で閉じる）が書き込みと同じトランザクションで行う。**TRIGGER はこの migration
-- では張らない**: `banto_tags::migrate` が migration の後に毎回「DROP TRIGGER IF
-- EXISTS → CREATE」で張り直す（`src/membership.rs` の `MEMBERSHIP_TRIGGERS_SQL` が
-- 唯一の定義）。後の migration が `tags` を作り直す（DROP → RENAME）と `tags` の
-- TRIGGER は消えるが、同じ `migrate` の最後に張り直されるので、作り直す migration の
-- 側で張り直す必要は無い。
--
-- 問い合わせ（`banto_tags::memberships_of`）は、そのタグが一度でも属した組をすべて返す。
-- 時刻の列は壁の時計で、時計が戻ると値の時刻と順が合わないので、読み手のグループの
-- 候補を時刻で絞らない（安全側。関係の無い古いグループの読めない元でも帳票全体が 422
-- になりうるが、#1467 のグループ単位の安全側と同じ考え）。時刻は記録として残す。

CREATE TABLE tag_group_membership (
    id INTEGER PRIMARY KEY,
    tag_id INTEGER NOT NULL,
    group_id INTEGER NOT NULL,
    entered_at_ms INTEGER,
    left_at_ms INTEGER
);

CREATE INDEX idx_tag_group_membership_tag_id ON tag_group_membership (tag_id);
CREATE INDEX idx_tag_group_membership_group_id ON tag_group_membership (group_id);

-- 今の組を全部、両端 NULL（記録を始める前から居て、今も居る）で入れる。
INSERT INTO tag_group_membership (tag_id, group_id, entered_at_ms, left_at_ms)
SELECT id, collection_group_id, NULL, NULL
  FROM tags
 WHERE collection_group_id IS NOT NULL
 ORDER BY id;
