//! 批次信封和公开回执；只允许固定字段，原始 URL 不进入回执或 Debug。
use super::types::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchItem {
    pub key: String,
    pub url: String,
    pub filename: Option<String>,
    pub directory: Option<String>,
    pub connections: Option<u8>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchAddRequest {
    #[serde(rename = "batchID")]
    pub batch_id: String,
    pub directory: String,
    pub connections: Option<u8>,
    pub items: Vec<BatchItem>,
}
#[derive(Debug, Clone, Default, Serialize)]
pub struct BatchItemResult {
    pub key: String,
    pub index: usize,
    pub id: String,
    pub filename: String,
    pub field: String,
    pub error: String,
}
#[derive(Debug, Clone, Default, Serialize)]
pub struct BatchAddResult {
    pub items: Vec<BatchItemResult>,
    pub accepted: usize,
    pub rejected: usize,
    pub field: String,
    pub error: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControlAction {
    Pause,
    Resume,
    Retry,
    Remove,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchControlRequest {
    pub action: ControlAction,
    pub ids: Vec<String>,
}
#[derive(Debug, Clone, Default, Serialize)]
pub struct ControlItemResult {
    pub id: String,
    pub error: String,
    pub notice: String,
}
#[derive(Debug, Clone, Default, Serialize)]
pub struct BatchControlResult {
    pub items: Vec<ControlItemResult>,
    pub error: String,
}

/// 与既有草稿契约一致，身份是 8～80 字节的安全 ASCII，不能用 URL 或位置代替。
fn valid_key(key: &str) -> bool {
    (8..=80).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}
/// 字段错误只返回受控名字，避免把含凭据的输入拼接进结果。
pub(super) fn invalid(field: &'static str) -> ServiceError {
    ServiceError {
        code: ErrorCode::InvalidInput,
        field: Some(field),
    }
}
impl BatchAddRequest {
    /// 先检查整批身份、条目数和原始 UTF-8 输入总量，所有信封失败都发生在任何副作用前。
    pub(super) fn validate(&mut self) -> Result<[u8; 32]> {
        if !valid_key(&self.batch_id) || !(1..=100).contains(&self.items.len()) {
            return Err(invalid("urls"));
        }
        // 默认并发是整批信封条件；单项覆盖值仍由单项入口独立裁决。
        if self.connections.is_some_and(|n| !(1..=32).contains(&n)) {
            return Err(invalid("connections"));
        }
        let mut bytes = self.directory.len();
        let mut keys = HashSet::new();
        for item in &self.items {
            if !valid_key(&item.key) || !keys.insert(&item.key) {
                return Err(invalid("urls"));
            }
            // 饱和累加防溢出；空白也计入原始输入，不能靠 trim 绕过总量边界。
            bytes = bytes
                .saturating_add(item.url.len())
                .saturating_add(item.filename.as_ref().map_or(0, String::len))
                .saturating_add(item.directory.as_ref().map_or(0, String::len));
            if bytes > 256 * 1024 {
                return Err(invalid("urls"));
            }
        }
        // 空行由草稿层忽略；已经带 key 的空 URL 保留位置并作为单项拒绝，不能静默缩短回执。
        self.directory = self.directory.trim().to_owned();
        for item in &mut self.items {
            item.url = item.url.trim().to_owned();
            item.directory = item.directory.take().map(|value| value.trim().to_owned());
        }
        // 同一在途快照共用执行和回执；持久幂等仍以每项派生 key 为准，无需新增批次表。
        let encoded = serde_json::to_vec(self).map_err(|_| invalid("urls"))?;
        Ok(Sha256::digest(encoded).into())
    }
    /// 子项覆盖默认值后交给单项入口，修正和子集重试仍派生同一个持久提交身份。
    pub(super) fn input(&self, item: &BatchItem) -> Result<AddRequest> {
        if item.url.len() > 8 * 1024 {
            return Err(invalid("url"));
        }
        // NUL 分隔的两段 ASCII 身份无拼接歧义，摘要长度固定且满足持久 submission 的约束。
        let digest = Sha256::digest(format!("{}\0{}", self.batch_id, item.key));
        Ok(AddRequest {
            submission: format!("batch-{digest:x}"),
            url: item.url.clone(),
            directory: item
                .directory
                .as_ref()
                .filter(|value| !value.is_empty())
                .unwrap_or(&self.directory)
                .into(),
            filename: item.filename.clone(),
            connections: item.connections.or(self.connections),
        })
    }
}
impl BatchControlRequest {
    /// 不去重或扩大选择；重复／超限／非法身份整批拒绝，合法但不存在的 ID 留给逐项结果。
    pub(super) fn validate(&self) -> Result<()> {
        if !(1..=10000).contains(&self.ids.len()) {
            return Err(invalid("ids"));
        }
        let mut seen = HashSet::new();
        for id in &self.ids {
            // 身份长度与单项持久键边界一致；不要求它已经存在，未找到仍必须有逐项回执。
            if id.is_empty()
                || id.len() > 128
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                || !seen.insert(id)
            {
                return Err(invalid("ids"));
            }
        }
        Ok(())
    }
}
impl BatchAddResult {
    /// 信封拒绝不构造逐项结果，也不将未执行条目计为已经逐项拒绝。
    pub(super) fn rejected(error: ServiceError) -> Self {
        Self {
            field: error.field.unwrap_or("form").into(),
            error: error.to_string(),
            ..Self::default()
        }
    }
}
impl BatchControlResult {
    /// 删除尚未接入等整体拒绝保留明确错误，不执行列表移除或停止任务。
    pub(super) fn rejected(error: ServiceError) -> Self {
        Self {
            error: error.to_string(),
            ..Self::default()
        }
    }
}
