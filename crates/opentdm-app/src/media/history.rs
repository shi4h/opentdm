use super::{Error, Result};
use crate::metadata::{self, MetadataClient};
use rusqlite::params;
use serde::Serialize;

/// 位置跨运行代次复用，文件或来源变化时旧回执失效。
#[derive(Clone)]
pub struct Bookmark {
    db: MetadataClient,
    id: String,
    ordinal: i64,
    source: [u8; 32],
    object: String,
    pub position: u64,
}

#[derive(Serialize)]
pub struct HistoryItem {
    pub id: String,
    pub index: Option<usize>,
    pub name: String,
    pub generation: i64,
    pub position: u64,
}

impl MetadataClient {
    pub async fn bookmark(
        &self,
        id: String,
        generation: i64,
        index: Option<usize>,
    ) -> Result<Bookmark> {
        let ordinal = match index {
            Some(n) if n <= 99999 => n as i64,
            Some(_) => return Err(Error::Unavailable),
            None => -1,
        };
        let client = self.clone();
        self.enqueue(move |db, _| {
            Ok(db.query_row(
                "SELECT f.source, f.object_key, coalesce(h.position_ms,0)
                 FROM playable_files f LEFT JOIN playback_history h USING(task_id,ordinal,source,object_key)
                 WHERE f.task_id=?1 AND f.ordinal=?2 AND f.generation=?3",
                params![id, ordinal, generation],
                |row| {
                    Ok(Bookmark {
                        db: client,
                        id: id.clone(),
                        ordinal,
                        source: row.get(0)?,
                        object: row.get(1)?,
                        position: row.get::<_, i64>(2)? as u64,
                    })
                },
            )?)
        })?
        .resolve()
        .await
        .map_err(Into::into)
    }

    pub async fn playback_history(&self) -> Result<Vec<HistoryItem>> {
        self.enqueue(|db, _| {
            let mut query = db.prepare(
                "SELECT f.task_id,f.ordinal,f.name,f.generation,h.position_ms
                 FROM playback_history h JOIN playable_files f USING(task_id,ordinal,source,object_key)
                 ORDER BY h.played_at DESC,h.rowid DESC LIMIT 50")?;
            let items = query.query_map([], |row| {
                let ordinal: i64 = row.get(1)?;
                Ok(HistoryItem {
                    id: row.get(0)?,
                    index: usize::try_from(ordinal).ok(),
                    name: row.get(2)?,
                    generation: row.get(3)?,
                    position: row.get::<_, i64>(4)? as u64,
                })
            })?;
            Ok(items.collect::<rusqlite::Result<Vec<_>>>()?)
        })?
        .resolve()
        .await
        .map_err(Into::into)
    }
}
impl Bookmark {
    pub fn same_file(&self, other: &Self) -> bool {
        self.id == other.id
            && self.ordinal == other.ordinal
            && self.source == other.source
            && self.object == other.object
    }
    pub async fn save(&self, position: u64) -> Result<()> {
        if position > metadata::MAX_INTEGER as u64 {
            return Err(Error::Unavailable);
        }
        let key = self.clone();
        self.db.enqueue(move |db, _| {
            let changed = db.execute(
                "INSERT OR REPLACE INTO playback_history(task_id,ordinal,source,object_key,position_ms,played_at)
                 SELECT task_id,ordinal,source,object_key,?5,CAST(unixepoch('subsec')*1000 AS INTEGER)
                 FROM playable_files WHERE task_id=?1 AND ordinal=?2 AND source=?3 AND object_key=?4",
                params![key.id, key.ordinal, key.source, key.object, position as i64],
            )?;
            if changed == 0 {
                return Err(metadata::Error::StaleGeneration);
            }
            Ok(())
        })?
        .resolve()
        .await
        .map_err(Into::into)
    }
}
