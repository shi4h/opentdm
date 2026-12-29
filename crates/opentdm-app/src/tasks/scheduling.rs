//! 每个数据空间一份持久偏好与活动任务计数。BT 保留独立的 peer 池。
use crate::metadata::{self, MetadataClient};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Scheduling {
    pub automatic: bool,
    pub tasks: u8,
    pub http_tasks: u8,
    pub cloud_tasks: u8,
    pub ftp_tasks: u8,
    pub hls_tasks: u8,
    pub bt_tasks: u8,
    pub service: u8,
    pub account: u8,
    pub host: u8,
    pub per_task: u8,
    pub download_kib: u32,
    pub upload_kib: u32,
    pub write_kib: u32,
    pub mechanical: bool,
}
impl Default for Scheduling {
    fn default() -> Self {
        Self {
            automatic: true,
            tasks: 3,
            http_tasks: 3,
            cloud_tasks: 3,
            ftp_tasks: 3,
            hls_tasks: 3,
            bt_tasks: 3,
            service: 56,
            account: 48,
            host: 32,
            per_task: 48,
            download_kib: 0,
            upload_kib: 1024,
            write_kib: 0,
            mechanical: false,
        }
    }
}
impl Scheduling {
    pub fn valid(self) -> bool {
        [
            self.tasks,
            self.http_tasks,
            self.cloud_tasks,
            self.ftp_tasks,
            self.hls_tasks,
            self.bt_tasks,
        ]
        .into_iter()
        .all(|n| (1..=6).contains(&n))
            && (1..=60).contains(&self.service)
            && (1..=60).contains(&self.account)
            && (1..=48).contains(&self.host)
            && (1..=48).contains(&self.per_task)
            && [self.download_kib, self.upload_kib, self.write_kib]
                .into_iter()
                .all(|n| n == 0 || (16..=1_048_576).contains(&n))
    }
    fn caps(self) -> [u8; 5] {
        [
            self.http_tasks,
            self.cloud_tasks,
            self.ftp_tasks,
            self.hls_tasks,
            self.bt_tasks,
        ]
    }
}
#[derive(Clone, Copy, Debug)]
pub(crate) enum Protocol {
    Http,
    Cloud,
    Ftp,
    Hls,
    Bt,
}
impl Protocol {
    pub(crate) fn of(locator: &str) -> Self {
        if locator.starts_with("cloud-v1:") {
            Self::Cloud
        } else if opentdm_engine::ftp::source::is_ftp(locator) {
            Self::Ftp
        } else if opentdm_engine::hls::is_hls(locator) {
            Self::Hls
        } else {
            Self::Http
        }
    }
}
#[derive(Default)]
struct Counts {
    config: Scheduling,
    used: [u8; 5],
}
#[derive(Default, Clone)]
pub(crate) struct Admission {
    state: Arc<Mutex<Counts>>,
    pace: Arc<tokio::sync::Mutex<()>>,
    pub wake: Arc<Notify>,
}
pub(crate) struct Slot(Admission, usize);
impl Drop for Slot {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().used[self.1] -= 1;
        self.0.wake.notify_one();
    }
}
impl Admission {
    pub async fn pace(
        &self,
        length: usize,
        cancel: &opentdm_engine::http::CancellationToken,
    ) -> bool {
        if self.rate() == 0 {
            return true;
        }
        let _turn = tokio::select! {
            biased;
            _ = cancel.cancelled() => return false,
            turn = self.pace.lock() => turn,
        };
        // 排队期间用户可能已调高限速或切回不限速。
        let rate = self.rate();
        if rate == 0 {
            return true;
        }
        let wait = std::time::Duration::from_secs_f64(length as f64 / (rate as f64 * 1024.));
        tokio::select! {
            biased;
            _ = cancel.cancelled() => false,
            _ = tokio::time::sleep(wait) => true,
        }
    }
    pub(crate) fn rate(&self) -> u32 {
        let config = self.config();
        match (config.download_kib, config.write_kib) {
            (0, n) | (n, 0) => n,
            (a, b) => a.min(b),
        }
    }
    pub fn config(&self) -> Scheduling {
        self.state.lock().unwrap().config
    }
    pub fn available(&self) -> [bool; 5] {
        let state = self.state.lock().unwrap();
        let room = state.used.iter().sum::<u8>() < state.config.tasks;
        std::array::from_fn(|i| room && state.used[i] < state.config.caps()[i])
    }
    pub fn reserve(&self, protocol: Protocol) -> Option<Slot> {
        let i = protocol as usize;
        let mut state = self.state.lock().unwrap();
        if state.used.iter().sum::<u8>() >= state.config.tasks
            || state.used[i] >= state.config.caps()[i]
        {
            return None;
        }
        state.used[i] += 1;
        Some(Slot(self.clone(), i))
    }
}
impl MetadataClient {
    pub(crate) fn scheduling(
        &self,
        update: Option<Scheduling>,
    ) -> metadata::Result<metadata::Pending<Scheduling>> {
        let admission = self.admission.clone();
        self.enqueue(move |db, _| {
            let config = if let Some(config) = update {
                if !config.valid() {
                    return Err(metadata::Error::InvalidInput);
                }
                let encoded =
                    serde_json::to_string(&config).map_err(|_| metadata::Error::InvalidInput)?;
                db.execute("INSERT OR REPLACE INTO scheduling VALUES(1,?1)", [encoded])?;
                config
            } else {
                let saved = db
                    .query_row(
                        "SELECT settings FROM scheduling WHERE singleton=1",
                        [],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?;
                match saved {
                    None => Scheduling::default(),
                    Some(text) => serde_json::from_str::<Scheduling>(&text)
                        .ok()
                        .filter(|s| s.valid())
                        .ok_or(metadata::Error::CorruptDatabase)?,
                }
            };
            admission.state.lock().unwrap().config = config;
            Ok(config)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opentdm_engine::http::CancellationToken;
    use tokio::time::{Duration, Instant};

    #[tokio::test(start_paused = true)]
    async fn scheduling_admission_and_pacing_share_one_budget() {
        let admission = Admission::default();
        admission.state.lock().unwrap().config = Scheduling {
            tasks: 2,
            cloud_tasks: 1,
            download_kib: 128,
            write_kib: 64,
            ..Default::default()
        };
        let cloud = admission.reserve(Protocol::Cloud).unwrap();
        assert!(admission.reserve(Protocol::Cloud).is_none());
        let bt = admission.reserve(Protocol::Bt).unwrap();
        assert!(admission.reserve(Protocol::Ftp).is_none());
        drop(bt);
        assert!(admission.reserve(Protocol::Ftp).is_some());
        drop(cloud);
        let cancel = CancellationToken::new();
        let start = Instant::now();
        let results = tokio::join!(
            admission.pace(32768, &cancel),
            admission.pace(32768, &cancel)
        );
        assert_eq!(results, (true, true));
        assert!(start.elapsed() >= Duration::from_secs(1));
        cancel.cancel();
        assert!(!admission.pace(65536, &cancel).await);
    }
}
