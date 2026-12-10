-- Delivery attempts, append-only; the delivery state is folded from them in Rust. Each row
-- is written once by the node that made the attempt.
CREATE TABLE notification_attempts (
    attempt_id TEXT NOT NULL PRIMARY KEY,
    notification_id TEXT NOT NULL DEFAULT '',
    node_id TEXT NOT NULL DEFAULT '',
    at_ms INTEGER NOT NULL DEFAULT 0,
    outcome TEXT NOT NULL DEFAULT '',
    detail TEXT NOT NULL DEFAULT '',
    -- The receiver's Retry-After in milliseconds, when it sent one.
    retry_after_ms INTEGER
);

CREATE INDEX notification_attempts_by_notification ON notification_attempts (notification_id, at_ms, attempt_id);
