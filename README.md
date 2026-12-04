# OpenTDM Rust V2

状态：独立重构方案访谈中。仓库根目录已有最小 Rust workspace 入口，已确认 Tauri 2 宿主及 `data-v2/` 元数据目录；存储与写入技术方案已形成，待确认使用边界。

开发分支为 `feature/rust-v2`，起点是已发布 `v1.0.0` 的提交 `aa5c9a891e1e1b75984922295456b1ffab2af076`。**根目录承载 Rust V2，`V1/` 保存只读 Go 基线**。Rust 实现在根工程中独立推进，前端等资源按需从 V1 复制后适配。

```text
opentdm/
├── Cargo.toml           # Rust V2 workspace 与最小库入口
├── src/                 # Rust V2 代码
├── docs/                # V2 设计、ADR 与基线记录
├── GLOSSARY.md          # V2 领域术语
└── V1/                  # 已发布 Go V1，只读参照
```

设计记录：

- [独立重建决策](docs/adr/0001-independent-rust-rebuild.md)
- [首要目标与首发范围](docs/adr/0002-v2-goals-and-first-release-scope.md)
- [Tauri 2 与前端复用](docs/adr/0003-tauri-desktop-and-reused-frontend.md)
- [独立数据与不兼容 V1](docs/adr/0004-separate-v2-data-without-v1-import.md)
- [V2 数据目录](docs/adr/0005-v2-data-directory.md)
- [存储、写入与恢复推荐方案](docs/design/storage-and-download.md)
- [方案审查、决策树与访谈](docs/plans/design-review.md)
- [业务术语](GLOSSARY.md)
- [用户提供的原始提案](docs/OpenTDM_Rust_V2_重构方案.md)
- [V1 基线指纹](docs/reference/v1-baseline.json)

首版面向 Windows 11 x64 桌面，采用 Rust＋Tauri 2 和现有前端的独立副本，完整继承 V1 功能，以行为正确和可维护性为优先目标。发布形态为解压即用的 ZIP，CLI、跨平台、安装器及自动更新后置。

V2 从独立空任务库开始，不接管 V1 历史任务、断点或凭据。旧数据继续保留并由 V1 管理。任务库、配置、凭据和日志已确定放在程序旁 `data-v2/`；存储与写入推荐方案为 SQLite 元数据、目标同卷单临时文件和明确的持久检查点，待确认整体路线及使用边界。

V1 的现用 EXE、工具缓存与真实数据属于本机未纳入版本管理的运行产物，保留原位置。根目录 `docs/specs/desktop-v0.md` 仅是既有 Go 程序的兼容启动定位标记，V1 原规格位于 `V1/docs/specs/desktop-v0.md`。
