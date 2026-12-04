-- 已接受任务的目标预约和创建责任；旧 schema 1 记录保留，不猜测缺失的文件身份。
CREATE TABLE task_runtime (
    task_id TEXT PRIMARY KEY NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    directory_path TEXT NOT NULL CHECK(length(directory_path) BETWEEN 1 AND 32768),
    final_name TEXT NOT NULL CHECK(length(final_name) BETWEEN 1 AND 255),
    target_key TEXT NOT NULL UNIQUE CHECK(length(target_key) = 64),
    directory_record TEXT NOT NULL CHECK(length(directory_record) BETWEEN 1 AND 4096),
    work_record TEXT CHECK(length(work_record) BETWEEN 1 AND 8192),
    phase TEXT NOT NULL CHECK(phase IN ('registered','creating','ready')),
    creation_generation INTEGER CHECK(creation_generation BETWEEN 1 AND 9007199254740991),
    last_error TEXT CHECK(length(last_error) <= 64),
    running_connections INTEGER CHECK(running_connections BETWEEN 1 AND 32),
    CHECK((phase = 'registered' AND creation_generation IS NULL AND work_record IS NULL)
       OR (phase = 'creating' AND creation_generation IS NOT NULL AND work_record IS NULL)
       OR (phase = 'ready' AND creation_generation IS NOT NULL AND work_record IS NOT NULL))
) STRICT;
PRAGMA user_version = 2;
