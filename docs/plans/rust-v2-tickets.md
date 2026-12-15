# Rust V2 实施 ticket 总表

V2-01～V2-12 已完成，P6 已交付本地 Windows x64 ZIP。[联合验收报告](../reports/rust-v2/12-package-and-acceptance.md) · [正式规格](../specs/rust-v2.md)

| 编号 | 阶段 | 可交付结果 | 前置 ticket | 状态 |
| --- | --- | --- | --- | --- |
| [V2-01](../tasks/rust-v2/01-workspace-and-shell.md) | P1 | 项目工具链、三层 workspace 和可运行桌面壳 | 无 | 已完成 |
| [V2-02](../tasks/rust-v2/02-frontend-bridge.md) | P1 | 前端副本、集中桥接和窗口生命周期 | V2-01 | 已完成 |
| [V2-03](../tasks/rust-v2/03-metadata-store.md) | P2 | 独立数据根、SQLite 事务及实例锁 | V2-01 | 已完成 |
| [V2-04](../tasks/rust-v2/04-file-lifecycle.md) | P2 | 本地 NTFS 工作文件及安全发布／清理接口 | V2-01 | 已完成 |
| [V2-05](../tasks/rust-v2/05-http-transfer.md) | P3 | HTTP、来源一致性、有界重试与共享额度 | V2-01 | 已完成 |
| [V2-06](../tasks/rust-v2/06-writer-and-checkpoints.md) | P3 | 单写入者、背压、持久检查点与停止屏障 | V2-03、V2-04、V2-05 | 已完成 |
| [V2-07](../tasks/rust-v2/07-task-lifecycle.md) | P4 | 幂等接收、调度、单项控制与启动恢复 | V2-03、V2-06 | 已完成 |
| [V2-08](../tasks/rust-v2/08-batch-operations.md) | P4 | 批量新增／控制及逐项结果 | V2-07 | 已完成 |
| [V2-09](../tasks/rust-v2/09-publish-delete-shutdown.md) | P4 | 完成发布、持久删除与保存退出闭环 | V2-04、V2-07、V2-08 | 已完成 |
| [V2-10](../tasks/rust-v2/10-huggingface-credentials.md) | P5 | HF 单文件、受保护凭据与共享刷新 | V2-05、V2-07、V2-09 | 已完成 |
| [V2-11](../tasks/rust-v2/11-desktop-integration.md) | P6 | 全部命令接入真实服务与实际界面验收 | V2-02、V2-08、V2-09、V2-10 | 已完成 |
| [V2-12](../tasks/rust-v2/12-package-and-acceptance.md) | P6 | Windows ZIP、短时联合回归与交付记录 | V2-11 | 已完成 |

默认按编号推进，阶段总览保留在[实施清单](rust-v2-implementation.md)。依赖表示完成条件，不授权自动派发多个智能体，也不要求为每张票重新审批。低层能力在自身票内先验证，桌面接入由 V2-11 闭环，不把核心正确性留到最后才检查。

## 状态与证据规则

- 状态使用“未开始／进行中／受阻／已完成”；标记完成须满足本票通过条件，并同步本表及阶段清单。尚未接入的后续票能力不得写成当前票已完成。
- 每票给出 spec 需求 Rxx 和验收 Axx；共担验收只记录本票负责部分，最后一张责任票补齐闭环，不能各自默认另一张已验证。
- 实现报告放 `docs/reports/rust-v2/`，原始证据放独立验证产物目录；按实际产生创建，不预造成功报告。报告记录命令、版本、结果、限制及下一步。
- 测试使用隔离目录、小型受控来源和真实 I/O；V1 只读，真实任务／凭据／现用 EXE 不参与自动验证。长时间耐久和大体量文件验证已移出全部 ticket 及交付门槛，不列为待补项，转由用户本地实际使用反馈；真实受限账号测试单独遵循明确授权。
- 复用已有前端样式，实际窗口检查先于 UI 交付。未实现命令明确未就绪；不得用假任务证明真实功能完成。
- 工程与编译检查命令由 V2-01 建立；后续沿用并按改动选择短测。没有新增问题时不无理由重复扩大验证。

## 需求覆盖

| 需求 | 负责 ticket |
| --- | --- |
| R01 独立工程 | V2-01 |
| R02 桥接 | V2-02、V2-11 |
| R03 元数据与容量 | V2-03、V2-07、V2-09 |
| R04 文件边界 | V2-04、V2-09 |
| R05 HTTP 与重试 | V2-05 |
| R06 写入与检查点 | V2-06 |
| R07 并发资源 | V2-05、V2-07、V2-10 |
| R08 任务生命周期 | V2-07 |
| R09 批量管理 | V2-08、V2-11 |
| R10 发布与删除 | V2-09 |
| R11 HF 与凭据 | V2-10 |
| R12 界面与投影 | V2-02、V2-11 |
| R13 诊断 | V2-05、V2-10、V2-11 |
| R14 退出 | V2-09、V2-10、V2-11 |
| R15 有限验收与交付 | V2-12 |

## 扩展阶段（ADR 0009、0010）

V2-01～V2-12 保持已完成。下表记录多协议与 Linux 支持的阶段交付，需求及验收见[正式规格](../specs/rust-v2.md)。扩展阶段遗留项在 V2-22～28 逐项跟踪。

| 编号 | 阶段 | 可交付结果 | 前置 ticket | 状态 |
| --- | --- | --- | --- | --- |
| [V2-13](../tasks/rust-v2/13-linux-toolchain.md) | P7 | Linux 工具链就绪，现有 workspace 在 Linux 编译，平台无关测试通过；去除固定主机三元组 | V2-12 | 已完成（范围限于工具链与可编译性，见下）|
| [V2-14](../tasks/rust-v2/14-platform-file-layer.md) | P7 | `platform/windows.rs`／`platform/unix.rs` 与共用文件行为契约测试；Linux 能力探测 | V2-13 | 已完成 |
| [V2-15](../tasks/rust-v2/15-linux-credentials-and-package.md) | P7 | 凭据 trait 与 Secret Service、XDG／便携数据目录、Linux `tar.gz` 与使用说明 | V2-14 | 已完成 |
| [V2-16](../tasks/rust-v2/16-source-and-transfer-abstraction.md) | P8 | 来源抽象与三种传输计划类型，HTTP 行为不变 | V2-15 | 已完成（范围缩减，见记录）|
| [V2-17](../tasks/rust-v2/17-work-stealing-and-benchmark.md) | P8 | 吞吐基准（对比 Gopeed、aria2）、检查点“拆分”事务、工作窃取、区间失败预算规则 | V2-16 | 已完成（回环基准见记录）|
| [V2-18](../tasks/rust-v2/18-ftp-protocol.md) | P9 | FTP／FTPS：续传、独立配额、凭据脱敏 | V2-17 | 已完成（独立配额由 V2-24 收尾） |
| [V2-19](../tasks/rust-v2/19-hls-vod-and-transmux.md) | P9 | HLS 点播：分段、AES-128、单 mp4 输出；先调研转封装方案 | V2-17 | 已完成（有限制） |
| [V2-20](../tasks/rust-v2/20-bt-protocol.md) | P9 | BT：库集成、`.torrent` 与磁力、多文件、tracker、做种默认停止、多文件回执 | V2-17 | 已完成（下载与控制已交付，网络管理及回执界面见 V2-25～27） |
| [V2-21](../tasks/rust-v2/21-ed2k-feasibility.md) | P9 | ed2k 可行性核实与是否实施的决定 | V2-20 | 已完成（核实后决定本期不实施） |

## 本次收尾（2026-12-10）

起点为 `5a8e172` 上的 schema 4 修复工作区。V2-22 固定可复现的提交，随后 V2-23～27 可分别推进，V2-28 汇总同一候选版本的交付证据。[多协议收尾实施方案](../design/multi-protocol-closeout.md)

| 编号 | 可交付结果 | 前置 | 状态 |
| --- | --- | --- | --- |
| [V2-22](../tasks/rust-v2/22-review-fix-baseline.md) | 将 12 项修复和 schema 4 新文件纳入可复现提交 | V2-18～20 | 已完成（`479a659`） |
| [V2-23](../tasks/rust-v2/23-global-task-capacity.md) | 普通任务与 BT 合计 10,000 条的事务容量检查 | V2-22 | 已完成 |
| [V2-24](../tasks/rust-v2/24-ftp-quota-isolation.md) | FTP/FTPS 独立配额及 R21、A25 口径对齐 | V2-22 | 已完成 |
| [V2-25](../tasks/rust-v2/25-bt-peer-upload-limits.md) | BT peer 总额度和上传带宽限制 | V2-22 | 已完成，双平台通过 `9877c40` |
| [V2-26](../tasks/rust-v2/26-bt-trackers-and-utp.md) | 任务级 Tracker 管理、脱敏及默认 uTP | V2-22 | 已完成，双平台通过 `9877c40` |
| [V2-27](../tasks/rust-v2/27-bt-file-receipt.md) | 桌面按任务分页查看逐文件完成回执 | V2-22 | 已完成，双平台通过 `9877c40` |
| [V2-28](../tasks/rust-v2/28-cross-platform-closeout.md) | Windows/Linux 短测、实机窗口与候选包交付记录 | V2-23～27 | 已完成，双平台通过 `9877c40` |

## 网盘下载与边下边播

2026-12-13，Q1～Q16 已确认。每票对应一项验收，按实际结果更新状态。[正式规格](../specs/rust-v2.md#网盘与播放需求) · [设计访谈](cloud-download-review.md)

| 编号 | 可交付结果 | 前置 | 状态 |
| --- | --- | --- | --- |
| [V2-29](../tasks/rust-v2/29-source-renewal.md) | 稳定来源、自动刷新与普通 HTTP 手动换链 | V2-28 | [已完成，Linux 短测及窗口通过](../reports/rust-v2/29-source-renewal.md) |
| [V2-30](../tasks/rust-v2/30-cloud-account-cleanup.md) | 账号绑定、转存授权与独立清理 | V2-29 | [已完成，受控账号和 Linux 管理入口通过](../reports/rust-v2/30-cloud-account-cleanup.md) |
| [V2-31](../tasks/rust-v2/31-quark-groups.md) | 夸克分享、个人网盘和目录任务分组 | V2-30 | [进行中，受控下载及窗口通过，待真实账号联调](../reports/rust-v2/31-quark-groups.md) |
| [V2-32](../tasks/rust-v2/32-cloud-providers.md) | 依次接入 UC、阿里云盘、迅雷云盘 | V2-31 | [进行中，三家受控短测与窗口通过，待真实账号联调](../reports/rust-v2/32-cloud-providers.md) |
| [V2-33](../tasks/rust-v2/33-source-scheduling.md) | 来源额度、动态并发与任务优先级 | V2-31 | [已完成](../reports/rust-v2/33-source-scheduling.md) |
| [V2-34](../tasks/rust-v2/34-media-serving.md) | 本机媒体读取、按播放位置调度与外部播放 | V2-32、V2-33 | [已完成](../reports/rust-v2/34-media-serving.md) |
| [V2-35](../tasks/rust-v2/35-playback-lifecycle.md) | 内置播放、任务控制与播放记忆 | V2-34 | [已完成](../reports/rust-v2/35-playback-lifecycle.md) |
| [V2-36](../tasks/rust-v2/36-cloud-media-acceptance.md) | Windows 与 Linux 短测及实际窗口验收 | V2-35 | [进行中，Linux 通过，待 Windows 11 x64 实机复验](../reports/rust-v2/36-cloud-media-acceptance.md) |

## 历史阶段记录

以下记录按当时的提交保留，当前状态以上表及对应票据为准。

V2-13 阶段记录（2026-12-09，Linux x86_64 CachyOS，rustc 1.100.1）：`rust-toolchain.toml` 已改为仅写通道；`opentdm-engine` 编译通过，32 项测试通过。`opentdm-app` 能编译，但 `download`、`files`、`tasks` 模块及 `metadata` 的 `credentials`、`disposition`、`lifecycle` 均为 `cfg(windows)`，Linux 实际未编译也未测试，“能编译”不代表这些功能可用。可运行的 22 项中 21 通过、1 失败：`metadata::tests::real_process_lock_and_release` 断言被锁文件不可重命名，这是 Windows 独占锁语义，Linux 允许重命名，需在 V2-14 按平台定义锁契约。`src-tauri` 尚未在 Linux 检查。

V2-13 收尾（同日）：`src-tauri` 的原生能力拆为 `native/windows.rs` 与 `native/linux.rs`（目录选择与确认经 xdg-desktop-portal，剪贴板用 `arboard` 并启用 Wayland，下载目录取 XDG，打开所在目录用 `xdg-open`）；`windows` crate 移到 `cfg(windows)` 依赖；新增由 `icon.svg` 生成的 `icons/icon.png`。桌面壳在 Linux 上仍有 3 个编译错误，均因 `opentdm_app::tasks` 等被 `cfg(windows)` 排除，由 V2-14 解决。Linux 下 Reveal 只打开目录、不选中文件，这是与 Windows 的已知行为差异。上述 Linux 原生对话框尚未在真实桌面上运行验证。

V2-14 阶段记录（2026-12-09）：文件层拆为 `files/platform/{windows,unix}.rs`，`lib.rs`/`metadata` 不再依赖 `cfg(windows)`；数据根在 Unix 下拒绝 NFS/SMB/CIFS/FUSE/9p。Linux 上 `opentdm-app --lib` 79 通过、7 忽略（须 `TMPDIR` 指向 ext4/btrfs/xfs/ntfs3，`/tmp` 为 tmpfs 会被拒绝），`opentdm-engine` 32 通过，`cargo check --workspace` 通过。已知限制：Windows 侧新增代码仅人工核对，未能编译（缺 MSVC）；ext4/xfs 未验证，本机仅验证 btrfs、ntfs3、tmpfs 原语；Linux 的 flock 为建议性锁，持锁文件可被改名，保证弱于 Windows 独占共享（相关断言仅在 Windows 执行）；4 个 HF 测试与 1 个凭据相关测试在非 Windows 上忽略，待 V2-15 接入 Secret Service；文件名非法用例按平台取不同输入；Linux 原生对话框未实机验证。

V2-15 阶段记录（2026-12-09）：Linux 凭据用 `keyring`（Secret Service），磁盘仅存占位标记，服务不可用时报凭据不可用、不落明文，清除时同步删除条目；HF 测试在本机 ksecretd 下全部通过（`opentdm-app --lib` 83 通过、3 忽略），测试会在用户钥匙串留下随机空间标识的 `opentdm-v2-hf-token` 条目，未做清理。数据目录：程序旁有 `data-v2` 为便携，否则 `$XDG_DATA_HOME/opentdm-v2/data-v2`（`LaunchOptions.user_data_home`）。新增 `scripts/package-linux.sh`（产物在 `target/package/`，含二进制、LICENSE、`docs/usage/linux-tarball.md`、sha256）与使用说明；发布二进制在隔离数据目录下启动 8 秒无报错。限制：tar.gz 暂无第三方许可证清单与构建输入清单（Windows 打包脚本有）；仅验证 KDE ksecretd，未验证 gnome-keyring；未实机验证窗口内操作与 Linux 对话框；Windows 侧 `native::data_home` 等新增代码未编译；Linux 开发脚本（对应 `rust-v2.ps1`）未做。

V2-16 阶段记录（2026-12-09）：新增 `opentdm_engine::transfer`，定义 `RangedPlan`（区间、来源身份、恢复能力、并发槽位、`open_range`）与 `RangeStream`（拉取式数据流与重启确认）；HTTP 的 `DownloadPlan`／`Transfer` 实现这两个 trait，`PreparedRequest` 改为持有 `Arc<dyn RangedPlan>`，下载运行器、调度采样与失败事实均只依赖 trait。HTTP 行为未改：`cargo test --workspace` 全部通过（app 84、engine 32，3 项忽略）。范围缩减：本票只落地“固定字节区间”这一种计划类型（HTTP、FTP 共用）；分段（HLS）与分片（BT）计划类型留到 V2-19、V2-20 按实际需要定义，避免没有调用方的推测性抽象。错误类型暂沿用 `http::Error`（FTP 需要时在 V2-18 扩展 `Failure`）。`docs/specs/rust-v2.md` 与 `docs/tasks/rust-v2/` 的扩展票据仍未生成，按协议票开工前逐票补。

V2-17 阶段记录（2026-12-09）：（1）拆分事务：账本区间最多 32 个不变，初始布局降为最多 16 个以留出拆分余量（`INITIAL_RANGES`）；序号只追加，不重排，`WriterPlan::validate` 改为按起点排序核对覆盖；写入线程内 `steal` 与写入严格排序，边界 4 KiB 对齐且领先已写前缀一个缓冲，使受害传输在途数据不越界，随即缩短受害 `Transfer` 的末端（共享原子上限，只减不增）；运行器在保存闸门内先改写入者账本、再提交 `split_range` 数据库事务（核对代次、文件身份、旧末端与已保存前缀，代次不变），之后才可能出现带新布局的检查点；恢复按持久布局建立计划（`plan_with_layout`）。数据库拆分失败属任务级存储错误，进度只保留到上次已提交检查点。（2）窃取策略：有空闲槽位且无区间排队时，空闲 worker（含区间数少于连接数时一开始多出的 worker）选预计剩余时间最长的区间，按速度比例切分（速度未知对半），最小剩余 512 KiB。（3）区间失败预算：重试预算（次数／无进展／等待总量）耗尽且仍有其他区间正常传输时，该区间可从已确认前缀重新领取一次新预算，数值不变；仍再次失败才使任务失败。（4）基准见 [报告](../reports/rust-v2/17-throughput-benchmark.md)：本机回环模拟下 OpenTDM 与 aria2、Gopeed 持平或更优，限制见报告。测试：`opentdm-app` 85 通过、4 忽略（1 个为基准入口），`opentdm-engine` 33 通过，新增拆分的写入层单测与端到端内容／账本核对。未完成：按 ADR 0009 要求的“新增能力长稳／大体量验证”尚未做；重新领取预算的路径无专门测试（重试退避过长，需注入小退避的测试钩子）；拆分后详情页区间数最多 32，界面未专门核对；真实网络下的基准未做。

V2-17 补记（同日）：按用户决定，长稳与大体量验证不再安排，转由用户本地实际使用观察反馈，不列为待补验收。已补：（1）重新领取预算的专门测试 `exhausted_range_gets_one_new_budget_while_peers_transfer`，通过 `HttpEngine::with_retry_base` 缩短退避基数（次数、无进展、等待总量上限不变），覆盖只给一次新预算后继续完成，以及再次耗尽仍使任务失败。（2）详情页因拆分追加区间序号，`projection.rs` 按起点排序展示，状态仍按账本序号取；前端按字节占比绘制，不依赖固定 32 等宽槽，只做了桌面壳编译检查，未实机核对界面。仍未做：真实网络基准、重复运行与方差、aria2／Gopeed 下载内容的逐字节核对。

V2-18 阶段记录（2026-12-09）：新增 opentdm_engine::ftp，支持 ftp、ftpes（显式 TLS）、ftps（隐式 TLS）；基于 suppaftp 13.1.0（native-tls），经 REST+RETR 续传，每个区间独占一条连接，实现 RangedPlan／RangeStream，并复用 HTTP 的重试预算与工作窃取。账号口令不入库：source_locator 只存脱敏地址，口令按任务保存（Linux 为 Secret Service，Windows 为 DPAPI 文件），删除任务时一并清除。应用层用 Origin 枚举统一 HTTP 与 FTP 的探测、登记和恢复。测试依赖 libunftp（关闭默认特性，改用 ring，避免本机 aws-lc 链接冲突）；本机服务端测试覆盖探测、16 区间并行逐字节重组和前缀续传。未完成：应用层端到端测试（添加、暂停、恢复、删除）、FTP 独立配额接入共享限流器、凭据脱敏的日志与界面核对、前端 FTP 地址与账号输入、FTPS 的 TLS 握手测试。Windows 侧凭据文件代码未编译验证。

V2-18 补记（2026-12-09）：新增应用层端到端测试 ftp_task_with_login_completes_and_hides_the_secret（本机 libunftp，带账号地址添加、4 连接下载、完成后内容逐字节一致，任务视图不含口令）。该测试会在用户钥匙串留下按任务命名的 opentdm-v2-ftp 条目，任务未删除时不清理。仍未完成：暂停恢复与删除清凭据的应用层测试、FTP 接入共享限流器、前端 FTP 地址与账号输入、FTPS TLS 握手测试。

V2-18 补记二（2026-12-09）：FTP 区间连接建立前先向 HTTP 共用的 RequestLimiter 申请数据配额（全局 64、单主机 36、控制位预留 4），持有到区间结束或断线重试时释放；HttpEngine::limiter() 供其他协议共用。cargo test --workspace 全绿（app 87、engine 39）。仍未完成：暂停恢复与删除清凭据的应用层测试、前端 FTP 地址与账号输入、FTPS TLS 握手测试。

V2-18 补记三（2026-12-09）：新增应用层测试 removing_an_ftp_task_erases_its_saved_login（任务完成后按任务保存的账号可读，删除后已清除）。暂停恢复用例未补：本机回环下载过快，难以稳定地在传输中途暂停，续传正确性已由引擎层 open_range_resumes_after_the_confirmed_prefix 覆盖。仍未完成：前端 FTP 地址与账号输入、FTPS TLS 握手测试（需要自签证书服务端）。

V2-18 收尾（2026-12-09）：前端不新增账号输入框，账号口令写在地址里（ftp://用户:口令@主机/路径），由后端剥离并按任务单独保存；链接输入框的占位提示改为同时提示 HTTP 与 FTP 写法，界面未做实机核对。限制与未验证项：1）FTPS（ftpes 显式、ftps 隐式）只有代码路径，没有 TLS 握手测试（需要自签证书服务端和信任配置，现有连接使用系统证书校验，自签证书服务器会被拒绝）；2）暂停恢复没有应用层用例，续传仅由引擎层测试覆盖；3）FTP 被动模式以外（主动模式）未支持；4）服务端无 SIZE 或 MDTM 时按不可续传、单连接处理，无 SIZE 直接拒绝；5）Windows 侧凭据文件代码未编译验证；6）仅用 libunftp 验证，未对 vsftpd、ProFTPD、FileZilla Server 等真实服务端验证。
V2-19 阶段记录（2026-12-09）：新增 opentdm_engine::hls 与 http::fetch（清单、密钥、分段共用 HTTP 的限流、重定向与超时）。全部分段含 fMP4 初始化段按解密后的字节顺序映射为一条逻辑字节轴，再在分段边界切成至多 16 个初始区间，不突破账本 32 区间上限；区间内逐段顺序拉取，区间之间并行；AES-128 逐段流式 CBC 解密，续传时从断点所在分段开头重取并丢弃已交付前缀。加密分段的明文大小在探测阶段用末尾 32 字节区间请求解出填充长度得到。应用层 Origin 新增 Hls，以 m3u8 或 m3u 路径后缀识别，沿用同一套登记、恢复与发布流程。已踩坑：m3u8-rs 只把 KEY 与 MAP 挂在紧随其后的一段，已改为沿用当前生效值。测试：引擎层 5 个用例（明文逐字节一致、AES 精确大小、区间落在分段边界、加密区间中途续传、主清单选最高带宽），cargo test --workspace 全绿（app 88、engine 44），clippy 无告警。限制与未验证项：1）工作文件是顺序拼接的 TS 或 fMP4，没有转封装成单个 mp4，TS 来源的文件名为 .ts，fMP4 的输出未验证可播放，转封装方案（纯 Rust 或系统 ffmpeg）尚未决定；2）只支持点播（须有 ENDLIST）、整段、无 BYTERANGE、无加密或 AES-128，直播、SAMPLE-AES、I-frame 清单会被拒绝；3）加密分段要求服务端支持 Range 且密文长度为 16 的整数倍；4）主清单只取最高带宽的变体，独立音轨与字幕不下载；5）探测阶段每段至少一次请求，分段数千时启动较慢；6）没有应用层 HLS 端到端测试，没有断线重试、多密钥轮换、相对路径与重定向的专门用例；7）只用本机回环服务验证，未对真实站点验证；8）前端未做 HLS 提示或实机核对；9）不支持工作窃取。
V2-19 转封装调研（2026-12-09）：候选 hls-transmux 0.10.0（MIT，纯 Rust，TS 与 fMP4 进、MP4 出，不解码不转码，支持本地清单与 BYTERANGE，StreamingMp4 输出经 fMP4 再整理为经典 MP4）与 ts2mp4 0.4.0（MIT，仅 TS）。推荐 hls-transmux，理由是同时覆盖 TS 与 fMP4，且不要求用户安装 ffmpeg，Windows 与 Linux 行为一致；系统 ffmpeg 仅本机存在，不作为依赖。接入设想：任务发布工作文件后，为已解密的工作文件生成本地清单（每段用 BYTERANGE 指向文件内偏移，fMP4 用带 BYTERANGE 的 MAP），转封装写出同目录的 mp4，源 TS 是否保留待定。未决：1）这会产生第二个文件，与 ADR 0006 单一工作文件的假设有出入，需要新增转换阶段、持久意图与失败回退（转换失败时保留 TS 并如实报告）；2）只支持 H.264／H.265 与 AAC-LC，其他编码须回退为保留 TS；3）hls-transmux 的 reqwest 与 aes、cbc 版本固定，需关闭默认特性并核对与现有依赖共存；4）尚未写任何转封装代码，也未用真实视频验证。

V2-19 转封装记录（2026-12-09）：引擎层 `hls::convert::ts_to_mp4` 用 hls-transmux 把已解密的 TS 转为 mp4，并提供阻塞入口 `ts_to_mp4_blocking`。用本机 ffmpeg 生成的 H.264 加 AAC 夹具验证：输出 ffprobe 显示 h264 加 aac，时长 6.037 秒，与源一致；把整个拼接 TS 当作单一 BYTERANGE 段也能正确转换，所以转换阶段只读工作文件，不联网，不保存分段偏移。应用层 `tasks/convert.rs`：发布事务提交、任务进入 completed 之后才开始，作为尽力而为的后处理，不拉长发布事务。仅当来源为 HLS 且已发布文件以 MPEG-TS 同步字节开头时才转换；fMP4 保持原文件。输出先写内部临时名，再用硬链接以不覆盖方式发布为同目录同名 .mp4，同名已存在则放弃；原 TS 在任何结果下都保留。任务视图新增 `conversion`（converted／failed），投影为 `conversion` 字段。决定与限制：1）转换结果只在内存视图中，不持久化；重启后不重新转换也不显示结果，已有 mp4 仍在目录里；2）转换期间任务已是 completed，转换进行时没有进度显示；3）删除任务不删除 mp4，与保留已发布文件的规则一致，mp4 不由应用登记所有权；4）转换在阻塞线程里用独立运行时执行，占用一个文件操作槽位；5）非 H.264／H.265 加 AAC-LC 的编码会转换失败，保留 TS 并标记 failed，失败原因未向用户细分；6）崩溃可能遗留 `.opentdm-<任务ID>.mp4.partial`，下次同任务转换会先覆盖清理，但不会自动扫描。测试：app 层新增 4 个（命名规则、TS 识别、坏输入失败且不留输出、夹具转换成功且不覆盖，夹具用例需设置 OPENTDM_HLS_FIXTURE）。未验证：没有应用层 HLS 端到端测试，没有真实站点验证，没有断线重试、多密钥、相对路径或重定向的专门用例，转换结果通过任务 notice 字段显示为已完成任务的提示文字，前端未改动，未做实机界面核对。

V2-20 阶段记录（2026-12-09）：设计见 docs/design/bt.md。结论是 BT 不并入 ADR 0006 的单工作文件账本，而作为独立任务类型，由 librqbit 9.1.0 在任务专属子目录内自管存储与续传。引擎层 opentdm_engine::bt 已完成并通过一个回环互传测试。依赖踩坑：librqbit 的 rust-tls 特性会引入 aws-lc-sys，本机链接失败，已改为不启用它并启用 librqbit-core 的 sha1-crypto-hash。未完成与未验证项见设计文档末尾。

V2-19 应用层验证补充（2026-12-09）：新增 tasks/tests/hls.rs，3 个应用层端到端用例，均走本机回环 HTTP 服务：1）相对路径（./、../）与清单入口 302 重定向，下载内容与分段拼接逐字节一致；2）AES-128 四段（含非块对齐与整块对齐长度）解密一致，且被中途切断的分段确实被请求至少 3 次后重试成功；3）真实 H.264 加 AAC 的 TS 分段（本机 ffmpeg 生成，需设置 OPENTDM_HLS_FIXTURE，未设置则跳过）下载完成后转换，出现同目录 .mp4 且原 TS 保留。cargo test --workspace 全绿（app 94 加夹具 1，engine 47），clippy 无告警。此前票据里“没有应用层端到端测试，没有断线重试、相对路径或重定向的专门用例”的说法作废。仍未验证：多密钥轮换（KEY 在中途变化）、fMP4 来源、转换失败路径的应用层用例、真实站点、前端实机界面。

V2-20 追加记录（2026-12-09）：应用层 `opentdm_app::bt::BtService` 已落地：预览（只列文件，磁力带 60 秒元数据超时）、登记（路径分量逐个拒绝而非改写，子目录独占创建，同键重试幂等，已存在目录不接管并回滚登记）、选文件下载、暂停、继续、完成后默认移出会话停止做种、两阶段删除（只清登记文件，未知文件保留并报告）、启动恢复。`TargetDirectory` 新增 `create_subdirectory`（Linux `mkdirat`，Windows `FILE_CREATE`）。回环测试：引擎 3 项、应用 BT 13 项（含多文件选择、重试幂等、删除保留未知文件）。`cargo test --workspace` 全绿（app 109、engine 49），clippy 无告警。观察：librqbit 会为未选中文件创建 0 字节占位文件，删除按登记的全部文件清理。

V2-19／V2-20／V2-21 收尾与 Windows 全量验证（2026-12-09，Windows x64，rustc 1.100.1）：
- **前端接 BT**：新增 `frontend/bt.js`、`frontend/bt-model.js` 与 `tests/bt.test.mjs`，更新 `frontend/bridge/contracts.js`、`frontend/bridge/desktop.js`、`frontend/index.html`、`frontend/downloads.js`、`frontend/styles.css`。BT 通过独立 5 个命令（`bt_choose_torrent`、`bt_preview`、`bt_add`、`bt_list`、`bt_control`）与 `bt:changed` 事件接入，不并入 `read_task_list`；活动 BT 任务期间按 1 秒周期轮询 `bt_list`，空闲或窗口隐藏自动停表。Node 前端测试 46 项全绿。
- **BT 应用层余项测试**：新增 `pause_resume_and_stop_manage_live_session_state`（验证 `start` → `pause` → `start` 复用句柄与 `stop()` 停机暂停）与 `restart_recovers_to_paused_and_resumes_existing_pieces`（模拟重启重开库、`recover()` 置为暂停、全新会话 `start()` 校验已有磁盘分片并续传完成）。同步修复 Windows 下相对路径分隔符归一化（`service.rs` `collect` 与引擎／应用 BT 测试）以及 `files/tests.rs` 的 Windows-only 导入。
- **HLS 余项测试**：新增 3 个应用层端到端用例：`rotating_aes_keys_and_plain_segment_decrypt_in_order`（多密钥轮换、显式 IV、序列号 IV 与 `METHOD=NONE` 切换）、`fmp4_with_init_map_downloads_in_order_without_ts_conversion`（fMP4 `#EXT-X-MAP` 与默认 `.mp4` 输出、不误触发 TS 转封装）、`corrupt_transport_stream_keeps_ts_and_marks_conversion_failed`（损坏 TS 转换失败后保留原 TS、标记 `Failed` 且不留 `.mp4`/`.partial`）。本机 FFmpeg 生成 H.264+AAC 夹具验证 `real_transport_stream_is_converted_after_completion` 与 `fixture_converts_once_and_never_overwrites` 均通过。
- **Windows 全量验证**：`cargo test --workspace --locked` 全绿（`opentdm-app` 112 通过／4 忽略、`opentdm-engine` 49 通过、`opentdm-desktop` 2 通过），`cargo clippy --workspace --all-targets --locked -- -D warnings` 零告警；`src-tauri/src/native/windows.rs`（含 `torrent_file`）与 Windows DPAPI FTP 凭据代码均已编译验证。
- **V2-21 ed2k 决策**：完成 Rust 生态许可证与工程成本核实，结论见 [ed2k 可行性评估](../design/ed2k-feasibility.md)，决定本期不实施 ed2k，不留占位代码。
- **规格与票据补齐**：已在 [spec](../specs/rust-v2.md) 补齐 R16～R24 与 A20～A28，并生成 `docs/tasks/rust-v2/13..21` 全部 9 份票据文件。
- **Windows 实机窗口核对**：在隔离数据目录启动 `target/debug/OpenTDM-V2.exe` 并核验完整窗口截图（150% DPI 物理 1672×1136），无 stderr 报错，成功初始化 SQLite WAL 与 WebView2，状态栏显示“就绪”；主工具栏（含 `BT 下载` 与 `HTTP / FTP / HLS / BT`）、常规列表空态及底部独立 `BT 下载` 区块布局对齐无遮挡。
- **仍未验证项（如实记录）**：公网 BT 种子、多 tracker、DHT 发现与跨 NAT 传输未实测；BT 限速与 HTTP 全局额度共享未实现；FTPS TLS 握手未建自签服务端实测；真实公网 HLS 站点与非本机商用 FTP 服务端未实测；窗口内逐项交互点击（HTTP／FTP／HLS／BT 实时下载对话框与文件选择器操作）留待本机人工走查；Linux 端新增前端与测试本轮在 Windows 执行，未重新在 Linux 跑一遍。
