# 任务 04：可诊断失败与重试恢复验证

日期：2026-11-29。任务 04 的功能、竞态检查与真实桌面恢复已通过；空闲复测出现一次超过 150 MiB 的峰值，资源预算尚未通过，不宣称完整交付。

后续记录：本文保留首次构建的失败事实。该峰值随后定位到 WebView2 规则索引，并通过配置修复；新构建空闲稳定峰值为 134.1 MiB，见 [独立修复报告](ticket-04-memory-recovery.md)。以下历史数值与构建哈希不作回写。

## 实现与发布构建

主窗口及详情已支持重试原任务，展示实际自动退避等待。详情保留最近一次失败的阶段、时间、分块尝试次数和原因，并可复制脱敏诊断。失败记录重启保留，恢复成功清除。日志容量限制为 1 MiB。规则与数据边界见 [失败与重试说明](../design/failure-retry.md)。

发布程序为 [OpenTDM.exe](../../build/bin/OpenTDM.exe)，SHA-256：`5A54C71F2727D59C5C60E9753DC55E64FDEB7CA562598E2D46E03C742EE97CE6`，见 [固定构建信息](../../artifacts/ticket-04/final-build-info.json)。Go 1.26.11、Wails v3.1.0，沿用内存 overlay、软件渲染和共享辅助进程配置。

## 自动验证

`./scripts/test.ps1 -Race` 通过所有包测试、竞态检查和 `go vet`，见 [检查日志](../../artifacts/ticket-04/race-check.log)。`frontend/downloads.js`、`details.js`、`format.js` 的 `node --check` 通过，发布构建成功。

复核时将完整分块重试测试扩展为支持及不支持 Range 两种情况；针对修改后的测试再次执行 `go test -race -count=1 -run '^TestRetryCompleteChunks$' ./internal/tasks`（沿用项目环境和发布 overlay），通过，见 [补充检查](../../artifacts/ticket-04/complete-chunks-check.log)。该补充仅改测试，发布 EXE 未变化。

- 断流持续失败到达有限尝试上限，记录读取阶段、失败时间与分块次数；临时故障可自动恢复。
- 503 最多三次尝试；403 及错误 Range 一次即停止，不生成错误完成文件。
- Range 部分内容按有效偏移复用，无 Range 部分内容完整重下；现有四组读流中断回归继续通过。
- 失败任务关闭并重新加载后原因和时间不变，没有自动网络请求；二十个并发重试仅一次被接受，记录与 ID 不变。
- 重试前探测再次失败会更新并持久化失败阶段，后续源恢复可重试完成。
- 自动退避快照只反映真实等待；暂停可以取消长退避，等待计数被清除。
- 发布目标冲突不覆盖已有文件；移除测试中制造的冲突后完整块直接重新合并，不追加正文请求，支持及不支持 Range 两种情况均覆盖。
- 诊断隐藏链接、凭据头、源凭据及查询值；并发日志写入保持容量限制并保留最近记录。

此前暂停、安全退出、异常中断、源变化、分块核对及不覆盖发布的回归一并通过。文件系统故障使用受控测试场景，不将其描述为物理磁盘故障实验。

## 真实桌面验证

Windows 11 x64，WebView2 150.0.4078.83，缩放 150%。使用独立配置 `ticket-04-gui` 和仅监听回环地址的 [故障测试源](../../scripts/failure-fixture.py)。测试 URL 中的用户名、密码和查询值均是专门生成的假凭据。

16 MiB 下载源先持续发送少量正文后断流。主窗口显示真实自动重试等待和分块预算，见 [等待截图](../../artifacts/ticket-04/gui/retry-observed.png)。最终进入失败；主窗口重试仍失败后保留 2 MiB、进度 12.5%。详情显示“读取数据”、发生时间、第 2 块 3/3 次及 `unexpected EOF`，见 [失败详情](../../artifacts/ticket-04/gui/failure-details.png)。

点击复制诊断，界面给出成功回执后检查系统剪贴板：包含阶段、时间和次数，不含测试用户名、密码、令牌、源主机或查询参数，见 [复制校验](../../artifacts/ticket-04/clipboard-verification.json)。

正常退出后重启同一配置，任务仍为失败，任务 ID、原因和时间相同，源请求数均为 35，见 [重启检查](../../artifacts/ticket-04/restart-verification.json) 及 [重启详情](../../artifacts/ticket-04/gui/restarted-details.png)。错误恢复不依赖活动任务的退出保存路径。

将测试源切换为正常，在详情点击重试。原任务保留身份，8 个部分完成块的真实请求均从已保存偏移开始，仅补传 14,680,064 字节（14 MiB）。主窗口无需手动刷新便显示完成，见 [主窗口完成](../../artifacts/ticket-04/gui/main-after-detail-retry.png)。详情清除失败面板，重试和复制按钮禁用，见 [完成详情](../../artifacts/ticket-04/gui/completed-details.png)。

最终文件 16,777,216 字节，SHA-256 `341aacac661ccb210720bedaa9ead5d668fe5ea41a73532fc147c71e34040df1`，与源一致；任务数始终为 1，见 [文件及断点验证](../../artifacts/ticket-04/retry-verification.json)。关闭主窗口后应用和该配置 WebView2 零残留，测试源已停止，见 [退出检查](../../artifacts/ticket-04/exit-verification.json)。

复现测试源时使用新的项目内证据目录，避免覆盖本次记录：

```powershell
python -B scripts/failure-fixture.py --directory artifacts/ticket-04-recheck/source --port 18765
# 在另一个终端恢复正文；首次启动源默认断流。
Set-Content artifacts/ticket-04-recheck/source/mode.txt normal
```

## 空闲资源复核

最终构建使用独立空配置，主窗口可见、详情关闭；六十秒预热后采集一百八十个稳定样本，完整统计六个应用进程。

| 稳定样本数 | 中位值 | 峰值 | 预热峰值 | 150 MiB 预算 |
| --- | --- | --- | --- | --- |
| 180 | 140.9 MiB | 156.5 MiB | 142.4 MiB | 未通过 |

原始数据见 [20261129-075718-idle](../../artifacts/ticket-04/20261129-075718-idle/)。已独立复算逐进程求和、样本数、中位值及峰值，核对 EXE 哈希一致，见 [资源复核](../../artifacts/ticket-04/memory-verification.json)。没有省略进程、强制 GC 或裁剪工作集，也不因只有一次超标而丢弃样本。

第 238 秒，WebView2 浏览器进程私有提交由约 61.2 MiB 临时升至 77.0 MiB，下一秒回落至 66.5 MiB；Go 主进程保持约 25.5 MiB。当前证据能定位到浏览器进程，尚不能归因于初始化延迟工作、周期性工作或窗口状态影响。追加同实例不操作窗口的采样用于核对持续增长，不能覆盖或替代本轮失败结论。

追加一百八十秒采样中位值 141.3 MiB、峰值 142.1 MiB，未再次复现超标或持续增长，见 [追加原始数据](../../artifacts/ticket-04/20261129-080247-idle/) 与 [独立复算](../../artifacts/ticket-04/memory-followup-verification.json)。这仅排除了该观察窗口中的持续增长，不能确认首次峰值根因。没有为了获得通过结果反复重启或重建配置；当前资源问题保持未解决，推进下一功能前优先复现和定位。

采样结束后正常关闭验收实例，应用、该配置 WebView2 和测试源均已退出，见 [最终清理检查](../../artifacts/ticket-04/final-exit-verification.json)。

## 验收边界

本次实际检查当前 150% 缩放下的失败、复制、重启、重试和完成状态，保持已确认浅色工具布局。真实分块视图与窗口生命周期专项在任务 05，筛选和文件定位在任务 06。任务 07 仍需完整界面三档 DPI、活动场景 ≤250 MiB 及三十分钟稳定性联合验收。
