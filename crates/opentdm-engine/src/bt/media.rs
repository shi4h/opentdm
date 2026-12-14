use super::Torrent;
use librqbit::storage::filesystem::OurFileExt;
use sha1::{Digest, Sha1};
use std::{fs::File, io::SeekFrom};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

impl Torrent {
    /// librqbit 的流会登记当前播放位置，并在 have 位确认前等待完整分片。
    pub async fn read_verified(
        &self,
        index: usize,
        offset: u64,
        size: u64,
        len: usize,
    ) -> Option<Vec<u8>> {
        let mut stream = self.0.clone().stream(index).await.ok()?;
        if stream.len() != size || offset >= size || len > crate::http::BUFFER_SIZE {
            return None;
        }
        stream.seek(SeekFrom::Start(offset)).await.ok()?;
        let mut data = vec![0; len];
        let n = stream.read(&mut data).await.ok()?;
        data.truncate(n);
        Some(data)
    }
}

/// 暂停和已脱离会话的种子逐片复核。跨文件分片连同相邻文件的字节一起散列，
/// 只保留所选文件中的请求片段，避免校验后重新读取已被替换的内容。
pub fn verified_block(
    torrent: &[u8],
    hash: [u8; 20],
    files: &[(String, File)],
    index: usize,
    offset: u64,
    len: usize,
) -> Option<Vec<u8>> {
    let meta = librqbit::torrent_from_bytes(torrent).ok()?;
    if meta.info_hash.0 != hash || len > crate::http::BUFFER_SIZE {
        return None;
    }
    let info = meta.info.data.validate().ok()?;
    let sizes: Vec<_> = info.iter_file_lengths().collect();
    if files.len() != sizes.len() || offset >= *sizes.get(index)? {
        return None;
    }
    let position = sizes[..index].iter().sum::<u64>() + offset;
    let piece_len = info.info().piece_length as u64;
    let piece = position / piece_len;
    let start = piece * piece_len;
    let end = start + piece_len;
    let mut hash = Sha1::new();
    let mut data = Vec::with_capacity(len);
    let stop = (position + len as u64).min(position + sizes[index] - offset);
    let mut base = 0;
    let mut buffer = vec![0; crate::http::BUFFER_SIZE];
    for ((_, file), size) in files.iter().zip(sizes) {
        let mut at = base.max(start);
        let limit = end.min(base + size);
        while at < limit {
            let count = (limit - at).min(buffer.len() as u64) as usize;
            file.pread_exact(at - base, &mut buffer[..count]).ok()?;
            hash.update(&buffer[..count]);
            let first = at.max(position);
            let last = (at + count as u64).min(stop);
            if first < last {
                data.extend_from_slice(&buffer[(first - at) as usize..(last - at) as usize]);
            }
            at += count as u64;
        }
        base += size;
        if base >= end {
            break;
        }
    }
    info.info()
        .compare_hash(piece as u32, hash.finalize().into())?
        .then_some(data)
}
