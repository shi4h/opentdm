# OpenTDM Rust V2

Windows 11 x64 便携版已完成本地交付。运行 `./scripts/rust-v2.ps1 package` 生成 `dist/rust-v2/` 下的 ZIP，解压后启动 `OpenTDM-V2.exe`。[使用说明](docs/usage/windows-zip.md) · [联合验收报告](docs/reports/rust-v2/12-package-and-acceptance.md)

开发分支为 `feature/rust-v2`，起点是已发布 `v1.0.0` 的提交 `aa5c9a891e1e1b75984922295456b1ffab2af076`。**根目录承载 Rust V2，`V1/` 保存只读 Go 基线**。Rust 实现在根工程中独立推进，前端等资源按需从 V1 复制后适配。

```text
opentdm/
├── Cargo.toml           # Rust V2 workspace
├── crates/              # 引擎与应用核心
├── src-tauri/           # 桌面宿主与权限
├── frontend/            # V1 前端独立副本与集中桌面桥接
├── scripts/             # 项目工具链、构建及短测入口
├── docs/                # V2 设计、ADR 与基线记录
├── GLOSSARY.md          # V2 领域术语
└── V1/                  # 已发布 Go V1，只读参照
```

设计记录：

- [Rust V2 实施规格（spec）](docs/specs/rust-v2.md)
- [实施 ticket 总表与依赖](docs/plans/rust-v2-tickets.md)
- [开发与桌面壳启动](docs/usage/rust-v2-development.md)
- [V2-01 实现与验证记录](docs/reports/rust-v2/01-workspace-and-shell.md)
- [V2-02 前端桥接与窗口验证](docs/reports/rust-v2/02-frontend-bridge.md)
- [V2-03 元数据与实例锁验证](docs/reports/rust-v2/03-metadata-store.md)
- [元数据 schema 与事务契约](docs/design/metadata-transactions.md)
- [V2-04 NTFS 文件生命周期验证](docs/reports/rust-v2/04-file-lifecycle.md)
- [工作文件身份、发布与清理契约](docs/design/file-lifecycle.md)
- [V2-05 HTTP 传输验证](docs/reports/rust-v2/05-http-transfer.md)
- [HTTP 来源、重试与额度契约](docs/design/http-transfer.md)
- [V2-06 写入与检查点验证](docs/reports/rust-v2/06-writer-and-checkpoints.md)
- [单写入者、背压与同步证明契约](docs/design/writer-and-checkpoints.md)
- [V2-07 任务生命周期验证](docs/reports/rust-v2/07-task-lifecycle.md)
- [可靠接收、调度与单项控制契约](docs/design/task-lifecycle.md)
- [V2-09 发布、删除与保存退出验证](docs/reports/rust-v2/09-publish-delete-shutdown.md)
- [V2-08 批量新增与控制验证](docs/reports/rust-v2/08-batch-operations.md)
- [批量操作契约](docs/design/batch-operations.md)
- [独立重建决策](docs/adr/0001-independent-rust-rebuild.md)
- [首要目标与首发范围](docs/adr/0002-v2-goals-and-first-release-scope.md)
- [Tauri 2 与前端复用](docs/adr/0003-tauri-desktop-and-reused-frontend.md)
- [独立数据与不兼容 V1](docs/adr/0004-separate-v2-data-without-v1-import.md)
- [V2 数据目录](docs/adr/0005-v2-data-directory.md)
- [SQLite 与单工作文件决策](docs/adr/0006-transactional-metadata-and-single-work-file.md)
- [首版本地 NTFS 下载目标](docs/adr/0007-local-ntfs-download-targets.md)
- [任务容量与删除回执](docs/adr/0008-task-capacity-and-durable-deletion-receipts.md)
- [存储、写入与恢复设计](docs/design/storage-and-download.md)
- [工程架构](docs/design/rust-v2-architecture.md)
- [桌面命令、事件与 DTO 契约](docs/design/desktop-bridge-contract.md)
- [V1 行为与 V2 回归场景](docs/reference/v2-regression-matrix.md)
- [分阶段实施清单](docs/plans/rust-v2-implementation.md)
- [方案审查、决策树与访谈](docs/plans/design-review.md)
- [业务术语](GLOSSARY.md)
- [用户提供的原始提案](docs/OpenTDM_Rust_V2_重构方案.md)
- [V1 基线指纹](docs/reference/v1-baseline.json)

首版面向 Windows 11 x64 桌面，采用 Rust＋Tauri 2 和现有前端的独立副本，完整继承 V1 功能，以行为正确和可维护性为优先目标。发布形态为解压即用的 ZIP，CLI、跨平台、安装器及自动更新后置。

V2 从独立空任务库开始，不接管 V1 历史任务、断点或凭据。旧数据继续保留并由 V1 管理。任务库、配置、凭据和日志位于程序旁、本地可写的 `data-v2/`；SQLite 管理持久元数据，下载内容采用目标同卷单工作文件，并按已确认的检查点协议恢复。仅备份 `data-v2/` 不包含下载内容。

首版下载目标限本地 NTFS（包括 NTFS 移动硬盘），暂不支持网络盘和其他文件系统。现存任务记录最多 10000 条，包含已完成记录；删除回执不自动过期，取消旧版 16 MiB 任务库及累计 100000 条回执的限制，实际存储失败仍需明确处理。

开发验收保留必要短时功能、故障回归和实际界面检查；长时间耐久及大体量文件验证已从计划与交付门槛移除，长期稳定性和大文件表现由本地实际使用观察反馈。

V1 的现用 EXE、工具缓存与真实数据属于本机未纳入版本管理的运行产物，保留原位置。根目录 `docs/specs/desktop-v0.md` 仅是既有 Go 程序的兼容启动定位标记，V1 原规格位于 `V1/docs/specs/desktop-v0.md`。
