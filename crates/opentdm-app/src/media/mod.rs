//! 本机播放能力仅由宿主持有，前端只提交任务身份与文件序号。
mod focus;
mod history;
pub use history::{Bookmark, HistoryItem};
mod mpv;
pub use mpv::supported as reports_position;
mod server;
use crate::{
    bt::BtService,
    files::{TargetDirectory, WorkRecord},
    metadata::{MetadataClient, TaskRow},
};
pub(crate) use focus::{Live, Registry};
use opentdm_engine::http::BUFFER_SIZE;
pub use server::Session;
use std::{
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::Arc,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Unavailable,
    Changed,
    Gap,
    Finalizing,
    Player,
}
type Result<T> = std::result::Result<T, Error>;
impl From<crate::metadata::Error> for Error {
    fn from(error: crate::metadata::Error) -> Self {
        match error {
            crate::metadata::Error::StaleGeneration | crate::metadata::Error::NotFound => {
                Self::Changed
            }
            _ => Self::Unavailable,
        }
    }
}

struct Standard {
    db: MetadataClient,
    id: String,
    generation: i64,
    identity: [u8; 32],
    work: WorkRecord,
}
struct Torrent {
    service: BtService,
    id: String,
    generation: i64,
    index: usize,
}
enum Source {
    Standard(Box<Standard>),
    Torrent(Torrent),
}

pub struct Media {
    source: Source,
    size: u64,
    mime: &'static str,
}
fn mime(name: &str) -> &'static str {
    match name
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "mp4" | "m4v" | "mov" => "video/mp4",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "ts" | "m2ts" => "video/mp2t",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "m4a" => "audio/mp4",
        "ogg" | "opus" => "audio/ogg",
        _ => "application/octet-stream",
    }
}
impl Media {
    pub async fn standard(db: MetadataClient, id: String, generation: i64) -> Result<Self> {
        let row = db.task_row(id.clone())?.resolve().await?;
        if row.generation != generation || row.state == "removing" {
            return Err(Error::Changed);
        }
        let runtime = row.runtime.ok_or(Error::Unavailable)?;
        let work = runtime.work.ok_or(Error::Unavailable)?;
        if row.total == 0 || work.expected_size != row.total || work.task_id != id {
            return Err(Error::Unavailable);
        }
        Ok(Self {
            size: row.total,
            mime: mime(&runtime.filename),
            source: Source::Standard(Box::new(Standard {
                db,
                id,
                generation,
                identity: row.source_identity,
                work,
            })),
        })
    }
    pub async fn torrent(
        service: BtService,
        id: String,
        generation: i64,
        index: usize,
    ) -> Result<Self> {
        let row = service.row(&id).await.map_err(|_| Error::Unavailable)?;
        if row.generation != generation || row.state == "removing" {
            return Err(Error::Changed);
        }
        let file = row
            .files
            .get(index)
            .filter(|f| f.selected && f.size > 0)
            .ok_or(Error::Unavailable)?;
        Ok(Self {
            size: file.size,
            mime: mime(&file.path),
            source: Source::Torrent(Torrent {
                service,
                id,
                generation,
                index,
            }),
        })
    }
    fn live(&self) -> Option<Arc<Live>> {
        if let Source::Standard(task) = &self.source {
            task.db.media.get(&task.id)
        } else {
            None
        }
    }
    async fn read(
        &self,
        offset: u64,
        len: usize,
        request: &server::RequestGuard,
    ) -> Result<Vec<u8>> {
        if offset >= self.size || len == 0 || len > BUFFER_SIZE {
            return Err(Error::Unavailable);
        }
        match &self.source {
            Source::Standard(task) => task.read(offset, len, request).await,
            Source::Torrent(task) => task
                .service
                .media_block(&task.id, task.generation, task.index, offset, len)
                .await,
        }
    }
}
impl Standard {
    async fn row(&self) -> Result<TaskRow> {
        let row = self.db.task_row(self.id.clone())?.resolve().await?;
        // 发布只接受从绑定代次直接进入完成处理，且工作对象和来源身份须一致。
        let publishing = matches!(row.state.as_str(), "finalizing" | "completed")
            && row.generation == self.generation + 1;
        if (!publishing && row.generation != self.generation)
            || row.state == "removing"
            || self.identity != row.source_identity
            || row.runtime.as_ref().and_then(|r| r.work.as_ref()) != Some(&self.work)
        {
            return Err(Error::Changed);
        }
        Ok(row)
    }
    async fn read(
        &self,
        offset: u64,
        len: usize,
        request: &server::RequestGuard,
    ) -> Result<Vec<u8>> {
        let row = self.row().await?;
        if row.state == "downloading" {
            let Some(live) = self.db.media.get(&self.id) else {
                return Ok(Vec::new());
            };
            let block = match live
                .writer
                .read_written(self.generation as u64, offset, len)
                .await
            {
                Ok(block) => block,
                Err(opentdm_engine::writer::Error::Closed) => return Ok(Vec::new()),
                Err(_) => return Err(Error::Changed),
            };
            let wanted = block
                .next_gap
                .filter(|(_, distance)| *distance < 512 * 1024)
                .map(|(index, _)| index);
            request.focus(&live, wanted);
            return Ok(block.bytes);
        }
        if row.state == "finalizing" {
            if row.runtime.as_ref().is_some_and(|r| r.error.is_some()) {
                return Err(Error::Unavailable);
            }
            return Err(Error::Finalizing);
        }
        // 排队期间可能已恢复写入。重新核验代次后把读锁交给实际持有文件的线程。
        let reading = self.db.media.files(&self.id).read_owned().await;
        let row = self.row().await?;
        if row.state == "finalizing" {
            if row.runtime.as_ref().is_some_and(|r| r.error.is_some()) {
                return Err(Error::Unavailable);
            }
            return Err(Error::Finalizing);
        }
        let completed = row.state == "completed";
        let length = if completed {
            len
        } else {
            let ranges = self.db.read_ranges(self.id.clone())?.resolve().await?;
            let available = ranges
                .iter()
                .find(|r| (r.start..r.end).contains(&(offset as i64)))
                .map_or(0, |r| (r.start + r.saved - offset as i64).max(0) as usize);
            if available == 0 {
                return Err(Error::Gap);
            }
            len.min(available)
        };
        let runtime = row.runtime.ok_or(Error::Unavailable)?;
        let record = self.work.clone();
        let bytes = tokio::task::spawn_blocking(move || -> Option<Vec<u8>> {
            let _reading = reading;
            let dir = TargetDirectory::open(Path::new(&runtime.directory)).ok()?;
            let mut data = vec![0; length];
            if completed {
                let mut file = dir.published_reader(&record).ok()?;
                file.seek(SeekFrom::Start(offset)).ok()?;
                file.read_exact(&mut data).ok()?;
            } else {
                let n = dir.read_work_at(&record, offset, &mut data).ok()?;
                if n == 0 {
                    return None;
                }
                data.truncate(n);
            }
            Some(data)
        })
        .await
        .map_err(|_| Error::Unavailable)?
        .ok_or(Error::Unavailable)?;
        self.row().await?;
        Ok(bytes)
    }
}

impl MetadataClient {
    /// 只由宿主原生文件选择器保存路径。播放请求没有路径或参数字段。
    pub async fn external_player(&self, selected: Option<String>) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        self.enqueue(move |db, _| {
            if let Some(path) = selected {
                if !Path::new(&path).is_absolute() {
                    return Err(crate::metadata::Error::InvalidInput);
                }
                db.execute(
                    "INSERT OR REPLACE INTO external_player VALUES(1,?1)",
                    [path],
                )?;
            }
            Ok(db
                .query_row(
                    "SELECT executable FROM external_player WHERE singleton=1",
                    [],
                    |r| r.get(0),
                )
                .optional()?)
        })?
        .resolve()
        .await
        .map_err(Into::into)
    }
}

/// 固定长度的单声道 PCM，用于各来源按字节比对播放响应。
#[cfg(test)]
pub(crate) fn wave(size: usize) -> Vec<u8> {
    let mut data = b"RIFF....WAVEfmt \x10\0\0\0\x01\0\x01\0........\x01\0\x08\0data....".to_vec();
    data[4..8].copy_from_slice(&((size - 8) as u32).to_le_bytes());
    data[24..28].copy_from_slice(&48000u32.to_le_bytes());
    data[28..32].copy_from_slice(&48000u32.to_le_bytes());
    data[40..44].copy_from_slice(&((size - 44) as u32).to_le_bytes());
    data.extend((44..size).map(|i| if i % 120 < 60 { 152 } else { 104 }));
    data
}
