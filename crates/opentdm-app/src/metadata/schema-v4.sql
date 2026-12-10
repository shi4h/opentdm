-- v3 没有 BT 子对象身份证明。升级保留任务，缺少证明时保留磁盘上的内容。
CREATE TABLE bt_ownership (
    task_id TEXT PRIMARY KEY REFERENCES bt_tasks(id) ON DELETE CASCADE,
    manifest TEXT NOT NULL
) STRICT;
CREATE TABLE bt_deletion_receipts (
    key TEXT PRIMARY KEY NOT NULL,
    fingerprint BLOB NOT NULL CHECK(length(fingerprint)=32),
    task_id TEXT NOT NULL UNIQUE
) STRICT;
CREATE TABLE hls_segments (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
    lengths TEXT NOT NULL
) STRICT;
CREATE TABLE ftp_logins (task_id TEXT PRIMARY KEY NOT NULL CHECK(length(task_id) BETWEEN 1 AND 128 AND task_id NOT GLOB '*[^a-zA-Z0-9_-]*')) STRICT;
-- 旧版本没有匿名标记，既有 FTP 任务删除时须保守地检查凭据。
INSERT INTO ftp_logins SELECT id FROM tasks WHERE lower(source_locator) GLOB 'ftp://*' OR lower(source_locator) GLOB 'ftps://*' OR lower(source_locator) GLOB 'ftpes://*';
PRAGMA user_version=4;
