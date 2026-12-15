//! 只接收由本次启动参数指定的时间字段。播放器的其他输出直接丢弃。
use super::Bookmark;
use std::{
    io::{self, Read},
    path::Path,
    process::{ChildStdout, Command, Stdio},
    time::Duration,
};
use tokio::time::{sleep, Instant};

pub fn supported(path: &Path) -> bool {
    path.file_stem()
        .is_some_and(|stem| stem.eq_ignore_ascii_case("mpv"))
}

pub(super) fn prepare(command: &mut Command, position: u64) {
    command
        .args([
            "--terminal=yes",
            "--no-input-terminal",
            "--term-status-msg=OTDM@${=time-pos}/${=duration}",
        ])
        .stdout(Stdio::piped());
    if position > 0 {
        command.arg(format!(
            "--start={}.{:03}",
            position / 1000,
            position % 1000
        ));
    }
}
fn parse(line: &[u8]) -> Option<u64> {
    let (position, duration) = std::str::from_utf8(line)
        .ok()?
        .strip_prefix("OTDM@")?
        .split_once('/')?;
    let seconds: f64 = position.parse().ok()?;
    let length: f64 = duration.parse().ok()?;
    if !(0.0..=length).contains(&seconds) || !length.is_finite() || length <= 0.0 {
        return None;
    }
    Some(if length - seconds < 0.15 {
        0
    } else {
        (seconds * 1000.0).round() as u64
    })
}
/// 只读当前可用的输出。即使其他进程继承写端，也能随跟踪任务取消而关闭读端。
#[cfg(windows)]
fn available(pipe: &ChildStdout) -> io::Result<usize> {
    use std::{os::windows::io::AsRawHandle, ptr::null_mut};
    use windows_sys::Win32::System::Pipes::PeekNamedPipe;
    let mut bytes = 0;
    // 句柄由当前跟踪任务独占，查询与读取之间没有其他读者消耗可用数据。
    let ok = unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut bytes,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(bytes as usize)
}

/// 仅修改本进程持有的管道读端，保留已有文件状态标志。
#[cfg(unix)]
fn nonblocking(pipe: &ChildStdout) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let fd = pipe.as_raw_fd();
    // 管道在两次系统调用期间保持打开。
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// 管道和书签由同一任务持有，每秒合并位置，结束时补存最后一条有效报告。
pub(super) async fn track(mut pipe: ChildStdout, bookmark: Bookmark) {
    #[cfg(unix)]
    if nonblocking(&pipe).is_err() {
        return;
    }
    let mut buffer = [0; 1024];
    let mut line = Vec::with_capacity(96);
    let mut latest = None;
    let mut saved = None;
    let mut next_save = Instant::now();
    loop {
        #[cfg(windows)]
        let limit = available(&pipe).unwrap_or(usize::MAX);
        #[cfg(unix)]
        let limit = buffer.len();
        let capacity = limit.min(buffer.len());
        let result = if capacity == 0 {
            Err(io::ErrorKind::WouldBlock.into())
        } else if limit == usize::MAX {
            Ok(0)
        } else {
            pipe.read(&mut buffer[..capacity])
        };
        let (count, done) = match result {
            Ok(n) => (n, n == 0),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                (0, false)
            }
            Err(_) => (0, true),
        };
        for byte in &buffer[..count] {
            if matches!(byte, b'\r' | b'\n') {
                if let Some(ms) = parse(&line) {
                    latest = Some(ms);
                }
                line.clear();
            } else if line.len() < 96 {
                line.push(*byte);
            }
        }
        if done || Instant::now() >= next_save {
            if let Some(ms) = latest {
                if saved != latest && bookmark.save(ms).await.is_ok() {
                    saved = latest;
                }
            }
            next_save = Instant::now() + Duration::from_secs(1);
        }
        if done {
            return;
        }
        if count == 0 {
            sleep(Duration::from_millis(50)).await;
        } else {
            tokio::task::yield_now().await;
        }
    }
}

#[cfg(test)]
#[test]
fn media_mpv_accepts_only_valid_time_reports() {
    assert_eq!(parse(b"OTDM@8.124/25.0"), Some(8124));
    assert_eq!(parse(b"OTDM@24.99/25"), Some(0));
    for invalid in [
        "OTDM@-1/4",
        "OTDM@NaN/5",
        "OTDM@42/3",
        "OTDM@1/inf",
        "other",
    ] {
        assert_eq!(parse(invalid.as_bytes()), None);
    }
}
