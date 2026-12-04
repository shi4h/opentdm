# V1-01：普通文件恢复与诊断实现报告

日期：2026-12-02。状态：代码、自动化验证及 V1-01 定向桌面验收完成。候选构建与 12 月 1 日相同，未替换现用程序；全功能 DPI、性能和 100 GiB 联合验收仍归后续任务。

依据：[任务 V1-01](../../tasks/download-v1/01-recovery-and-diagnostics.md)、[一期规格](../../specs/download-v1.md)、[最初诊断](../download-audit-20261130.md)。仅实施 V1-01，没有实施 HF Token、32 路设置、批量管理或 100 GiB 验收。

## 修复结果

| 问题 | 当前实现 | 证明方式 |
| --- | --- | --- |
| 无版本来源在断流后混拼内容 | 仅可信强 ETag／有效 HTTP 日期且支持 Range 时多分块；其他新任务完整单响应重下，不追加旧前缀 | 正式回归由混合文件哈希失败转为完整新版本匹配 |
| 第三次断流即停止，尽管已有有效进展 | 连续无进展计数与总次数分别限制 | 第四次请求实际完成同版本文件，最终哈希匹配 |
| 忽略 Retry-After | 支持秒数、HTTP 日期、非法回退及溢出饱和，取不可提前的最晚时刻 | 短上下文内不发第二次请求，取消立即结束等待 |
| 历史无版本块可能被认定完整或截断 | 恢复前校验布局与策略来源；无法确认时保留并拒绝 | 部分、完整、超长、多块及旧单块样本均保留原字节，保存重启不重切 |
| 固定 `/3` 与诊断缺失 | 当前失败保存当次上限，历史缺失不猜测；按真实失败事件写有界脱敏日志 | 新旧记录展示、保存重载、成功清除及日志凭据检查通过 |

如服务器返回与原版本不同的 ETag／Last-Modified，即使错误返回 206，也在写入正文前拒绝。弱标签、畸形标签与无效日期不能开启安全续传。

## 有限预算及理由

- 每分块每次调度最多 **12 次总尝试**，包括首次请求。
- **连续 3 次没有有效续传进展**提前停止；同版本且已成功保存的新前缀清除连续失败计数。
- **累计计划重试等待最多 10 分钟**。有进展不清除总次数或累计等待；这不是文件整体下载时长限制。
- 初始退避为 2 秒并保留抖动；无进展时指数增长，有进展后回到短退避。
- 服务端指定的等待超出剩余额度时明确停止，不提前请求。持续一字节进展最多十二次，永久零进展最多三次，验证了不会因进展重置变成无限循环。
- 不可重试响应、错误范围、版本变化、写入与同步失败立即停止。用户取消不伪装成新网络失败；写入或同步错误与超时并发时保留磁盘原因。

十二次为本轮确定的有界容错默认值，可覆盖已复现的第四次恢复场景；不是公网成功率或性能承诺。手动重试原任务开始新的调度预算，同时继续核对来源与磁盘事实。

## 数据兼容

版本 1 任务库新增可缺省字段 `errorAttemptLimit` 与 `meta.fullResponse`，不改变分块命名及既有可信区间布局。前者保存失败发生时的总上限；后者表明新无版本任务使用完整响应策略。旧记录没有该标记时，不仅凭长度自动补信任。

旧错误的次数、时间和内容在加载时保留，缺少上限显示“上限未记录”。用户再次重试而发生新的恢复校验失败时，正常更新最新失败事实；这不属于伪造旧记录。新版完整响应任务保存重启后仍可通过明确继续操作从头下载。

历史无版本多块或无法证实来源的已下载单块拒绝继续；提示用户另建任务时，应使用不同文件名或目录避免已有任务目标冲突。原任务及分块保留，未提供自动迁移、删除或修复其内容的操作。

日志保持每次启动覆盖、单次 1 MiB 的既有规则。失败摘要包含任务身份、请求区间、实际写入、耗时、尝试与停止理由；先按来源脱敏并限制单条错误，再交给有界日志。没有故障的运行不必为了非空日志制造警告。

## 验证

修复前已运行正式新增回归：第四次恢复、无版本混拼、Retry-After 秒数／日期及历史分块保护均失败；修复后这些断言全部通过。原诊断目录保留旧版复现与结果，其旧策略断言不作为新版通过入口。

| 验证 | 结果 |
| --- | --- |
| `go test ./internal/... -count=1 -timeout=90s` | 通过 |
| `./scripts/test.ps1 -Race`，含所有包与 `go vet` | 通过，原始输出见下方证据 |
| `./scripts/test-frontend.ps1` | 语法检查与 10 项行为测试通过 |
| 最终日志分类调整后的定向回归 | `TestAttemptLogRedaction`、`TestRetryHardLimits`、`TestValidatorSafety` 通过 |
| 带现有内存 overlay 的 production 候选构建 | 通过 |
| 原生详情窗口文案与布局 | 2026-12-02 补验通过：历史次数、新预算、真实退避及暂停后的等待清除 |
| 100 GiB 与新增高并发性能 | 未执行，属于后续 V1-08／V1-04 |

正式回归入口：`internal/transfer/reliability_test.go`、`internal/transfer/retry_test.go`、`internal/tasks/legacy_recovery_test.go`、`tests/retry-format.test.mjs`。原多分块夹具补充稳定 ETag，以继续验证真正可安全续传的 8 路／32 块；无版本场景由独立回归保留，没有删除原核心断言。

复现核心修复可执行：

```powershell
. ./scripts/env.ps1
go test ./internal/transfer -run 'TestProgressSurvivesFourthAttempt|TestUnversionedSourceRestartsWholeResponse|TestRetryAfterDoesNotRequestEarly|TestLegacyUnversionedChunksPreserved' -count=1 -v
```

竞态及静态检查证据：[go-race.txt](../../../artifacts/download-v1/01-recovery-and-diagnostics/go-race.txt)。

候选文件：`build/bin/OpenTDM-v1-01.exe`，SHA-256：`989C46C28469C24CF3FBD6661F8B159B27E588BFFA06E847F77451F5F1A34D31`。它与现用 `OpenTDM.exe` 分开，没有替换现用构建，也未改写真实 `data/` 中的任务或分块。

## 桌面补验与原阻塞记录

2026-12-01，自动审批审查拒绝了准备并启动独立验收实例的命令，仅返回 `blocked by policy`，没有更具体原因。当时测试任务库未创建，未通过其他方式绕过限制。不能据此认定是用户未授权、某种固定配置错误或程序本身有问题。

2026-12-02，用户明确表示“我批准了”后，正常启动命令成功，不再发生上述策略拒绝。最初的 `@oai/sky` 控制通道报告 native pipe 不存在，按指引重试与重建会话仍失败，随后使用已安装的 Orca Computer Use 完成实际窗口操作。初次隐藏启动没有可读取窗口，停止该专属空闲实例后以可见方式重新启动同一候选构建；这一排障停止不计作正常退出验收。

测试使用独立 `artifacts/v1-01-ui/app-data/`，由 [夹具脚本](../../../artifacts/download-v1/01-recovery-and-diagnostics/desktop-fixture.py)准备两条明确的历史／新预算失败样本；这些是显示验证数据，不冒充真实网络故障生成的历史记录。通过主窗口选择和正式“查看详情”入口读取，然后点击新记录“重试”，实际向本机服务请求并收到 HTTP 429 / Retry-After: 60。

| 场景 | 实际观察及证据 |
| --- | --- |
| 旧记录无上限字段 | 显示“第 1 块，已尝试 3 次，上限未记录”，未套用新版上限；[截图](../../../artifacts/download-v1/01-recovery-and-diagnostics/desktop-legacy.png)、[窗口树](../../../artifacts/download-v1/01-recovery-and-diagnostics/desktop-legacy.json) |
| 新记录已保存上限 | 显示“第 1 块，已尝试 12 次，总上限 12 次”；[截图](../../../artifacts/download-v1/01-recovery-and-diagnostics/desktop-current.png)、[窗口树](../../../artifacts/download-v1/01-recovery-and-diagnostics/desktop-current.json) |
| 真实自动退避 | 显示“1 个分块等待重试，下一次为第 2 次，总上限 12 次”，分块同时显示等待；[截图](../../../artifacts/download-v1/01-recovery-and-diagnostics/desktop-waiting.png)、[窗口树](../../../artifacts/download-v1/01-recovery-and-diagnostics/desktop-waiting.json) |
| 等待期间暂停 | 主窗口正式暂停后显示已暂停，详情等待数归零，保存的前缀仍为 12 字节；[截图](../../../artifacts/download-v1/01-recovery-and-diagnostics/desktop-paused.png)、[窗口树](../../../artifacts/download-v1/01-recovery-and-diagnostics/desktop-paused.json)、[任务摘要](../../../artifacts/download-v1/01-recovery-and-diagnostics/desktop-final-tasks.json) |

实际失败事件见 [桌面日志](../../../artifacts/download-v1/01-recovery-and-diagnostics/desktop-events.log)：请求从偏移 12 开始，HTTP 429，等待约 60 秒，尚未重试即被用户操作路径暂停。两种失败说明及等待提示在 1080×840 像素的实际详情窗口中可读，没有新增遮挡；沿用原布局的内容滚动和底部操作区。

本轮只补 V1-01 文案和相关交互的实际桌面验证，没有改变系统缩放，也没有重新执行 100%／125%／150% 的整套 DPI 验收，不能将截图尺寸作为 DPI 证明。全量 UI、长时性能及 100 GiB 场景继续由 V1-08 完成。

验收结束通过主窗口的正式关闭按钮退出，关闭后的状态抓取返回 `app_not_found`；随后以进程枚举和保存记录独立确认，测试应用、专属 WebView2 与本机测试服务均无残留，新记录保存为暂停、旧记录仍为失败，见 [清理核验](../../../artifacts/download-v1/01-recovery-and-diagnostics/desktop-cleanup.json)。关闭前 Orca 自动更新曾短暂导致控制接口不可用，待同一工具恢复后完成关闭，没有将更新中断误判为应用失败。
