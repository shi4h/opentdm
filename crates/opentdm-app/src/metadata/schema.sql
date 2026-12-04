-- 首个 V2 schema；身份、提交索引和名额变化必须与业务事实同事务提交。
CREATE TABLE metadata (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    format TEXT NOT NULL CHECK(format = 'opentdm-rust-v2'),
    space_id BLOB NOT NULL CHECK(length(space_id) = 16)
) STRICT;
INSERT INTO metadata VALUES (1, 'opentdm-rust-v2', randomblob(16));

CREATE TABLE tasks (
    id TEXT PRIMARY KEY NOT NULL CHECK(length(id) BETWEEN 1 AND 128),
    source_identity BLOB NOT NULL CHECK(length(source_identity) = 32),
    source_locator TEXT NOT NULL CHECK(length(source_locator) BETWEEN 1 AND 8192),
    target_path TEXT NOT NULL CHECK(length(target_path) BETWEEN 1 AND 32768),
    connections INTEGER NOT NULL CHECK(connections BETWEEN 1 AND 32),
    state TEXT NOT NULL CHECK(state IN ('paused','queued','downloading','failed','finalizing','completed','removing')),
    generation INTEGER NOT NULL DEFAULT 0 CHECK(generation BETWEEN 0 AND 9007199254740991),
    total_bytes INTEGER CHECK(total_bytes BETWEEN 0 AND 9007199254740991),
    work_identity TEXT CHECK(length(work_identity) BETWEEN 1 AND 256)
) STRICT;

CREATE TABLE submissions (
    key TEXT PRIMARY KEY NOT NULL CHECK(length(key) BETWEEN 1 AND 128),
    fingerprint BLOB NOT NULL CHECK(length(fingerprint) = 32),
    task_id TEXT NOT NULL UNIQUE REFERENCES tasks(id) ON DELETE CASCADE
) STRICT;

-- 半开区间 [start,end)，saved 是有效前缀长度，不能从工作文件长度推断。
CREATE TABLE ranges (
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL CHECK(ordinal BETWEEN 0 AND 31),
    generation INTEGER NOT NULL CHECK(generation BETWEEN 1 AND 9007199254740991),
    start INTEGER NOT NULL CHECK(start >= 0),
    end INTEGER NOT NULL CHECK(end > start AND end <= 9007199254740991),
    saved INTEGER NOT NULL CHECK(saved BETWEEN 0 AND end-start),
    PRIMARY KEY(task_id, ordinal)
) STRICT;

-- 发布事实需要文件层证据；此票定义存储结构，不提前提供伪造发布成功的入口。
CREATE TABLE intents (
    task_id TEXT PRIMARY KEY NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK(kind IN ('publish','delete')),
    generation INTEGER NOT NULL CHECK(generation BETWEEN 1 AND 9007199254740991),
    source_identity BLOB CHECK(source_identity IS NULL OR length(source_identity) = 32),
    work_path TEXT, final_path TEXT, volume_id TEXT, file_id TEXT,
    expected_size INTEGER CHECK(expected_size BETWEEN 0 AND 9007199254740991),
    digest BLOB CHECK(digest IS NULL OR length(digest) = 32),
    CHECK(kind = 'delete' OR (source_identity IS NOT NULL AND work_path IS NOT NULL AND final_path IS NOT NULL AND volume_id IS NOT NULL AND file_id IS NOT NULL AND expected_size IS NOT NULL))
) STRICT;

CREATE TABLE deletion_receipts (
    key TEXT PRIMARY KEY NOT NULL CHECK(length(key) BETWEEN 1 AND 128),
    fingerprint BLOB NOT NULL CHECK(length(fingerprint) = 32),
    task_id TEXT NOT NULL UNIQUE CHECK(length(task_id) BETWEEN 1 AND 128)
) STRICT;

-- 名额只统计现存记录，完成和待清理状态仍占名额；回执没有累计数量上限。
CREATE TRIGGER task_capacity BEFORE INSERT ON tasks
WHEN (SELECT count(*) FROM tasks) >= 10000
BEGIN SELECT RAISE(ABORT, 'task capacity'); END;

CREATE TRIGGER range_bounds BEFORE INSERT ON ranges
WHEN NEW.generation != (SELECT generation FROM tasks WHERE id = NEW.task_id)
 OR NEW.end > (SELECT total_bytes FROM tasks WHERE id = NEW.task_id)
 OR EXISTS(SELECT 1 FROM ranges WHERE task_id = NEW.task_id AND start < NEW.end AND end > NEW.start)
BEGIN SELECT RAISE(ABORT, 'invalid range'); END;

PRAGMA application_id = 1330922546;
PRAGMA user_version = 1;
