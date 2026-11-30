# 任务 06：筛选与完成文件定位验收

日期：2026-11-29。功能、真实窗口、竞态、静态检查及最终构建空闲资源复核通过。完整产品联合验收仍由任务 07 完成。

设计和操作语义见 [列表与定位说明](../design/filter-locate.md)。本次统一“下载中”的分类及计数，保留筛选、选择和滚动记忆，禁止操作隐藏任务，新增完成文件定位。

## 自动检查

`./scripts/test.ps1 -Race` 全包测试、竞态检查及 `go vet` 通过，见 [日志](../../artifacts/ticket-06/go-tests.txt)。新增测试从真实 HTTP 下载结果核对完成路径，覆盖中文、空格、逗号、环境变量形状的文件名；外部移动、目录占用及尚未发布文件均返回明确错误，任务历史不改变。首次测试使用过短提交标识，被正式校验拒绝；修正测试输入后重新通过完整检查，没有放宽产品校验。

`./scripts/test-frontend.ps1` 检查所有前端脚本语法，五项行为测试通过，见 [日志](../../artifacts/ticket-06/frontend-tests.txt)。保留三个详情生命周期回归，新增混合状态分类与全局统计、隐藏选择与状态变化测试。测试脚本自动纳入 `tests/*.test.mjs`，不增加发布依赖。

## 真实桌面和文件

Windows 11 x64、WebView2 150.0.4078.83、150% 缩放。采用独立配置 `ticket-06-gui-final`；[准备工具](../../scripts/list-fixture/main.go) 经正式管理器发起真实 HTTP 下载，形成 28 个完成小文件、1 个有实际断点的暂停文件及 1 个真实 HTTP 403 失败记录，没有直接伪造任务库或进度。原始状态见 [准备快照](../../artifacts/ticket-06/fixture-snapshot.json)，下载源和区间日志保存在 [测试源目录](../../artifacts/ticket-06/source/)。

| 检查 | 实际结果及证据 |
| --- | --- |
| 五种分类 | 全部 30、完成 28、暂停 1、失败 1；继续暂停任务后，暂停分类变空，下载中变为 1，侧栏与底部同步。完成后变为完成 29、下载中 0。见 [继续后](../../artifacts/ticket-06/ui-resume-r2.json)、[活动分类](../../artifacts/ticket-06/ui-active-filter.json)、[失败分类](../../artifacts/ticket-06/ui-failed-filter.json)、[完成分类](../../artifacts/ticket-06/ui-completed-filter.json)。 |
| 隐藏选择 | 选择失败任务后切到下载中，全部任务操作禁用；切回全部后，原失败任务仍选中，重试和详情重新可用。见 [活动分类](../../artifacts/ticket-06/ui-active-filter.json) 与 [返回原分类](../../artifacts/ticket-06/ui-filter-return.json)。 |
| 持续刷新与滚动 | End 到末行，真实下载持续推进；约 17 秒间隔的两次 UI Automation 读取中，所选失败行坐标均为 `746,1035,1282,59`，焦点均保持。分类切换后坐标仍一致。见 [刷新前](../../artifacts/ticket-06/scroll-fixed-before.json)、[刷新后](../../artifacts/ticket-06/scroll-fixed-after.json)、[切回后](../../artifacts/ticket-06/scroll-filter-return.json)。 |
| 长列表与最小窗口 | 修正了长列表撑高容器、End 键滚走整页的问题。最终版本只滚动表格，工具栏、侧栏及底部保持可见；最小 720×460 逻辑尺寸（1080×690 物理像素）按钮和中文错误可用。见 [修正后](../../artifacts/ticket-06/end-key-fixed.png)、[最小窗口](../../artifacts/ticket-06/minimum-bottom.png)。 |
| 键盘 | End 可选择末行；Down 从第 1 个完成文件移到第 2 个；Enter 打开的详情显示第 2 个文件，见 [焦点记录](../../artifacts/ticket-06/keyboard-focus.txt) 和 [详情核对](../../artifacts/ticket-06/ui-details-keyboard-verified.json)。 |
| 真实文件定位 | 资源管理器实际选中 `中文 $HOME,%TEMP% 文件.bin`，父目录也含中文、空格、逗号和 `$HOME`；按窗口句柄读取的 Shell 选中项与记录路径完全一致。见 [选中路径](../../artifacts/ticket-06/explorer-selected.json) 与 [截图](../../artifacts/ticket-06/explorer-selected.png)。 |
| 外部移动 | 只移动本轮生成的测试文件，点击后提示原文件已被移动或删除，完成记录保留；随后恢复测试文件并复核摘要。见 [界面错误](../../artifacts/ticket-06/missing-file.png)。 |

28 个小文件均为 7 字节，SHA-256 为 `57355AC3303C148F11AEF7CB179456B9232CDE33A818DFDA2C2FCB9325749A6B`。暂停文件在真实界面继续后生成完整 64 MiB 文件，SHA-256 为 `281E519DF3077B557C6B03F5DA83C4E8D397219259615DD7C3308F89CAE8F2A6`。长度和全部摘要见 [文件核对](../../artifacts/ticket-06/completed-files.json)。

## 构建与资源

最终构建 SHA-256：`B8722F64A59A5A9B0A24837974FDE745E7BF6894C110BABE15D88C8C65C37EF7`。初次发现容器问题的构建为 `F27E637729FF331EB2C758AE2163E5FB8F00A7A64C6A6FF46C8E79C36F2B8752`；修正样式后重新构建，上表界面验证均使用最终版本。

Go 1.26.11、Wails v3.1.0，沿用此前验证过的内存 overlay、软件渲染、共享辅助进程和本地界面子资源过滤配置，见 [构建信息](../../artifacts/ticket-06/final-build-info.json)。最终版本使用独立空配置 `ticket-06-idle-final`，主窗口可见、详情关闭，先预热 60 秒，再逐秒采样 180 秒。

| 稳定样本数 | 进程数 | 稳定中位值 | 稳定峰值 | 预热峰值 | 150 MiB 预算 |
| --- | --- | --- | --- | --- | --- |
| 180 | 6 | 134.3 MiB | 136.9 MiB | 137.8 MiB | 通过 |

原始数据见 [空闲采样](../../artifacts/ticket-06/20261129-101241-idle/)。独立复算逐进程字节之和、每样本成员数、240 个总样本及被测二进制哈希一致，见 [复算结果](../../artifacts/ticket-06/memory-verification.json)。未强制 GC、裁剪工作集或省略辅助进程。采样后核对 [真实空态](../../artifacts/ticket-06/idle-final.png)，正常关闭应用；本轮应用、WebView2 和测试源零残留，见 [退出核对](../../artifacts/ticket-06/exit-verification.json)。只关闭本次定位创建的资源管理器窗口，既有资源管理器窗口保留。

完整界面的 100% / 125% / 150% DPI、单任务八连接且打开详情的 ≤250 MiB 预算及 30 分钟耐久尚待任务 07；本次局部窗口验证和空闲复核不替代联合验收。
