-- 確認の要求に送った側が付けた ID（#1620）。冪等キーではないので一意にはしない。
ALTER TABLE events ADD COLUMN request_id TEXT;
-- ACK の口が、送った回を確認したイベントを引くための索引。
CREATE INDEX events_ack_occurrence ON events (occurrence, recurrence)
    WHERE kind IN ('acked','autoAcked');
