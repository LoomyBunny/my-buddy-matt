-- Fence scan and preparation failure recording by the attempt that started at
-- scan begin. An older failed scan/worker cannot fail a newer attempt.

ALTER TABLE up_next_state ADD COLUMN scan_token TEXT;
