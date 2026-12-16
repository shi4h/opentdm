# OpenTDM Rust V2

## 开源许可与致谢

OpenTDM 自有代码采用 MIT 许可证。分发副本或实质性部分时，请保留版权声明和许可文本。第三方组件各自适用上游许可。[MIT 全文](LICENSE) · [第三方许可与发行包说明](THIRD-PARTY-NOTICES.md)

感谢 Naman Balaji 的 tdm 为 V1 下载引擎提供基础，也感谢为 V2 的技术调研、下载能力和桌面应用提供支持的开源项目。[项目致谢与参考范围](ACKNOWLEDGEMENTS.md)

## 构建与使用

在目标系统上从仓库根目录运行打包命令。每个包都附带同名的 `.sha256` 校验文件。

| 平台 | 本机构建命令 | 产物 | 使用说明 |
| --- | --- | --- | --- |
| Windows 11 x64 | `./scripts/rust-v2.ps1 package` | `dist/rust-v2/*.zip` | [Windows 便携版](docs/usage/windows-zip.md) |
| macOS Intel 和 Apple Silicon | `bash scripts/package-macos.sh` | `target/package/*-macos-universal.dmg` | [macOS 通用版](docs/usage/macos-dmg.md) |
| Linux x86_64 | `bash scripts/package-linux.sh` | `target/package/*.tar.gz` | [Linux 便携版](docs/usage/linux-tarball.md) |

打包时使用 Python 收集第三方许可。Windows 需要 MSVC 和 Python 3.11+，首次构建先运行 `./scripts/rust-v2.ps1 setup`。macOS 和 Linux 需要 Python 3.9+ 和 rustup。macOS 还需要 Xcode Command Line Tools，首次构建先运行 `rustup target add x86_64-apple-darwin aarch64-apple-darwin`。Linux 需要 WebKitGTK 4.1 和 D-Bus 等开发包，Ubuntu 安装命令见工作流。

在 GitHub Actions 中手动运行 **Package OpenTDM V2** 或推送 `v2.*` 标签，三个系统会分别构建并上传到该次运行的 Artifacts。[三端打包工作流](.github/workflows/package.yml)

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

V2 采用 Rust＋Tauri 2 和现有前端的独立副本，面向 Windows、macOS 和 Linux 桌面。[Windows 与 Linux 平台决策](docs/adr/0010-windows-and-linux-platform-support.md) · [macOS 平台决策](docs/adr/0012-macos-universal.md)

V2 从独立空任务库开始，不接管 V1 历史任务、断点或凭据。旧数据继续保留并由 V1 管理。macOS 使用用户的 Application Support，Linux 默认使用 XDG 数据目录，Windows 默认使用程序旁的 `data-v2/`。SQLite 管理持久元数据，下载内容采用目标同卷单工作文件，并按已确认的检查点协议恢复。仅备份 `data-v2/` 不包含下载内容。

下载目标限本地盘。Windows 支持 NTFS，macOS 支持 APFS，Linux 支持 ext4、btrfs、xfs 和 ntfs3。现存任务记录最多 10000 条，包含已完成记录。删除回执不自动过期，取消旧版 16 MiB 任务库及累计 100000 条回执的限制，实际存储失败仍需明确处理。

开发验收保留必要短时功能、故障回归和实际界面检查；长时间耐久及大体量文件验证已从计划与交付门槛移除，长期稳定性和大文件表现由本地实际使用观察反馈。

V1 的现用 EXE、工具缓存与真实数据属于本机未纳入版本管理的运行产物，保留原位置。根目录 `docs/specs/desktop-v0.md` 仅是既有 Go 程序的兼容启动定位标记，V1 原规格位于 `V1/docs/specs/desktop-v0.md`。
