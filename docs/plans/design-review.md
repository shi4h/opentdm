# Rust V2 方案审查与决策记录

日期：2026-12-04。状态：第 1 轮已确认，进入第 2 轮；完整实施方案尚未确认。

输入：[原重构提案](../OpenTDM_Rust_V2_重构方案.md)。固定事实基线为已发布 `v1.0.0`，提交 `aa5c9a891e1e1b75984922295456b1ffab2af076`。原稿作为提案保留，不能直接按其旧参数生成 Rust 实现。

## 已确定的边界

- 用户明确选择 Rust 重构方向，并要求新分支开发，见 [Rust V2 ADR 0001](../adr/0001-independent-rust-rebuild.md)。当前分支为 `feature/rust-v2`，基于 `dev`；V1 发布基线保留。用户已进一步确认独立重建：仓库根目录作为 Rust V2 工程，Go V1 放入 `V1/` 保持只读；不在 Go 源码、前端或构建入口上原位替换。
- 用户在第 1 轮回答“全部按建议”：优先保证 Rust 实现、行为正确和可维护性；完整继承已发布 V1；首发 Windows 11 x64 桌面，CLI 与跨平台后置。详见 [Rust V2 ADR 0002](../adr/0002-v2-goals-and-first-release-scope.md)。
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
    A[已确认：独立 Rust 工程，Go V1 只读基线] --> B[已确认：Rust、行为正确、可维护性]
    A --> C[已确认：完整继承 V1 功能]
    A --> D[已确认：Windows 11 x64 桌面]
    B --> E[Q4：桌面宿主与前端复用]
    D --> E
    C --> F[Q5：V1 历史数据接管范围]
    D --> I[Q6：发行包形态]
    F --> J[数据目录、凭据迁移与互斥机制]
    I --> J
    C --> G[模块职责与迁移顺序]
    E --> G
    J --> G
    G --> H[实施计划与有限验收投入]
```

### 第 1 轮：已确认

1. **首要目标**：完整 Rust 核心迁移、行为正确和可维护性优先，整体内存改善需要实测，不预先保证降幅。
2. **功能范围**：首版覆盖已发布 V1，包括 HF、1～32 路、批量新增／控制／删除及恢复保护；可以分阶段实现，不默认下线原稿遗漏的能力。
3. **平台与交付**：首发 Windows 11 x64 桌面，CLI 与跨平台后置，不扩大为媒体解析等新产品范围。

用户答复：“全部按建议”。

### 第 2 轮：当前待确认

4. **桌面宿主**：建议采用 Tauri 2，复制既有 HTML／CSS／JavaScript 到 V2 后迁移桥接，保持现有视觉及主要交互。该选择保留 WebView2 的资源成本。
5. **V1 数据接管范围**：建议支持接管 V1 任务、有效分块、完成／失败记录、HF 来源身份与删除回执，兼容方向为 Go V1 → Rust V2，不承诺 Go 读取 Rust 后续写入的数据。这是本次跨语言兼容范围的确认，不授权实际环境迁移。具体导入目录、复制或接管方式、凭据处理和回退步骤在该范围确定后再讨论。
6. **发行包形态**：建议继续提供完整解压即用的 Windows ZIP，安装器和自动更新后置。业务数据放在何处是下一层决策，不因 ZIP 选择自动确定。

Q4～Q6 均未批准；本轮不把 Tauri 写入依赖或执行数据迁移。既有“不启动自动续传”“不覆盖最终文件”等保护原则不重复拿来做任意取舍。
