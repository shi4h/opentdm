use super::{retry, types::*};
use reqwest::header::HeaderMap;
use std::time::{Duration, SystemTime};

/// 单值协议字段拒绝重复，防止不同代理对重复长度／版本的解释不一致。
pub(super) fn single<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>> {
    let mut values = headers.get_all(name).iter();
    let value = values
        .next()
        .map(|value| {
            value
                .to_str()
                .map_err(|_| Error::new(Stage::Headers, Failure::InvalidRange))
        })
        .transpose()?;
    if values.next().is_some() {
        return Err(Error::new(Stage::Headers, Failure::InvalidRange));
    }
    Ok(value)
}

/// 自动解压关闭后仍核对服务端编码，不能把编码字节按原文件 Range 偏移写入。
pub(super) fn identity_encoding(headers: &HeaderMap) -> Result<()> {
    if single(headers, "content-encoding")?
        .is_some_and(|value| !value.eq_ignore_ascii_case("identity"))
    {
        return Err(Error::new(Stage::Headers, Failure::Encoding));
    }
    if single(headers, "content-type")?.is_some_and(|value| {
        value
            .to_ascii_lowercase()
            .starts_with("multipart/byteranges")
    }) {
        return Err(Error::new(Stage::Headers, Failure::InvalidRange));
    }
    Ok(())
}

/// 只接受有界十进制整数，避免负数、加号和超安全整数经桥接丢失精度。
fn number(value: &str) -> Option<u64> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok().filter(|number| *number <= MAX_BYTES)
}

/// Content-Length 可缺省由区间提供长度，但存在时必须合法且与区间一致。
pub(super) fn length(headers: &HeaderMap) -> Result<Option<u64>> {
    single(headers, "content-length")?
        .map(|value| {
            number(value).ok_or_else(|| Error::new(Stage::Headers, Failure::InvalidLength))
        })
        .transpose()
}

/// 将 HTTP 闭区间转为内部半开区间；未知总长或超出总长均不能作为恢复依据。
pub(super) fn content_range(headers: &HeaderMap) -> Result<(ByteRange, u64)> {
    let parsed = single(headers, "content-range")?.and_then(|value| {
        let (bounds, total) = value.strip_prefix("bytes ")?.split_once('/')?;
        let (start, end) = bounds.split_once('-')?;
        let (start, end, total) = (number(start)?, number(end)?, number(total)?);
        (start <= end && end < total).then_some((
            ByteRange {
                start,
                end: end + 1,
            },
            total,
        ))
    });
    parsed.ok_or_else(|| Error::new(Stage::Headers, Failure::InvalidRange))
}

/// 强 ETag 优先；日期只有满足 RFC 的至少 60 秒独立 Date 间隔时才可视作强校验器。
pub(super) fn validator(headers: &HeaderMap) -> Result<Option<Validator>> {
    if let Some(value) = single(headers, "etag")? {
        let bytes = value.as_bytes();
        if bytes.len() >= 2
            && bytes.len() <= 1024
            && bytes[0] == b'"'
            && bytes[bytes.len() - 1] == b'"'
            && bytes[1..bytes.len() - 1]
                .iter()
                .all(|byte| *byte >= 0x21 && *byte != b'"' && *byte != 0x7f)
        {
            return Ok(Some(Validator::Etag(value.into())));
        }
    }
    let modified = single(headers, "last-modified")?;
    let date = single(headers, "date")?;
    if let (Some(modified), Some(date)) = (modified, date) {
        if let (Ok(modified_at), Ok(date_at)) = (
            httpdate::parse_http_date(modified),
            httpdate::parse_http_date(date),
        ) {
            if date_at
                .duration_since(modified_at)
                .is_ok_and(|age| age >= Duration::from_secs(60))
            {
                return Ok(Some(Validator::Modified(modified.into())));
            }
        }
    }
    Ok(None)
}

/// 已采用校验器的请求必须得到同一版本确认；缺失也不能默认相同，防止错误忽略 If-Range。
pub(super) fn check_validator(headers: &HeaderMap, expected: &Validator) -> Result<()> {
    let name = match expected {
        Validator::Etag(_) => "etag",
        Validator::Modified(_) => "last-modified",
    };
    if single(headers, name)? != Some(expected.value()) {
        return Err(Error::new(Stage::Headers, Failure::SourceChanged));
    }
    Ok(())
}

/// 返回可遵守的重试等待，纯时间解析便于受控测试日期与超长等待，不实际等待十分钟。
pub(super) fn retry_delay(headers: &HeaderMap) -> Result<Option<Duration>> {
    Ok(single(headers, "retry-after")?
        .and_then(|value| retry::retry_after(value, SystemTime::now())))
}

/// 保留 filename*／filename 的常见标准语义，处理引号内分号和转义；非法目标由应用拒绝。
pub(super) fn filename(headers: &HeaderMap, url: &reqwest::Url) -> Result<String> {
    let mut plain = None;
    let mut extended = None;
    if let Some(header) =
        single(headers, "content-disposition")?.filter(|value| value.len() <= 8192)
    {
        let mut parts = Vec::new();
        let mut part = String::new();
        let mut quoted = false;
        let mut escaped = false;
        for character in header.chars() {
            if escaped {
                part.push(character);
                escaped = false;
                continue;
            }
            if quoted && character == '\\' {
                escaped = true;
                continue;
            }
            if character == '"' {
                quoted = !quoted;
                continue;
            }
            if character == ';' && !quoted {
                parts.push(std::mem::take(&mut part));
            } else {
                part.push(character);
            }
        }
        parts.push(part);
        if !quoted && !escaped {
            for part in parts.into_iter().skip(1) {
                if let Some((key, value)) = part.split_once('=') {
                    let value = value.trim();
                    if key.trim().eq_ignore_ascii_case("filename") {
                        plain = Some(value.to_owned());
                    }
                    if key.trim().eq_ignore_ascii_case("filename*") {
                        let values: Vec<_> = value.splitn(3, '\'').collect();
                        if values.len() == 3 && values[0].eq_ignore_ascii_case("utf-8") {
                            extended = percent_encoding::percent_decode_str(values[2])
                                .decode_utf8()
                                .ok()
                                .map(|v| v.into_owned());
                        }
                    }
                }
            }
        }
    }
    if let Some(name) = extended.or(plain).filter(|value| !value.is_empty()) {
        return Ok(name);
    }
    let name = url
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .unwrap_or("");
    Ok(percent_encoding::percent_decode_str(name)
        .decode_utf8()
        .ok()
        .filter(|value| !value.is_empty())
        .map_or_else(|| "download.bin".into(), |value| value.into_owned()))
}
