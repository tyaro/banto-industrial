-- 分類キー（#1620）。そのイベントを書いた時点の定義の labels（JSON のオブジェクト）の写し。
-- 警報でないイベントと、この列を足す前の行は NULL（今の定義で埋めない）。
ALTER TABLE events ADD COLUMN labels TEXT;
