# V2-12 Windows x64 便携包与联合验收

2026-12-04 在 Windows 11 专业版 x64（26200）、本地固定 NTFS、WebView2 150.0.4078.83 上完成本地验收。版本为 `2.0.0-dev`。解压到可写目录后启动 `OpenTDM-V2.exe`。[Windows ZIP](../../../dist/rust-v2/OpenTDM-2.0.0-dev-windows-x64.zip) · [SHA-256 校验文件](../../../dist/rust-v2/OpenTDM-2.0.0-dev-windows-x64.zip.sha256) · [使用说明](../../usage/windows-zip.md)

## 构建与复核

| 项目 | 实测值 |
| --- | --- |
| 源码基点 | `1fc8114ec298ea9f4a7390575e6c8e2d60d86974`，工作树含未提交实现 |
| 实际输入清单 SHA-256 | `a24e93c20566fb74eb3f0c483e3fd8d741a8e0c0aabe2eac63332c6b7a87af7f` |
| 工具链 | Rust 1.100.1，Windows x64 MSVC，release，Cargo.lock 锁定 |
| EXE SHA-256 | `906b7f77671e474a15d1ac8562ce939904315a1f1bc06f6da89385fd9d85046f` |
| ZIP SHA-256 | `8118a284cb799bd307914b2f9e36b02db47d23596487030a7daa2a94de6fd30b` |
| 包大小及内容 | 6,212,365 字节，486 个文件，269 个外部普通及构建依赖 |

在同一工作树与工具链下重复执行打包命令，两次 ZIP 摘要相同。解压前核对外部摘要、包内清单和每个文件。包内包含项目许可证、第三方许可原文、WebView2 SDK 声明、Rust 标准库声明和依赖源码定位。程序嵌入前端资源，系统提供 WebView2 Runtime。[构建脚本](../../../scripts/package-v2.py) · [补充许可原文](../../reference/release-licenses)

```powershell
./scripts/rust-v2.ps1 package
node --experimental-websocket scripts/verify-v2-desktop.mjs artifacts/rust-v2/v2-12 dist/rust-v2/OpenTDM-2.0.0-dev-windows-x64.zip
```

`fmt`、`check` 通过。`test` 通过 116 项，另有 3 个由父测试调用的进程辅助入口。`test-frontend` 通过 41 项。[开发与复现](../../usage/rust-v2-development.md)

## 本票实际操作

- 解压后的 EXE 从另一工作目录启动，未设置数据根变量。它在程序旁创建独立 SQLite，页面报告的版本与包清单一致。原生目录选择取消、批量部分接收、失败诊断、重试、删除及最终文件逐字节比对通过。[桌面脚本](../../../scripts/verify-v2-desktop.mjs) · [失败详情](../../../artifacts/rust-v2/v2-12/failure.png)
- 同一应用服务批次接收一个普通 URL 和一个 HF 模型 URL。两个任务同时写入时共占两个 HTTP 额度。整组暂停并重开后两者均有断点，额度归零。手动继续后完成发布，删除记录后两个最终文件仍逐字节匹配。HF 验证使用回环 Hub/CDN 和合成凭据。[混合批次测试](../../../crates/opentdm-app/src/tasks/tests/hf.rs)
- 取消原生退出确认后字节继续增长。注入临时库提交故障后窗口保留并提示重试。解除故障后宿主正常退出，重新读取磁盘上的 SQLite，唯一剩余任务为 paused。WebView2 退出期间输出一次窗口类注销提示 1412，宿主退出码为 0。[保存失败界面](../../../artifacts/rust-v2/v2-12/saving.png)
- 修正开库错误在应用层被转换成普通保存失败的问题。使用同一解压 EXE 验证未知 SQLite 和非法数据根的中文弹窗，两个进程均以 1 退出，未知库内容逐字节保留。
- 只读比对 V1 基线的全部 197 个文件，路径集合及 SHA-256 一致。现用 `build/bin/OpenTDM.exe` 的 SHA-256 为 `952a2d7d7fd8dfba805d6835c688efefe59f5f21d3eeaedd67333710e2b4c82f`。真实 `data/` 只比较路径、大小、最后修改时间，前后摘要均为 `c8048dadd9392c33abac95e36f30b1cd17d2e728ddf3516dcd41a5446ddd9d70`。[V1 基线](../../reference/v1-baseline.json)

## 进程资源短时快照

每行均在同一解压 EXE 的一次会话中采集。工作集与专用字节单位为 MiB，WebView2 一栏合计宿主的浏览器子孙进程。开关详情前后会复用渲染缓存，共享工作集页可能重复计数。采样没有强制 GC 或裁剪工作集，也没有运行同条件 V1 性能对照。[逐进程读数与时间](../../../artifacts/rust-v2/v2-12/resources.json)

| 状态 | 详情 | 活动分块 | WebView2 进程数 | 宿主工作集 | WebView2 工作集 | 宿主专用 | WebView2 专用 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 空闲 | 关 | 0 | 6 | 33.9 | 353.3 | 11.2 | 242 |
| 传输 | 关 | 1 | 6 | 35.9 | 363.8 | 12.1 | 256.4 |
| 传输 | 关 | 8 | 6 | 36.6 | 363.3 | 12.7 | 254.8 |
| 传输 | 开 | 8 | 7 | 37.1 | 465.7 | 13.1 | 386.2 |
| 暂停空闲 | 开 | 0 | 7 | 36.6 | 466.7 | 12.8 | 386 |
| 暂停空闲 | 关 | 0 | 6 | 36.8 | 404.2 | 12.7 | 352.2 |
| 传输 | 关 | 16 | 6 | 37.5 | 406.1 | 13.5 | 353.8 |
| 传输 | 关 | 32 | 6 | 38.2 | 406.8 | 14.2 | 354.2 |

## 规格逐项结果

| 项目 | 状态 | 覆盖范围 | 实施证据 |
| --- | --- | --- | --- |
| A01 | 通过 | 独立构建、桌面运行及 V1 基线复核。 | [V2-01](01-workspace-and-shell.md) |
| A02 | 通过 | 桥接命令、事件、迟到监听和真实业务回执。 | [V2-02](02-frontend-bridge.md)、[V2-11](11-desktop-integration.md) |
| A03 | 通过 | 跨进程锁、坏库／未知库、事务与重开。本次另核对原生拒绝弹窗。 | [V2-03](03-metadata-store.md) |
| A04 | 通过 | 名额竞争、旧回执和删除后重放。 | [V2-03](03-metadata-store.md)、[V2-07](07-task-lifecycle.md)、[V2-09](09-publish-delete-shutdown.md) |
| A05 | 通过 | 固定 NTFS 的身份、链接、替换和无覆盖发布。设备分支使用受控条件。 | [V2-04](04-file-lifecycle.md)、[V2-09](09-publish-delete-shutdown.md) |
| A06 | 通过 | Range 最终字节、响应及版本失配和完整重下。 | [V2-05](05-http-transfer.md)、[V2-06](06-writer-and-checkpoints.md)、[V2-09](09-publish-delete-shutdown.md) |
| A07 | 通过 | 有限次数和时间预算、取消等待及写盘故障分类。 | [V2-05](05-http-transfer.md)、[V2-06](06-writer-and-checkpoints.md) |
| A08 | 通过 | 写入顺序、短写、背压和过期代次。 | [V2-06](06-writer-and-checkpoints.md) |
| A09 | 通过 | 写入、同步和提交中断，重开仅恢复已保存前缀。 | [V2-06](06-writer-and-checkpoints.md)、[V2-07](07-task-lifecycle.md) |
| A10 | 通过 | 三任务、全局及主机额度、修改下一轮生效。本票观察四档实际活动分块和混合批次共用额度。 | [V2-05](05-http-transfer.md)、[V2-07](07-task-lifecycle.md)、[V2-10](10-huggingface-credentials.md) |
| A11 | 通过 | 重复接收和离线重启，手动继续／重试原任务。 | [V2-07](07-task-lifecycle.md) |
| A12 | 通过 | 部分接收、未知回执、可见选择和整组暂停。 | [V2-08](08-batch-operations.md)、[V2-11](11-desktop-integration.md) |
| A13 | 通过 | 发布事务间隙恢复、拒绝覆盖、完成处理中状态。 | [V2-09](09-publish-delete-shutdown.md)、[V2-11](11-desktop-integration.md) |
| A14 | 通过 | 删除竞争与清理责任，已发布最终文件保留。 | [V2-09](09-publish-delete-shutdown.md) |
| A15 | 通过 | 受控 Hub/CDN 与 DPAPI，固定提交、权限、刷新、可信摘要。 | [V2-10](10-huggingface-credentials.md) |
| A16 | 通过 | 视图版本、详情清空与节流，用真实窗口核对布局。 | [V2-02](02-frontend-bridge.md)、[V2-11](11-desktop-integration.md) |
| A17 | 通过 | 失败事实和脱敏，任务库每项只保留最近失败，字段上限 64 字符、任务上限 10000 条。未配置独立的文本下载日志。 | [V2-05](05-http-transfer.md)、[V2-10](10-huggingface-credentials.md)、[V2-11](11-desktop-integration.md) |
| A18 | 通过 | 取消后继续传输，保存失败留窗与实例锁，重试后正常退出。 | [V2-09](09-publish-delete-shutdown.md)、[V2-10](10-huggingface-credentials.md)、[V2-11](11-desktop-integration.md) |
| A19 | 通过 | 解压启动与默认数据根、逐文件校验、联合短测和进程组采样。 | [发布包验收脚本](../../../scripts/verify-v2-desktop.mjs) |

**未执行的环境场景**包括真实受限 HF 账号、公网模型、移动盘拔插与同盘符换设备、真实网络盘／非 NTFS 目标、物理断电，以及逐档切换系统 DPI 后检查原生对话框。已执行的页面缩放为 1、1.25、1.5 倍。长期耐久与大体量传输按约定交给本地实际使用观察。[文件验收范围](04-file-lifecycle.md) · [实际窗口检查](11-desktop-integration.md)
