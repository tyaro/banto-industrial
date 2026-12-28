-- #1017: 管理者が断った（信頼をやめた）OPC UA の相手の証明書。
-- 証明書のファイルは拒否の一覧の上限で消えうるので、断ったことはここを正とする。
-- 行があるかぎり信頼しない（Hub は OPC UA サーバーの起動のたびに、信頼の一覧から外す）。
CREATE TABLE hub_opcua_denied_certificates (
    -- 拇印（大文字の 16 進 40 桁）。
    thumbprint TEXT PRIMARY KEY NOT NULL
        CHECK (length(thumbprint) = 40 AND thumbprint NOT GLOB '*[^0-9A-F]*'),
    -- 表示だけに使う写し（相手が決めた文字。長さは切ってある）。
    subject TEXT NOT NULL,
    sha256 TEXT,
    not_before INTEGER,
    not_after INTEGER,
    -- 断った時刻（ミリ秒）。
    denied_at INTEGER NOT NULL
);
