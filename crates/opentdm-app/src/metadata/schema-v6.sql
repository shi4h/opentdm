-- 账号键由服务名与服务端账号 ID 计算。凭据使用平台保护，短期授权属于当前进程。
CREATE TABLE cloud_accounts (
    id TEXT PRIMARY KEY CHECK(length(id)=64),
    provider TEXT NOT NULL CHECK(provider IN ('quark','uc','aliyun','xunlei')),
    name TEXT NOT NULL CHECK(length(name) BETWEEN 1 AND 128),
    cipher BLOB NOT NULL CHECK(length(cipher) BETWEEN 1 AND 131072),
    is_default INTEGER NOT NULL CHECK(is_default IN (0,1)),
    expired INTEGER NOT NULL DEFAULT 0 CHECK(expired IN (0,1)),
    policy TEXT NOT NULL DEFAULT 'ask' CHECK(policy IN ('ask','always','direct'))
) STRICT;
CREATE UNIQUE INDEX cloud_default ON cloud_accounts(provider) WHERE is_default=1;

-- 移除登录后仍按原账号恢复。任务删除时只撤销绑定，副本另行追踪。
CREATE TABLE cloud_bindings (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
    account TEXT NOT NULL CHECK(length(account)=64),
    submission TEXT NOT NULL CHECK(length(submission) BETWEEN 1 AND 128),
    needs_consent INTEGER NOT NULL DEFAULT 0 CHECK(needs_consent IN (0,1))
) STRICT;
CREATE TABLE cloud_copies (
    id TEXT PRIMARY KEY CHECK(length(id)=32),
    task_id TEXT NOT NULL CHECK(length(task_id) BETWEEN 1 AND 128),
    provider TEXT NOT NULL CHECK(provider IN ('quark','uc','aliyun','xunlei')),
    account TEXT NOT NULL CHECK(length(account)=64),
    directory TEXT NOT NULL CHECK(length(directory) BETWEEN 1 AND 256),
    version BLOB NOT NULL CHECK(length(version)=32),
    bytes INTEGER NOT NULL CHECK(bytes BETWEEN 0 AND 9007199254740991),
    object_id TEXT CHECK(length(object_id) BETWEEN 1 AND 512),
    released INTEGER NOT NULL DEFAULT 0 CHECK(released IN (0,1)),
    retained INTEGER NOT NULL DEFAULT 0 CHECK(retained IN (0,1)),
    authorized INTEGER NOT NULL DEFAULT 1 CHECK(authorized IN (0,1)),
    status TEXT NOT NULL DEFAULT 'intent' CHECK(status IN ('intent','owned','failed','review')),
    retry_at INTEGER NOT NULL DEFAULT 0,
    CHECK(status <> 'owned' OR object_id IS NOT NULL)
) STRICT;
CREATE UNIQUE INDEX cloud_in_use ON cloud_copies(task_id) WHERE released=0;
CREATE INDEX cloud_by_task ON cloud_copies(task_id);
CREATE INDEX cloud_retry ON cloud_copies(retry_at);
-- 用户选择保留的副本仍可用于续传，释放时只结束本地追踪。
CREATE TRIGGER cloud_retained AFTER UPDATE OF released ON cloud_copies WHEN NEW.released AND NEW.retained
BEGIN DELETE FROM cloud_copies WHERE id=NEW.id; END;
-- 发布与删除的同一事务内解除占用，异常退出后仍能找到原副本。
CREATE TRIGGER cloud_publish AFTER UPDATE OF state ON tasks WHEN NEW.state='completed'
BEGIN UPDATE cloud_copies SET released=1 WHERE task_id=NEW.id; END;
CREATE TRIGGER cloud_delete AFTER DELETE ON tasks
BEGIN UPDATE cloud_copies SET released=1 WHERE task_id=OLD.id; END;
PRAGMA user_version=6;
