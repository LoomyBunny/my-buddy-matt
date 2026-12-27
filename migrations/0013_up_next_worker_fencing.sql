-- Each preparation attempt receives a fresh random token. Older workers fenced
-- out by a newer attempt cannot advance cursors or progress for the same run.

ALTER TABLE up_next_runs ADD COLUMN worker_token TEXT;
