//! HLS 完成后的转封装：发布事务已提交后才开始，结果只影响展示；原 TS 在任何结果下都保留。
use super::types::Conversion;
use crate::metadata::TaskRow;
use opentdm_engine::hls;

use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

const TS_PACKET: usize = 188;

/// 只有无 MAP 的 MPEG-TS 才转换；fMP4 与其他封装保持原文件。
fn is_transport_stream(path: &Path) -> bool {
    let mut head = [0u8; TS_PACKET + 1];
    fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut head))
        .is_ok()
        && head[0] == 0x47
        && head[TS_PACKET] == 0x47
}

fn mp4_name(filename: &str) -> Option<String> {
    let stem = filename.rsplit_once('.').map_or(filename, |(stem, _)| stem);
    let name = format!("{stem}.mp4");
    (name != filename && !stem.is_empty()).then_some(name)
}

/// 返回 None 表示不适用；Some 为实际尝试的结果。输出先写内部临时名，再以不覆盖的硬链接发布。
pub(super) fn after_publish(row: &TaskRow) -> Option<Conversion> {
    if !hls::is_hls(&row.source_locator) {
        return None;
    }
    let runtime = row.runtime.as_ref()?;
    let directory = PathBuf::from(&runtime.directory);
    let media = directory.join(&runtime.filename);
    if !is_transport_stream(&media) {
        return None;
    }
    let target = directory.join(mp4_name(&runtime.filename)?);
    let temp = directory.join(format!(".opentdm-{}.mp4.partial", row.id));
    let outcome = convert(&media, &temp, &target, row.total);
    if outcome.is_err() {
        drop(fs::remove_file(&temp));
    }
    Some(match outcome {
        Ok(()) => Conversion::Converted,
        Err(()) => Conversion::Failed,
    })
}

fn convert(media: &Path, temp: &Path, target: &Path, size: u64) -> Result<(), ()> {
    if target.symlink_metadata().is_ok() {
        return Err(());
    }
    drop(fs::remove_file(temp));
    hls::convert::ts_to_mp4_blocking(media, temp, &[(0, size)]).map_err(drop)?;
    if fs::metadata(temp).map_err(drop)?.len() == 0 {
        return Err(());
    }
    fs::hard_link(temp, target).map_err(drop)?;
    fs::remove_file(temp).map_err(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mp4_name_replaces_extension_and_rejects_degenerate_names() {
        assert_eq!(mp4_name("a.ts").as_deref(), Some("a.mp4"));
        assert_eq!(mp4_name("video").as_deref(), Some("video.mp4"));
        assert_eq!(mp4_name("a.mp4"), None);
        assert_eq!(mp4_name(".ts"), None);
    }

    #[test]
    fn only_real_transport_streams_are_converted() {
        let temp = tempfile::tempdir().unwrap();
        let plain = temp.path().join("plain.ts");
        fs::write(&plain, vec![0u8; 1000]).unwrap();
        assert!(!is_transport_stream(&plain));
        let short = temp.path().join("short.ts");
        fs::write(&short, [0x47u8; 10]).unwrap();
        assert!(!is_transport_stream(&short));
        let mut packets = vec![0u8; TS_PACKET * 2];
        packets[0] = 0x47;
        packets[TS_PACKET] = 0x47;
        let ts = temp.path().join("real.ts");
        fs::write(&ts, packets).unwrap();
        assert!(is_transport_stream(&ts));
    }

    #[test]
    fn garbage_input_fails_and_leaves_no_output() {
        let temp = tempfile::tempdir().unwrap();
        let media = temp.path().join("bad.ts");
        let mut packets = vec![0u8; TS_PACKET * 4];
        for i in 0..4 {
            packets[i * TS_PACKET] = 0x47;
        }
        fs::write(&media, &packets).unwrap();
        let temp_out = temp.path().join("t.partial");
        let target = temp.path().join("bad.mp4");
        assert!(convert(&media, &temp_out, &target, packets.len() as u64).is_err());
        assert!(!target.exists());
    }

    #[test]
    fn fixture_converts_once_and_never_overwrites() {
        let Ok(dir) = std::env::var("OPENTDM_HLS_FIXTURE") else {
            return;
        };
        let source = PathBuf::from(dir).join("joined.ts");
        if !source.exists() {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let media = temp.path().join("v.ts");
        fs::copy(&source, &media).unwrap();
        let size = fs::metadata(&media).unwrap().len();
        assert!(is_transport_stream(&media));
        let partial = temp.path().join(".v.partial");
        let target = temp.path().join("v.mp4");
        convert(&media, &partial, &target, size).unwrap();
        assert_eq!(&fs::read(&target).unwrap()[4..8], b"ftyp");
        assert!(!partial.exists());
        assert!(media.exists());
        let before = fs::read(&target).unwrap();
        assert!(convert(&media, &partial, &target, size).is_err());
        assert_eq!(fs::read(&target).unwrap(), before);
    }
}
