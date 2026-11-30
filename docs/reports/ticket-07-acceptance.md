# 任务 07：完整桌面与性能验收

日期：2026-11-29。状态：完成，按已确认规格的本机验收口径通过。主列表限频推送与文字去重接入后，空闲峰值 136.18 MiB、活动峰值 209.63 MiB；三十分钟耐久峰值 211.11 MiB，同状态首末五分钟增量为 6.72 / 8.05 MiB，趋势为 0.299 / 0.336 MiB/分钟，均低于既定调查阈值。真实 2 GiB 文件、暂停续传、重启与正常退出复核通过；旧失败记录保留。

## 被测版本与环境

当前修复构建 SHA-256 为 `D6C27012D35455099D21AC7E19D28AEB82C9FC128B8C40D7A5C1A71746ED697B`。修复前沿用任务 06 的构建 `B8722F64A59A5A9B0A24837974FDE745E7BF6894C110BABE15D88C8C65C37EF7`，旧 EXE 与失败记录保留。两者使用相同 Windows 11 专业版 10.0.26200 x64、WebView2 150.0.4078.83、Go 1.26.11、Wails v3.1.0；内存采样均为 150% 缩放。

继续使用既定 Go 内存 overlay、软件渲染、共享辅助进程及关闭本地界面未使用的子资源过滤配置。生产程序未开放开发者工具，没有使用强制 GC 或工作集裁剪。应用、下载源和验收数据全部使用本项目内的独立目录。

## 刷新修复与正式复测

### 修复后验收结果

2026-11-29 已将主列表改为带版本的限频推送，并在实际文字变化时才写入 DOM。快照发布仅面向主窗口，空闲停止生成与推送、隐藏降频、退出停止循环；手动读取与事件共用版本校验。新增生命周期与乱序回归通过，全包 `-race`、静态检查及前端八项行为测试通过。新发布构建 SHA-256 为 `D6C27012D35455099D21AC7E19D28AEB82C9FC128B8C40D7A5C1A71746ED697B`，已在独立 profile 中完成正式复测。

| 新构建场景 | 预热 / 稳定采样 | 中位值 | 峰值 | 结果与证据 |
| --- | --- | --- | --- | --- |
| 空列表、详情关闭 | 60 / 180 秒 | 133.07 MiB | 136.18 MiB | 六进程组，≤150 MiB，通过；[独立复算](../../artifacts/ticket-07/feed-fix/idle-verification.json) |
| 空列表、空详情打开 | 60 / 180 秒 | 190.43 MiB | 192.00 MiB | 七进程组，中位增量 57.36 MiB；[独立复算](../../artifacts/ticket-07/feed-fix/empty-details-verification.json) |
| 单任务八路下载、详情打开 | 60 / 300 秒 | 204.69 MiB | 209.63 MiB | 七进程组，≤250 MiB，通过；[源端对齐与复算](../../artifacts/ticket-07/feed-fix/active-verification.json) |

新构建原始采样在 [资源目录](../../artifacts/ticket-07-feed/)，所有逐进程字节与汇总一致。活动稳定段的 300 个样本全部对应源端 8 路正文连接，实际约 127.6 KiB/s。空详情实例与活动实例有部分同机运行时段，使用独立 profile、PID 与创建时间分别统计；空详情正常关闭，耐久开始时只保留一个发布实例。主列表实际进度、暂停后 0 连接与续传后的 8 连接、详情真实分块和空态均通过 Orca 核验，见 [主列表](../../artifacts/ticket-07/feed-fix/active-main.png)、[详情](../../artifacts/ticket-07/feed-fix/active-details.png)、[空详情](../../artifacts/ticket-07/feed-fix/empty-details.png)。

正式耐久持续 **1800.005 秒**，完成 30 次打开与关闭，主窗口始终可见；实际半周期 29.522～30.486 秒，最大调度迟到 0.518 秒。1800 个正式样本全部对应实际八连接，源端约 127.9 KiB/s。峰值 **211.11 MiB**，包含 300 个加载/释放样本；各阶段其余 750 个样本用于同状态趋势计算。见 [独立复算](../../artifacts/ticket-07/feed-fix/final-verification.json)、[真实窗口时序](../../artifacts/ticket-07/feed-fix/cycles/)、[完整曲线](../../artifacts/ticket-07/feed-fix/endurance-trends.png)。

| 新构建窗口状态 | 首五分钟中位值 | 末五分钟中位值 | 增量 | 全段趋势 |
| --- | --- | --- | --- | --- |
| 详情打开 | 201.48 MiB | 208.20 MiB | +6.72 MiB | +0.299 MiB/分钟 |
| 详情关闭 | 160.39 MiB | 168.43 MiB | +8.05 MiB | +0.336 MiB/分钟 |

两种状态均低于 10 MiB / 0.5 MiB 每分钟的既定调查阈值，硬预算与场景条件也满足，**本轮通过规格的三十分钟稳定性判定**。这不是零增长，也不证明任意时长都恒定。关闭阶段的常驻渲染器增量由旧轮约 15.90 MiB 降至约 4.95 MiB，见 [逐进程分析](../../artifacts/ticket-07/feed-fix/growth-final.json)。证据支持减轻持续绑定与重复文字写入的分配压力，不把尚未确认的浏览器底层机制宣称为特定内存泄漏根因。

耐久结束后测试取消退出、保存退出和重启：同一任务保留 307625984 字节有效断点，重启源端为零连接，手动继续后的八个 Range 起点均匹配保存偏移。解除测试源限速后完成 2147483648 字节文件，SHA-256 与源文件同为 `382045c648d7c2a42a01bb3132186a0397d40e2e4e85a99377dbc79c20e6671e`，见 [文件与续传核验](../../artifacts/ticket-07/feed-fix/file-verification.json)。完成终态自动显示，无需手动刷新。活动实例、重启实例、空详情实例均经正常关闭入口退出；工具在窗口消失后返回 `app_not_found` 的动作，由独立进程枚举与持久化状态确认效果。测试源停止且测试进程零残留，见 [清理记录](../../artifacts/ticket-07/feed-fix/cleanup-verification.json)。

修复前 EXE、源码和构建记录保留在 `artifacts/ticket-07/before-feed/`；以下旧资源结果与原增长调查仍对应旧 SHA，不能混作新构建数据。备份 Go 源码起初未改扩展名，被 `go test ./...` 当作独立包而导致嵌入资源缺失；已改为 `.go.txt`，保留该次工具错误记录并完成全量重跑。Orca 不支持启动参数或 `.lnk`，项目内临时启动器为原发布 EXE 传递测试 profile；第一次错误使用隐藏首窗口的启动参数，空任务实例清理后改为显示但不激活，此启动器排障不计入退出验收。新证据位于 `artifacts/ticket-07/feed-fix/` 与 `artifacts/ticket-07-feed/`。

## 功能对应与验证

修复后 `./scripts/test.ps1 -Race` 全包竞态测试与 `go vet` 通过；`./scripts/test-frontend.ps1` 全部脚本语法和八项行为测试通过。见 [新 Go 日志](../../artifacts/ticket-07/feed-fix/go-tests.txt)、[新前端日志](../../artifacts/ticket-07/feed-fix/frontend-tests.txt)、[并发版本竞态回归](../../artifacts/ticket-07/feed-fix/concurrency-test.txt)。新增覆盖主列表乱序回执、无常驻绑定轮询、错误重试合并、终态发布、隐藏降频与销毁清理。下表区分新构建实测与此前证据，不把历史截图称作新构建重拍。

| 编号 | 最终验证依据 | 结果 |
| --- | --- | --- |
| F01 创建及完成 | 新构建通过正式表单创建并完成 2 GiB 真实下载；完成状态由推送自动更新。长度与 SHA-256 匹配源文件，见 [哈希证据](../../artifacts/ticket-07/feed-fix/file-verification.json) 和 [完成截图](../../artifacts/ticket-07/feed-fix/completed.png)。真实完成与幂等回归通过。 | 通过 |
| F02 重复提交与输入错误 | 20 个并发同键提交的集成测试仍只创建一个任务；新构建拒绝 FTP 地址且保留输入，未新增记录，见 [输入错误](../../artifacts/ticket-07/feed-fix/form-invalid.png)。修复前的 [Tab 焦点记录](../../artifacts/ticket-07/form-tab-focus-100.txt) 对应未改变的表单结构。 | 通过 |
| F03 暂停续传 | `TestPauseResumeAndRestart`、`TestQueuedPause`、`TestDamagedCheckpointRecovery` 通过；新构建保存退出后重启暂停，手动继续恢复八路，八个请求区间均匹配已保存偏移，同一任务最终文件 SHA-256 一致。 | 通过 |
| F04 有限重试 | 本轮 `TestAutomaticRetrySnapshot`、`TestFailureKinds`、`TestRetriesBoundedAndCancelable`、`TestPauseAutomaticRetry` 等回归通过；真实桌面失败、复制诊断和重试证据见 [任务 04](ticket-04-failure-retry.md)。 | 通过 |
| F05 Range 降级与错误 | 本轮真实 HTTP 集成测试覆盖无 Range 完整文件、错误 Content-Range 拒绝、短读与重试；既有真实无 Range 单块桌面证据见 [任务 05](ticket-05-chunk-details.md)。 | 通过 |
| F06 分块与窗口 | 本轮实际看到 32 块、8 块传输；三十次原生窗口开关完成，关闭期间持续下载，每次窗口数均为 2→1，主窗口始终可见。选择版本与迟到响应回归通过，跨任务唯一窗口切换证据见 [任务 05](ticket-05-chunk-details.md)。 | 通过 |
| F07 退出与重启 | 新构建取消退出后仍保持 8 路；确认退出后为 0，重启保持暂停且不联网，手动继续恢复。见 [取消退出](../../artifacts/ticket-07/feed-fix/quit-cancelled.json)、[重启暂停](../../artifacts/ticket-07/feed-fix/restart-paused-ready.json)、[续传源端记录](../../artifacts/ticket-07/feed-fix/restart-network.json)。保存失败、超时与异常中断回归通过。 | 通过 |
| F08 文件系统错误 | 新增真实 Windows ACL 场景：不可写目录拒绝新增；新增后撤销目标目录创建文件权限，真实分块完成但合并失败，不发布文件，恢复权限后同任务重试并核对内容。目标冲突、缺失块、任务库写入失败及退出保存失败回归全部通过。ACL 仅修改测试临时目录并自动恢复。 | 通过 |
| F09 数据隔离与多实例 | 本轮 `TestInstanceLockProcess` 子进程互斥回归通过。生产存储从项目根或显式测试 profile 定位，没有旧 TDM 导入或清理路径；本轮全部测试数据归属 `artifacts/ticket-07*` 与项目测试缓存。 | 通过 |
| F10 筛选与定位 | 新构建实测分类计数、隐藏选择禁用操作和切回完成任务，见 [隐藏选择](../../artifacts/ticket-07/feed-fix/filter-paused.json)、[完成分类](../../artifacts/ticket-07/feed-fix/filter-completed.json)；真实 Shell 选中目标文件见 [定位核验](../../artifacts/ticket-07/feed-fix/locate-verification.json)。长列表与键盘的既有证据见 [任务 06](ticket-06-filter-locate.md)，分类模型与定位回归通过。 | 通过 |
| F11 显示与键盘 | 修复前完成 100%、125%、150% 的默认及最小窗口、原生 DPI、渲染器比例、表单和长路径核验；本次未改变 HTML、CSS、尺寸及键盘规则，沿用该布局证据。新构建在 150% 实测主列表、活动与空详情、错误表单、完成与分类状态，截图已复查。 | 通过 |

## 三档 DPI

为避免只根据截图尺寸推测缩放，每档分别重新启动应用，记录 `GetDpiForWindow`、UI Automation 实际窗口边界及新渲染器的 `--device-scale-factor`。主窗口最小逻辑尺寸为 720×460，详情为 520×420；默认尺寸分别为 1040×660 和 720×560。

| 档位 | 原生 DPI / 渲染器比例 | 最小主窗口 | 最小详情 | 最小窗口表单 |
| --- | --- | --- | --- | --- |
| 100% | 96 / 1 | [截图](../../artifacts/ticket-07/dpi-100-fresh/main-minimum.png) | [截图](../../artifacts/ticket-07/dpi-100-fresh/details-minimum.png) | [截图](../../artifacts/ticket-07/dpi-100-fresh/form-minimum.png) |
| 125% | 120 / 1.25 | [截图](../../artifacts/ticket-07/dpi-125-fresh/main-minimum.png) | [截图](../../artifacts/ticket-07/dpi-125-fresh/details-minimum.png) | [截图](../../artifacts/ticket-07/dpi-125-fresh/form-minimum.png) |
| 150% | 144 / 1.5 | [截图](../../artifacts/ticket-07/dpi-150-fresh/main-minimum.png) | [截图](../../artifacts/ticket-07/dpi-150-fresh/details-minimum.png) | [截图](../../artifacts/ticket-07/dpi-150-fresh/form-minimum.png) |

同目录还保留默认尺寸截图、可访问树、原生尺寸和渲染器命令行。工具栏、底部操作与表单按钮没有关键遮挡；详情内容区可以滚动到真实分块表，见 [滚动证据](../../artifacts/ticket-07/details-scroll-100.png)。截图工具在跨 DPI 过程中有重采样，图片用于布局和可读性复查，不作为逐像素字体锐度对比。测试后恢复原有 150%，见 [系统恢复记录](../../artifacts/ticket-07/settings-restored150.json)。

## 修复前空闲与活动资源

私有提交按应用主进程及其完整 WebView2 进程组逐秒求和；工作集仅作辅助，不能简单相加当独占物理内存。每个 PID 以创建时间复核身份，独立解析逐进程 CSV 再计算总量，不只相信采样器汇总。

| 场景 | 预热 / 稳定采样 | 进程数 | 稳定中位值 | 稳定峰值 | 硬预算 |
| --- | --- | --- | --- | --- | --- |
| 主窗口可见、空列表、详情关闭 | 60 / 180 秒 | 6 | 134.3 MiB | 136.9 MiB | ≤150 MiB，通过 |
| 主窗口空列表、空详情打开 | 60 / 180 秒 | 7 | 186.9 MiB | 190.0 MiB | 增量单列，不套用单窗口预算 |
| 单任务真实 8 连接、详情开启 | 60 / 300 秒 | 7 | 216.4 MiB | 220.9 MiB | ≤250 MiB，通过 |

空闲使用刚完成任务 06 时采得的同一 SHA-256 二进制、相同运行配置和空 profile，原始数据及独立复算见 [空闲记录](../../artifacts/ticket-06/20261129-101241-idle/) 与 [复算](../../artifacts/ticket-06/memory-verification.json)，不是更早骨架数据。

活动原始数据见 [360 秒采样](../../artifacts/ticket-07/20261129-102218-details/)，独立复算见 [活动验证](../../artifacts/ticket-07/active-verification.json)。300 个稳定样本对齐源端记录，全部为 8 路正文连接，实际发送速率约 128 KiB/s；不以界面的工作块数代替连接数。源端发送字节与本地 TCP 连接数也有交叉检查。该场景没有暂停、重启或 DPI 切换，之后才进入其他桌面检查。

空详情使用同一发布构建和全新空 profile，通过既有 `-details` 入口打开，稳定中位值较空闲主窗口增加 **52.57 MiB**，见 [240 秒原始记录](../../artifacts/ticket-07/20261129-114217-details/) 和 [逐进程复算](../../artifacts/ticket-07/empty-details-verification.json)。该实例没有下载任务；同机另有独立诊断实例运行，采样按 profile、父子关系及创建时间隔离，只计入目标的七个进程。采样器的旧字段 `IdlePass` 只会在 `idle` 场景置为真，其余场景一律为假，不能把该假值误读为空详情增量验收失败；规格的 150 MiB 预算限定为空主窗口、详情关闭。

## 修复前三十分钟耐久（失败记录）

使用同一 2 GiB 本地确定性文件，默认每路 16 KiB/s。每个首批区间为 64 MiB，可持续约 68 分钟，因此三十分钟测试不会提前完成或依赖重新添加任务。源端每秒记录 UTC、活动正文连接、累计发送字节及增量，详见 [测试源](../../scripts/endurance-fixture.py) 与 [原始记录](../../artifacts/ticket-07/source/)。

恢复 150% 后重新启动同一测试配置、手动继续，主窗口恢复默认尺寸并保持可见。先预热 60 秒，再通过正式“查看详情”按钮和原生窗口关闭执行 30 次循环；每分钟前 30 秒打开、后 30 秒关闭。每次操作核对真实窗口数量、主窗口可见性、句柄及完成时刻，不用纯计时器次数代替窗口事实。脚本见 [窗口循环](../../scripts/measure-window-cycles.ps1)，正式记录见 [循环目录](../../artifacts/ticket-07/cycles/)，2 秒半周期的调试记录不计入正式结果。

内存原始记录见 [耐久采样](../../artifacts/ticket-07/20261129-103706-endurance/)，[独立复算](../../artifacts/ticket-07/final-verification.json) 和 [完整曲线](../../artifacts/ticket-07/endurance-trends.png)。1800.002 秒内完成三十次开关，半周期为 29.683～30.319 秒，最大调度迟到 0.363 秒。1800 个正式样本全部对齐到实际八连接，源端约 127.9 KiB/s；峰值 232.96 MiB，满足硬预算。各阶段切换后的前五秒共 300 个样本单列作加载阶段，仍参与峰值判断。

| 窗口状态 | 首五分钟中位值 | 末五分钟中位值 | 增量 | 全段趋势 |
| --- | --- | --- | --- | --- |
| 详情打开 | 208.92 MiB | 229.16 MiB | +20.24 MiB | +0.770 MiB/分钟 |
| 详情关闭 | 170.05 MiB | 189.80 MiB | +19.74 MiB | +0.782 MiB/分钟 |

两个状态都超过调查阈值，**该次稳定性未通过**。逐进程比较将主要增长定位到主窗口常驻渲染器（约 +15.90 MiB），其次为 Go 主进程（约 +2.73 MiB）；详情进程每次均退出，见 [进程增长分析](../../artifacts/ticket-07/growth-final.json)。后续在独立测试 profile 中诊断；调试端口与加速刷新只用于原因定位，不计入发布预算结果，不使用强制回收。

## 修复前文件与退出

正式耐久结束后解除源端限速，同一次暂停、重启和续传任务完成发布。文件长度为 2147483648 字节，SHA-256 为 `382045c648d7c2a42a01bb3132186a0397d40e2e4e85a99377dbc79c20e6671e`，与源文件一致，见 [哈希复核](../../artifacts/ticket-07/file-verification.json)、[完成界面](../../artifacts/ticket-07/completed.png)。被测发布实例与空详情实例均已经通过正常关闭入口退出。

全部本轮应用进程、WebView2 和测试源已清理，见 [身份核对与零残留记录](../../artifacts/ticket-07/cleanup-verification.json)。最后一个临时诊断实例在下载完成后按路径、profile、PID 和创建时间核对并终止，因为桌面控制管道不可用；这一步只算诊断环境清理，不计入产品正常退出验收。源文件、任务记录和原始采样保留在项目内。

## 修复前调查与连接恢复记录

修复前功能、DPI、硬预算、空详情增量及最终文件均已有证据；主窗口渲染器增长已复现，若干单变量实验没有独立消除增长，详见 [诊断记录](../../artifacts/ticket-07/diagnostics/README.md)。当时正式产品源码及 EXE 没有并入临时推送、JIT 或调试修改；随后实现评估形成当前正式候选修复，结果在上节单列。

最后的“推送加同文字去重”原始采样在用户中断时停于 90 秒，随后另采 60 秒，不能拼成连续 180 秒验收。2026-11-29 12:19～12:28 已使用恢复的 Orca Computer Use，在新 profile 上补完真实页面与交互复核：主窗口进度持续增加、刷新计数增长、暂停与继续生效、详情显示 32 个分块及八路传输、新增表单拒绝非法链接、保存退出后任务为暂停且源端连接为零。见 [复核证据](../../artifacts/ticket-07/diagnostics/README.md) 和 [详情截图](../../artifacts/ticket-07/diagnostics/recheck-details.png)。

该诊断轮重新获得连续 180 秒的独立进程采样，常驻渲染器首末 30 秒中位值为 36.68 / 39.79 MiB，增量 3.10 MiB；这是已经运行一段时间的加速实例，不能与正式启动基线直接比较。当时仍需完成实现评估、正常速率发布构建、完整回归与正式复测；这些工作随后完成，结果在修复后验收部分单列。

11:51～11:54 的原生控制管道缺失与 Orca 路径缺失是历史环境问题；12:19 后 Orca 的读树、截图、语义点击及输入均已验证可用。坐标点击曾被 Windows 拒绝前台激活，随后用语义操作完成检查。该诊断实例通过“保存并退出”正常关闭，测试源停止，见 [当时的复核汇总](../../artifacts/ticket-07/diagnostics/recheck-verification.json)；正式验收通过依据为后续发布构建的完整复测，不是该短时记录。
