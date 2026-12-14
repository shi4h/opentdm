use crate::files::{self, WorkFile};
use opentdm_engine::writer::{IoFailure, WriteTarget};

/// 适配器只拥有已经核验的工作对象，不把平台文件层或数据库反向依赖注入引擎。
pub struct FileTarget {
    work: WorkFile,
    identity: String,
}
impl FileTarget {
    /// 固定身份键和工作对象一起移动到写线程，避免构造一个与实际文件不同的声明身份。
    pub fn new(work: WorkFile) -> Self {
        let identity = work.identity_key();
        Self { work, identity }
    }
    /// 等写线程结束后才取回工作对象，后续发布仍需应用持久意图裁决。
    pub fn into_work(self) -> WorkFile {
        self.work
    }
}
impl WriteTarget for FileTarget {
    /// 返回创建适配器时固定的真实对象键，文件层每次实际操作仍会再次核验身份。
    fn identity(&self) -> &str {
        &self.identity
    }
    /// 实际文件长度用于检查已保存前缀是否越过文件末端，不用于推断下载进度。
    fn actual_length(&mut self) -> Result<u64, IoFailure> {
        self.work.actual_length().map_err(map_error)
    }
    /// WorkFile 已循环处理短写，返回成功才确认完整输入片段。
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), IoFailure> {
        self.work.write_at(offset, bytes).map_err(map_error)
    }
    fn read_at(&mut self, offset: u64, bytes: &mut [u8]) -> Result<usize, IoFailure> {
        self.work.read_at(offset, bytes).map_err(map_error)
    }
    /// 同步调用完成后引擎才能生成 SyncProof，错误只保留受控系统类别。
    fn sync_all(&mut self) -> Result<(), IoFailure> {
        self.work.sync_all().map_err(map_error)
    }
}
/// 受控映射保留原生 I/O 码，不把文件路径或平台错误文本放进网络／界面诊断。
fn map_error(error: files::Error) -> IoFailure {
    use std::io::ErrorKind;
    match error {
        files::Error::Io { kind, code, .. } => IoFailure { kind, code },
        files::Error::Unavailable { code, .. } => IoFailure {
            kind: ErrorKind::NotConnected,
            code: Some(code),
        },
        _ => IoFailure {
            kind: ErrorKind::InvalidData,
            code: None,
        },
    }
}
