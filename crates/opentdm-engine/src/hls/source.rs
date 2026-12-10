//! HLS 可信来源：清单、密钥与每段真实探测出的大小；密钥只在内存，入库只有清单地址。
use super::{
    plan::HlsPlan,
    playlist::{self, KeyRef, Parsed, Piece},
    Segment,
};
use crate::http::{
    ByteRange, CancellationToken, Error, Failure, HttpEngine, Result, Stage, INITIAL_RANGES,
    MAX_BYTES,
};
use aes::Aes128;
use cbc::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
use futures_util::{stream, StreamExt};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, sync::Arc};

const MAX_PLAYLIST: usize = 8 * 1024 * 1024;
const PROBE_CONCURRENCY: usize = 16;

pub type Keys = Arc<HashMap<String, [u8; 16]>>;

#[derive(Clone)]
pub struct Source {
    locator: String,
    filename: String,
    fragmented: bool,
    segments: Arc<Vec<Segment>>,
    keys: Keys,
    size: u64,
}
impl std::fmt::Debug for Source {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Source")
            .field("size", &self.size)
            .field("segments", &self.segments.len())
            .finish()
    }
}

/// 是否按 HLS 处理：只看地址路径是否以 .m3u8／.m3u 结尾，不联网。
pub fn is_hls(raw: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(raw.trim()) else {
        return false;
    };
    let path = url.path().to_ascii_lowercase();
    matches!(url.scheme(), "http" | "https") && (path.ends_with(".m3u8") || path.ends_with(".m3u"))
}

fn invalid() -> Error {
    Error::new(Stage::Input, Failure::InvalidMetadata)
}

/// 取到最终媒体清单：主清单最多跟一层，选带宽最高的变体。
async fn media(
    engine: &HttpEngine,
    raw: &str,
    cancel: &CancellationToken,
) -> Result<(Vec<Piece>, bool, String)> {
    let mut address = raw.to_owned();
    for depth in 0..2 {
        let (bytes, final_url) = engine.fetch_bytes(&address, MAX_PLAYLIST, cancel).await?;
        match playlist::parse(&bytes, &final_url)? {
            Parsed::Media { pieces, fragmented } => return Ok((pieces, fragmented, final_url)),
            Parsed::Variants(urls) if depth == 0 => {
                address = urls.into_iter().next().ok_or_else(invalid)?;
            }
            Parsed::Variants(_) => return Err(invalid()),
        }
    }
    Err(invalid())
}

async fn fetch_key(engine: &HttpEngine, url: &str, cancel: &CancellationToken) -> Result<[u8; 16]> {
    let (bytes, _) = engine.fetch_bytes(url, 64, cancel).await?;
    bytes.try_into().map_err(|_| invalid())
}

/// 取最后两个密文块解出填充长度，得到明文大小；要求服务端支持区间。
async fn plain_length(
    engine: &HttpEngine,
    piece: &Piece,
    key: &KeyRef,
    secret: &[u8; 16],
    cipher_len: u64,
    version: Option<[u8; 32]>,
    cancel: &CancellationToken,
) -> Result<u64> {
    let tail = cipher_len.min(32);
    let range = ByteRange {
        start: cipher_len - tail,
        end: cipher_len,
    };
    let mut body = engine.open_fetch(&piece.url, Some(range), cancel).await?;
    if version.is_some() && body.version() != version {
        return Err(Error::new(Stage::Headers, Failure::SourceChanged));
    }
    let mut data = Vec::with_capacity(tail as usize);
    let mut chunk = [0u8; 64];
    loop {
        let count = body.read(&mut chunk, cancel).await?;
        if count == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..count]);
        if data.len() as u64 > tail {
            return Err(Error::new(Stage::Body, Failure::ExcessBody));
        }
    }
    if data.len() as u64 != tail {
        return Err(Error::new(Stage::Body, Failure::ShortRead));
    }
    let (previous, last) = if tail == 32 {
        (<[u8; 16]>::try_from(&data[..16]).unwrap(), &data[16..])
    } else {
        (key.iv, &data[..])
    };
    let mut block = [0u8; 16];
    block.copy_from_slice(last);
    let plain = cbc::Decryptor::<Aes128>::new(secret.into(), &previous.into())
        .decrypt_padded_mut::<Pkcs7>(&mut block)
        .map_err(|_| Error::new(Stage::Body, Failure::Framing))?
        .len() as u64;
    Ok(cipher_len - 16 + plain)
}

impl Source {
    /// 新提交：取清单、密钥并逐段探测大小；加密分段需要区间能力。
    pub async fn probe(engine: &HttpEngine, raw: &str, cancel: &CancellationToken) -> Result<Self> {
        let locator = crate::http::normalize_locator(raw)?;
        let (pieces, fragmented, final_url) = media(engine, &locator, cancel).await?;
        let mut keys = HashMap::new();
        for piece in &pieces {
            if let Some(key) = &piece.key {
                if !keys.contains_key(&key.url) {
                    keys.insert(key.url.clone(), fetch_key(engine, &key.url, cancel).await?);
                }
            }
        }
        let keys = Arc::new(keys);
        let measured: Vec<Result<_>> = stream::iter(pieces.iter().cloned())
            .map(|piece| {
                let keys = keys.clone();
                async move {
                    let (size, ranged, version) = engine.probe_size(&piece.url, cancel).await?;
                    let Some(key) = &piece.key else {
                        return Ok((size, size, version));
                    };
                    if size == 0 || size % 16 != 0 {
                        return Err(invalid());
                    }
                    if !ranged {
                        return Err(Error::new(Stage::Headers, Failure::Unsupported));
                    }
                    let secret = keys.get(&key.url).ok_or_else(invalid)?;
                    let plain =
                        plain_length(engine, &piece, key, secret, size, version, cancel).await?;
                    Ok((size, plain, version))
                }
            })
            .buffered(PROBE_CONCURRENCY)
            .collect()
            .await;
        let mut segments = Vec::with_capacity(pieces.len());
        let mut start = 0u64;
        for (piece, found) in pieces.into_iter().zip(measured) {
            let (cipher_len, plain_len, version) = found?;
            if plain_len == 0 {
                return Err(invalid());
            }
            segments.push(Segment {
                url: piece.url,
                key: piece.key,
                version,
                cipher_len,
                plain_len,
                start,
            });
            start = start
                .checked_add(plain_len)
                .filter(|total| *total <= MAX_BYTES)
                .ok_or_else(invalid)?;
        }
        let filename = filename(&final_url, fragmented);
        Ok(Self {
            locator,
            filename,
            fragmented,
            segments: Arc::new(segments),
            keys,
            size: start,
        })
    }
    pub fn locator(&self) -> &str {
        &self.locator
    }
    pub fn size(&self) -> u64 {
        self.size
    }
    pub fn suggested_filename(&self) -> &str {
        &self.filename
    }
    pub fn segment_count(&self) -> usize {
        self.segments.len()
    }
    pub fn can_resume(&self) -> bool {
        self.segments
            .iter()
            .all(|segment| segment.version.is_some())
    }
    pub fn segment_lengths(&self) -> Vec<u64> {
        self.segments.iter().map(|s| s.plain_len).collect()
    }
    /// 顺序、实际资源版本及解密参数均参与比较。数据库仅保存摘要。
    pub fn identity_digest(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update((self.locator.len() as u64).to_le_bytes());
        hash.update(self.locator.as_bytes());
        hash.update([u8::from(self.fragmented)]);
        for segment in self.segments.iter() {
            hash.update((segment.url.len() as u64).to_le_bytes());
            hash.update(segment.url.as_bytes());
            hash.update([u8::from(segment.version.is_some())]);
            if let Some(version) = segment.version {
                hash.update(version);
            }
            hash.update(segment.cipher_len.to_le_bytes());
            hash.update(segment.plain_len.to_le_bytes());
            match &segment.key {
                None => hash.update([0]),
                Some(key) => {
                    hash.update([1]);
                    hash.update(key.iv);
                    hash.update(self.keys[&key.url]);
                }
            }
        }
        hash.finalize().into()
    }
    /// Schema 3 did not record segment validators. This digest can recognize the
    /// previous layout only to discard all old prefixes and start a new generation.
    pub fn legacy_layout_digest(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update((self.locator.len() as u64).to_le_bytes());
        hash.update(self.locator.as_bytes());
        hash.update([u8::from(self.fragmented)]);
        for segment in self.segments.iter() {
            hash.update(segment.cipher_len.to_le_bytes());
            hash.update(segment.plain_len.to_le_bytes());
            match &segment.key {
                Some(key) => {
                    hash.update([1]);
                    hash.update(key.iv);
                }
                None => hash.update([0]),
            }
        }
        hash.finalize().into()
    }
    /// 在分段边界上切出至多 16 个区间，与并发数无关。
    pub fn ranges(&self) -> Vec<ByteRange> {
        if !self.can_resume() {
            return vec![ByteRange {
                start: 0,
                end: self.size,
            }];
        }
        let count = (self.segments.len() as u64).min(INITIAL_RANGES);
        let mut starts = vec![0u64];
        for index in 1..count {
            let target = self.size / count * index;
            let at = self
                .segments
                .partition_point(|segment| segment.start < target);
            if let Some(segment) = self.segments.get(at) {
                if segment.start > *starts.last().unwrap() {
                    starts.push(segment.start);
                }
            }
        }
        starts
            .iter()
            .zip(starts.iter().skip(1).chain(std::iter::once(&self.size)))
            .map(|(start, end)| ByteRange {
                start: *start,
                end: *end,
            })
            .collect()
    }
    pub fn plan(
        &self,
        engine: &HttpEngine,
        connections: u8,
        layout: Vec<ByteRange>,
    ) -> Result<HlsPlan> {
        HlsPlan::new(
            engine.clone(),
            self.locator.clone(),
            self.segments.clone(),
            self.keys.clone(),
            self.identity_digest(),
            self.size,
            connections,
            layout,
        )
    }
}

/// 建议文件名取清单路径末段，去掉扩展名后按形态补 .ts 或 .mp4；应用层仍做目标系统核验。
fn filename(final_url: &str, fragmented: bool) -> String {
    let stem = reqwest::Url::parse(final_url)
        .ok()
        .and_then(|url| {
            url.path_segments()
                .and_then(|mut parts| parts.next_back().map(str::to_owned))
        })
        .map(|name| {
            name.rsplit_once('.')
                .map_or(name.clone(), |(stem, _)| stem.to_owned())
        })
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| "video".to_owned());
    format!("{stem}.{}", if fragmented { "mp4" } else { "ts" })
}
