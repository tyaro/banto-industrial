-- #1584 共有テーブルはこの後に作成される。削除時の後始末は db.rs で登録する。
-- 名前は再利用できるので所有権に使わない。既存行は手動のまま。
CREATE TABLE hub_config_bundle_owners (
    kind TEXT NOT NULL CHECK(kind IN ('connection','group','tag','wordBlock')),
    resource_id INTEGER NOT NULL,
    bundle TEXT NOT NULL,
    definition_hash TEXT NOT NULL CHECK(length(definition_hash)=64),
    PRIMARY KEY (kind,resource_id)
);
