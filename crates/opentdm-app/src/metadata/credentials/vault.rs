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

#[cfg(windows)]
const CLOUD_HEADER: &[u8] = b"OTDM-CLOUD\x01";

impl Vault {
    /// 账号和任务定位共用网盘域。旧版 tracker 原样使用空间与任务 ID。
    #[cfg(windows)]
    fn entropy(self, space: &[u8; 16], id: &str) -> Vec<u8> {
        let domain: &[u8] = match self {
            Self::Trackers => b"",
            Self::Cloud => b"opentdm-v2-cloud:",
        };
        [domain, space.as_slice(), id.as_bytes()].concat()
    }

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
            let cipher = super::protect(plain, &self.entropy(&space(db)?, id), true)?;
            Ok(match self {
                Self::Cloud => [CLOUD_HEADER, cipher.as_slice()].concat(),
                Self::Trackers => cipher,
            })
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
            let space = space(db)?;
            let entropy = self.entropy(&space, id);
            if matches!(self, Self::Trackers) {
                return super::protect(&cipher, &entropy, false);
            }
            if let Some(blob) = cipher.strip_prefix(CLOUD_HEADER) {
                return super::protect(blob, &entropy, false);
            }
            // 两版无标记 V2 密文分别使用独立域和原始熵。仅允许网盘业务上下文回读旧格式。
            let result = super::protect(&cipher, &entropy, false);
            if result.is_ok() || !(id.starts_with("cloud:") || id.contains(":cloud-v1:")) {
                return result;
            }
            super::protect(&cipher, &Self::Trackers.entropy(&space, id), false)
        }
    }
}

#[cfg(all(test, windows))]
#[test]
fn cloud_dpapi_reads_both_legacy_formats_and_rejects_wrong_context() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE metadata(singleton INTEGER, space_id BLOB);
         INSERT INTO metadata VALUES(1, randomblob(16));",
    )
    .unwrap();
    let space = space(&db).unwrap();
    for id in ["cloud:uc:account", "task:cloud-v1:uc:group:smart"] {
        for domain in [b"".as_slice(), b"opentdm-v2-cloud:"] {
            let entropy = [domain, &space, id.as_bytes()].concat();
            let legacy = super::protect(b"value", &entropy, true).unwrap();
            assert_eq!(Vault::Cloud.open(&db, id, legacy.clone()).unwrap(), b"value");
            assert!(Vault::Cloud.open(&db, "cloud:uc:other", legacy).is_err());
        }
        let cipher = Vault::Cloud.seal(&db, id, b"value").unwrap();
        assert!(cipher.starts_with(CLOUD_HEADER));
        assert!(Vault::Trackers.open(&db, id, cipher.clone()).is_err());
        assert_eq!(Vault::Cloud.open(&db, id, cipher).unwrap(), b"value");
    }
}
