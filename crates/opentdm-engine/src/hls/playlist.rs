//! HLS 清单解析：只接受点播、整段（无 BYTERANGE）、无加密或 AES-128；其余形态明确拒绝，不猜测。
use crate::http::{Error, Failure, Result, Stage};
use m3u8_rs::{KeyMethod, Playlist};
use reqwest::Url;

pub const MAX_SEGMENTS: usize = 50_000;

/// 一段内容在清单中的声明；大小在探测后才知道。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub url: String,
    pub key: Option<KeyRef>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyRef {
    pub url: String,
    pub iv: [u8; 16],
}

pub enum Parsed {
    /// 主清单：按带宽从高到低排列的变体地址。
    Variants(Vec<String>),
    /// 媒体清单：初始化段（若有）与按序分段。
    Media {
        pieces: Vec<Piece>,
        fragmented: bool,
    },
}

fn invalid() -> Error {
    Error::new(Stage::Input, Failure::InvalidMetadata)
}
fn unsupported() -> Error {
    Error::new(Stage::Input, Failure::Unsupported)
}

/// 解析库对不带 IV 的 `METHOD=NONE` 会误报错，先补上无意义的 IV。
fn patch_none_keys(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    for line in text.lines() {
        out.push_str(line);
        if line.starts_with("#EXT-X-KEY:") && line.contains("METHOD=NONE") && !line.contains("IV=")
        {
            out.push_str(",IV=0x00000000000000000000000000000000");
        }
        out.push('\n');
    }
    out
}

fn resolve(base: &Url, reference: &str) -> Result<String> {
    let url = base.join(reference).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(invalid());
    }
    Ok(url.to_string())
}

fn parse_iv(text: &str) -> Result<[u8; 16]> {
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .ok_or_else(invalid)?;
    if digits.is_empty()
        || digits.len() > 32
        || !digits.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(invalid());
    }
    let value = u128::from_str_radix(digits, 16).map_err(|_| invalid())?;
    Ok(value.to_be_bytes())
}

/// `base` 是清单最终地址，相对引用据此解析。
pub fn parse(bytes: &[u8], base: &str) -> Result<Parsed> {
    let base = Url::parse(base).map_err(|_| invalid())?;
    let text = std::str::from_utf8(bytes).map_err(|_| invalid())?;
    if !text.trim_start().starts_with("#EXTM3U") {
        return Err(invalid());
    }
    let patched = patch_none_keys(text);
    match m3u8_rs::parse_playlist_res(patched.as_bytes()).map_err(|_| invalid())? {
        Playlist::MasterPlaylist(master) => {
            let mut variants: Vec<_> = master.variants.iter().filter(|v| !v.is_i_frame).collect();
            variants.sort_by_key(|variant| std::cmp::Reverse(variant.bandwidth));
            let urls = variants
                .into_iter()
                .map(|variant| resolve(&base, &variant.uri))
                .collect::<Result<Vec<_>>>()?;
            if urls.is_empty() {
                return Err(invalid());
            }
            Ok(Parsed::Variants(urls))
        }
        Playlist::MediaPlaylist(media) => {
            if !media.end_list || media.i_frames_only {
                return Err(unsupported());
            }
            if media.segments.is_empty() || media.segments.len() > MAX_SEGMENTS {
                return Err(invalid());
            }
            let mut pieces = Vec::with_capacity(media.segments.len() + 1);
            let mut fragmented = false;
            let mut init: Option<String> = None;
            let mut active_key: Option<m3u8_rs::Key> = None;
            let mut active_map: Option<m3u8_rs::Map> = None;
            for (index, segment) in media.segments.iter().enumerate() {
                if segment.byte_range.is_some() {
                    return Err(unsupported());
                }
                if segment.key.is_some() {
                    active_key = segment.key.clone();
                }
                if segment.map.is_some() {
                    active_map = segment.map.clone();
                }
                let key = match &active_key {
                    None => None,
                    Some(key) => match &key.method {
                        KeyMethod::None => None,
                        KeyMethod::AES128 => {
                            if key
                                .keyformat
                                .as_deref()
                                .is_some_and(|format| format != "identity")
                            {
                                return Err(unsupported());
                            }
                            let uri = key.uri.as_deref().ok_or_else(invalid)?;
                            let iv = match &key.iv {
                                Some(text) => parse_iv(text)?,
                                None => {
                                    (u128::from(media.media_sequence) + index as u128).to_be_bytes()
                                }
                            };
                            Some(KeyRef {
                                url: resolve(&base, uri)?,
                                iv,
                            })
                        }
                        _ => return Err(unsupported()),
                    },
                };
                if let Some(map) = &active_map {
                    if map.byte_range.is_some() {
                        return Err(unsupported());
                    }
                    let url = resolve(&base, &map.uri)?;
                    if init.as_deref() != Some(url.as_str()) {
                        init = Some(url.clone());
                        fragmented = true;
                        pieces.push(Piece {
                            url,
                            key: key.clone(),
                        });
                    }
                }
                pieces.push(Piece {
                    url: resolve(&base, &segment.uri)?,
                    key,
                });
            }
            Ok(Parsed::Media { pieces, fragmented })
        }
    }
}
