use super::{DatabaseInfo, Error, Result};
use crate::data_root::check_path;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::{fs::OpenOptions, path::Path, time::Duration};

pub(super) const SCHEMA: &str = include_str!("schema.sql");
pub(super) const UPGRADE_V2: &str = include_str!("schema-v2.sql");
pub(super) const UPGRADE_V3: &str = include_str!("schema-v3.sql");
const UPGRADE_V4: &str = include_str!("schema-v4.sql");
const UPGRADE_V5: &str = include_str!("schema-v5.sql");
const UPGRADE_V7: &str = include_str!("schema-v7.sql");
const UPGRADE_V6: &str = include_str!("schema-v6.sql");
const APPLICATION_ID: i64 = 1_330_922_546;
pub(super) const SCHEMA_VERSION: i64 = 9;
const UPGRADE_V9: &str = include_str!("schema-v9.sql");
pub(super) const UPGRADE_V8: &str = "CREATE TABLE external_player (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    executable TEXT NOT NULL CHECK(length(executable) BETWEEN 1 AND 32768)
) STRICT;
PRAGMA user_version=8;";

/// 已有库先以只读方式识别和核验，再开启写连接；任何未知文件都不得初始化成空库。
pub(super) fn open(root: &Path) -> Result<(Connection, DatabaseInfo)> {
    if rusqlite::version_number() < 3_051_003 {
        return Err(Error::SqliteVersion);
    }
    let path = root.join("metadata.sqlite3");
    for name in [
        "metadata.sqlite3",
        "metadata.sqlite3-wal",
        "metadata.sqlite3-shm",
        "metadata.sqlite3-journal",
    ] {
        check_path(&root.join(name))?;
    }
    // 主库缺失但日志仍在时可能是误删或不完整复制；创建空库会破坏恢复线索，必须保留现场。
    if !path.try_exists()? {
        for suffix in ["-wal", "-shm", "-journal"] {
            if root
                .join(format!("metadata.sqlite3{suffix}"))
                .try_exists()?
            {
                return Err(Error::UnknownDatabase);
            }
        }
    }
    // 独占创建只适用于不存在的文件；零字节或半初始化的已有文件保留并拒绝。
    let created = match OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(file) => {
            file.sync_all()?;
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(error) => return Err(error.into()),
    };
    if !created {
        let probe = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        validate(&probe)?;
        probe.close().map_err(|(_, error)| Error::from(error))?;
    }
    let mut connection = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(Duration::ZERO)?;
    connection.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;",
    )?;
    if created {
        // schema 和身份标记一起提交；中断不会把部分表误认为可用 V2 库。
        let transaction = connection.transaction()?;
        transaction.execute_batch(SCHEMA)?;
        transaction.execute_batch(UPGRADE_V2)?;
        transaction.execute_batch(UPGRADE_V3)?;
        transaction.execute_batch(UPGRADE_V4)?;
        transaction.execute_batch(UPGRADE_V5)?;
        transaction.execute_batch(UPGRADE_V6)?;
        transaction.execute_batch(UPGRADE_V7)?;
        transaction.execute_batch(UPGRADE_V8)?;
        transaction.execute_batch(UPGRADE_V9)?;
        transaction.commit()?;
    } else if let version @ 1..=8 =
        connection.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))?
    {
        // 已确认保留 V2 自身数据：先取得包含 WAL 的一致快照，成功后才开始版本专属事务。
        upgrade(&mut connection, root, version)?;
    }
    validate(&connection)?;
    // 单写者连接的寿命即应用会话，关闭或崩溃都会释放临时授权。
    connection.execute_batch(
        "CREATE TEMP TABLE cloud_grants(
            account TEXT NOT NULL, scope TEXT NOT NULL, PRIMARY KEY(account,scope)
        ) STRICT;",
    )?;
    let mode: String = connection.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
    connection.execute_batch("PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON; PRAGMA wal_autocheckpoint=1000; PRAGMA journal_size_limit=8388608; PRAGMA cache_size=-2048;")?;
    let info = DatabaseInfo {
        sqlite_version: rusqlite::version().into(),
        sqlite_source_id: connection
            .query_row("SELECT sqlite_source_id()", [], |row| row.get(0))?,
        schema_version: SCHEMA_VERSION,
        journal_mode: mode,
        synchronous: connection.query_row("PRAGMA synchronous", [], |row| row.get(0))?,
        foreign_keys: connection.query_row("PRAGMA foreign_keys", [], |row| row.get(0))?,
    };
    if info.journal_mode != "wal" || info.synchronous != 2 || info.foreign_keys != 1 {
        return Err(Error::Configuration);
    }
    Ok((connection, info))
}

/// 已知 V2 自身版本的保留升级：备份必须先成功，DDL 和版本号同事务失败回滚。
#[cfg(test)]
pub(super) fn upgrade_v1(connection: &mut Connection, root: &Path) -> Result<()> {
    upgrade(connection, root, 1)
}

/// 从已识别的 V2 schema 逐级升级，保留旧表与既有记录。
pub(super) fn upgrade(connection: &mut Connection, root: &Path, version: i64) -> Result<()> {
    let backup_name = format!(
        "backup-schema-{version}-{}.sqlite3",
        uuid::Uuid::new_v4().simple()
    );
    backup(connection, &root.join(backup_name))?;
    // SQLite 重建父表时禁用级联删除，提交前在同一事务核验外键。失败后连接随启动退出。
    connection.execute_batch("PRAGMA foreign_keys=OFF;")?;
    let transaction = connection.transaction()?;
    if version == 1 {
        transaction.execute_batch(UPGRADE_V2)?;
    }
    if version < 3 {
        transaction.execute_batch(UPGRADE_V3)?;
    }
    if version < 4 {
        transaction.execute_batch(UPGRADE_V4)?;
    }
    if version < 5 {
        transaction.execute_batch(UPGRADE_V5)?;
    }
    if version < 6 {
        transaction.execute_batch(UPGRADE_V6)?;
    }
    if version < 7 {
        transaction.execute_batch(UPGRADE_V7)?;
    }
    if version < 8 {
        transaction.execute_batch(UPGRADE_V8)?;
    }
    transaction.execute_batch(UPGRADE_V9)?;
    if transaction
        .prepare("PRAGMA foreign_key_check")?
        .exists([])?
    {
        return Err(Error::CorruptDatabase);
    }
    transaction.commit()?;
    connection.execute_batch("PRAGMA foreign_keys=ON;")?;
    Ok(())
}

/// 仅识别已知 schema 版本，先完整核对结构与数据，再决定是否执行已定义的升级。
pub(super) fn validate(connection: &Connection) -> Result<()> {
    connection.execute_batch("PRAGMA trusted_schema=OFF;")?;
    let identity: i64 = connection.query_row("PRAGMA application_id", [], |row| row.get(0))?;
    if identity != APPLICATION_ID {
        return Err(Error::UnknownDatabase);
    }
    let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if !(1..=SCHEMA_VERSION).contains(&version) {
        return Err(Error::UnsupportedVersion);
    }
    // 对照本版本的完整 schema，防止只有版本号正确却缺表、丢约束或带陌生触发器。
    let reference = Connection::open_in_memory()?;
    reference.execute_batch(SCHEMA)?;
    if version >= 2 {
        reference.execute_batch(UPGRADE_V2)?;
    }
    if version >= 3 {
        reference.execute_batch(UPGRADE_V3)?;
    }
    if version >= 4 {
        reference.execute_batch(UPGRADE_V4)?;
    }
    if version >= 5 {
        reference.execute_batch(UPGRADE_V5)?;
    }
    if version >= 6 {
        reference.execute_batch(UPGRADE_V6)?;
    }
    if version >= 7 {
        reference.execute_batch(UPGRADE_V7)?;
    }
    if version >= 8 {
        reference.execute_batch(UPGRADE_V8)?;
    }
    if version >= 9 {
        reference.execute_batch(UPGRADE_V9)?;
    }
    if schema_rows(connection)? != schema_rows(&reference)? {
        return Err(Error::CorruptDatabase);
    }
    let marker: Option<String> = connection
        .query_row(
            "SELECT format FROM metadata WHERE singleton=1 AND length(space_id)=16",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if marker.as_deref() != Some("opentdm-rust-v2") {
        return Err(Error::UnknownDatabase);
    }
    let integrity: String = connection.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    if integrity != "ok" {
        return Err(Error::CorruptDatabase);
    }
    // 外键检查采用游标只取第一条失败记录，不将所有历史回执加载到内存。
    let mut foreign_keys = connection.prepare("PRAGMA foreign_key_check")?;
    if foreign_keys.query([])?.next()?.is_some() {
        return Err(Error::CorruptDatabase);
    }
    Ok(())
}

/// schema 对象数量固定且很小，超出上界直接拒绝，不接受恶意无限结构枚举。
fn schema_rows(connection: &Connection) -> Result<Vec<(String, String, String)>> {
    let mut statement = connection.prepare("SELECT type,name,coalesce(sql,'') FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%' ORDER BY type,name LIMIT 64")?;
    let rows = statement.query_map([], |row| {
        let sql: String = row.get(2)?;
        // 归一化行尾，避免 Windows CRLF 与 Linux LF 构建产物互相误判为损坏库。
        Ok((row.get(0)?, row.get(1)?, sql.replace("\r\n", "\n")))
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// 为将来 schema 升级提供一致元数据快照；目标必须是独占新文件，失败不修改源库。
/// 不复制工作内容，也不能替代文件层的完整备份协议。
pub(super) fn backup(connection: &Connection, destination: &Path) -> Result<()> {
    check_path(destination)?;
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;
    file.sync_all()?;
    let mut target = Connection::open_with_flags(destination, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    target.busy_timeout(Duration::ZERO)?;
    target.execute_batch("PRAGMA synchronous=FULL;")?;
    // Backup API 从同一连接取得包含已提交 WAL 的快照，不分开复制 db/wal/shm。
    let backup = rusqlite::backup::Backup::new(connection, &mut target)?;
    loop {
        // 外部占用应明确失败，不能让默认无限重试阻塞唯一写者和正常退出。
        match backup.step(128)? {
            rusqlite::backup::StepResult::Done => break,
            rusqlite::backup::StepResult::More => continue,
            _ => return Err(Error::Busy),
        }
    }
    drop(backup);
    validate(&target)?;
    target.close().map_err(|(_, error)| Error::from(error))?;
    file.sync_all()?;
    Ok(())
}
