-- 每个任务内文件只保留最近一次播放。普通任务的序号为 -1。
CREATE TABLE playback_history (
    task_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL CHECK(ordinal BETWEEN -1 AND 99999),
    source BLOB NOT NULL CHECK(length(source)=32),
    object_key TEXT NOT NULL,
    position_ms INTEGER NOT NULL CHECK(position_ms BETWEEN 0 AND 9007199254740991),
    played_at INTEGER NOT NULL,
    PRIMARY KEY(task_id,ordinal)
) STRICT;
CREATE TRIGGER clear_standard_history AFTER DELETE ON tasks BEGIN
    DELETE FROM playback_history WHERE task_id=OLD.id AND ordinal=-1;
END;
CREATE TRIGGER clear_torrent_history AFTER DELETE ON bt_tasks BEGIN
    DELETE FROM playback_history WHERE task_id=OLD.id AND ordinal>=0;
END;
CREATE VIEW playable_files AS
    SELECT t.id task_id, -1 ordinal, t.source_identity source, t.work_identity object_key,
           r.final_name name, t.generation generation
    FROM tasks t JOIN task_runtime r ON t.id=r.task_id
    WHERE t.state!='removing' AND t.work_identity IS NOT NULL
    UNION ALL
    SELECT t.id, f.ordinal, t.source_identity, f.path, f.path, t.generation
    FROM bt_tasks t JOIN bt_files f ON t.id=f.task_id
    WHERE t.state!='removing' AND f.selected=1;
PRAGMA user_version=9;
