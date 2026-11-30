# 任务 05：真实分块详情与窗口生命周期验收

日期：2026-11-29。状态：功能、竞态、真实窗口与空闲资源复核通过；完整产品联合验收尚未完成。

实现边界和状态语义见 [分块详情设计](../design/chunk-details.md)。分块来自同一原子快照，只为当前详情任务复制；主窗口选择可切换已打开的唯一详情，迟到响应按选择版本丢弃。

## 自动验证

`./scripts/test.ps1 -Race` 全包测试、竞态检查及 `go vet` 通过，见 [日志](../../artifacts/ticket-05/race-check.log)。新增集成测试覆盖真实 Range 前缀、无 Range 单块、七字节文件七块、暂停重启、消费端修改快照不影响引擎、退避摘要与分块一致、失败停止状态，以及全部块完整但尚未发布文件的合并阶段。

`./scripts/test-frontend.ps1` 检查全部前端脚本语法，并通过三个异步生命周期测试，见 [日志](../../artifacts/ticket-05/frontend-check.log)：A→B→A 后迟到响应被丢弃；关闭后成功或错误都不能恢复刷新；密集刷新只保留一条计时链。测试使用 Node 内置运行器，不增加发布依赖。

## 真实桌面与文件

Windows 11 x64、WebView2 150.0.4078.83、150% 缩放。使用独立配置 `ticket-05-gui` 和 [本地测试源](../../scripts/details-fixture.py)，通过真实新增表单创建三个任务。

| 文件 | 大小 | 实际分块 | 文件校验 |
| --- | --- | --- | --- |
| large.bin | 64 MiB | 32 | SHA-256 与源一致 |
| small.bin | 7 B | 7 | SHA-256 与源一致 |
| single.bin | 128 KiB，无 Range | 1 | SHA-256 与源一致 |

完整长度和摘要见 [文件验证](../../artifacts/ticket-05/file-verification.json)。大文件详情实际显示八块传输、其余等待，条形按每块的已写入前缀填充；最终显示 32 块均已下载。见 [活动详情](../../artifacts/ticket-05/large-details.png)、[分块表格](../../artifacts/ticket-05/large-table.png) 和 [完成详情记录](../../artifacts/ticket-05/completed-large-details.json)。

关闭详情后约 29 秒，实际分块总长度从 14,680,064 增至 16,777,216 字节，主任务继续下载，见 [关闭后增长证据](../../artifacts/ticket-05/closed-download-verification.json)。

打开无 Range 文件详情后，在主列表选择小文件，原详情窗口直接切换为七块，窗口句柄仍为 788568；前后只有一个主窗口和一个详情窗口，见 [切换前](../../artifacts/ticket-05/native-windows-before-switch.json)、[切换后](../../artifacts/ticket-05/native-windows-after-switch.json) 与 [小文件详情](../../artifacts/ticket-05/small-switched.png)。无 Range 实际区间为 0–131,071，见 [单块记录](../../artifacts/ticket-05/single-details.json)。

窗口默认 720×560、最小 520×420 逻辑尺寸。在 150% 缩放下检查默认视图、滚动表格及最小窗口：长路径可换行，详情内容和块表可滚动，底部按钮可见，见 [最小窗口](../../artifacts/ticket-05/minimum-details.png)、[最小窗口表格](../../artifacts/ticket-05/minimum-table.png)。整体沿原主题、表格字号、边框与按钮规则扩展。

## 最终构建与资源复核

最终构建 SHA-256：`49709450D1053ADA9C6581E36BC0861FF658B0EE011A095A4D42ED38B60B05BC`，见 [构建信息](../../artifacts/ticket-05/final-build-info.json)。Go 1.26.11、Wails v3.1.0，沿用 Go 内存 overlay、软件渲染、共享辅助进程及关闭本地界面未使用的子资源过滤配置。

首次真实下载及尺寸截图使用构建 `47DACF967E50B4FCA5F9778D1E273777F30BA62F95D42911274C34870BDBB5AE`。随后只补充“切换任务回到详情顶部”的界面行为，重新通过全部前端测试并构建；最终版本重载同一份完成记录，再次实际检查大文件到小文件切换，见 [最终切换截图](../../artifacts/ticket-05/final-switch-top.png)。下载引擎与分块快照代码未再变化，真实文件证据仍适用。

最终版本三轮原生详情创建、复用、关闭重开均通过，最后保持详情打开关闭主窗口，见 [生命周期记录](../../artifacts/ticket-05-windows/window-lifecycle.json)。

最终发布文件使用独立空配置 `ticket-05-idle`，主窗口可见、详情关闭、没有下载；前 60 秒预热，其后连续 180 秒采样，完整记录六个应用进程。

| 稳定样本数 | 中位值 | 稳定峰值 | 预热峰值 | 150 MiB 预算 |
| --- | --- | --- | --- | --- |
| 180 | 136.0 MiB | 137.9 MiB | 138.2 MiB | 通过 |

原始数据见 [空闲采样](../../artifacts/ticket-05/20261129-094300-idle/)，逐进程求和、样本数和构建哈希独立复算一致，见 [复算结果](../../artifacts/ticket-05/memory-verification.json)。没有省略辅助进程、强制 GC 或裁剪工作集。采样结束后正常关闭实例，应用、本轮配置 WebView2 和测试源均零残留，见 [退出核对](../../artifacts/ticket-05/exit-verification.json)。

完整界面三档 DPI、活动场景 ≤250 MiB 和三十分钟耐久仍由任务 07 联合验收。本次不把短时窗口开关或空闲预算当作完整稳定性通过。
