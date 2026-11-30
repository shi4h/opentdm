# 任务 01：真实窗口交互补验

日期：2026-11-28。范围：当前发布构建，SHA-256 为 `9F22DD51DFABC90982ACC565C0E622E33AB51657B5AC2474AA253D0D796C1778`。本轮未修改产品代码和二进制。

## 通道与环境

原 `@oai/sky` 与统一控制通道仍报告原生管道不可用。替代工具 `orca computer` 成功连接 Windows UI Automation，并取得实际 Wails 窗口截图；不再将整个桌面验收描述为工具完全不可用。

首轮使用本机 150% 缩放。用户随后确认允许临时使用前台和切换缩放，本轮补齐 Windows 100%、125%、150% 的实际检查，结束后已恢复原 150%。每档重新启动应用，并保存 WebView 渲染器实际缩放因子 1、1.25、1.5，避免用浏览器模拟替代系统缩放。

采集器在系统缩放改变后仍以相同坐标尺寸输出窗口图像，100%/125% 截图有重采样模糊，因此不能从 PNG 尺寸推断实际屏幕缩放或评估逐像素字体锐度。本次以系统选项和渲染器参数确认缩放，截图用于检查中文可读性、布局与控件遮挡。

Orca 首次读取主窗口时 WebView 的无障碍树尚未展开，稍后重读可见真实按钮。首次坐标点击被 `background_unavailable` 拒绝，未发送输入；之后使用按钮语义点击成功，不需要强行切换前台。详情打开时应用自行来到前台，工具记录 delivery=foreground。

## 已观察通过

| 场景 | 观察结果 | 证据 |
| --- | --- | --- |
| 主窗口中文及布局 | 工具栏、左侧分类、表头、空状态和底部状态栏完整；新增、暂停、继续禁用，数量为零 | [主窗口截图](../../artifacts/ticket-01/gui/main-150.png) |
| 工具栏查看详情 | UI Automation 点击真实前端按钮后创建独立详情，首次窗口句柄 526400 | 会话工具记录；[详情截图](../../artifacts/ticket-01/gui/details-150.png) |
| 空状态入口与重开 | 关闭首次详情后，点击空状态入口创建新详情，句柄 920760 | [入口调用记录](../../artifacts/ticket-01/gui/open-from-empty.json) |
| 重复打开 | 再次点击主窗口查看详情，所返回详情仍为句柄 920760 | [重复打开调用](../../artifacts/ticket-01/gui/reopen-existing.json)，会话窗口枚举 |
| 详情 Tab 焦点 | 详情已在前台时按 Tab，关闭详情按钮出现清晰蓝色焦点框 | [焦点截图](../../artifacts/ticket-01/gui/details-tab-focus-150.png) |
| 详情 Escape | 按 Escape 后详情消失，返回仍存活的主窗口 9964474 | 会话动作返回的主窗口树 |
| 详情关闭按钮 | UI Automation 点击页面关闭按钮后返回主窗口 | [关闭记录](../../artifacts/ticket-01/gui/close-details-button.json) |
| 空列表分类 | 点击“下载中”后标题及选中态变为下载中，列表仍为空 | [截图](../../artifacts/ticket-01/gui/filter-downloading-150.png)、[动作记录](../../artifacts/ticket-01/gui/filter-downloading.json) |
| 带详情关闭应用 | 第三次打开详情后，点击主窗口原生标题栏关闭按钮，主进程及专属 WebView2 均退出 | [关闭前状态](../../artifacts/ticket-01/gui/before-main-close.json)、[退出复查](../../artifacts/ticket-01/gui/exit-check.json) |

关闭应用动作的后续自动状态读取报 `app_not_found`；这是关闭后目标进程已不存在，另以进程查询确认残留数为零。不能单凭这个错误判断关闭成功。

Orca 的单次动作记录经常标为 unverified，本表以随后实际窗口、截图或进程状态作为验证依据。Windows 提供器只枚举当前主窗口，不能仅凭枚举列表长度证明没有其他窗口；唯一详情数量另由已通过的原生生命周期自检佐证。

## 前台与缩放补验结果

- 主窗口取得内容区焦点后，Tab 到达可操作按钮并显示蓝色焦点框，Enter 成功打开详情；[内容区焦点](../../artifacts/ticket-01/gui/main-keyboard-tab-150.png)、[Enter 操作](../../artifacts/ticket-01/gui/main-keyboard-enter.json)。
- 在工具栏前取得焦点后，Tab 跳过新增、暂停、继续三个禁用按钮，直接到“查看详情”；再按 Tab 到全部任务，Shift+Tab 回到查看详情。[跳过禁用按钮](../../artifacts/ticket-01/gui/keyboard-skips-disabled.png)、[正向焦点](../../artifacts/ticket-01/gui/keyboard-tab-next.png)、[反向焦点](../../artifacts/ticket-01/gui/keyboard-shift-tab.png)。
- 系统设置先前停在加载画面，关闭后通过 Windows 的显示设置协议重新打开，正确找到缩放控件。Orca 不能直接把该协议当应用启动，因此在用户已允许前台操作后由系统协议启动，再用 Orca 操作实际设置控件。

| 系统缩放 | 主窗口 | 详情窗口 | 最小主窗口 | 最小详情 | 环境证据 |
| --- | --- | --- | --- | --- | --- |
| 100% | [截图](../../artifacts/ticket-01/gui/main-100.png) | [截图](../../artifacts/ticket-01/gui/details-100.png) | [截图](../../artifacts/ticket-01/gui/main-min-100.png) | [截图](../../artifacts/ticket-01/gui/details-min-100.png) | [渲染器参数](../../artifacts/ticket-01/gui/environment-100.json) |
| 125% | [截图](../../artifacts/ticket-01/gui/main-125.png) | [截图](../../artifacts/ticket-01/gui/details-125.png) | [截图](../../artifacts/ticket-01/gui/main-min-125.png) | [截图](../../artifacts/ticket-01/gui/details-min-125.png) | [渲染器参数](../../artifacts/ticket-01/gui/environment-125.json) |
| 150% | [截图](../../artifacts/ticket-01/gui/main-150.png) | [截图](../../artifacts/ticket-01/gui/details-150.png) | [截图](../../artifacts/ticket-01/gui/main-min-150.png) | [截图](../../artifacts/ticket-01/gui/details-min-150.png) | [渲染器参数](../../artifacts/ticket-01/gui/environment-150.json) |

三档下主窗口最小逻辑尺寸 720×460、详情最小逻辑尺寸 520×420 均未遮挡关键操作。详情较小时内容区滚动，底部关闭按钮固定可见；[滚动后的分块区域](../../artifacts/ticket-01/gui/details-min-scroll-125.png)可正常到达。中文、表头、状态栏与按钮标签可读。

[恢复记录](../../artifacts/ticket-01/gui/scale-restored.json)确认系统回到 150%。最后以实际主窗口关闭按钮带详情退出，复查应用与专属 WebView2 为零残留，见 [退出记录](../../artifacts/ticket-01/gui/final-exit-check.json)。缩放切换期间为取得全新进程而停止的空测试实例不计入安全退出证据。

任务 01 的真实窗口检查已完成；结合已通过的空闲预算与原生生命周期验证，可以推进任务 02。本结果限于骨架，不代替完整下载后的最终功能、资源和耐久验收。
