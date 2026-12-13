-- 同じ PC は NULL。別 PC の公開情報だけを保存し、秘密と全バイトを digest で照合する。
ALTER TABLE cg_identity_binding ADD COLUMN remote TEXT
    CHECK (remote IS NULL OR (typeof(remote) = 'text' AND length(CAST(remote AS BLOB)) BETWEEN 1 AND 65536));
