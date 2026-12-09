-- BT 独立任务表：只增表，不改 tasks、ranges、task_runtime、intents，不进入单工作文件流水线。
CREATE TABLE bt_tasks (
    id TEXT PRIMARY KEY NOT NULL CHECK(length(id) BETWEEN 1 AND 128),
    source_identity BLOB NOT NULL CHECK(length(source_identity) = 32),
    info_hash BLOB NOT NULL CHECK(length(info_hash) = 20),
    magnet TEXT CHECK(magnet IS NULL OR length(magnet) BETWEEN 1 AND 8192),
    torrent BLOB CHECK(torrent IS NULL OR length(torrent) BETWEEN 1 AND 8388608),
    directory_path TEXT NOT NULL CHECK(length(directory_path) BETWEEN 1 AND 32768),
    directory_record TEXT NOT NULL CHECK(length(directory_record) BETWEEN 1 AND 4096),
    folder_name TEXT NOT NULL CHECK(length(folder_name) BETWEEN 1 AND 255),
    target_key TEXT NOT NULL UNIQUE CHECK(length(target_key) = 64),
    state TEXT NOT NULL CHECK(state IN ('paused','downloading','completed','failed','removing')),
    generation INTEGER NOT NULL DEFAULT 0 CHECK(generation BETWEEN 0 AND 9007199254740991),
    total_bytes INTEGER CHECK(total_bytes BETWEEN 0 AND 9007199254740991),
    saved_bytes INTEGER NOT NULL DEFAULT 0 CHECK(saved_bytes BETWEEN 0 AND 9007199254740991),
    last_error TEXT CHECK(last_error IS NULL OR length(last_error) <= 64),
    seed INTEGER NOT NULL DEFAULT 0 CHECK(seed IN (0,1)),
    CHECK(magnet IS NOT NULL OR torrent IS NOT NULL)
) STRICT;

-- 多文件回执：每个文件的相对路径、大小与是否被选中，完成后原样展示。
CREATE TABLE bt_files (
    task_id TEXT NOT NULL REFERENCES bt_tasks(id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL CHECK(ordinal BETWEEN 0 AND 99999),
    path TEXT NOT NULL CHECK(length(path) BETWEEN 1 AND 4096),
    size INTEGER NOT NULL CHECK(size BETWEEN 0 AND 9007199254740991),
    selected INTEGER NOT NULL CHECK(selected IN (0,1)),
    PRIMARY KEY(task_id, ordinal)
) STRICT;

CREATE TABLE bt_submissions (
    key TEXT PRIMARY KEY NOT NULL CHECK(length(key) BETWEEN 1 AND 128),
    fingerprint BLOB NOT NULL CHECK(length(fingerprint) = 32),
    task_id TEXT NOT NULL UNIQUE REFERENCES bt_tasks(id) ON DELETE CASCADE
) STRICT;
PRAGMA user_version = 3;
