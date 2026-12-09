//! 种子内名称净化：拒绝而不是静默改写，避免两个不同文件被净化成同名。
use super::{Error, Result};

const MAX_COMPONENT: usize = 255;
const MAX_DEPTH: usize = 32;

fn valid_component(part: &str) -> bool {
    !part.is_empty()
        && part.len() <= MAX_COMPONENT
        && part != "."
        && part != ".."
        && !part.ends_with(['.', ' '])
        && !part.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
}

/// 任务子目录名取自种子名；不合规直接拒绝，由调用方决定改用哈希名。
pub fn folder_name(name: &str) -> Result<String> {
    if valid_component(name) {
        Ok(name.to_owned())
    } else {
        Err(Error::UnsafeName)
    }
}

/// 文件路径分量必须逐个合规；返回以 `/` 连接的相对路径，用于登记和展示。
pub fn relative_path(parts: &[String]) -> Result<String> {
    if parts.is_empty() || parts.len() > MAX_DEPTH || !parts.iter().all(|part| valid_component(part)) {
        return Err(Error::UnsafeName);
    }
    Ok(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn rejects_traversal_and_separators() {
        for bad in ["..", ".", "", "a/b", "a\\b", "x\0y", "name.", "name ", "a:b"] {
            assert_eq!(folder_name(bad), Err(Error::UnsafeName), "{bad:?}");
        }
        assert_eq!(relative_path(&parts(&["ok", "..", "x"])), Err(Error::UnsafeName));
        assert_eq!(relative_path(&[]), Err(Error::UnsafeName));
    }

    #[test]
    fn accepts_ordinary_names() {
        assert_eq!(folder_name("Album 2024").unwrap(), "Album 2024");
        assert_eq!(relative_path(&parts(&["sub", "b.bin"])).unwrap(), "sub/b.bin");
        assert_eq!(relative_path(&parts(&["歌曲.flac"])).unwrap(), "歌曲.flac");
    }

    #[test]
    fn rejects_excess_depth() {
        let deep: Vec<String> = (0..40).map(|i| format!("d{i}")).collect();
        assert_eq!(relative_path(&deep), Err(Error::UnsafeName));
    }
}
