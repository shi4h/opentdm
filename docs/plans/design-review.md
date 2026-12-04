# Rust V2 方案审查与决策记录

日期：2026-12-04。状态：第 1、2 轮及 Q7 已确认；Q8／Q9 已重新进行技术评估，进入使用边界确认。完整实施方案尚未确认。

输入：[原重构提案](../OpenTDM_Rust_V2_重构方案.md)。固定事实基线为已发布 `v1.0.0`，提交 `aa5c9a891e1e1b75984922295456b1ffab2af076`。原稿作为提案保留，不能直接按其旧参数生成 Rust 实现。

## 已确定的边界

- 用户明确选择 Rust 重构方向，并要求新分支开发，见 [Rust V2 ADR 0001](../adr/0001-independent-rust-rebuild.md)。当前分支为 `feature/rust-v2`，基于 `dev`；V1 发布基线保留。用户已进一步确认独立重建：仓库根目录作为 Rust V2 工程，Go V1 放入 `V1/` 保持只读；不在 Go 源码、前端或构建入口上原位替换。
- 用户在第 1 轮回答“全部按建议”：优先保证 Rust 实现、行为正确和可维护性；完整继承已发布 V1；首发 Windows 11 x64 桌面，CLI 与跨平台后置。详见 [Rust V2 ADR 0002](../adr/0002-v2-goals-and-first-release-scope.md)。
- 第 2 轮已确认 Tauri 2、前端副本复用及 ZIP 发布；用户明确不需要 V1 数据兼容，V2 使用独立空库，旧任务和凭据不接管，真实旧数据保留。见 [ADR 0003](../adr/0003-tauri-desktop-and-reused-frontend.md)、[ADR 0004](../adr/0004-separate-v2-data-without-v1-import.md)。
- Q7 已确认运行元数据放程序旁 `data-v2/`，见 [ADR 0005](../adr/0005-v2-data-directory.md)。用户对 Q8／Q9 要求合理的长期技术方案，未批准先前 JSON＋独立分块的简单沿用建议。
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
| 796 行：不可信块清零或重下 | 这是 Go V1 的历史保护规则。V2 不导入 Go 历史布局；自身损坏分块和来源变化仍需保留现场并拒绝混拼，不能借“不兼容”清理旧数据。见 `internal/transfer/recovery.go:13`、`internal/tasks/control.go:129`。 |
| 832～833 行：建议引入 schemaVersion | Go 任务库已有 `version`，读取版本 1／2、写版本 2。V2 已确定不兼容，可设计自己的格式标记与字段，无需实现 Go 旧库反序列化或升级。见 `internal/tasks/store_windows.go:29`、`:80`、`:163`。 |
| 759 行和启动恢复：操作标记都是暂态 | 删除意图是持久责任，重启后待清理任务不能继续下载。需覆盖 `removing`、顶层 `deleted` 和删除回执。见 `internal/tasks/model.go:40`、`internal/tasks/manager.go:153`。 |
| 能力、模块、来源及 P2/P3：缺少 HF 迁移 | V1 已支持固定来源身份、DPAPI Token、有界共享刷新、可信 LFS SHA-256。单一 `final_url` 不能表达长期身份与临时地址。见 `internal/huggingface/`、`internal/credentials/`。 |
| 命令表和 P3/P4：只覆盖单项管理 | 还需映射批量新增、批量控制、删除、凭据和并发设置。批量逐项接收、稳定提交键及部分成功语义都已发布。见 `download_service.go`、`internal/tasks/batch.go`、`batch_control.go`、`removal.go`。 |
| 调度设计：只列三任务及八工作者 | 还存在共享 HTTP 总额度 64、每主机 36，以及控制请求预留；新增与恢复共用四路准备。配额覆盖响应体生命周期，不能仅限制连接池空闲连接数。见 `internal/requestlimit/limit.go`、`internal/tasks/control.go:88`。 |
| 删除、幂等及文件安全：未展开 | 需迁移先存意图、停写、限定清块、原子移除记录与保存回执，以及拒绝 Junction／重解析点、保护最终路径、拒绝陈旧新增请求等行为。见 `internal/tasks/removal.go`、`cleanup_windows.go`。 |

Go V1 的任务身份为 32 位小写十六进制。V2 不接管旧记录，因此可以独立选择 ID 编码和提交指纹；仍须验证新任务身份稳定、重复提交不重复创建、删除后旧请求不复活。回归对照以业务结果为准，不要求旧格式字节相同。

## 技术事实与验证关口

- **Tauri 的内存边界**：Windows 上仍使用 WebView2，因此移除 Go 宿主不会移除浏览器进程及 DOM 分配。Rust 核心迁移和整体内存目标应分别定义；不能把语言变化当作内存指标已经满足。[Tauri 官方说明](https://v2.tauri.app/reference/webview-versions/)
- **两类文件提交不能共用错误语义**：Rust `std::fs::rename` 可替换已有目标，不能直接用于最终文件不覆盖发布；任务库原子保存反而需要替换旧库。合并必须在完成状态持久化成功后才清块。[Rust rename](https://doc.rust-lang.org/std/fs/fn.rename.html)
- **跨进程锁必须兼容实际打开方式**：Windows `OpenOptions` 默认允许读／写／删除共享，打开同名文件不等于取得 V1 的无共享互斥。V2 需要验证自己同一数据目录的跨进程互斥；既已决定隔离数据，不要求 Go/Rust 共写旧库的锁协议兼容。[Rust Windows OpenOptionsExt](https://doc.rust-lang.org/std/os/windows/fs/trait.OpenOptionsExt.html)
- **取消必须等待 I/O**：丢弃 `JoinHandle` 会分离任务，已经运行的 `spawn_blocking` 不会因 `abort` 自动停止。必须跟踪写入者并等待同步完成后再反馈或释放锁。[Tokio JoinHandle](https://docs.rs/tokio/latest/tokio/task/struct.JoinHandle.html)、[spawn_blocking](https://docs.rs/tokio/latest/tokio/task/fn.spawn_blocking.html)、[File](https://docs.rs/tokio/latest/tokio/fs/struct.File.html)
- **HTTP 配置要验证实际行为**：依赖 feature 合并可能重新启用压缩；空闲连接池限制不等于活动并发限制，无数据超时也不同于整个大文件请求的总超时。需以实际客户端配置和协议场景验证。[Reqwest ClientBuilder](https://docs.rs/reqwest/latest/reqwest/struct.ClientBuilder.html)

工具链只读检查结果：当前 PATH 未找到 `rustc`、`cargo`、`rustup`，标准 `.cargo/bin` 也未找到 Rust 编译器；已发现 VS 2022 BuildTools、MSVC 14.44.35207、Windows SDK 10.0.26100.0 和 WebView2 150.0.4078.83。这不是构建验证，不推断其他自定义路径完全没有 Rust，也未安装任何工具。

## 数据决策的适用范围

用户在 Q5 已明确“不需要兼容”，见 [ADR 0004](../adr/0004-separate-v2-data-without-v1-import.md)。取消原稿中的 Go 任务库导入、旧分块接管、旧凭据迁移与双向文件格式兼容要求。V1 的源码及小型合成场景仍用于行为回归对照，不读取真实用户任务来制作迁移样本。

V1 的 DPAPI 凭据绑定用户与 profile 路径这一事实仍成立，但 V2 无需处理旧密文迁移；用户在 V2 重新配置 Token。新凭据仍须加密保护，具体存储细节按新数据目录设计。新旧数据隔离，不删除或覆盖旧 `data/`。

不兼容仅针对 Go V1 存量，不授权未来清空 Rust V2 自己创建的数据。V2 遇到错误格式或损坏库时应保留并明确报错。

## 决策树与当前轮次

```mermaid
flowchart TD
    A[已确认：独立 Rust 工程与只读 V1 基线] --> B[已确认：行为正确与可维护性优先]
    A --> C[已确认：完整 V1 功能]
    B --> D[已确认：Tauri 2 与前端副本]
    C --> E[已确认：不接管 V1 数据]
    A --> F[已确认：Windows ZIP 首发]
    E --> G[已确认：data-v2 元数据目录]
    F --> G
    C --> H[技术建议：SQLite 与目标同卷单文件]
    G --> I[Q10：数据根的本地磁盘约束]
    H --> J[Q11：工作文件位置与备份边界]
    I --> K[存储方案定稿]
    J --> K
    D --> L[模块与接口设计]
    K --> L
    L --> M[实施计划与有限验证]
```

### 第 1 轮：已确认

1. **首要目标**：完整 Rust 核心迁移、行为正确和可维护性优先，整体内存改善需要实测，不预先保证降幅。
2. **功能范围**：首版覆盖已发布 V1，包括 HF、1～32 路、批量新增／控制／删除及恢复保护；可以分阶段实现，不默认下线原稿遗漏的能力。
3. **平台与交付**：首发 Windows 11 x64 桌面，CLI 与跨平台后置，不扩大为媒体解析等新产品范围。

用户答复：“全部按建议”。

### 第 2 轮：已确认

4. **桌面宿主**：采用 Tauri 2，复制既有 HTML／CSS／JavaScript 到 V2 后适配桥接，保持现有视觉及主要交互。用户答复“接受建议”。
5. **V1 数据接管范围**：用户答复“不需要兼容”。V2 独立空库，不导入或接管 V1 存量任务、分块、来源身份、删除回执或凭据，旧数据保留。原先建议的单向接管已被否决。
6. **发行包形态**：完整解压即用的 Windows ZIP，安装器和自动更新后置。用户答复“接受建议”；ZIP 形态不自动决定运行数据位置。

### 第 3 轮：Q7 已确认，Q8／Q9 重新评估

7. **运行数据位置**：发布版任务库、配置、凭据和日志默认放在程序旁 `data-v2/`；开发与回归使用独立测试目录，最终下载目录仍由用户选择。用户答复“接受建议”。
8. **任务库存储**、9. **临时分块模型**：用户明确“不用先简单的做，需要合理的技术方案处理”。原先以降低初期复杂度为主要理由的 JSON＋独立 `.part` 建议没有被采纳，不再作为默认实施路线。

已完成只读一手资料核查，形成 [存储、写入与恢复推荐方案](../design/storage-and-download.md)：SQLite 管理持久元数据，目标同卷单个工作文件保存内容；并发网络与单个磁盘写入所有者解耦；通过写入屏障、文件同步、数据库短事务、发布／删除意图保证恢复边界。该方案不是已实现或已验证性能的声明。

### 当前待确认：推荐方案的使用边界

10. **元数据磁盘条件**：建议程序与 `data-v2/` 放在本地可写磁盘，不直接在 NAS／UNC／网络映射盘上运行 WAL 数据库。此条件不自动决定最终下载目标的支持范围。
11. **工作文件位置**：建议工作内容放在最终目录同盘的应用专属临时文件，减少完整合并副本和跨盘复制；仅备份 `data-v2/` 不包含未完成内容和最终文件。

用户接受这些边界后，建议将技术方案确定为 Q8／Q9 的路线。SQL 参数、缓冲、线程实现与 Windows API 由工程核查负责，不把这些实现细节逐项交给用户代选。尚未加入相应依赖或生成业务实现。
