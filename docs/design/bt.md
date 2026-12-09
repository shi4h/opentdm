# BT 下载设计（V2-20）

日期：2026-12-09。状态：已落地引擎层、应用层 `BtService`、Tauri 命令与独立前端界面；公网／DHT／tracker 未实测。

## 结论

BT 不并入 ADR 0006 的“单工作文件加区间账本”。原因：`task_runtime` 每任务只有一个最终名、一个工作记录和唯一目标键，而 BT 是多文件、按分片乱序校验，librqbit 的 `TorrentStorage` 以文件编号和偏移读写，并自带分片位图续传。强行映射会破坏单文件发布、不覆盖和删除所有权的假设。ADR 0006 对 HTTP、FTP、HLS 保持不变。

## 方案

1. 引擎层新增 `opentdm_engine::bt`，封装 librqbit 9.1.0（Apache-2.0，`default-features = false`，不启用 `rust-tls`，另启 `librqbit-core` 的 `sha1-crypto-hash`；reqwest 只有 0.13.5 一份，复用 native-tls。启用 `rust-tls` 会引入 aws-lc-sys，本机 /usr/lib/aws-lc 的 libcrypto 会抢在 OpenSSL 前链接，导致 ERR_get_error_all 未定义，已踩坑并规避）。只暴露本项目需要的窄接口：解析 `.torrent` 与磁力、列文件、选文件、开始、暂停、进度、停止。
2. 每个 BT 任务在所选目录下独占一个子目录，名称由应用生成并登记；librqbit 只在该子目录内写入。不覆盖用户已有文件：子目录已存在则拒绝。
3. 任务表新增 BT 专属记录（信息哈希、所选文件、子目录身份、阶段），不复用 `task_runtime` 的单文件字段。迁移须提升 `SCHEMA_VERSION`，并只增表不改旧表。
4. 续传依赖 librqbit 对子目录内已有数据的重新校验，而非我们的区间账本。重启后先校验再继续，代价是大种子重启慢。
5. 默认不做种：完成后停止上传并释放会话；用户可显式开启，默认关闭。
6. 多文件回执：完成后列出每个文件的相对路径、大小与是否被跳过。删除任务只清理登记的子目录内容，用户在子目录外的文件不动。
7. 磁力链接先取元数据，期间任务显示准备中；取不到元数据按超时失败，不无限等待。

## 与用户目标的取舍

- 速度：BT 速度取决于种子与节点，不承诺提升。
- 隐私：DHT、本地发现、UPnP 会向外暴露本机，默认保留 DHT，关闭 UPnP 与本地发现，设置里可开。
- 平台：librqbit 在 Linux 与 Windows 均已编译并通过本地回环测试。

## 未决与未验证

- 没有公网种子可测，只能用本机回环 tracker 与两个会话互传。
- 任务队列、限速、连接额度与现有 HTTP 额度如何共享，实现前再定。
- 前端需要文件选择界面与多文件回执展示，尚未设计。

## 实施进度（2026-12-09）

已完成：引擎层 `opentdm_engine::bt`（Client、Torrent、Source、Progress，支持 .torrent 字节与磁力、选文件、初始节点、暂停、继续、进度）；回环测试一个：会话 A 做种，会话 B 经 `bt::Client` 下载 300 KB 单文件，逐字节一致。`cargo test --workspace` 全绿（app 92、engine 47），clippy 无告警。

未完成：应用层任务类型、SQLite 新表与迁移、子目录登记与删除所有权、多文件回执、做种停止策略、磁力取元数据超时、限速与额度共享、前端文件选择与展示。多文件、磁力、tracker、DHT 均未测试；Windows 未编译核对。

## 应用层结构决定（2026-12-09）

读完调度器、登记、删除与恢复事务后确认：`tasks` 流水线以“单工作文件、固定字节区间、单写入者、发布后 completed”为前提，`task_runtime`、`ranges`、`recover`、`begin`、`bind`、`finalizing` 全部依赖它，BT 不接入这条流水线。

- 新增独立 `BtService`（`opentdm_app::bt`），自带表、状态机与恢复，不读写 `tasks`、`ranges`、`task_runtime`、`intents`。
- 新表（schema 3，只增表，不改旧表）：`bt_tasks`（身份、来源摘要、信息哈希、目标目录与身份、子目录名、状态、代次、总字节、已保存字节、错误码、做种开关）、`bt_files`（每文件序号、相对路径、大小、是否选中，即多文件回执）、`bt_submissions`（提交键与指纹，幂等）。
- 状态：`paused`、`downloading`、`completed`、`failed`、`removing`。启动时 `downloading` 恢复为 `paused`，与现有语义一致。
- 删除：先持久化 `removing`，停止并移除会话中的种子，仅清理本任务登记的子目录内容，成功后同事务删除任务行；子目录内出现未登记的文件时保留并报告，不递归清理未知对象。
- 目录所有权：子目录由应用独占创建（目标已存在则拒绝），名称由应用从种子名生成并去除路径分隔符，登记目标目录身份，恢复时核对。
- 不改 ADR 0006。HTTP、FTP、HLS 行为不变。
- Tauri 层与前端采用独立通道，不把 BT 行并入 `read_task_list`（避免破坏既有 `taskView` 严格状态枚举校验）：新增 5 个独立命令（`bt_choose_torrent`、`bt_preview`、`bt_add`、`bt_list`、`bt_control`）与 `bt:changed` 事件；种子字节仅在后端暂存（上限 10 MB），前端只接触预览元数据、固定中文错误文案与进度行。
- 前端新增 `bt.js` 与 `bt-model.js`，在主界面底部独立呈现 BT 区块与新增对话框（支持磁力解析、选择本地 `.torrent`、文件勾选、目录选择、开始／暂停／重试／做种开关／删除确认），结合 `bt:changed` 与活动任务 1 秒按需轮询刷新，无活动 BT 任务或窗口隐藏时停表。

## 实施进度与未验证项（2026-12-09）

已完成：
- 引擎层 `opentdm_engine::bt`（预览、添加、选文件、初始节点、暂停、继续、进度、移出会话）。
- 应用层 `opentdm_app::bt::BtService` 与 schema v3（`bt_tasks`、`bt_files`、`bt_submissions`）：预览、路径安全拒绝、子目录独占创建、幂等重试、多文件选择、暂停／继续／停机暂停、完成后默认移出会话停止做种、两阶段删除（仅清登记文件，保留并报告未知文件，跨平台统一 `/` 分隔符）、重启恢复 `recover()` 与 `start()` 校验已有分片续传。
- Tauri 层 5 个命令、`bt:changed` 事件、ACL 权限、Windows／Linux `.torrent` 文件选择及退出前最多 10 秒暂停保存。
- 前端独立 BT 区块、新增对话框、桥接契约校验与 Node 单元测试。
- Windows 与 Linux 均完成本地回环自动化测试。

未验证与已知限制：
- 本机测试均基于回环 seeder，未在真实公网验证公网种子、多 tracker、DHT 发现与跨 NAT 连接。
- BT peer 连接数、上传带宽限速尚未与 HTTP 共享配额体系做全局联动限制。
- `librqbit` 对未选中文件会创建 0 字节占位文件，删除按登记文件清单统一清理。
- `bt:changed` 目前仅在新增与控制操作时主动推送，下载中实时进度与自动完成状态由前端在存在活动 BT 任务时以 1 秒周期轮询 `bt_list` 同步。
