//! Preserve the raw info dictionary. Its exact bencoded bytes determine the info hash.
use reqwest::Url;

pub const MAX_TRACKERS: usize = 128;

pub fn address(input: &str) -> Option<Url> {
    if input.len() > 2048 || input.chars().any(char::is_control) {
        return None;
    }
    let parsed = Url::parse(input).ok()?;
    (matches!(parsed.scheme(), "http" | "https" | "udp")
        && parsed.host().is_some()
        && parsed.fragment().is_none())
    .then_some(parsed)
}

pub fn label(input: &str) -> Option<String> {
    let url = address(input)?;
    Some(format!(
        "{}://{}{}",
        url.scheme(),
        url.host()?,
        url.port().map(|p| format!(":{p}")).unwrap_or_default()
    ))
}

pub fn extract(torrent: &[u8]) -> Option<Vec<String>> {
    extract_with_limit(torrent).map(|(urls, _)| urls)
}

/// 只有遇到额外的有效且不同的地址，预览才提示截断。
pub fn extract_with_limit(torrent: &[u8]) -> Option<(Vec<String>, bool)> {
    let parsed = librqbit::torrent_from_bytes(torrent).ok()?;
    let mut urls = Vec::new();
    for raw in parsed.iter_announce() {
        let Some(url) = std::str::from_utf8(raw.as_ref()).ok().and_then(address) else {
            continue;
        };
        let url = url.to_string();
        if !urls.contains(&url) {
            if urls.len() == MAX_TRACKERS {
                return Some((urls, true));
            }
            urls.push(url);
        }
    }
    Some((urls, false))
}

pub fn replace(torrent: &[u8], urls: &[String]) -> Option<Vec<u8>> {
    let parsed = librqbit::torrent_from_bytes(torrent).ok()?;
    let mut output = vec![b'd'];
    let string = |out: &mut Vec<u8>, value: &str| {
        out.extend(value.len().to_string().bytes());
        out.push(b':');
        out.extend(value.bytes());
    };
    if let Some(first) = urls.first() {
        output.extend(b"8:announce");
        string(&mut output, first);
        output.extend(b"13:announce-listll");
        for url in urls {
            string(&mut output, url);
        }
        output.extend(b"ee");
    }
    // Keep the filename encoding from the original envelope as well.
    if let Some(encoding) = parsed.encoding {
        output.extend(b"8:encoding");
        let raw = encoding.as_ref();
        output.extend(raw.len().to_string().bytes());
        output.push(b':');
        output.extend(raw);
    }
    output.extend(b"4:info");
    output.extend_from_slice(parsed.info.raw_bytes.as_ref());
    output.push(b'e');
    Some(output)
}
