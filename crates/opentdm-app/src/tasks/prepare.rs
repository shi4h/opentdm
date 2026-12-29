use super::types::*;
use crate::{
    download::{PreparedDownload, PreparedRequest},
    files::{self, CreateWork, TargetDirectory},
    metadata::{self, MetadataClient},
};
use opentdm_engine::{
    ftp, hls,
    http::{self, CancellationToken, HttpEngine, Source},
    transfer::RangedPlan,
    writer::BufferBudget,
};
use sha2::{Digest, Sha256};
use std::path::PathBuf;

#[derive(Clone)]
pub(crate) struct ValidatedAdd {
    pub cloud: Option<Box<metadata::cloud::Binding>>,
    pub key: String,
    pub url: String,
    pub directory: PathBuf,
    pub filename: Option<String>,
    pub connections: u8,
    pub fingerprint: [u8; 32],
}
pub(crate) struct ProbedAdd {
    pub input: ValidatedAdd,
    pub source: Origin,
    pub target: TargetDirectory,
    pub filename: String,
    pub target_key: String,
}
#[derive(Clone)]
pub(crate) struct Resources {
    pub cloud: metadata::cloud::CloudService,
    pub metadata: MetadataClient,
    pub http: HttpEngine,
    pub ftp_pool: http::limit::RequestLimiter,
    pub budget: BufferBudget,
}

/// 已探测的可信来源；HTTP、FTP 与 HLS 共用同一套登记、恢复与区间下载流程。
#[derive(Clone)]
pub(crate) enum Origin {
    Http(Source),
    Cloud([u8; 32], u64),
    Ftp(ftp::Source),
    Hls(hls::Source),
}
impl Origin {
    pub fn identity_digest(&self) -> [u8; 32] {
        match self {
            Self::Cloud(version, _) => *version,
            Self::Http(source) => source.identity_digest(),
            Self::Ftp(source) => source.identity_digest(),
            Self::Hls(source) => source.identity_digest(),
        }
    }
    pub fn size(&self) -> u64 {
        match self {
            Self::Cloud(_, size) => *size,
            Self::Http(source) => source.size(),
            Self::Ftp(source) => source.size(),
            Self::Hls(source) => source.size(),
        }
    }
    pub fn can_resume(&self) -> bool {
        match self {
            Self::Cloud(..) => true,
            Self::Http(source) => source.can_resume(),
            Self::Ftp(source) => source.can_resume(),
            Self::Hls(source) => source.can_resume(),
        }
    }
    pub fn suggested_filename(&self) -> &str {
        match self {
            Self::Cloud(..) => "",
            Self::Http(source) => source.suggested_filename(),
            Self::Ftp(source) => source.suggested_filename(),
            Self::Hls(source) => source.suggested_filename(),
        }
    }
    pub fn ranges(&self) -> Vec<http::ByteRange> {
        match self {
            Self::Cloud(..) => Vec::new(),
            Self::Http(source) => source.ranges(),
            Self::Ftp(source) => source.ranges(),
            Self::Hls(source) => source.ranges(),
        }
    }
    /// 入库地址：模型用固定提交定位，FTP 用脱敏地址，其余沿用提交原文。
    pub fn locator(&self, submitted: &str) -> String {
        match self {
            Self::Cloud(..) => submitted.to_owned(),
            Self::Http(source) => source.hf_locator().unwrap_or_else(|| submitted.to_owned()),
            Self::Ftp(source) => source.locator().to_owned(),
            Self::Hls(source) => source.locator().to_owned(),
        }
    }
    /// 只有 FTP 来源带账号口令，需要单独保存。
    pub fn login(&self) -> Option<(String, String)> {
        match self {
            Self::Cloud(..) | Self::Http(_) => None,
            Self::Hls(_) => None,
            Self::Ftp(source) => source.login(),
        }
    }
    pub fn plan(
        self,
        engine: &HttpEngine,
        connections: u8,
        layout: Vec<http::ByteRange>,
    ) -> http::Result<std::sync::Arc<dyn RangedPlan>> {
        Ok(match self {
            Self::Cloud(..) => unreachable!("网盘在执行前须解析为 HTTP 来源"),
            Self::Http(source) => {
                std::sync::Arc::new(engine.plan_with_layout(source, connections, layout)?)
                    as std::sync::Arc<dyn RangedPlan>
            }
            Self::Ftp(source) => std::sync::Arc::new(source.plan(connections, layout)?),
            Self::Hls(source) => std::sync::Arc::new(source.plan(engine, connections, layout)?),
        })
    }
}

/// 在任何 I/O 前统一输入与指纹，默认八路和显式八路是相同业务请求。
pub(crate) fn validate(input: AddRequest) -> Result<ValidatedAdd> {
    if input.submission.is_empty()
        || input.submission.len() > 128
        || !input
            .submission
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(ServiceError {
            code: ErrorCode::InvalidInput,
            field: Some("submission"),
        });
    }
    let url = if ftp::source::is_ftp(&input.url) {
        ftp::parse(&input.url).map(|_| input.url.trim().to_owned())
    } else {
        http::normalize_locator(&input.url)
    }
    .map_err(|_| ServiceError {
        code: ErrorCode::InvalidInput,
        field: Some("url"),
    })?;
    let connections = input.connections.unwrap_or(8);
    if !(1..=32).contains(&connections) {
        return Err(ServiceError {
            code: ErrorCode::InvalidInput,
            field: Some("connections"),
        });
    }
    let path = input
        .directory
        .to_str()
        .filter(|path| input.directory.is_absolute() && path.len() <= 32768)
        .ok_or(ServiceError {
            code: ErrorCode::InvalidInput,
            field: Some("directory"),
        })?;
    let filename = input.filename.filter(|name| !name.is_empty());
    if filename.as_ref().is_some_and(|name| name.len() > 1024) {
        return Err(ServiceError {
            code: ErrorCode::InvalidInput,
            field: Some("filename"),
        });
    }
    let normalized = path
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_uppercase();
    let payload = serde_json::to_vec(&(&url, normalized, &filename, connections))
        .map_err(|_| ServiceError::new(ErrorCode::InvalidInput))?;
    Ok(ValidatedAdd {
        cloud: None,
        key: input.submission,
        url,
        directory: input.directory,
        filename,
        connections,
        fingerprint: Sha256::digest(payload).into(),
    })
}
/// 新增只检查来源和目标，不创建工作文件；接收事务失败不会留下未登记文件。
pub(crate) async fn probe_add(
    input: ValidatedAdd,
    resources: Resources,
    cancel: CancellationToken,
) -> Result<ProbedAdd> {
    cancelled(&cancel)?;
    let directory = input.directory.clone();
    let target = tokio::task::spawn_blocking(move || TargetDirectory::open(&directory))
        .await
        .map_err(|_| ServiceError::new(ErrorCode::Internal))?
        .map_err(file_error)?;
    let source = if let Some(binding) = &input.cloud {
        if target.identity() != &binding.target {
            return Err(ServiceError::new(ErrorCode::IdentityConflict));
        }
        Origin::Cloud(binding.version, binding.bytes)
    } else if hls::is_hls(&input.url) {
        Origin::Hls(
            hls::Source::probe(&resources.http, &input.url, &cancel)
                .await
                .map_err(http_error)?,
        )
    } else if ftp::source::is_ftp(&input.url) {
        Origin::Ftp(
            ftp::Source::probe(&resources.ftp_pool, &input.url, &cancel)
                .await
                .map_err(http_error)?,
        )
    } else {
        Origin::Http(
            resources
                .http
                .probe_submission(&input.url, &cancel)
                .await
                .map_err(http_error)?,
        )
    };
    let filename = input
        .filename
        .clone()
        .unwrap_or_else(|| source.suggested_filename().to_owned());
    let checked_name = filename.clone();
    let target = tokio::task::spawn_blocking(move || {
        target.ensure_target_available(&checked_name)?;
        Ok::<_, files::Error>(target)
    })
    .await
    .map_err(|_| ServiceError::new(ErrorCode::Internal))?
    .map_err(file_error)?;
    cancelled(&cancel)?;
    let identity = serde_json::to_vec(&(target.identity(), filename.to_uppercase()))
        .map_err(|_| ServiceError::new(ErrorCode::Internal))?;
    let target_key = format!("{:x}", Sha256::digest(identity));
    Ok(ProbedAdd {
        input,
        source,
        target,
        filename,
        target_key,
    })
}
/// 手动继续／重试先核对来源与对象；这个准备结果不缓存文件句柄，真正开跑时再次验证。
pub(crate) async fn verify_task(
    id: String,
    renewal: Option<RenewRequest>,
    mut resources: Resources,
    cancel: CancellationToken,
) -> Result<Option<Box<metadata::SourceChange>>> {
    // 批量恢复的等待项可能在获得四路准备额度前被暂停或退出；取消后无需再读库或探测。
    cancelled(&cancel)?;
    let task = resources.metadata.task_row(id.clone())?.resolve().await?;
    if let Some(request) = renewal {
        return verify_renewal(task, request, resources, cancel)
            .await
            .map(Box::new)
            .map(Some);
    }
    let cloud = metadata::cloud::Binding::provider(&task.source_locator)
        .zip(task.cloud_account.clone())
        .map(|(service, account)| (service.name().to_owned(), account));
    let finish_scope = cloud.is_some();
    if let Some((service, account)) = cloud {
        let scoped = resources.http.limiter().scoped(
            id.clone(),
            Some((service, account)),
            false,
            task.priority,
        );
        resources.http = resources.http.with_limiter(scoped);
    }
    let verified = async {
        let (_source, target) = source_and_target(&task, &resources, &cancel).await?;
        if let Some(record) = task
            .runtime
            .as_ref()
            .and_then(|runtime| runtime.work.clone())
        {
            // Windows 独占打开前等待已有播放读取释放；核验句柄在锁内关闭。
            let opening = resources.metadata.media.files(&id).write_owned().await;
            tokio::task::spawn_blocking(move || {
                let _opening = opening;
                target.reopen_work(record).map(drop)
            })
            .await
            .map_err(|_| ServiceError::new(ErrorCode::Internal))?
            .map_err(file_error)?;
        }
        cancelled(&cancel)?;
        Ok(None)
    }
    .await;
    if finish_scope {
        resources.http.limiter().finish(&id);
    }
    verified
}

/// 换链只做只读准备。旧地址可能已失效，所以只访问用户给出的候选地址。
async fn verify_renewal(
    task: metadata::TaskRow,
    request: RenewRequest,
    resources: Resources,
    cancel: CancellationToken,
) -> Result<metadata::SourceChange> {
    if request.id != task.id
        || request.generation != task.generation as u64
        || !matches!(task.state.as_str(), "paused" | "failed")
        || !metadata::plain_http(&task.source_locator)
    {
        return Err(ServiceError::new(ErrorCode::InvalidState));
    }
    let locator = http::replacement_locator(&request.url).map_err(http_error)?;
    if !metadata::plain_http(&locator) {
        return Err(ServiceError::new(ErrorCode::InvalidInput));
    }
    let source = resources
        .http
        .probe(&locator, &cancel)
        .await
        .map_err(http_error)?;
    if source.size() != task.total {
        return Err(ServiceError::new(ErrorCode::SourceSizeMismatch));
    }
    if !request.restart && !source.verifies_previous(&task.source_locator, &task.source_identity) {
        return Err(ServiceError::new(ErrorCode::SourceChanged));
    }
    let version = metadata::TaskVersion {
        task_id: task.id.clone(),
        generation: task.generation,
    };
    let previous = task.source_identity;
    let boundaries = if !request.restart && task.saved > 0 && source.identity_digest() != previous {
        resources
            .metadata
            .read_ranges(task.id.clone())?
            .resolve()
            .await?
    } else {
        Vec::new()
    };
    let opening = resources.metadata.media.files(&task.id).write_owned().await;
    let samples = tokio::task::spawn_blocking(move || {
        let _opening = opening;
        let (runtime, directory) = super::disposition::context(&task)?;
        directory
            .ensure_target_available(&runtime.filename)
            .map_err(file_error)?;
        let mut samples = Vec::new();
        if let Some(record) = &runtime.work {
            let mut work = directory.reopen_work(record.clone()).map_err(file_error)?;
            // 只采集已提交前缀的末尾。预分配空间和未保存的字节不能作为来源证据。
            for range in boundaries.into_iter().filter(|range| range.saved > 0) {
                let end = range.start as u64 + range.saved as u64;
                let start = end - range.saved.min(4096) as u64;
                let mut bytes = vec![0; (end - start) as usize];
                let mut read = 0;
                while read < bytes.len() {
                    let n = work
                        .read_at(start + read as u64, &mut bytes[read..])
                        .map_err(file_error)?;
                    if n == 0 {
                        return Err(ServiceError::new(ErrorCode::RecoveryUnavailable));
                    }
                    read += n;
                }
                samples.push((http::ByteRange { start, end }, bytes));
            }
        } else if task.saved > 0 {
            return Err(ServiceError::new(ErrorCode::RecoveryUnavailable));
        } else if let Some(generation) = runtime.creation_generation {
            directory
                .confirm_uncreated(&task.id, generation)
                .map_err(file_error)?;
        }
        Ok::<_, ServiceError>(samples)
    })
    .await
    .map_err(|_| ServiceError::new(ErrorCode::Internal))??;
    for (range, expected) in samples {
        verify_boundary(&resources.http, &source, range, &expected, &cancel).await?;
    }
    cancelled(&cancel)?;
    Ok(metadata::SourceChange {
        version,
        previous,
        locator,
        source,
        restart: request.restart,
    })
}

/// 复用正常传输的 If-Range、配额与取消检查，防止跨地址复用相同标签时混入其他内容。
async fn verify_boundary(
    engine: &HttpEngine,
    source: &Source,
    range: http::ByteRange,
    expected: &[u8],
    cancel: &CancellationToken,
) -> Result<()> {
    let request = http::TransferRequest {
        source: source.clone(),
        range,
        received_prefix: 0,
    };
    let mut transfer = engine
        .transfer(request, cancel.clone())
        .map_err(http_error)?;
    let mut buffer = [0; 4096];
    let mut checked = 0;
    loop {
        match transfer.next(&mut buffer).await.map_err(http_error)? {
            http::StreamEvent::Data { offset, length }
                if offset == range.start + checked as u64
                    && expected.get(checked..checked + length) == Some(&buffer[..length]) =>
            {
                checked += length;
            }
            http::StreamEvent::Complete if checked == expected.len() => return Ok(()),
            _ => return Err(ServiceError::new(ErrorCode::SourceChanged)),
        }
    }
}

/// 一个活动槽位覆盖准备与运行；创建责任先入库，创建成功后无论是否取消都先登记真实身份。
pub(crate) async fn start_task(
    id: String,
    generation: i64,
    connections: u8,
    mut resources: Resources,
    cancel: CancellationToken,
) -> Result<PreparedDownload> {
    let task = resources.metadata.task_row(id.clone())?.resolve().await?;
    let cloud = metadata::cloud::Binding::provider(&task.source_locator)
        .zip(task.cloud_account.clone())
        .map(|(service, account)| (service.name().to_owned(), account));
    let path = task
        .runtime
        .as_ref()
        .ok_or(ServiceError::new(ErrorCode::RecoveryUnavailable))?
        .directory
        .clone();
    let mechanical = tokio::task::spawn_blocking(move || files::mechanical(&path))
        .await
        .unwrap_or(false);
    let profile = http::limit::TaskProfile::for_transfer(
        connections,
        task.total,
        cloud.is_some(),
        mechanical,
    );
    if ftp::source::is_ftp(&task.source_locator) {
        resources.ftp_pool =
            resources
                .ftp_pool
                .scoped_with(id.clone(), None, mechanical, task.priority, profile);
    } else {
        let scoped = resources.http.limiter().scoped_with(
            id.clone(),
            cloud,
            mechanical,
            task.priority,
            profile,
        );
        resources.http = resources.http.with_limiter(scoped);
    }
    let (source, target) = source_and_target(&task, &resources, &cancel).await?;
    cancelled(&cancel)?;
    let upgrade = match &source {
        Origin::Hls(hls) if hls.identity_digest() != task.source_identity => {
            Some(metadata::HlsUpgrade {
                old: task.source_identity,
                new: hls.identity_digest(),
                layout: hls.ranges(),
                lengths: hls.segment_lengths(),
            })
        }
        _ => None,
    };
    let task = resources
        .metadata
        .begin_execution(id.clone(), generation, connections, upgrade)?
        .resolve()
        .await?;
    resources.http.limiter().priority(&id, task.priority);
    resources.ftp_pool.priority(&id, task.priority);
    let runtime = task
        .runtime
        .ok_or(ServiceError::new(ErrorCode::RecoveryUnavailable))?;
    let work = if let Some(record) = runtime.work {
        let opening = resources.metadata.media.files(&id).write_owned().await;
        tokio::task::spawn_blocking(move || {
            let _opening = opening;
            target.reopen_work(record)
        })
        .await
        .map_err(|_| ServiceError::new(ErrorCode::Internal))?
        .map_err(file_error)?
    } else {
        cancelled(&cancel)?;
        let creation = CreateWork {
            task_id: id.clone(),
            generation: runtime
                .creation_generation
                .ok_or(ServiceError::new(ErrorCode::RecoveryUnavailable))?,
            final_name: runtime.filename,
            expected_size: task.total,
        };
        let work = tokio::task::spawn_blocking(move || target.create_work(creation))
            .await
            .map_err(|_| ServiceError::new(ErrorCode::Internal))?
            .map_err(file_error)?;
        // 创建后先登记，再响应取消；存在同名未知对象时只报错，不清理、不接管。
        resources
            .metadata
            .bind_work(metadata::BindWork {
                id: id.clone(),
                generation: task.generation,
                identity: work.identity_key(),
                work: work.record().clone(),
                ranges: source
                    .ranges()
                    .into_iter()
                    .map(|range| metadata::RangeRecord {
                        start: range.start as i64,
                        end: range.end as i64,
                        saved: 0,
                    })
                    .collect(),
            })?
            .resolve()
            .await?;
        work
    };
    cancelled(&cancel)?;
    let layout: Vec<_> = resources
        .metadata
        .read_writer_plan(id.clone())?
        .resolve()
        .await?
        .ranges
        .iter()
        .map(|progress| progress.range)
        .collect();
    PreparedDownload::attach(
        work,
        PreparedRequest {
            task_id: id,
            plan: source
                .plan(
                    &resources.http,
                    runtime.running_connections.unwrap_or(task.connections),
                    layout,
                )
                .map_err(|error| run_error(error.into()))?,
            metadata: resources.metadata,
            budget: resources.budget,
        },
    )
    .await
    .map_err(run_error)
}
/// 比较可信来源摘要与固定目录身份；源变化保留原文件，不自动接受新版或重新命名目标。
async fn source_and_target(
    task: &metadata::TaskRow,
    resources: &Resources,
    cancel: &CancellationToken,
) -> Result<(Origin, TargetDirectory)> {
    let runtime = task
        .runtime
        .as_ref()
        .ok_or(ServiceError::new(ErrorCode::RecoveryUnavailable))?;
    let source = if task.source_locator.starts_with("cloud-v1:") {
        Origin::Http(
            resources
                .cloud
                .source(task, &resources.http, cancel)
                .await?,
        )
    } else if hls::is_hls(&task.source_locator) {
        Origin::Hls(
            hls::Source::probe(&resources.http, &task.source_locator, cancel)
                .await
                .map_err(http_error)?,
        )
    } else if ftp::source::is_ftp(&task.source_locator) {
        let login = resources
            .metadata
            .ftp_login(task.id.clone())?
            .resolve()
            .await?;
        Origin::Ftp(
            ftp::Source::probe_registered(&resources.ftp_pool, &task.source_locator, login, cancel)
                .await
                .map_err(http_error)?,
        )
    } else {
        Origin::Http(
            resources
                .http
                .probe_registered(&task.source_locator, cancel)
                .await
                .map_err(http_error)?,
        )
    };
    let legacy_layout =
        matches!(&source, Origin::Hls(hls) if hls.legacy_layout_digest() == task.source_identity);
    if (!legacy_layout && source.identity_digest() != task.source_identity)
        || source.size() != task.total
    {
        return Err(ServiceError::new(ErrorCode::SourceChanged));
    }
    let directory = runtime.directory.clone();
    let expected = runtime.directory_identity.clone();
    let filename = runtime.filename.clone();
    let target = tokio::task::spawn_blocking(move || {
        let target = TargetDirectory::open(PathBuf::from(directory).as_path())?;
        if target.identity() != &expected {
            return Err(files::Error::IdentityMismatch);
        }
        target.ensure_target_available(&filename)?;
        Ok::<_, files::Error>(target)
    })
    .await
    .map_err(|_| ServiceError::new(ErrorCode::Internal))?
    .map_err(file_error)?;
    cancelled(cancel)?;
    Ok((source, target))
}
/// 已完成的真实文件操作不能通过取消 future 丢弃；返回前明确检查取消，不擅自启动下一阶段。
fn cancelled(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() {
        Err(ServiceError::new(ErrorCode::Cancelled))
    } else {
        Ok(())
    }
}
/// 只暴露固定失败类别，保留“来源变化”与普通网络故障的处理边界。
pub(crate) fn http_error(error: http::Error) -> ServiceError {
    ServiceError::new(match error.failure {
        http::Failure::Cancelled => ErrorCode::Cancelled,
        http::Failure::SourceChanged => ErrorCode::SourceChanged,
        http::Failure::InvalidInput => ErrorCode::InvalidInput,
        http::Failure::CredentialUnavailable => ErrorCode::CredentialUnavailable,
        http::Failure::InvalidToken => ErrorCode::InvalidToken,
        http::Failure::TokenRequired => ErrorCode::TokenRequired,
        http::Failure::Forbidden => ErrorCode::Forbidden,
        http::Failure::FtpLogin => ErrorCode::Forbidden,
        http::Failure::GatedRepo => ErrorCode::GatedRepo,
        http::Failure::DataDenied => ErrorCode::DataDenied,
        http::Failure::AddressExpired => ErrorCode::AddressExpired,
        http::Failure::HfNotFound => ErrorCode::HfNotFound,
        http::Failure::InvalidMetadata => ErrorCode::InvalidMetadata,
        http::Failure::HashMismatch => ErrorCode::HashMismatch,
        _ => ErrorCode::Network,
    })
}
/// 文件冲突、位置不可用与归属不符分别报告，不包含具体系统路径。
pub(crate) fn file_error(error: files::Error) -> ServiceError {
    match error {
        files::Error::TargetExists => ServiceError {
            code: ErrorCode::TargetConflict,
            field: Some("filename"),
        },
        files::Error::InvalidName => ServiceError {
            code: ErrorCode::InvalidInput,
            field: Some("filename"),
        },
        files::Error::IdentityMismatch | files::Error::MultipleLinks => {
            ServiceError::new(ErrorCode::IdentityConflict)
        }
        files::Error::Io {
            kind: std::io::ErrorKind::AlreadyExists,
            ..
        } => ServiceError::new(ErrorCode::RecoveryUnavailable),
        _ => ServiceError {
            code: ErrorCode::TargetUnavailable,
            field: Some("directory"),
        },
    }
}
/// 写盘与保存错误不转换成网络重试；失败后的任务身份和已有内容必须保留。
pub(crate) fn run_error(error: crate::download::RunError) -> ServiceError {
    use crate::download::RunError;
    ServiceError::new(match error {
        RunError::Http(error) => return http_error(error),
        RunError::Writer(_) => ErrorCode::FileFailed,
        RunError::Metadata(_) => ErrorCode::SaveFailed,
        RunError::Cancelled => ErrorCode::Cancelled,
        _ => ErrorCode::IdentityConflict,
    })
}
