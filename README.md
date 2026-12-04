# OpenTDM Rust V2

状态：独立重构方案访谈中。仓库根目录已建立最小 Rust workspace 入口，业务模块与桌面宿主尚待设计确认。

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
- [方案审查、决策树与访谈](docs/plans/design-review.md)
- [业务术语](GLOSSARY.md)
- [用户提供的原始提案](docs/OpenTDM_Rust_V2_重构方案.md)
- [V1 基线指纹](docs/reference/v1-baseline.json)

Rust 方向与工程隔离方式已经确认。首版面向 Windows 11 x64 桌面，完整继承 V1 功能，以行为正确和可维护性为优先目标；CLI 与跨平台后置。桌面宿主、历史数据接管机制、发行包形态和实施阶段仍在讨论，设计讨论不授权直接操作真实任务或凭据。

V1 的现用 EXE、工具缓存与真实数据属于本机未纳入版本管理的运行产物，保留原位置。根目录 `docs/specs/desktop-v0.md` 仅是既有 Go 程序的兼容启动定位标记，V1 原规格位于 `V1/docs/specs/desktop-v0.md`。
