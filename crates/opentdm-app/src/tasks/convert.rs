//! HLS 完成后的转封装：发布事务已提交后才开始，结果只影响展示；原 TS 在任何结果下都保留。
use super::types::Conversion;
use crate::{
    files::TargetDirectory,
    metadata::{MetadataClient, TaskRow},
};
use opentdm_engine::hls;

use std::{fs::File, io::Read};

const TS_PACKET: usize = 188;

/// 只有无 MAP 的 MPEG-TS 才转换；fMP4 与其他封装保持原文件。
fn is_transport_stream(mut media: &File) -> bool {
    let mut head = [0u8; TS_PACKET + 1];
    media.read_exact(&mut head).is_ok() && head[0] == 0x47 && head[TS_PACKET] == 0x47
}

fn mp4_name(filename: &str) -> Option<String> {
    let stem = filename.rsplit_once('.').map_or(filename, |(stem, _)| stem);
    let name = format!("{stem}.mp4");
    (name != filename && !stem.is_empty()).then_some(name)
}

/// 返回 None 表示不适用；Some 为实际尝试的结果。转换持有独占临时句柄，以不覆盖改名发布。
pub(super) fn after_publish(
    row: &TaskRow,
    dir: &TargetDirectory,
    meta: &MetadataClient,
) -> Option<Conversion> {
    if !hls::is_hls(&row.source_locator) {
        return None;
    }
    let runtime = row.runtime.as_ref()?;
    let media = match dir.published_reader(runtime.work.as_ref()?) {
        Ok(f) => f,
        Err(_) => return Some(Conversion::Failed),
    };
    if !is_transport_stream(&media) {
        return None;
    }
    let target = mp4_name(&runtime.filename)?;
    let lengths = meta
        .hls_segments(row.id.clone())
        .and_then(|p| p.blocking_wait());
    let outcome = match lengths {
        Ok(Some(lengths)) => convert(dir, media, &target, row.total, &lengths),
        _ => Err(()),
    };
    Some(if outcome.is_ok() {
        Conversion::Converted
    } else {
        Conversion::Failed
    })
}
fn convert(
    dir: &TargetDirectory,
    media: File,
    target: &str,
    size: u64,
    lengths: &[u64],
) -> Result<(), ()> {
    let mut offset = 0u64;
    let mut spans = Vec::with_capacity(lengths.len());
    for &length in lengths {
        if length == 0 || length > hls::convert::MAX_SEGMENT {
            return Err(());
        }
        spans.push((offset, length));
        offset = offset.checked_add(length).ok_or(())?;
    }
    if offset != size {
        return Err(());
    }
    dir.ensure_target_available(target).map_err(drop)?;
    let name = format!(".opentdm-{}.mp4.partial", uuid::Uuid::new_v4().simple());
    let file = dir.conversion_output(&name).map_err(drop)?;
    let result = (|| {
        hls::convert::ts_to_mp4_blocking(media, file.try_clone().map_err(drop)?, &spans)
            .map_err(drop)?;
        if file.metadata().map_err(drop)?.len() == 0 {
            return Err(());
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = dir.discard_output(&file, &name);
        return result;
    }
    // Once renamed, the Windows handle designates the final file. Never use it for cleanup.
    dir.publish_output(&file, &name, target).map_err(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf};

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
        assert!(!is_transport_stream(&File::open(plain).unwrap()));
        let short = temp.path().join("short.ts");
        fs::write(&short, [0x47u8; 10]).unwrap();
        assert!(!is_transport_stream(&File::open(short).unwrap()));
        let mut packets = vec![0u8; TS_PACKET * 2];
        packets[0] = 0x47;
        packets[TS_PACKET] = 0x47;
        let ts = temp.path().join("real.ts");
        fs::write(&ts, packets).unwrap();
        assert!(is_transport_stream(&File::open(ts).unwrap()));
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
        let dir = TargetDirectory::open(temp.path()).unwrap();
        let target = temp.path().join("bad.mp4");
        assert!(convert(
            &dir,
            File::open(media).unwrap(),
            "bad.mp4",
            packets.len() as u64,
            &[packets.len() as u64]
        )
        .is_err());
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
        assert!(is_transport_stream(&File::open(&media).unwrap()));
        let dir = TargetDirectory::open(temp.path()).unwrap();
        let partial = temp.path().join(".v.partial");
        let target = temp.path().join("v.mp4");
        convert(&dir, File::open(&media).unwrap(), "v.mp4", size, &[size]).unwrap();
        assert_eq!(&fs::read(&target).unwrap()[4..8], b"ftyp");
        assert!(!partial.exists());
        assert!(media.exists());
        let before = fs::read(&target).unwrap();
        assert!(convert(&dir, File::open(&media).unwrap(), "v.mp4", size, &[size]).is_err());
        assert_eq!(fs::read(&target).unwrap(), before);
    }
}
