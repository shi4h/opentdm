use super::{Error, Media, Result, BUFFER_SIZE};
use opentdm_engine::http::CancellationToken;
use std::{
    io,
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::{JoinHandle, JoinSet},
    time::{sleep, timeout},
};

const WAIT: Duration = Duration::from_secs(15);
struct Endpoint {
    media: Media,
    host: String,
    path: String,
    current: Mutex<u64>,
    embedded: bool,
}
pub(super) struct RequestGuard(Arc<Endpoint>, u64);
impl RequestGuard {
    fn new(endpoint: Arc<Endpoint>) -> Self {
        let serial = {
            let mut current = endpoint.current.lock().unwrap();
            *current += 1;
            *current
        };
        Self(endpoint, serial)
    }
    pub(super) fn focus(&self, live: &super::Live, index: Option<usize>) {
        let current = self.0.current.lock().unwrap();
        if *current == self.1 {
            live.focus(index);
        }
    }
}
impl Drop for RequestGuard {
    fn drop(&mut self) {
        if let Some(live) = self.0.media.live() {
            self.focus(&live, None);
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
            current: Mutex::new(0),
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
        session.player = Some(tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stop.cancelled() => {
                        let _ = tokio::task::spawn_blocking(move || {
                            let _ = child.kill();
                            let _ = child.wait();
                        }).await;
                        break;
                    }
                    _ = sleep(Duration::from_millis(200)) => {
                        if !matches!(child.try_wait(),Ok(None)) {stop.cancel(); break;}
                    }
                }
            }
            if let Some(handle) = tracking {
                let _ = handle.await;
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
    socket.write_all(format!("HTTP/1.1 {code} Error\r\n{header}Connection: close\r\nContent-Length: 0\r\nCache-Control: no-store\r\n\r\n").as_bytes()).await
}
async fn serve_one(mut socket: TcpStream, endpoint: Arc<Endpoint>) -> io::Result<()> {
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
    let headers = format!("HTTP/1.1 {span}\r\nAccept-Ranges: bytes\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",endpoint.media.mime,req.end-req.start);
    if req.head {
        return socket.write_all(headers.as_bytes()).await;
    }
    let guard = RequestGuard::new(endpoint.clone());
    let mut at = req.start;
    while at < req.end {
        let len = (req.end - at).min(BUFFER_SIZE as u64) as usize;
        let read = async {
            loop {
                match endpoint.media.read(at, len, &guard).await {
                    Ok(bytes) if bytes.is_empty() => sleep(Duration::from_millis(80)).await,
                    // WebKit 会预读远端范围。遇到已暂停文件的缺口时保留可解码前缀，
                    // 直到界面切换代次并关闭该连接。
                    Err(Error::Gap) if endpoint.embedded => std::future::pending().await,
                    result => return result,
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
            socket.write_all(headers.as_bytes()).await?;
        }
        timeout(WAIT, socket.write_all(&bytes)).await??;
        at += bytes.len() as u64;
    }
    Ok(())
}
