//! 凭据密文与业务事实同事务提交。不同用途使用独立密钥和认证上下文。
// Unix 密钥环显式映射凭据错误，Windows 的 DPAPI 封装已完成映射。
#[cfg(unix)]
use super::Error;
use super::{space, Result};
use rusqlite::Connection;

#[derive(Clone, Copy)]
pub(in crate::metadata) enum Vault {
    Trackers,
    Cloud,
}

#[cfg(unix)]
fn key(db: &Connection, vault: Vault, create: bool) -> Result<ring::aead::LessSafeKey> {
    use ring::{
        aead,
        rand::{SecureRandom, SystemRandom},
    };
    // 测试在进程内持有独立密钥，仍经过相同的加解密与上下文校验。
    #[cfg(test)]
    if matches!(vault, Vault::Cloud) {
        static TEST_KEY: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
        let key = TEST_KEY.get_or_init(|| {
            let mut bytes = [0; 32];
            SystemRandom::new().fill(&mut bytes).unwrap();
            bytes
        });
        return Ok(aead::LessSafeKey::new(
            aead::UnboundKey::new(&aead::AES_256_GCM, key).unwrap(),
        ));
    }
    let (service, existing) = match vault {
        Vault::Trackers => (
            "opentdm-v2-bt-trackers",
            "SELECT EXISTS(SELECT 1 FROM bt_trackers)",
        ),
        Vault::Cloud => (
            "opentdm-v2-cloud",
            "SELECT EXISTS(SELECT 1 FROM cloud_accounts)",
        ),
    };
    let user: String = space(db)?.iter().map(|b| format!("{b:02x}")).collect();
    let entry = keyring::Entry::new(service, &user).map_err(|_| Error::CredentialUnavailable)?;
    let key = match entry.get_password() {
        Ok(hex) if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) => (0..32)
            .map(|i| {
                u8::from_str_radix(&hex[2 * i..2 * i + 2], 16)
                    .map_err(|_| Error::CredentialUnavailable)
            })
            .collect::<Result<Vec<_>>>()?,
        Err(keyring::Error::NoEntry)
            if create && !db.query_row(existing, [], |r| r.get::<_, bool>(0))? =>
        {
            let mut key = vec![0; 32];
            SystemRandom::new()
                .fill(&mut key)
                .map_err(|_| Error::CredentialUnavailable)?;
            let encoded: String = key.iter().map(|b| format!("{b:02x}")).collect();
            entry
                .set_password(&encoded)
                .map_err(|_| Error::CredentialUnavailable)?;
            key
        }
        _ => return Err(Error::CredentialUnavailable),
    };
    Ok(aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::AES_256_GCM, &key)
            .map_err(|_| Error::CredentialUnavailable)?,
    ))
}

impl Vault {
    pub(in crate::metadata) fn seal(
        self,
        db: &Connection,
        id: &str,
        plain: &[u8],
    ) -> Result<Vec<u8>> {
        #[cfg(unix)]
        {
            use ring::{
                aead,
                rand::{SecureRandom, SystemRandom},
            };
            let mut nonce = [0; 12];
            SystemRandom::new()
                .fill(&mut nonce)
                .map_err(|_| Error::CredentialUnavailable)?;
            let mut data = plain.to_vec();
            key(db, self, true)?
                .seal_in_place_append_tag(
                    aead::Nonce::assume_unique_for_key(nonce),
                    aead::Aad::from(id.as_bytes()),
                    &mut data,
                )
                .map_err(|_| Error::CredentialUnavailable)?;
            Ok([&nonce[..], &data].concat())
        }
        #[cfg(windows)]
        {
            let prefix: &[u8] = match self {
                // 保持 bt_trackers 既有 v5 密文格式兼容，cloud 使用独立用途域标签隔离。
                Self::Trackers => b"",
                Self::Cloud => b"opentdm-v2-cloud:",
            };
            super::protect(
                plain,
                &[prefix, space(db)?.as_slice(), id.as_bytes()].concat(),
                true,
            )
        }
    }

    pub(in crate::metadata) fn open(
        self,
        db: &Connection,
        id: &str,
        cipher: Vec<u8>,
    ) -> Result<Vec<u8>> {
        #[cfg(unix)]
        {
            use ring::aead;
            let (prefix, rest) = cipher
                .split_at_checked(12)
                .ok_or(Error::CredentialUnavailable)?;
            let mut data = rest.to_vec();
            let nonce = aead::Nonce::try_assume_unique_for_key(prefix)
                .map_err(|_| Error::CredentialUnavailable)?;
            let plain = key(db, self, false)?
                .open_in_place(nonce, aead::Aad::from(id.as_bytes()), &mut data)
                .map_err(|_| Error::CredentialUnavailable)?;
            Ok(plain.to_vec())
        }
        #[cfg(windows)]
        {
            let prefix: &[u8] = match self {
                Self::Trackers => b"",
                Self::Cloud => b"opentdm-v2-cloud:",
            };
            super::protect(
                &cipher,
                &[prefix, space(db)?.as_slice(), id.as_bytes()].concat(),
                false,
            )
        }
    }
}
