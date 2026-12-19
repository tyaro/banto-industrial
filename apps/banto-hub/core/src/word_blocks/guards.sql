-- Hub で使う外部名は hub::external_name と同じ順で組み立てる。
CREATE TRIGGER IF NOT EXISTS hub_word_create BEFORE INSERT ON hub_word_blocks
BEGIN
    SELECT RAISE(ABORT,'word_block: invalid connection') WHERE NOT EXISTS (
        SELECT 1 FROM plc_connections WHERE id=NEW.connection_id AND protocol='slmp'
            AND enabled=1 AND simulation=0
    );
    SELECT RAISE(ABORT,'word_block: conflicting timing') WHERE EXISTS (
        SELECT 1 FROM hub_word_blocks WHERE connection_id=NEW.connection_id AND timing IS NOT NEW.timing
    );
    SELECT RAISE(ABORT,'word_block: duplicate') WHERE EXISTS (
        SELECT 1 FROM tags t JOIN collection_groups g ON g.id=t.collection_group_id
        JOIN plc_connections c ON c.id=g.plc_connection_id
        WHERE c.name||'.'||g.name||'.'||t.name=NEW.name
    );
END;
CREATE TRIGGER IF NOT EXISTS hub_word_immutable BEFORE UPDATE ON hub_word_blocks
BEGIN SELECT RAISE(ABORT,'word_block: immutable'); END;
CREATE TRIGGER IF NOT EXISTS hub_word_delete BEFORE DELETE ON hub_word_blocks
WHEN EXISTS(SELECT 1 FROM hub_write_audit WHERE word_pending=1 AND json_extract(detail,'$.blockId')=OLD.id)
BEGIN SELECT RAISE(ABORT,'word_block: unfinished write'); END;
CREATE TRIGGER IF NOT EXISTS hub_word_conn_delete BEFORE DELETE ON plc_connections
WHEN EXISTS(SELECT 1 FROM hub_word_blocks WHERE connection_id=OLD.id)
BEGIN SELECT RAISE(ABORT,'word_block: connection in use'); END;
CREATE TRIGGER IF NOT EXISTS hub_word_conn_update BEFORE UPDATE ON plc_connections
WHEN EXISTS(SELECT 1 FROM hub_word_blocks WHERE connection_id=OLD.id)
 AND (NEW.id<>OLD.id OR NEW.name<>OLD.name OR NEW.protocol<>OLD.protocol
      OR NEW.simulation<>OLD.simulation OR NEW.settings<>OLD.settings OR NEW.settings_version<>OLD.settings_version)
BEGIN SELECT RAISE(ABORT,'word_block: connection in use'); END;

CREATE TRIGGER IF NOT EXISTS hub_word_tag_insert AFTER INSERT ON tags
WHEN EXISTS (SELECT 1 FROM hub_word_blocks)
BEGIN
    SELECT RAISE(ABORT,'word_block: duplicate') WHERE EXISTS (
        SELECT 1 FROM collection_groups g JOIN plc_connections c ON c.id=g.plc_connection_id
        JOIN hub_word_blocks b ON b.name=c.name||'.'||g.name||'.'||NEW.name
        WHERE g.id=NEW.collection_group_id
    );
END;
CREATE TRIGGER IF NOT EXISTS hub_word_tag_update AFTER UPDATE OF name,collection_group_id ON tags
WHEN EXISTS (SELECT 1 FROM hub_word_blocks)
BEGIN
    SELECT RAISE(ABORT,'word_block: duplicate') WHERE EXISTS (
        SELECT 1 FROM collection_groups g JOIN plc_connections c ON c.id=g.plc_connection_id
        JOIN hub_word_blocks b ON b.name=c.name||'.'||g.name||'.'||NEW.name
        WHERE g.id=NEW.collection_group_id
    );
END;
CREATE TRIGGER IF NOT EXISTS hub_word_group_update AFTER UPDATE OF name,plc_connection_id ON collection_groups
WHEN EXISTS (SELECT 1 FROM hub_word_blocks)
BEGIN
    SELECT RAISE(ABORT,'word_block: duplicate') WHERE EXISTS (
        SELECT 1 FROM tags t JOIN plc_connections c ON c.id=NEW.plc_connection_id
        JOIN hub_word_blocks b ON b.name=c.name||'.'||NEW.name||'.'||t.name
        WHERE t.collection_group_id=NEW.id
    );
END;
CREATE TRIGGER IF NOT EXISTS hub_word_conn_rename AFTER UPDATE OF name ON plc_connections
WHEN EXISTS (SELECT 1 FROM hub_word_blocks)
BEGIN
    SELECT RAISE(ABORT,'word_block: duplicate') WHERE EXISTS (
        SELECT 1 FROM collection_groups g JOIN tags t ON g.id=t.collection_group_id
        JOIN hub_word_blocks b ON b.name=NEW.name||'.'||g.name||'.'||t.name
        WHERE g.plc_connection_id=NEW.id
    );
END;
