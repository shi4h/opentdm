//! 把已解密、按序拼接的 TS 工作文件转封装为单个 mp4：为文件生成虚拟清单，每段用 BYTERANGE 指向文件内偏移。
//! 不转码；失败由调用方保留原 TS。
use hls_transmux::{
    ByteRange, Error, HlsInput, OutputFormat, Source, SourceLocation, TextResource, TransmuxOptions,
};
use std::{future::Future, path::PathBuf, pin::Pin, sync::Arc};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

const VIRTUAL_DIR: &str = "/opentdm-virtual";
const MEDIA_NAME: &str = "media.ts";

/// 只读本地工作文件的来源：清单文本在内存，媒体字节按区间从真实文件读取。
#[derive(Debug)]
struct FileSource {
    media: tokio::sync::Mutex<tokio::fs::File>,
    playlist: String,
}

impl Source for FileSource {
    fn read_text<'a>(
        &'a self,
        location: &'a SourceLocation,
    ) -> Pin<Box<dyn Future<Output = hls_transmux::Result<TextResource>> + Send + 'a>> {
        Box::pin(async move {
            Ok(TextResource {
                content: self.playlist.clone(),
                location: location.clone(),
            })
        })
    }
    fn read_bytes<'a>(
        &'a self,
        location: &'a SourceLocation,
        range: Option<&'a ByteRange>,
    ) -> Pin<Box<dyn Future<Output = hls_transmux::Result<Vec<u8>>> + Send + 'a>> {
        Box::pin(async move {
            let SourceLocation::File(path) = location else {
                return Err(Error::invalid("only the work file is readable"));
            };
            if path.file_name().and_then(|name| name.to_str()) != Some(MEDIA_NAME) {
                return Err(Error::invalid("unknown resource"));
            }
            let mut file = self.media.lock().await;
            let Some(range) = range else {
                return Err(Error::invalid("segment range required"));
            };
            if range.length > MAX_SEGMENT {
                return Err(Error::invalid("segment too large"));
            }
            file.seek(std::io::SeekFrom::Start(range.offset)).await?;
            let mut data = vec![0u8; range.length as usize];
            file.read_exact(&mut data).await?;
            Ok(data)
        })
    }
}

fn playlist(spans: &[(u64, u64)]) -> String {
    let mut text = String::from(
        "#EXTM3U\n#EXT-X-VERSION:4\n#EXT-X-TARGETDURATION:10\n#EXT-X-MEDIA-SEQUENCE:0\n",
    );
    for (offset, length) in spans {
        text += &format!("#EXTINF:1.0,\n#EXT-X-BYTERANGE:{length}@{offset}\n{MEDIA_NAME}\n");
    }
    text + "#EXT-X-ENDLIST\n"
}

pub const MAX_SEGMENT: u64 = 16 * 1024 * 1024;

async fn transmux(
    media: std::fs::File,
    output: std::fs::File,
    spans: &[(u64, u64)],
) -> Result<(), String> {
    if spans.is_empty()
        || spans.len() > super::playlist::MAX_SEGMENTS + 1
        || spans.iter().any(|(_, n)| *n == 0 || *n > MAX_SEGMENT)
    {
        return Err("unsupported segment length".into());
    }
    // Keep adjacent small TS segments together for continuous AAC timestamps.
    // Split only at original segment boundaries, with a fixed upper bound on each read.
    let mut groups: Vec<(u64, u64)> = Vec::new();
    let mut end = 0u64;
    for &(offset, length) in spans {
        if offset != end {
            return Err("invalid segment layout".into());
        }
        end = end.checked_add(length).ok_or("invalid segment length")?;
        match groups.last_mut() {
            Some((_, count)) if *count + length <= 2 * 1024 * 1024 => *count += length,
            _ => groups.push((offset, length)),
        }
    }
    let source = Arc::new(FileSource {
        media: tokio::sync::Mutex::new(tokio::fs::File::from_std(media)),
        playlist: playlist(&groups),
    });
    let location = SourceLocation::File(PathBuf::from(VIRTUAL_DIR).join("index.m3u8"));
    let options = TransmuxOptions {
        output_format: OutputFormat::FragmentedMp4,
        ..Default::default()
    };
    let mut writer = tokio::fs::File::from_std(output);
    hls_transmux::transmux_hls_to_writer_async(
        HlsInput::custom(source, location),
        &mut writer,
        options,
    )
    .await
    .map_err(|error| error.to_string())?;
    writer
        .sync_all()
        .await
        .map_err(|_| "sync failed".to_owned())
}
#[cfg(test)]
pub(super) async fn ts_to_mp4(
    media: &std::path::Path,
    output: &std::path::Path,
    spans: &[(u64, u64)],
) -> Result<(), String> {
    transmux(
        std::fs::File::open(media).map_err(|e| e.to_string())?,
        std::fs::File::create_new(output).map_err(|e| e.to_string())?,
        spans,
    )
    .await
}
pub fn ts_to_mp4_blocking(
    media: std::fs::File,
    output: std::fs::File,
    spans: &[(u64, u64)],
) -> Result<(), String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?
        .block_on(transmux(media, output, spans))
}
