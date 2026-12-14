//! 只接收由本次启动参数指定的时间字段。播放器的其他输出直接丢弃。
use super::Bookmark;
use std::{
    io::Read,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};
use tokio::sync::watch;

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
fn read_status(mut pipe: impl Read, sender: watch::Sender<Option<u64>>) {
    let mut buffer = [0; 1024];
    let mut line = Vec::with_capacity(96);
    while let Ok(count) = pipe.read(&mut buffer) {
        if count == 0 {
            break;
        }
        for byte in &buffer[..count] {
            if matches!(byte, b'\r' | b'\n') {
                if let Some(ms) = parse(&line) {
                    sender.send_replace(Some(ms));
                }
                line.clear();
            } else if line.len() < 96 {
                line.push(*byte);
            }
        }
    }
}

pub(super) async fn track(pipe: std::process::ChildStdout, bookmark: Bookmark) {
    let (sender, mut latest) = watch::channel(None);
    tokio::task::spawn_blocking(move || read_status(pipe, sender));
    let mut timer = tokio::time::interval(Duration::from_secs(1));
    let mut saved = None;
    loop {
        let done = tokio::select! {
            result = latest.changed() => {
                if result.is_ok() { continue; }
                true
            }
            _ = timer.tick() => false,
        };
        let position = *latest.borrow();
        if let Some(ms) = position {
            if saved != position && bookmark.save(ms).await.is_ok() {
                saved = position;
            }
        }
        if done {
            return;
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
