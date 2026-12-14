-- 事务中重建带并发与区间上限的表。每个区间的序号、代次和已同步前缀按原值复制。
CREATE TABLE next_tasks (
    id TEXT PRIMARY KEY NOT NULL CHECK(length(id) BETWEEN 1 AND 128),
    source_identity BLOB NOT NULL CHECK(length(source_identity) = 32),
    source_locator TEXT NOT NULL CHECK(length(source_locator) BETWEEN 1 AND 8192),
    target_path TEXT NOT NULL CHECK(length(target_path) BETWEEN 1 AND 32768),
    connections INTEGER NOT NULL CHECK(connections BETWEEN 1 AND 48 AND (connections <= 32 OR source_locator GLOB 'cloud-v1:*')),
    state TEXT NOT NULL CHECK(state IN ('paused','queued','downloading','failed','finalizing','completed','removing')),
    generation INTEGER NOT NULL DEFAULT 0 CHECK(generation BETWEEN 0 AND 9007199254740991),
    total_bytes INTEGER CHECK(total_bytes BETWEEN 0 AND 9007199254740991),
    work_identity TEXT CHECK(length(work_identity) BETWEEN 1 AND 256)
) STRICT;
INSERT INTO next_tasks SELECT * FROM tasks;
CREATE TABLE next_task_runtime (
    task_id TEXT PRIMARY KEY NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    directory_path TEXT NOT NULL CHECK(length(directory_path) BETWEEN 1 AND 32768),
    final_name TEXT NOT NULL CHECK(length(final_name) BETWEEN 1 AND 255),
    target_key TEXT NOT NULL UNIQUE CHECK(length(target_key) = 64),
    directory_record TEXT NOT NULL CHECK(length(directory_record) BETWEEN 1 AND 4096),
    work_record TEXT CHECK(length(work_record) BETWEEN 1 AND 8192),
    phase TEXT NOT NULL CHECK(phase IN ('registered','creating','ready')),
    creation_generation INTEGER CHECK(creation_generation BETWEEN 1 AND 9007199254740991),
    last_error TEXT CHECK(length(last_error) <= 64),
    running_connections INTEGER CHECK(running_connections BETWEEN 1 AND 48),
    CHECK((phase = 'registered' AND creation_generation IS NULL AND work_record IS NULL)
       OR (phase = 'creating' AND creation_generation IS NOT NULL AND work_record IS NULL)
       OR (phase = 'ready' AND creation_generation IS NOT NULL AND work_record IS NOT NULL))
) STRICT;
INSERT INTO next_task_runtime SELECT * FROM task_runtime;
CREATE TABLE next_ranges (
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL CHECK(ordinal BETWEEN 0 AND 47),
    generation INTEGER NOT NULL CHECK(generation BETWEEN 1 AND 9007199254740991),
    start INTEGER NOT NULL CHECK(start >= 0),
    end INTEGER NOT NULL CHECK(end > start AND end <= 9007199254740991),
    saved INTEGER NOT NULL CHECK(saved BETWEEN 0 AND end-start),
    PRIMARY KEY(task_id, ordinal)
) STRICT;
INSERT INTO next_ranges SELECT * FROM ranges;
DROP TABLE ranges;
DROP TABLE task_runtime;
DROP TABLE tasks;
ALTER TABLE next_tasks RENAME TO tasks;
ALTER TABLE next_task_runtime RENAME TO task_runtime;
ALTER TABLE next_ranges RENAME TO ranges;
ALTER TABLE tasks ADD COLUMN priority INTEGER NOT NULL DEFAULT 1 CHECK(priority BETWEEN 0 AND 2);
CREATE TABLE scheduling (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    settings TEXT NOT NULL CHECK(length(settings) BETWEEN 1 AND 2048)
) STRICT;
CREATE TRIGGER task_capacity BEFORE INSERT ON tasks
WHEN (SELECT count(*) FROM tasks) >= 10000
BEGIN SELECT RAISE(ABORT, 'task capacity'); END;

CREATE TRIGGER range_bounds BEFORE INSERT ON ranges
WHEN NEW.generation != (SELECT generation FROM tasks WHERE id = NEW.task_id)
 OR NEW.end > (SELECT total_bytes FROM tasks WHERE id = NEW.task_id)
 OR EXISTS(SELECT 1 FROM ranges WHERE task_id = NEW.task_id AND start < NEW.end AND end > NEW.start)
BEGIN SELECT RAISE(ABORT, 'invalid range'); END;

CREATE TRIGGER cloud_publish AFTER UPDATE OF state ON tasks WHEN NEW.state='completed'
BEGIN UPDATE cloud_copies SET released=1 WHERE task_id=NEW.id; END;
CREATE TRIGGER cloud_delete AFTER DELETE ON tasks
BEGIN UPDATE cloud_copies SET released=1 WHERE task_id=OLD.id; END;
PRAGMA user_version=7;
