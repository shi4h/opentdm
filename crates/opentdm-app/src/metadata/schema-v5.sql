-- NULL indicates a legacy torrent whose effective list is still in the original envelope.
CREATE TABLE bt_trackers (
    task_id TEXT PRIMARY KEY REFERENCES bt_tasks(id) ON DELETE CASCADE,
    cipher BLOB NOT NULL
) STRICT;
PRAGMA user_version=5;
