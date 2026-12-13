-- Hub のグループ公開設定。止めた経路だけを記録する（既定は全経路に公開）。
-- collection_groups は別の migrator が後から作るので FK は張らない。
-- 削除時の掃除は db::run_shared_migrations が同じ DB に作るトリガーで行う。
CREATE TABLE hub_group_publication (
  group_id INTEGER NOT NULL,
  route TEXT NOT NULL CHECK (route IN ('opcua', 'rest', 'grpc', 'mcp', 'mqtt')),
  updated_at TEXT NOT NULL DEFAULT (datetime('now')),
  PRIMARY KEY (group_id, route)
);
