//! FTP 账号口令按任务保存：Linux 存 Secret Service，Windows 存 DPAPI 密文文件；数据库和 source_locator 永不含它们。
use super::{space, Error, MetadataClient, Pending, Result};
use crate::metadata::types::valid_id;
use rusqlite::Connection;

const MAX_FIELD: usize = 1024;

/// 账号与口令均不得为空或含控制字符；分隔符 NUL 因此不会出现在字段内。
fn valid(user: &str, secret: &str) -> bool {
    [user, secret]
        .iter()
        .all(|text| text.len() <= MAX_FIELD && !text.chars().any(char::is_control))
        && !user.is_empty()
}
fn encode(user: &str, secret: &str) -> Vec<u8> {
    format!("{user}\0{secret}").into_bytes()
}
fn decode(bytes: Vec<u8>) -> Result<(String, String)> {
    let text = String::from_utf8(bytes).map_err(|_| Error::CredentialUnavailable)?;
    text.split_once('\0')
        .map(|(user, secret)| (user.to_owned(), secret.to_owned()))
        .ok_or(Error::CredentialUnavailable)
}

#[cfg(unix)]
fn entry(conn: &Connection, task_id: &str) -> Result<keyring::Entry> {
    let prefix: String = space(conn)?
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    keyring::Entry::new("opentdm-v2-ftp", &format!("{prefix}-{task_id}"))
        .map_err(|_| Error::CredentialUnavailable)
}
#[cfg(unix)]
fn store(conn: &Connection, _root: &std::path::Path, id: &str, bytes: &[u8]) -> Result<()> {
    let text = std::str::from_utf8(bytes).map_err(|_| Error::CredentialUnavailable)?;
    entry(conn, id)?
        .set_password(text)
        .map_err(|_| Error::CredentialUnavailable)
}
#[cfg(unix)]
fn load(conn: &Connection, _root: &std::path::Path, id: &str) -> Result<Option<Vec<u8>>> {
    match entry(conn, id)?.get_password() {
        Ok(text) => Ok(Some(text.into_bytes())),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(_) => Err(Error::CredentialUnavailable),
    }
}
#[cfg(unix)]
pub(in crate::metadata) fn erase(
    conn: &Connection,
    _root: &std::path::Path,
    id: &str,
) -> Result<()> {
    match entry(conn, id)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => Err(Error::CredentialUnavailable),
    }
}

#[cfg(windows)]
fn file(root: &std::path::Path, id: &str) -> Result<std::path::PathBuf> {
    let path = root.join(format!("ftp-{id}.dpapi"));
    crate::data_root::check_path(&path)?;
    Ok(path)
}
#[cfg(windows)]
fn store(conn: &Connection, root: &std::path::Path, id: &str, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let cipher = super::protect(bytes, &space(conn)?, true)?;
    let path = file(root, id)?;
    let temp = root.join(format!("ftp-{}.tmp", uuid::Uuid::new_v4().simple()));
    let mut handle = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temp)?;
    let result = (|| {
        handle.write_all(&cipher)?;
        handle.sync_all()?;
        drop(handle);
        std::fs::rename(&temp, &path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    Ok(result?)
}
#[cfg(windows)]
fn load(conn: &Connection, root: &std::path::Path, id: &str) -> Result<Option<Vec<u8>>> {
    use std::io::Read;
    let handle = match std::fs::File::open(file(root, id)?) {
        Ok(handle) => handle,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut data = Vec::new();
    handle.take(super::MAX_CIPHER + 1).read_to_end(&mut data)?;
    if data.is_empty() || data.len() as u64 > super::MAX_CIPHER {
        return Err(Error::CredentialUnavailable);
    }
    Ok(Some(super::protect(&data, &space(conn)?, false)?))
}
#[cfg(windows)]
pub(in crate::metadata) fn erase(
    _conn: &Connection,
    root: &std::path::Path,
    id: &str,
) -> Result<()> {
    match std::fs::remove_file(file(root, id)?) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => Ok(other?),
    }
}

impl MetadataClient {
    /// 仅处理已经持久登记、且没有被任何任务接收的凭据。钱包离线时保留标记供重试。
    pub(crate) fn reap_unused_ftp_logins(&self) -> Result<Pending<()>> {
        self.enqueue(|db,root| {
            let ids = db.prepare("SELECT f.task_id FROM ftp_logins f LEFT JOIN tasks t ON t.id=f.task_id WHERE t.id IS NULL")?.query_map([],|r| r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            for id in ids {
                if !valid_id(&id) { return Err(Error::CorruptDatabase); }
                erase(db,root,&id)?;
                db.execute("DELETE FROM ftp_logins WHERE task_id=?1",[id])?;
            }
            Ok(())
        })
    }
    /// 保存或替换某任务的 FTP 账号；失败不落盘明文，也不退回匿名访问。
    pub(crate) fn save_ftp_login(
        &self,
        task_id: String,
        user: String,
        secret: String,
    ) -> Result<Pending<()>> {
        if !valid_id(&task_id) || !valid(&user, &secret) {
            return Err(Error::InvalidInput);
        }
        self.enqueue(move |conn, root| {
            // 先登记清理责任；替换同任务账号时保持幂等，不触发主键冲突。
            conn.execute(
                "INSERT INTO ftp_logins(task_id) VALUES(?1) ON CONFLICT(task_id) DO NOTHING",
                [&task_id],
            )?;
            store(conn, root, &task_id, &encode(&user, &secret))
        })
    }
    /// 未保存返回 None（匿名或公开来源）；读取失败是 CredentialUnavailable，绝不当作匿名。
    pub(crate) fn ftp_login(&self, task_id: String) -> Result<Pending<Option<(String, String)>>> {
        if !valid_id(&task_id) {
            return Err(Error::InvalidInput);
        }
        self.enqueue(move |conn, root| {
            if !conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM ftp_logins WHERE task_id=?1)",
                [&task_id],
                |r| r.get::<_, bool>(0),
            )? {
                return Ok(None);
            }
            load(conn, root, &task_id)?.map(decode).transpose()
        })
    }
}
