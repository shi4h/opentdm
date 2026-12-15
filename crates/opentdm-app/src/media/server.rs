use super::{Error, Media, Result, BUFFER_SIZE};
use opentdm_engine::http::CancellationToken;
use std::{
    collections::VecDeque,
    io,
    path::Path,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::{JoinHandle, JoinSet},
    time::{sleep, timeout},
};

const WAIT: Duration = Duration::from_secs(15);
const MAX_EMBEDDED_GAP_WAITERS: usize = 4;

#[derive(Default)]
struct FocusTracker {
    next: u64,
    requests: Vec<(u64, Option<usize>)>,
}
struct Endpoint {
    media: Media,
    host: String,
    path: String,
    focus: Mutex<FocusTracker>,
    gap_waiters: Mutex<VecDeque<CancellationToken>>,
    active_connections: Arc<AtomicUsize>,
    embedded: bool,
}
pub(super) struct RequestGuard(Arc<Endpoint>, u64);
impl RequestGuard {
    fn new(endpoint: Arc<Endpoint>) -> Self {
        let serial = {
            let mut tracker = endpoint.focus.lock().unwrap();
            tracker.next += 1;
            let serial = tracker.next;
            tracker.requests.push((serial, None));
            serial
        };
        Self(endpoint, serial)
    }
    pub(super) fn focus(&self, live: &super::Live, index: Option<usize>) {
        let target = {
            let mut tracker = self.0.focus.lock().unwrap();
            if let Some((_, slot)) = tracker.requests.iter_mut().find(|(id, _)| *id == self.1) {
                *slot = index;
            }
            tracker.requests.iter().rev().find_map(|(_, slot)| *slot)
        };
        live.focus(target);
    }
}
impl Drop for RequestGuard {
    fn drop(&mut self) {
        let target = {
            let mut tracker = self.0.focus.lock().unwrap();
            tracker.requests.retain(|(id, _)| *id != self.1);
            tracker.requests.iter().rev().find_map(|(_, slot)| *slot)
        };
        if let Some(live) = self.0.media.live() {
            live.focus(target);
        }
    }
}
/// 会话拥有监听器和所有请求，关闭时连同正在等数据的连接一起撤销。
pub struct Session {
    endpoint: Arc<Endpoint>,
    stop: CancellationToken,
    worker: Option<JoinHandle<()>>,
    player: Option<JoinHandle<()>>,
}
impl Drop for Session {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}
impl Session {
    pub async fn open(media: Media) -> Result<Self> {
        Self::bind(media, false).await
    }
    pub async fn embedded(media: Media) -> Result<Self> {
        Self::bind(media, true).await
    }
    async fn bind(media: Media, embedded: bool) -> Result<Self> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| Error::Unavailable)?;
        let host = listener
            .local_addr()
            .map_err(|_| Error::Unavailable)?
            .to_string();
        let endpoint = Arc::new(Endpoint {
            media,
            host,
            path: format!("/{}", uuid::Uuid::new_v4().simple()),
            focus: Default::default(),
            gap_waiters: Default::default(),
            active_connections: Arc::new(AtomicUsize::new(0)),
            embedded,
        });
        let stop = CancellationToken::new();
        let worker = tokio::spawn(serve(listener, endpoint.clone(), stop.clone()));
        Ok(Self {
            endpoint,
            stop,
            worker: Some(worker),
            player: None,
        })
    }
    pub fn address(&self) -> String {
        format!("http://{}{}", self.endpoint.host, self.endpoint.path)
    }
    pub fn active(&self) -> bool {
        !self.stop.is_cancelled()
    }
    pub async fn close(mut self) {
        self.stop.cancel();
        if let Some(player) = self.player.take() {
            let _ = player.await;
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.await;
        }
    }
    pub async fn launch(
        media: Media,
        path: &Path,
        bookmark: super::Bookmark,
        resume: bool,
    ) -> Result<Self> {
        if !path.is_absolute() || !path.is_file() {
            return Err(Error::Player);
        }
        #[cfg(windows)]
        if !path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
        {
            return Err(Error::Player);
        }
        let mut session = Self::open(media).await?;
        let mut command = Command::new(path);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if super::mpv::supported(path) {
            super::mpv::prepare(&mut command, if resume { bookmark.position } else { 0 });
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                command.creation_flags(0x0800_0000);
            }
        }
        let mut child = command
            .arg(session.address())
            .spawn()
            .map_err(|_| Error::Player)?;
        let tracking = child
            .stdout
            .take()
            .map(|pipe| tokio::spawn(super::mpv::track(pipe, bookmark)));
        let stop = session.stop.clone();
        let active_connections = session.endpoint.active_connections.clone();
        let is_mpv = tracking.is_some();
        let launched = Instant::now();
        session.player = Some(tokio::spawn(async move {
            let mut child = Some(child);
            let mut idle_since: Option<Instant> = None;
            loop {
                tokio::select! {
                    _ = stop.cancelled() => {
                        if let Some(mut proc) = child.take() {
                            let _ = tokio::task::spawn_blocking(move || {
                                let _ = proc.kill();
                                let _ = proc.wait();
                            }).await;
                        }
                        break;
                    }
                    _ = sleep(Duration::from_millis(200)) => {
                        if let Some(proc) = child.as_mut() {
                            match proc.try_wait() {
                                Ok(None) => {}
                                Ok(Some(status))
                                    if !is_mpv
                                        && status.success()
                                        && launched.elapsed() < Duration::from_secs(3) =>
                                {
                                    // 单实例外部播放器转交地址后快速正常退出，保留服务至连接空闲回收。
                                    child = None;
                                    idle_since = Some(Instant::now());
                                }
                                _ => {
                                    drop(child.take());
                                    stop.cancel();
                                    break;
                                }
                            }
                        } else if active_connections.load(Ordering::Acquire) > 0 {
                            idle_since = None;
                        } else if idle_since
                            .get_or_insert_with(Instant::now)
                            .elapsed()
                            >= Duration::from_secs(30)
                        {
                            stop.cancel();
                            break;
                        }
                    }
                }
            }
            if let Some(mut handle) = tracking {
                if timeout(Duration::from_secs(2), &mut handle).await.is_err() {
                    handle.abort();
                    let _ = handle.await;
                }
            }
        }));
        Ok(session)
    }
}
async fn serve(listener: TcpListener, endpoint: Arc<Endpoint>, stop: CancellationToken) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = stop.cancelled() => break,
            _ = connections.join_next(), if !connections.is_empty() => {},
            accepted = listener.accept(), if connections.len() < 8 => {
                let Ok((socket, peer)) = accepted else {break};
                if peer.ip().is_loopback() { connections.spawn(serve_one(socket,endpoint.clone())); }
            }
        }
    }
    stop.cancel();
    connections.shutdown().await;
}
fn range(value: &str, size: u64) -> Option<(u64, u64)> {
    let (first, last) = value.strip_prefix("bytes=")?.split_once('-')?;
    let number = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| s.parse::<u64>().ok())
            .flatten()
    };
    if first.is_empty() {
        let suffix = number(last)?;
        return (suffix > 0).then_some((size.saturating_sub(suffix), size));
    }
    let start = number(first)?;
    let end = if last.is_empty() {
        size
    } else {
        number(last)?.saturating_add(1).min(size)
    };
    (start < end).then_some((start, end))
}
struct Request {
    head: bool,
    partial: bool,
    start: u64,
    end: u64,
}
async fn request(socket: &mut TcpStream, endpoint: &Endpoint) -> std::result::Result<Request, u16> {
    let mut buf = [0; 8192];
    let mut used = 0;
    loop {
        let n = socket.read(&mut buf[used..]).await.map_err(|_| 400u16)?;
        if n == 0 {
            return Err(400);
        }
        used += n;
        let mut headers = [httparse::EMPTY_HEADER; 48];
        let mut req = httparse::Request::new(&mut headers);
        if req.parse(&buf[..used]).map_err(|_| 400u16)?.is_partial() {
            continue;
        }
        let mut host = false;
        let mut bounds = None;
        if !matches!(req.method, Some("GET" | "HEAD")) || req.path != Some(&endpoint.path) {
            return Err(404);
        }
        for h in req.headers.iter() {
            if h.name.eq_ignore_ascii_case("host") {
                if host || h.value != endpoint.host.as_bytes() {
                    return Err(404);
                }
                host = true;
            } else if h.name.eq_ignore_ascii_case("range") {
                if bounds.is_some() {
                    return Err(416);
                }
                bounds = Some(
                    range(
                        std::str::from_utf8(h.value).map_err(|_| 416u16)?,
                        endpoint.media.size,
                    )
                    .ok_or(416u16)?,
                );
            }
        }
        if !host {
            return Err(404);
        }
        let (start, end) = bounds.unwrap_or((0, endpoint.media.size));
        return Ok(Request {
            head: req.method == Some("HEAD"),
            partial: bounds.is_some(),
            start,
            end,
        });
    }
}
async fn fail(socket: &mut TcpStream, code: u16, size: u64) -> io::Result<()> {
    let header = if code == 416 {
        format!("Content-Range: bytes */{size}\r\n")
    } else {
        String::new()
    };
    let response = format!("HTTP/1.1 {code} Error\r\n{header}X-Content-Type-Options: nosniff\r\nConnection: close\r\nContent-Length: 0\r\nCache-Control: no-store\r\n\r\n");
    timeout(WAIT, socket.write_all(response.as_bytes())).await??;
    Ok(())
}
struct ActiveConnection(Arc<AtomicUsize>);
impl ActiveConnection {
    fn new(counter: Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self(counter)
    }
}
impl Drop for ActiveConnection {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}
async fn serve_one(mut socket: TcpStream, endpoint: Arc<Endpoint>) -> io::Result<()> {
    let _active = ActiveConnection::new(endpoint.active_connections.clone());
    let size = endpoint.media.size;
    let req = match timeout(Duration::from_secs(3), request(&mut socket, &endpoint)).await {
        Ok(Ok(req)) => req,
        Ok(Err(code)) => return fail(&mut socket, code, size).await,
        Err(_) => return Ok(()),
    };
    let span = if req.partial {
        format!(
            "206 Partial Content\r\nContent-Range: bytes {}-{}/{size}",
            req.start,
            req.end - 1
        )
    } else {
        "200 OK".into()
    };
    let headers = format!("HTTP/1.1 {span}\r\nAccept-Ranges: bytes\r\nContent-Type: {}\r\nContent-Length: {}\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",endpoint.media.mime,req.end-req.start);
    if req.head {
        timeout(WAIT, socket.write_all(headers.as_bytes())).await??;
        return Ok(());
    }
    let guard = RequestGuard::new(endpoint.clone());
    let mut at = req.start;
    while at < req.end {
        let len = (req.end - at).min(BUFFER_SIZE as u64) as usize;
        let read = async {
            let mut finalizing_since: Option<Instant> = None;
            loop {
                match endpoint.media.read(at, len, &guard).await {
                    Ok(bytes) if bytes.is_empty() => {
                        finalizing_since = None;
                        sleep(Duration::from_millis(80)).await;
                    }
                    // 同一读取位置共享 15 秒预算：外部播放器由外层 WAIT 限制，内置播放器在此避免异常流无限空转。
                    Err(Error::Finalizing) => {
                        if endpoint.embedded
                            && finalizing_since.get_or_insert_with(Instant::now).elapsed() >= WAIT
                        {
                            return Err(Error::Unavailable);
                        }
                        sleep(Duration::from_millis(80)).await;
                    }
                    // WebKit 会预读远端范围。遇到已暂停文件的缺口时保留可解码前缀，
                    // 超出上限时驱逐最早挂起连接，避免耗尽全部并发槽。
                    Err(Error::Gap) if endpoint.embedded => {
                        struct DropCancel(CancellationToken);
                        impl Drop for DropCancel {
                            fn drop(&mut self) {
                                self.0.cancel();
                            }
                        }
                        let evict = DropCancel(CancellationToken::new());
                        {
                            let mut waiters = endpoint.gap_waiters.lock().unwrap();
                            waiters.retain(|token| !token.is_cancelled());
                            waiters.push_back(evict.0.clone());
                            while waiters.len() > MAX_EMBEDDED_GAP_WAITERS {
                                if let Some(oldest) = waiters.pop_front() {
                                    oldest.cancel();
                                }
                            }
                        }
                        evict.0.cancelled().await;
                        return Err(Error::Gap);
                    }
                    Ok(bytes) => return Ok(bytes),
                    Err(error) => return Err(error),
                }
            }
        };
        let mut probe = [0; 1];
        let result = tokio::select! {
            _ = socket.read(&mut probe) => return Ok(()),
            result = read => result,
            _ = sleep(WAIT), if !endpoint.embedded => Err(Error::Gap),
        };
        let bytes = match result {
            Ok(bytes) => bytes,
            _ if at != req.start => return Ok(()),
            Err(Error::Changed) => return fail(&mut socket, 410, size).await,
            _ => return fail(&mut socket, 503, size).await,
        };
        if at == req.start {
            timeout(WAIT, socket.write_all(headers.as_bytes())).await??;
        }
        timeout(WAIT, socket.write_all(&bytes)).await??;
        at += bytes.len() as u64;
    }
    Ok(())
}
