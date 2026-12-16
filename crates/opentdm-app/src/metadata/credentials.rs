//! 当前用户的 HF 凭据。Windows 独立文件只存 DPAPI 密文，稳定熵取自 V2 数据库；Linux 令牌存 Secret Service，macOS 存钥匙串，文件仅存占位标记。
use super::{Error, MetadataClient, Pending, Result};
use rusqlite::Connection;
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::Path,
};
#[cfg(windows)]
use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};

const NAME: &str = "hf-token-v2.dpapi";
pub(super) mod ftp;
pub(super) mod vault;
const MAX_CIPHER: u64 = 16 * 1024;
/// 校验头值前拒绝空白、控制字符和异常长度，错误不引用输入。
fn valid(token: &str) -> bool {
    (8..=2048).contains(&token.len())
        && token.starts_with("hf_")
        && token.bytes().all(|b| b.is_ascii_graphic())
}
/// 使用固定数据空间标识作为附加熵；目录移动仍可解密，另一空间不能借用密文。
fn space(conn: &Connection) -> Result<[u8; 16]> {
    Ok(conn.query_row(
        "SELECT space_id FROM metadata WHERE singleton=1",
        [],
        |row| row.get(0),
    )?)
}
/// DPAPI 在当前用户上下文运行，输入和熵在同步调用期间有效，系统返回的内存用 LocalFree 释放。
#[cfg(windows)]
fn protect(input: &[u8], space: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    use std::ptr;
    let blob = |bytes: &[u8]| CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    let flags = CRYPTPROTECT_UI_FORBIDDEN;
    // 两个接口均只读输入，不申请整机保护或弹出系统交互框。
    let ok = unsafe {
        if encrypt {
            CryptProtectData(
                &blob(input),
                ptr::null(),
                &blob(space),
                ptr::null(),
                ptr::null(),
                flags,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &blob(input),
                ptr::null_mut(),
                &blob(space),
                ptr::null(),
                ptr::null(),
                flags,
                &mut out,
            )
        }
    };
    if ok == 0 {
        return Err(Error::CredentialUnavailable);
    }
    if out.cbData == 0 || out.pbData.is_null() {
        unsafe {
            LocalFree(out.pbData.cast());
        }
        return Err(Error::CredentialUnavailable);
    }
    // 先复制输出再释放系统缓冲，失败只返回固定类别。
    let result = unsafe {
        let result = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData.cast());
        result
    };
    Ok(result)
}
/// Unix 密文文件只存占位标记，令牌本体保存在系统密钥环（以数据空间标识区分）。
#[cfg(target_os = "macos")]
const MARKER: &[u8] = b"keychain:v1";
#[cfg(target_os = "linux")]
const MARKER: &[u8] = b"secret-service:v1";
/// 服务不可用、被锁定或条目缺失均归为凭据不可用，绝不落盘明文，也不退回匿名访问。
#[cfg(unix)]
fn entry(space: &[u8; 16]) -> Result<keyring::Entry> {
    let user: String = space.iter().map(|byte| format!("{byte:02x}")).collect();
    keyring::Entry::new("opentdm-v2-hf-token", &user).map_err(|_| Error::CredentialUnavailable)
}
#[cfg(unix)]
fn protect(input: &[u8], space: &[u8; 16], encrypt: bool) -> Result<Vec<u8>> {
    let entry = entry(space)?;
    if encrypt {
        let token = std::str::from_utf8(input).map_err(|_| Error::CredentialUnavailable)?;
        entry
            .set_password(token)
            .map_err(|_| Error::CredentialUnavailable)?;
        Ok(MARKER.to_vec())
    } else if input == MARKER {
        entry
            .get_password()
            .map(String::into_bytes)
            .map_err(|_| Error::CredentialUnavailable)
    } else {
        Err(Error::CredentialUnavailable)
    }
}
/// 清除时同步删除系统密钥环条目；条目本就不存在视为成功。
#[cfg(unix)]
fn forget(conn: &Connection) -> Result<()> {
    match entry(&space(conn)?)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => Err(Error::CredentialUnavailable),
    }
}
#[cfg(windows)]
fn forget(_conn: &Connection) -> Result<()> {
    Ok(())
}
/// 只将文件缺失解释为未配置；密文损坏、空间不符及读取错误均不能退回匿名访问。
fn read(conn: &Connection, root: &Path) -> Result<Option<String>> {
    let path = root.join(NAME);
    crate::data_root::check_path(&path)?;
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    // 有界读取避免巨大异常文件占用专用线程；解密后仍要验证格式。
    let mut data = Vec::new();
    file.take(MAX_CIPHER + 1).read_to_end(&mut data)?;
    if data.is_empty() || data.len() as u64 > MAX_CIPHER {
        return Err(Error::CredentialUnavailable);
    }
    let token = String::from_utf8(protect(&data, &space(conn)?, false)?)
        .map_err(|_| Error::CredentialUnavailable)?;
    if !valid(&token) {
        return Err(Error::CredentialUnavailable);
    }
    Ok(Some(token))
}
impl MetadataClient {
    /// 凭据仅交给同一应用的 HF 请求层，公共状态接口不返回明文。
    pub(crate) fn hf_token(&self) -> Result<Pending<Option<String>>> {
        self.enqueue(|conn, root| read(conn, root))
    }
    /// 状态只证明本机可以读取，网络访问权由实际模型请求判断。
    pub fn hf_token_status(&self) -> Result<Pending<bool>> {
        self.enqueue(|conn, root| Ok(read(conn, root)?.is_some()))
    }
    /// 单写者串行保存或替换小型密文；临时文件同步后原子替换，失败保留原凭据。
    pub fn save_hf_token(&self, token: String) -> Result<Pending<()>> {
        if !valid(&token) {
            return Err(Error::InvalidInput);
        }
        self.enqueue(move |conn, root| {
            let cipher = protect(token.as_bytes(), &space(conn)?, true)?;
            let path = root.join(NAME);
            crate::data_root::check_path(&path)?;
            let temp = root.join(format!("hf-{}.tmp", uuid::Uuid::new_v4().simple()));
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&temp)?;
            // 只清理本次独占创建的临时文件；替换成功前原密文始终可读。
            let result = (|| {
                file.write_all(&cipher)?;
                file.sync_all()?;
                drop(file);
                fs::rename(&temp, path)
            })();
            if result.is_err() {
                let _ = fs::remove_file(temp);
            }
            Ok(result?)
        })
    }
    /// 清除仅作用于 V2 固定文件，重复清除成功，凭据变更不调度任何任务。
    pub fn clear_hf_token(&self) -> Result<Pending<()>> {
        self.enqueue(|conn, root| {
            let path = root.join(NAME);
            crate::data_root::check_path(&path)?;
            match fs::remove_file(path) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                other => other?,
            }
            forget(conn)
        })
    }
}
