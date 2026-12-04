# Windows NTFS 工作文件接口

日期：2026-12-04。V2-04 已实现，代码位于 `crates/opentdm-app/src/files/`，仅为 Windows 编译。依据 [R04](../specs/rust-v2.md)、[ADR 0007](../adr/0007-local-ntfs-download-targets.md) 及[存储协议](storage-and-download.md)。

## 路径和对象身份

`TargetDirectory::open` 接受已经存在的本地盘符绝对目录。默认目录也必须经过同一入口；不自动创建目录、不自动换盘或回退。拒绝 UNC、设备路径、回退／当前组件、命名流、保留设备名和末尾空格／点等歧义名称。

先打开盘符根，之后逐组件以父目录句柄调用 `NtCreateFile`；只接受普通目录，不跟随重解析点。每级目录句柄不共享删除，持有期间阻止祖先或目标目录改名／替换；目录句柄仍允许正常子文件操作，不锁卷。相对打开依据 [NtCreateFile](https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntcreatefile) 与 [OBJECT_ATTRIBUTES.RootDirectory](https://learn.microsoft.com/en-us/windows/win32/api/ntdef/ns-ntdef-_object_attributes)。

卷 GUID 从实际句柄取得，文件系统从 `GetVolumeInformationByHandleW` 取得；按 GUID 查询实际驱动器类型，仅接受固定盘／移动盘上的 NTFS。目录身份由卷 GUID、卷序列号、128 位文件 ID 和创建时间组成，文件也记录对象身份。恢复时比对当前打开的目录及文件，不根据盘符、同名或同大小接管。依据 [卷信息](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getvolumeinformationbyhandlew)、[句柄路径](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getfinalpathnamebyhandlew) 和 [FILE_ID_INFO](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_id_info)。

打开之后的操作相对固定目录对象进行，不再次沿可变化盘符解析工作路径。新重解析点、身份不符、多个硬链接或设备不可用均停止并保留内容；不会因移动盘失联改写另一设备。文件 ID 和创建时间不是内容摘要，也不构成跨删除重建的永久身份承诺，应用恢复仍须核对来源、意图和范围事实。

## 所有者与接口

`TargetDirectory` 可共享以延长目录固定时间，`WorkFile` 不可克隆且不暴露裸句柄。文件创建／恢复使用独占共享，只有一个实际写入所有者；方法同步执行，调用方应在专用 I/O 线程中使用，不能在 UI 或异步运行时线程直接进行磁盘操作。

| 接口 | 保证与边界 |
| --- | --- |
| `create_work(CreateWork)` | 生成 `.opentdm-<task-id>-<generation>.partial`，以 `FILE_CREATE` 独占创建；任何已有同名对象均报错，不接管。最终文件名仅单组件，不能进入 `.opentdm-` 内部命名空间 |
| `record()` | 提供任务／代次、目录和文件身份、工作名、最终名、计划大小，供应用持久登记；记录不包含进度 |
| `reopen_work(WorkRecord)` | 校验生成名称及全部身份，只认领单链接的原未发布对象；不创建缺失文件，不按前缀扫描 |
| `prepare_length()` | 只将长度扩展到计划大小；已有文件超过计划长度时拒绝，避免截断其他有效区间。不使用 `SetFileValidData`；长度、洞和零值都不是下载进度 |
| `write_at`／`read_at` | 使用 `FileExt::seek_write`／`seek_read` 的显式偏移，预先校验边界；写入循环处理短写及 Interrupted，零写和实际错误如实返回，不分配整文件缓冲 |
| `sync_all()` | 等待句柄写入同步成功后清除脏标记；只证明文件层同步，不能代表数据库检查点已保存 |
| `publish()` | 要求未发布、无待同步修改且实际大小符合计划；从源文件句柄向同一固定目录执行不覆盖改名。成功立即转 `Published` 并关闭工作句柄，再无写入／清理能力 |
| `remove()` | 只核验并删除当前未发布对象；成功明确关闭句柄并转 `Removed`。失败保留工作状态及对象，不触碰邻居或最终文件 |

`Working → Published` 和 `Working → Removed` 是不可逆的底层能力转换。普通 Drop、写入失败和程序退出只关闭句柄，不自动删除文件。清理使用显式 `FILE_DISPOSITION_INFO` 后立即关闭，未使用创建时的 `FILE_FLAG_DELETE_ON_CLOSE`，也不以关闭即删除替代业务裁决。

本机 Win32 `SetFileInformationByHandle(FileRenameInfo)` 的相对目录调用组合返回错误 87；最终实现使用用户态 `NtSetInformationFile(FileRenameInformation)`，保留 `RootDirectory` 和单组件目标，`ReplaceIfExists=false`。不进行“先检查目标不存在再覆盖改名”，目标冲突由内核原子返回失败。API 依据见 [FILE_RENAME_INFORMATION](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information) 和 [NtSetInformationFile](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntsetinformationfile)。

## 后续接入必须遵守的顺序

V2-06 已通过 `FileTarget` 把 `WorkFile` 的唯一所有权交给专用写线程，接入运行代次、缓冲字节预算、停止屏障和同步证明，见[写入契约](writer-and-checkpoints.md)。文件层只做偏移和对象边界核验，不自行决定哪些字节已下载。写入尝试先标脏，即使部分写入失败也不能使用旧同步状态发布。

V2-07 已将 `WorkRecord` 作为 schema 2 内部元数据保存，不接受前端伪造记录。先保存创建责任，再独占创建和登记实际身份；创建后但身份登记前中断的对象不会仅按名称认领。来源和有效区间核验由应用服务执行，文件长度本身没有证明力；最终发布／删除恢复仍由 V2-09 接入。

发布前由应用完成范围及可信摘要验证，并保存发布意图；`publish()` 的成功仅表示底层改名已发生，随后才提交数据库完成事实。文件层不能根据“大小正确且已同步”判断内容完整。发布后数据库失败仍保留最终文件，禁止重新调用旧工作清理入口；重启须按意图核对文件事实。

删除前应用保存删除意图并停止所有生产者，之后调用 `remove()`，最后提交任务移除及最小回执。`WorkRecord` 不是删除授权：已完成或发布间隙中的记录不得重新当作工作记录传入恢复入口。文件层不执行 SQL、不修改任务状态，也没有任意路径删除接口。

## 验证范围

已在 Windows 11 build 26200、C 盘固定 NTFS 上进行小型真实文件检查；Junction、硬链接、目录／文件占用和并发发布均使用实际系统操作。移动盘拔插、真实网络／非 NTFS 下载目标未实测；相关分类及设备失联错误采用明确的受控测试，不冒充硬件证据。未修改磁盘配置、挂载系统隐藏分区或转换文件系统。

测试与限制见 [V2-04 报告](../reports/rust-v2/04-file-lifecycle.md)。正常同步与原子改名不等于已经验证物理断电耐久；发布意图与数据库之间的恢复裁决仍由 V2-09 完成。
