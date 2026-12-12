CREATE TABLE identity_apps (
    aud             TEXT    PRIMARY KEY,
    kind            TEXT    NOT NULL,
    label           TEXT    NOT NULL,
    secret_hash     TEXT    UNIQUE,
    created_at      INTEGER NOT NULL,
    credential_at   INTEGER NOT NULL,
    credential_igen INTEGER NOT NULL
);
CREATE TABLE identity_app_permissions (
    aud             TEXT    NOT NULL REFERENCES identity_apps(aud) ON DELETE CASCADE,
    position        INTEGER NOT NULL,
    permission      TEXT    NOT NULL,
    label_key       TEXT    NOT NULL,
    description_key TEXT    NOT NULL,
    PRIMARY KEY (aud, permission)
);
