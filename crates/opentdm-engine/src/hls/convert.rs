//! 把已解密、按序拼接的 TS 工作文件转封装为单个 mp4：为文件生成虚拟清单，每段用 BYTERANGE 指向文件内偏移。
//! 不转码；失败由调用方保留原 TS。
use hls_transmux::{
    ByteRange, Error, HlsInput, OutputFormat, Source, SourceLocation, TextResource, TransmuxOptions,
};
use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

const VIRTUAL_DIR: &str = "/opentdm-virtual";
const MEDIA_NAME: &str = "media.ts";

/// 只读本地工作文件的来源：清单文本在内存，媒体字节按区间从真实文件读取。
#[derive(Debug)]
struct FileSource {
    media: PathBuf,
    playlist: String,
}

impl Source for FileSource {
    fn read_text<'a>(
        &'a self,
        location: &'a SourceLocation,
    ) -> Pin<Box<dyn Future<Output = hls_transmux::Result<TextResource>> + Send + 'a>> {
        Box::pin(async move {
            Ok(TextResource { content: self.playlist.clone(), location: location.clone() })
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
            let mut file = tokio::fs::File::open(&self.media).await?;
            let Some(range) = range else {
                let mut all = Vec::new();
                file.read_to_end(&mut all).await?;
                return Ok(all);
            };
            file.seek(std::io::SeekFrom::Start(range.offset)).await?;
            let mut data = vec![0u8; range.length as usize];
            file.read_exact(&mut data).await?;
            Ok(data)
        })
    }
}

fn playlist(spans: &[(u64, u64)]) -> String {
    let mut text = String::from("#EXTM3U\n#EXT-X-VERSION:4\n#EXT-X-TARGETDURATION:10\n#EXT-X-MEDIA-SEQUENCE:0\n");
    for (offset, length) in spans {
        text += &format!("#EXTINF:1.0,\n#EXT-X-BYTERANGE:{length}@{offset}\n{MEDIA_NAME}\n");
    }
    text + "#EXT-X-ENDLIST\n"
}

/// `spans` 是每段在工作文件里的 (偏移, 长度)；输出经流式 fMP4 整理为经典 mp4。失败返回固定说明，不含路径。
pub async fn ts_to_mp4(media: &Path, output: &Path, spans: &[(u64, u64)]) -> Result<(), String> {
    if spans.is_empty() {
        return Err("no segments".into());
    }
    let source = Arc::new(FileSource { media: media.to_owned(), playlist: playlist(spans) });
    let location = SourceLocation::File(PathBuf::from(VIRTUAL_DIR).join("index.m3u8"));
    let options = TransmuxOptions { output_format: OutputFormat::StreamingMp4, ..Default::default() };
    hls_transmux::transmux_hls_to_mp4_async(HlsInput::custom(source, location), output, options)
        .await
        .map(|_| ())
        .map_err(|error| format!("{error}"))
}

/// 阻塞线程里的同步入口：独立单线程运行时承载转封装，不借用调用方的调度器。
pub fn ts_to_mp4_blocking(media: &Path, output: &Path, spans: &[(u64, u64)]) -> Result<(), String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("{error}"))?
        .block_on(ts_to_mp4(media, output, spans))
}
