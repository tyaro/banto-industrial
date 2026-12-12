-- 共通認証に参加した DB が使用する発行元・宛先と資格の照合値。秘密は DB に残さない。
CREATE TABLE cg_identity_binding (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    iss TEXT NOT NULL CHECK (length(iss) > 0),
    aud TEXT NOT NULL CHECK (length(aud) > 0),
    active INTEGER NOT NULL CHECK (active IN (0, 1)),
    digest TEXT NOT NULL CHECK (length(digest) > 0)
);

-- 自由トレンドの所有者を、同じ名前で作り直した別の利用者に引き継がせない。
CREATE TABLE cg_subjects (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    sub TEXT NOT NULL UNIQUE
);
