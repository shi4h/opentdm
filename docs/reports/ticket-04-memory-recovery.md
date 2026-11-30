# 任务 04：空闲内存峰值定位与修复

日期：2026-11-29。范围：任务 04 后出现的 WebView2 空闲瞬时峰值；完整产品的活动预算和三十分钟验收仍由任务 07 负责。

## 失败与根因证据

保留 [原始失败报告](ticket-04-failure-retry.md)：进程组中位值 140.9 MiB、峰值 156.5 MiB，确实未通过 150 MiB 预算。后续低峰值采样不替代这一结论。

同一未修改构建在新配置下先取得 300 秒普通采样（峰值 138.0 MiB），随后高频计数器再次观察到 156.0 MiB。该峰值发生在首次 UI 观察之前；后续分别读取无截图树和带截图状态，也未复现该幅度增长，不能归咎于截图。

临时 Chromium 任务跟踪定位到 `IndexAndStoreRuleset@components\subresource_filter\content\browser\ruleset_service.cc:608`。该调用从 UTC 01:10:18.775512 开始，持续 246.697 毫秒；浏览器私有提交在调用期间的 01:10:18.9332275 达到 78.0664 MiB，相对原基线增长约 16 MiB。调用时刻由 Chromium 单调时钟偏移换算，与外部 Windows 计数器对齐，见 [对应关系](../../artifacts/ticket-04-memory/ruleset-correlation.json)。

这将峰值定位到网页子资源过滤规则的索引操作。[Chromium 组件安装器](https://raw.githubusercontent.com/chromium/chromium/main/chrome/browser/component_updater/subresource_filter_component_installer.cc) 在规则就绪后调用索引服务，并在相应功能关闭时跳过注册；[功能定义](https://raw.githubusercontent.com/chromium/chromium/main/components/subresource_filter/core/browser/subresource_filter_features.cc) 给出了 `SubresourceFilter` 名称。上游源码解释调用职责，本机运行跟踪提供实际归因证据。

内存跟踪和任务跟踪本身增加开销，尤其导出跟踪时产生明显峰值。因此三个跟踪目录已标注 `DIAGNOSTIC-ONLY.txt`，其内存数值不能作为产品预算。原始记录、构建覆盖文件、配置和计数器均保存在 [诊断目录](../../artifacts/ticket-04-memory/)，发布构建不包含跟踪参数。

## 修复范围

`probe.go` 默认通过 Wails `DisabledFeatures` 关闭 `SubresourceFilter`。当前 WebView 仅展示嵌入的本地应用界面，下载由 Go 引擎处理，不在 WebView 中加载下载源网页。规则过滤功能在该场景没有业务用途；保留其他组件更新和已有渲染配置，不改变下载、持久化、重试与文件校验。

增加 `-browser-subresource-filter=true` 作为诊断对照，`build-info.json` 记录默认设置。以后若引入外部网页，必须重新评估该配置，不能把本地界面的取舍直接用于通用浏览器。WebView2 参数的支持及升级复测约束继续遵循 [内存控制决策](../design/windows-memory.md)。

最终发布构建 SHA-256：`9CB3A8CF3EDE1324D88FA0037DBD194745100A318B7B2FFB8BD9D00565FC2806`，见 [固定构建信息](../../artifacts/ticket-04-memory/final-build-info.json)。Go 1.26.11、Wails v3.1.0、WebView2 150.0.4078.83、Windows 11 x64、150% 缩放；仍使用原有 Go overlay、软件渲染及共享辅助进程。没有强制 GC、裁剪工作集或改变 150 MiB 阈值。

## 修复验证

同一发布文件使用全新独立配置 `ticket-04-memory-filter-off`，主窗口可见、空任务列表、详情关闭。采样 420 秒，前 60 秒预热、其后 360 个稳定样本，整个期间记录六个应用进程。正式采样仍逐秒动态枚举后代及配置归属进程，没有用固定六个 PID 代替原有采集器。

| 稳定样本数 | 中位值 | 稳定峰值 | 预热峰值 | 150 MiB 预算 |
| --- | --- | --- | --- | --- |
| 360 | 132.0 MiB | 134.1 MiB | 134.4 MiB | 通过 |

原始数据见 [420 秒采样](../../artifacts/ticket-04-memory/20261129-091315-idle/)。独立复算逐进程字节和、进程数、样本数、中位值、峰值及 EXE 哈希全部一致，见 [复算结果](../../artifacts/ticket-04-memory/candidate-verification.json) 与 [复算脚本](../../artifacts/ticket-04-memory/verify-candidate.py)。

正式采样的后四分钟另用约 100 毫秒间隔观察已识别进程组，取得 2400 组样本，峰值 132.6 MiB，未观察到原来的短促跳升。该探针仅作诊断补充，预算结论仍来自动态枚举的正式采样。

浏览器实际命令行含 `--disable-features=msSmartScreenProtection,SubresourceFilter`；其中 `msSmartScreenProtection` 是 Wails 原有参数，本次只增加后者。新配置未生成 `Subresource Filter` 目录，同时存在证书撤销、PKI、令牌及 Widevine 等其他组件目录，见 [参数与目录检查](../../artifacts/ticket-04-memory/feature-verification.json)。没有采用关闭全部组件更新的参数。此结论限定于本次运行时和观察时段，升级后仍须复测。

## 功能与窗口回归

`./scripts/test.ps1 -Race` 全包测试、竞态检查及 `go vet` 通过，见 [日志](../../artifacts/ticket-04-memory/race-check.log)。修复仅修改浏览器配置与构建记录，没有修改下载引擎、持久化或界面样式。

空闲采样结束后，在同一实例通过真实新增表单提交本地限速源。测试源记录最大八条正文连接，累计正文 16,777,216 字节；最终文件长度相同，SHA-256 为 `341AACAC661CCB210720BEDAA9EAD5D668FE5EA41A73532FC147C71E34040DF1`，与源一致，见 [下载验证](../../artifacts/ticket-04-memory/download-verification.json)。主窗口曾短暂显示自动重试等待后继续传输，最终正常完成，未出现终止失败。

实际检查了 150% 缩放下的 [下载详情](../../artifacts/ticket-04-memory/downloading-details.png) 与 [完成主窗口](../../artifacts/ticket-04-memory/completed-main.png)：本地资源加载、Wails 调用、真实进度刷新、详情关闭和主窗口完成状态正常，保持既有浅色工具布局。完成后通过正常窗口关闭退出，测试源也已停止。

同一发布文件另以独立配置执行 `-verify-windows`，三轮详情创建、重复打开复用、关闭及重开均通过，最后带详情正常关闭主窗口，见 [生命周期记录](../../artifacts/ticket-04-memory-windows/window-lifecycle.json)。退出后项目应用、所有本轮配置 WebView2 和测试源均零残留，见 [退出核对](../../artifacts/ticket-04-memory/exit-verification.json)。

本次解除任务 05 前的空闲资源回归阻塞；真实分块视图仍未实现，不能将这次详情检查当作任务 05 通过。完整界面三档 DPI、活动场景 ≤250 MiB 及三十分钟耐久仍待任务 07。
