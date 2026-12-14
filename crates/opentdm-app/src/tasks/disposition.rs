//! 阻塞文件协调工作由任务服务跟踪，每次只接受一份持久任务上下文。
use super::{convert, prepare::file_error, types::*};
use crate::{
    files::{self, TargetDirectory},
    metadata::{MetadataClient, TaskRow, TaskVersion},
};

use std::{io, path::Path};

/// 从已经绑定的登记核对任务、创建代次、卷、最终名称与预期大小，防止串任务操作。
pub(super) fn context(row: &TaskRow) -> Result<(&crate::metadata::RuntimeRecord, TargetDirectory)> {
    let runtime = row
        .runtime
        .as_ref()
        .ok_or(ServiceError::new(ErrorCode::RecoveryUnavailable))?;
    let dir = TargetDirectory::open(Path::new(&runtime.directory)).map_err(file_error)?;
    if &runtime.directory_identity != dir.identity() {
        return Err(ServiceError::new(ErrorCode::IdentityConflict));
    }
    if let Some(work) = &runtime.work {
        if work.task_id != row.id
            || work.directory != runtime.directory_identity
            || work.final_name != runtime.filename
            || work.expected_size != row.total
            || Some(work.generation) != runtime.creation_generation
        {
            return Err(ServiceError::new(ErrorCode::IdentityConflict));
        }
    }
    Ok((runtime, dir))
}
/// 只在固定目录内相对打开工作名得到 NotFound 时认可缺失，路径／卷失联由 context 拒绝。
fn missing(error: &files::Error) -> bool {
    matches!(
        error,
        files::Error::Io {
            kind: io::ErrorKind::NotFound,
            ..
        }
    )
}

/// 内容齐备后先保存发布意图，再不覆盖改名；重启后已有意图必须匹配原摘要和实际对象。
pub(super) fn publish(meta: &MetadataClient, row: &TaskRow) -> Result<Option<Conversion>> {
    let (runtime, dir) = context(row)?;
    let record = runtime
        .work
        .clone()
        .ok_or(ServiceError::new(ErrorCode::RecoveryUnavailable))?;
    let v = TaskVersion {
        task_id: row.id.clone(),
        generation: row.generation,
    };
    let previous = meta.publish_digest(v.clone())?.blocking_wait()?;
    match dir.reopen_work(record.clone()) {
        Ok(mut work) => {
            dir.ensure_target_available(&record.final_name)
                .map_err(file_error)?;
            work.sync_all().map_err(file_error)?;
            let digest = work.digest().map_err(file_error)?;
            opentdm_engine::http::verify_publish_digest(&row.source_locator, &digest)
                .map_err(super::prepare::http_error)?;
            // 旧意图存在时不可更新摘要来接受外部改写的工作文件。
            meta.record_publish(v.clone(), record, digest)?
                .blocking_wait()?;
            boundary("intent");
            work.publish().map_err(file_error)?;
            boundary("rename");
            #[cfg(test)]
            wait_after_rename(&row.id);
            meta.confirm_publish(v)?.blocking_wait()?;
        }
        Err(error) if missing(&error) && previous.is_some() => {
            // 改名后的异常窗口，最终句柄仅允许读共享，持有直到完成事务提交。
            let mut file = dir.published_reader(&record).map_err(file_error)?;
            let digest = files::content_digest(&mut file).map_err(file_error)?;
            opentdm_engine::http::verify_publish_digest(&row.source_locator, &digest)
                .map_err(super::prepare::http_error)?;
            meta.record_publish(v.clone(), record, digest)?
                .blocking_wait()?;
            meta.confirm_publish(v)?.blocking_wait()?;
        }
        Err(error) => return Err(file_error(error)),
    }
    boundary("completed");
    Ok(convert::after_publish(row, &dir, meta))
}
#[cfg(test)]
type RenameGate = (
    String,
    std::sync::mpsc::SyncSender<()>,
    std::sync::mpsc::Receiver<()>,
);
#[cfg(test)]
pub(super) static RENAME_GATE: std::sync::Mutex<Option<RenameGate>> = std::sync::Mutex::new(None);
#[cfg(test)]
/// 仅匹配测试安排的任务，在改名和最终提交间保留一个可控窗口。
fn wait_after_rename(id: &str) {
    let gate = RENAME_GATE.lock().unwrap().take_if(|gate| gate.0 == id);
    if let Some((_, entered, release)) = gate {
        entered.send(()).unwrap();
        release
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
    }
}
/// 子进程短测在真实事务边界中止进程，产品构建不读取故障注入环境。
#[inline]
fn boundary(_stage: &str) {
    #[cfg(test)]
    if std::env::var("OPENTDM_TEST_PUBLICATION_BOUNDARY").as_deref() == Ok(_stage) {
        std::process::exit(81);
    }
}
/// 删除只在生产和写者已退出后运行；固定目录中已缺失的登记工作对象允许重放清理。
pub(super) fn cleanup(meta: &MetadataClient, row: &TaskRow) -> Result<()> {
    let v = TaskVersion {
        task_id: row.id.clone(),
        generation: row.generation,
    };
    if !meta.keep_published(v.clone())?.blocking_wait()? {
        let runtime = row
            .runtime
            .as_ref()
            .ok_or(ServiceError::new(ErrorCode::RecoveryUnavailable))?;
        if runtime.phase != "registered" {
            let (runtime, dir) = context(row)?;
            if let Some(record) = &runtime.work {
                match dir.reopen_work(record.clone()) {
                    Ok(mut work) => work.remove().map_err(file_error)?,
                    Err(error) if missing(&error) => {}
                    Err(error) => return Err(file_error(error)),
                }
            } else {
                // 创建中断时只允许证明预定名缺失；同名未知对象保留并阻止释放名额。
                dir.confirm_uncreated(
                    &row.id,
                    runtime
                        .creation_generation
                        .ok_or(ServiceError::new(ErrorCode::RecoveryUnavailable))?,
                )
                .map_err(file_error)?;
            }
        }
    }
    meta.confirm_cleanup(v)?.blocking_wait()?;
    Ok(())
}
