-- 受付は PLC・収集とは独立。起動時にも必ず停止に戻す。
CREATE TABLE hub_db_command_control (
    id INTEGER PRIMARY KEY CHECK(id=1),
    enabled INTEGER NOT NULL DEFAULT 0
);
INSERT INTO hub_db_command_control(id) VALUES(1);

-- SCADA 側だけの調査は対応する要求が無いこともある。業務値・自由記述は残さない。
CREATE TABLE hub_db_investigations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    audit_id INTEGER NOT NULL UNIQUE REFERENCES hub_db_audit(id) ON DELETE CASCADE,
    request_id INTEGER UNIQUE,
    source_id TEXT,
    correlation_id TEXT NOT NULL,
    opened_at TEXT NOT NULL DEFAULT (datetime('now')),
    opened_by TEXT NOT NULL,
    closed_at TEXT,
    closed_by TEXT,
    resolution TEXT CHECK(resolution IN ('stored','not_stored','unprovable')),
    comparison TEXT CHECK(comparison IN ('match','mismatch','missing','unavailable')),
    evidence TEXT CHECK(evidence IN ('audit','database','external','none')),
    UNIQUE(source_id,correlation_id)
);
CREATE INDEX hub_db_investigations_open ON hub_db_investigations(id) WHERE closed_at IS NULL;
CREATE INDEX hub_db_commands_recent ON hub_db_audit(id) WHERE action='execute' AND category='command';

-- 調査中は日数・件数の計算から外し、終了した時点から元の監査と一緒に保持する。
ALTER TABLE hub_db_audit ADD COLUMN held INTEGER NOT NULL DEFAULT 0;
ALTER TABLE hub_db_audit ADD COLUMN closed_at TEXT;
INSERT INTO hub_db_audit_limits VALUES('command',200000,0);
DROP TRIGGER hub_db_audit_recorded;
DROP TRIGGER hub_db_audit_completed_read;
DROP TRIGGER hub_db_audit_deleted;
DROP TRIGGER hub_db_audit_prune;
DROP INDEX hub_db_audit_completed;
CREATE INDEX hub_db_audit_completed ON hub_db_audit(category,coalesce(closed_at,at),id)
    WHERE result<>'pending' AND held=0;
CREATE TRIGGER hub_db_audit_recorded AFTER INSERT ON hub_db_audit
 WHEN NEW.result<>'pending' AND NEW.held=0
BEGIN
    UPDATE hub_db_audit_limits SET retained=retained+1 WHERE category=NEW.category;
END;
CREATE TRIGGER hub_db_audit_finished AFTER UPDATE OF result,held ON hub_db_audit
 WHEN (OLD.result='pending' OR OLD.held=1) AND NEW.result<>'pending' AND NEW.held=0
BEGIN
    UPDATE hub_db_audit_limits SET retained=retained+1 WHERE category=NEW.category;
END;
CREATE TRIGGER hub_db_audit_held AFTER UPDATE OF held ON hub_db_audit
 WHEN OLD.result<>'pending' AND OLD.held=0 AND NEW.held=1
BEGIN
    UPDATE hub_db_audit_limits SET retained=retained-1 WHERE category=OLD.category;
END;
CREATE TRIGGER hub_db_audit_deleted AFTER DELETE ON hub_db_audit WHEN OLD.result<>'pending' AND OLD.held=0
BEGIN
    UPDATE hub_db_audit_limits SET retained=retained-1 WHERE category=OLD.category;
END;
CREATE TRIGGER hub_db_audit_prune AFTER UPDATE OF retained ON hub_db_audit_limits
 WHEN NEW.retained>=OLD.retained
BEGIN
    DELETE FROM hub_db_audit WHERE id IN (
        SELECT id FROM hub_db_audit WHERE category=NEW.category AND result<>'pending' AND held=0
            AND coalesce(closed_at,at)<datetime('now','-90 days') ORDER BY coalesce(closed_at,at),id LIMIT 128
    );
    DELETE FROM hub_db_audit WHERE id IN (
        SELECT id FROM hub_db_audit WHERE category=NEW.category AND result<>'pending' AND held=0
        ORDER BY coalesce(closed_at,at),id LIMIT (
            SELECT min(128,max(0,retained-capacity)) FROM hub_db_audit_limits WHERE category=NEW.category
        )
    );
END;
