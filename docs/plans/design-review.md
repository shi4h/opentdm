# Rust V2 方案审查与决策记录

日期：2026-12-04。状态：设计访谈第 1 轮，尚未确认实施方案。

输入：[原重构提案](../OpenTDM_Rust_V2_重构方案.md)。固定事实基线为已发布 `v1.0.0`，提交 `aa5c9a891e1e1b75984922295456b1ffab2af076`。原稿作为提案保留，不能直接按其旧参数生成 Rust 实现。

## 已确定的边界

- 用户明确选择 Rust 重构方向，并要求新分支开发，见 [Rust V2 ADR 0001](../adr/0001-independent-rust-rebuild.md)。当前分支为 `feature/rust-v2`，基于 `dev`；V1 发布基线保留。用户已进一步确认独立重建：仓库根目录作为 Rust V2 工程，Go V1 放入 `V1/` 保持只读；不在 Go 源码、前端或构建入口上原位替换。
- 已有界面风格、任务与最终文件保护规则继续作为设计依据。任何样式方向变更仍需用户决定。
- 用户已要求停止自动长时间验证，转入使用反馈。原稿第 12、13 节的 30 分钟测试不构成重新启动长测的授权；测试投入与重构目标需要在后续计划中协调，不能机械照搬为每阶段关卡。
- 本轮完成用户要求的根目录 Rust 工程布局、最小无依赖 Cargo 入口及只读 Go 归档；继续审查和访谈，不安装工具链、生成 Rust 业务实现或操作真实任务库。

## 当前稿与已发布 V1 的差异

以下行号对应收到的原稿，源码路径相对 `V1/` 只读 Go 基线目录，事实不需要用户替代核查。

| 原稿位置 | 当前事实及修订要求 |
| --- | --- |
| 79、151、448、545、584、1075 行：最多 8 路 | 默认 8、可配置 1～32 路；设置下次调度生效，既有分块不重切。见 `internal/transfer/download.go:32`、`internal/tasks/connections.go:11`。 |
| 86、617、8.1 节：最多 3 次尝试 | 当前为每块最多 12 次总尝试、连续 3 次无有效进展提前停止、累计等待最多 10 分钟，遵守 `Retry-After`。见 `internal/transfer/retry.go:18`。 |
| 544～546 行：Range 可用即并行分块 | 安全并行还要求可信版本依据；不能把单有 Range 能力当作同一内容证明。见 `internal/transfer/types.go:21`、`:57`。 |
| 796 行：不可信块清零或重下 | 不可信历史布局当前保留并拒绝恢复；缺块核对、安全重下与历史不可信块必须分开。见 `internal/transfer/recovery.go:13`、`internal/tasks/control.go:129`。 |
| 832～833 行：建议引入 schemaVersion | 当前任务库已有 `version`，读取版本 1／2、写版本 2，并在首次升级前备份版本 1。不能直接改名或遗漏已有字段。见 `internal/tasks/store_windows.go:29`、`:80`、`:163`。 |
| 759 行和启动恢复：操作标记都是暂态 | 删除意图是持久责任，重启后待清理任务不能继续下载。需覆盖 `removing`、顶层 `deleted` 和删除回执。见 `internal/tasks/model.go:40`、`internal/tasks/manager.go:153`。 |
| 能力、模块、来源及 P2/P3：缺少 HF 迁移 | V1 已支持固定来源身份、DPAPI Token、有界共享刷新、可信 LFS SHA-256。单一 `final_url` 不能表达长期身份与临时地址。见 `internal/huggingface/`、`internal/credentials/`。 |
| 命令表和 P3/P4：只覆盖单项管理 | 还需映射批量新增、批量控制、删除、凭据和并发设置。批量逐项接收、稳定提交键及部分成功语义都已发布。见 `download_service.go`、`internal/tasks/batch.go`、`batch_control.go`、`removal.go`。 |
| 调度设计：只列三任务及八工作者 | 还存在共享 HTTP 总额度 64、每主机 36，以及控制请求预留；新增与恢复共用四路准备。配额覆盖响应体生命周期，不能仅限制连接池空闲连接数。见 `internal/requestlimit/limit.go`、`internal/tasks/control.go:88`。 |
| 删除、幂等及文件安全：未展开 | 需迁移先存意图、停写、限定清块、原子移除记录与保存回执，以及拒绝 Junction／重解析点、保护最终路径、拒绝陈旧新增请求等行为。见 `internal/tasks/removal.go`、`cleanup_windows.go`。 |

固定任务身份目前为 32 位小写十六进制。新任务 ID 生成库的选择不能默默改变旧记录身份格式；指纹和批次提交键应通过 fixture 对照，而不是直接使用 UUID 默认字符串。

## 技术事实与验证关口

- **Tauri 的内存边界**：Windows 上仍使用 WebView2，因此移除 Go 宿主不会移除浏览器进程及 DOM 分配。Rust 核心迁移和整体内存目标应分别定义；不能把语言变化当作内存指标已经满足。[Tauri 官方说明](https://v2.tauri.app/reference/webview-versions/)
- **两类文件提交不能共用错误语义**：Rust `std::fs::rename` 可替换已有目标，不能直接用于最终文件不覆盖发布；任务库原子保存反而需要替换旧库。合并必须在完成状态持久化成功后才清块。[Rust rename](https://doc.rust-lang.org/std/fs/fn.rename.html)
- **跨进程锁必须兼容实际打开方式**：Windows `OpenOptions` 默认允许读／写／删除共享，打开同名文件不等于取得 V1 的无共享互斥。Go 与 Rust 的锁还需要交叉测试。[Rust Windows OpenOptionsExt](https://doc.rust-lang.org/std/os/windows/fs/trait.OpenOptionsExt.html)
- **取消必须等待 I/O**：丢弃 `JoinHandle` 会分离任务，已经运行的 `spawn_blocking` 不会因 `abort` 自动停止。必须跟踪写入者并等待同步完成后再反馈或释放锁。[Tokio JoinHandle](https://docs.rs/tokio/latest/tokio/task/struct.JoinHandle.html)、[spawn_blocking](https://docs.rs/tokio/latest/tokio/task/fn.spawn_blocking.html)、[File](https://docs.rs/tokio/latest/tokio/fs/struct.File.html)
- **HTTP 配置要验证实际行为**：依赖 feature 合并可能重新启用压缩；空闲连接池限制不等于活动并发限制，无数据超时也不同于整个大文件请求的总超时。需以实际客户端配置和协议场景验证。[Reqwest ClientBuilder](https://docs.rs/reqwest/latest/reqwest/struct.ClientBuilder.html)

工具链只读检查结果：当前 PATH 未找到 `rustc`、`cargo`、`rustup`，标准 `.cargo/bin` 也未找到 Rust 编译器；已发现 VS 2022 BuildTools、MSVC 14.44.35207、Windows SDK 10.0.26100.0 和 WebView2 150.0.4078.83。这不是构建验证，不推断其他自定义路径完全没有 Rust，也未安装任何工具。

## 兼容问题的适用范围

[ADR 0002](../../V1/docs/adr/0002-preserve-existing-downloads-on-upgrade.md) 已确认 V1 功能扩展保留现有任务和有效断点，不要求旧程序读取新数据。Rust 跨语言接管属于本次需要明确的机制：直接接管同目录、导入独立目录、是否要求 Go/Rust 往返使用，不能混为一谈。

[ADR 0004](../../V1/docs/adr/0004-profile-scoped-hf-credentials.md) 还要求注意凭据绑定当前 Windows 用户及规范化 profile 路径。若 V2 改用 Tauri 默认数据目录，不能承诺复制 `hf-token.bin` 即可使用。具体接管范围、目录、凭据处理和失败回退要在功能范围确定后讨论；设计讨论不授权迁移或清理真实数据。

## 决策树与当前轮次

```mermaid
flowchart TD
    A[已确认：独立 Rust 工程，Go V1 只读基线] --> B[Q1：首要目标与内存收益要求]
    A --> C[Q2：V2 首版功能覆盖范围]
    A --> D[Q3：目标平台与交付形态]
    B --> E[桌面宿主与验证方式]
    D --> E
    C --> F[数据、凭据、锁及兼容边界]
    D --> F
    C --> G[模块职责与迁移顺序]
    E --> G
    F --> G
    G --> H[实施计划与有限验收投入]
```

当前只询问前置条件已经齐备的 Q1～Q3，均为待确认，不将建议写成已采纳决定：

1. **首要目标**：建议优先确保完整 Rust 核心迁移和可维护性，整体内存改善作为需要实测的目标，不预先保证降幅。
2. **功能范围**：建议 V2 首版覆盖已发布 V1，包括 HF、1～32 路、批量新增／控制／删除及恢复保护；可以分阶段实现，但不能因原稿遗漏默认下线能力。
3. **平台与交付**：建议首发仍为 Windows 11 x64 桌面，CLI 与跨平台交付后置；不扩大为媒体解析等新产品范围。

本轮回答后再决定 Tauri、跨语言数据接管和实现阶段。既有“不启动自动续传”“不覆盖最终文件”等保护原则不重复拿来做任意取舍。
