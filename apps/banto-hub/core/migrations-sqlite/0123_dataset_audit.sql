-- The audit row's AUTOINCREMENT id identifies a request from receipt to completion.
ALTER TABLE hub_db_audit ADD COLUMN category TEXT NOT NULL DEFAULT 'management';
ALTER TABLE hub_db_audit ADD COLUMN contract_version TEXT;
ALTER TABLE hub_db_audit ADD COLUMN correlation_id TEXT;
ALTER TABLE hub_db_audit ADD COLUMN row_count INTEGER;
ALTER TABLE hub_db_audit ADD COLUMN elapsed_ms INTEGER;
ALTER TABLE hub_db_audit ADD COLUMN reason TEXT;
CREATE INDEX hub_db_audit_completed ON hub_db_audit(category,at,id) WHERE result <> 'pending';
CREATE INDEX hub_db_audit_pending ON hub_db_audit(category,at) WHERE result = 'pending';

-- Count completed requests only. Avoid counting/scanning two million entries per read.
CREATE TABLE hub_db_audit_limits (
    category TEXT PRIMARY KEY,
    capacity INTEGER NOT NULL,
    retained INTEGER NOT NULL
);
INSERT INTO hub_db_audit_limits
 SELECT 'management',100000,count(*) FROM hub_db_audit WHERE result <> 'pending';
INSERT INTO hub_db_audit_limits VALUES('dataset',2000000,0);

CREATE TRIGGER hub_db_audit_recorded AFTER INSERT ON hub_db_audit WHEN NEW.result <> 'pending'
BEGIN
    UPDATE hub_db_audit_limits SET retained=retained+1 WHERE category=NEW.category;
END;
CREATE TRIGGER hub_db_audit_completed_read AFTER UPDATE OF result ON hub_db_audit
 WHEN OLD.result='pending' AND NEW.result<>'pending'
BEGIN
    UPDATE hub_db_audit_limits SET retained=retained+1 WHERE category=NEW.category;
END;
CREATE TRIGGER hub_db_audit_deleted AFTER DELETE ON hub_db_audit WHEN OLD.result <> 'pending'
BEGIN
    UPDATE hub_db_audit_limits SET retained=retained-1 WHERE category=OLD.category;
END;
CREATE TRIGGER hub_db_audit_prune AFTER UPDATE OF retained ON hub_db_audit_limits
 WHEN NEW.retained>=OLD.retained
BEGIN
    DELETE FROM hub_db_audit WHERE id IN (
        SELECT id FROM hub_db_audit WHERE category=NEW.category AND result<>'pending'
            AND at < datetime('now','-90 days') ORDER BY at,id LIMIT 128
    );
    DELETE FROM hub_db_audit WHERE id IN (
        SELECT id FROM hub_db_audit WHERE category=NEW.category AND result<>'pending'
        ORDER BY at,id LIMIT (
            SELECT min(128,max(0,retained-capacity)) FROM hub_db_audit_limits WHERE category=NEW.category
        )
    );
END;
UPDATE hub_db_audit_limits SET retained=retained;
