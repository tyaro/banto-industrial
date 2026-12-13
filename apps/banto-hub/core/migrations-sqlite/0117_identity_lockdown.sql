-- 共通の認証 D9: 参加アプリがあれば Hub はロックダウン必須。
-- 資格が失効しても登録は残る。登録と解除の競合は同じ DB の書き込み時に止める。
CREATE TRIGGER identity_apps_require_lockdown
BEFORE INSERT ON identity_apps
WHEN NOT EXISTS (
    SELECT 1 FROM settings WHERE key = 'commissioning.locked_down' AND value = 'true'
)
BEGIN
    SELECT RAISE(ABORT, 'identity_apps_require_lockdown');
END;

-- REPLACE の暗黙の DELETE は、再帰トリガが無効だと DELETE トリガを起動しない。
-- rowid の衝突で別のキーに置き換わる場合も含め、操作後にフラグが残ることを確かめる。
CREATE TRIGGER identity_lockdown_after_insert
AFTER INSERT ON settings
WHEN EXISTS (SELECT 1 FROM identity_apps) AND NOT EXISTS (
    SELECT 1 FROM settings WHERE key = 'commissioning.locked_down' AND value = 'true'
)
BEGIN
    SELECT RAISE(ABORT, 'identity_apps_require_lockdown');
END;

CREATE TRIGGER identity_lockdown_after_update
AFTER UPDATE ON settings
WHEN EXISTS (SELECT 1 FROM identity_apps) AND NOT EXISTS (
    SELECT 1 FROM settings WHERE key = 'commissioning.locked_down' AND value = 'true'
)
BEGIN
    SELECT RAISE(ABORT, 'identity_apps_require_lockdown');
END;

CREATE TRIGGER identity_lockdown_after_delete
AFTER DELETE ON settings
WHEN EXISTS (SELECT 1 FROM identity_apps) AND NOT EXISTS (
    SELECT 1 FROM settings WHERE key = 'commissioning.locked_down' AND value = 'true'
)
BEGIN
    SELECT RAISE(ABORT, 'identity_apps_require_lockdown');
END;
