---
status: accepted
---

# 在独立工程重建 Rust V2，Go V1 保持只读基线

2026-12-04，用户明确要求使用 Rust 重构 OpenTDM，并切到新的开发分支跟进。随后进一步确认：新分支保留 Go V1 作为参照和回归基线，不在原 Go 项目上直接改造。`feature/rust-v2` 从 `dev` 的 V1 发布提交 `aa5c9a891e1e1b75984922295456b1ffab2af076` 创建，已发布的 `V1` 分支与 `v1.0.0` 标签保留。

用户随后明确目录方向：仓库根目录直接作为 Rust V2 工程，原 Go V1 放入下一层 `V1/` 保持只读。Rust 在根目录建立自己的 workspace、前端副本、测试和文档；复用资源时从 `V1/` 复制出来，桥接替换在副本内完成。这样可以对照 V1 行为，而不将两套构建和运行时混为原位改造。分阶段实施指新 Rust 工程内部逐步补齐功能，不指逐块替换现有 Go 工程。

这项选择相较继续维护 Go 实现，需要承担下载、任务管理及桌面桥接的重建成本。首要目标与首发范围由 [ADR 0002](0002-v2-goals-and-first-release-scope.md) 确认，Tauri 2 与前端复用见 [ADR 0003](0003-tauri-desktop-and-reused-frontend.md)，独立数据及不兼容 V1 的范围见 [ADR 0004](0004-separate-v2-data-without-v1-import.md)。存储路线已由 [ADR 0006](0006-transactional-metadata-and-single-work-file.md) 确认，不将原始提案整体视为已批准的实现方案。

工程职责见 [实施架构](../design/rust-v2-architecture.md)，访谈与事实差异见 [Rust V2 方案审查与决策记录](../plans/design-review.md)。

基线归档包含 V1 发布提交的全部 197 个受版本管理文件，迁移前后逐文件 SHA-256 一致，记录于 `docs/reference/v1-baseline.json`。本机未跟踪的 EXE、下载数据和凭据没有移动；旧启动定位标记保留。归档阶段在根目录建立了无依赖的最小 Cargo 库入口，后续按已确认架构扩展，不将该占位入口视为业务实现。
