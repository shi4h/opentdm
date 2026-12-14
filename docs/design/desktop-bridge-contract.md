# Rust V2 桌面桥接契约

V2-02 建立集中门面和窗口生命周期，V2-11 完成全部服务和事件的桌面接入。主列表读取与推送共用服务版本，详情使用独立选择版本。退出开始事件使用空载荷，保存失败时同一事件携带固定值 `saveFailed` 以开放重试。[桌面验证报告](../reports/rust-v2/11-desktop-integration.md)

依据：[实施架构](rust-v2-architecture.md)、[存储与写入协议](storage-and-download.md)、[前端复用决定](../adr/0003-tauri-desktop-and-reused-frontend.md)、[独立 V2 数据决定](../adr/0004-separate-v2-data-without-v1-import.md)。只读参照为 `V1/`，对应 `v1.0.0`／`aa5c9a891e1e1b75984922295456b1ffab2af076`。

本文继承 V1 的用户可见行为和防错边界，不要求兼容 Go 序列化文件、Wails 服务名或其内部传输协议。V2 使用 SQLite 元数据、目标同盘单工作文件和持久检查点；Wails 仅作为事实参照，业务页面改用集中 Tauri 桥接。

## 1. 覆盖清单与读取范围

已逐项展开模板字符串和注入式 `call(method, ...args)`，不只统计写死的 `Call.ByName`：

- 前端实际调用 **18 个服务方法**：`DownloadService` 15 个、`WindowService` 3 个。
- 另有 **1 个 Wails 窗口运行时调用**：详情页的 `Window.Close()`。
- 前端实际订阅 **5 个应用自定义事件**；生产前端没有 `Events.Emit` 调用。
- 补充记录 **2 个未被生产前端调用的公开服务方法**及原生主窗口关闭流程，防止把诊断入口或原生回调误当成页面接口。
- DTO 覆盖 **21 个 Go 结构体**，包括嵌入结构的实际扁平 JSON 形状；`TaskView` 共 24 个字段。

P0 事实来源：[`V1/frontend/downloads.js`](../../V1/frontend/downloads.js)、[`add-form.js`](../../V1/frontend/add-form.js)、[`hf-credentials.js`](../../V1/frontend/hf-credentials.js)、[`connections.js`](../../V1/frontend/connections.js)、[`details.js`](../../V1/frontend/details.js)、[`download_service.go`](../../V1/download_service.go)、[`windows.go`](../../V1/windows.go)。V1 持续只读；后续 V2-02 的构建、测试和隔离运行见实现报告，不读取真实 `data/` 或凭据。

## 2. 前端实际服务调用与 V2 映射

下表的 JS 门面及 Tauri command 名称已在 V2-02 注册。统一参数对象 `{ request: ... }`；无参命令使用 `{}`。页面只调用门面，不拼接服务名，也不自行调用 Tauri SDK。V2-11 的命令实现调用应用服务，目录、剪贴板与文件定位使用 Windows 原生能力。

| 序号 | V1 服务方法 | 实际调用位置／触发方式 | V1 输入 → 输出 | 建议 JS 门面 → Tauri command |
| --- | --- | --- | --- | --- |
| 1 | `DownloadService.Add` | `add-form.js` 单个链接提交，经 `submission-gate.js` 冻结请求 | `AddRequest` → `AddResult` | `addDownload(request)` → `add_download` |
| 2 | `DownloadService.AddBatch` | `add-form.js` 批量提交、未接收项重试、单项修正；修正仍走批量入口 | `BatchAddRequest` → `BatchAddResult` | `addDownloads(request)` → `add_downloads` |
| 3 | `DownloadService.ControlBatch` | `downloads.js` 注入 `batch-controls.js`；多选暂停／继续／重试，单项及多项删除 | `BatchControlRequest` → `BatchControlResult` | `controlTasks(request)` → `control_tasks` |
| 4 | `DownloadService.HFTokenStatus` | `hf-credentials.js` 注入凭据状态机，打开窗口及写入后查询 | 无参 → `CredentialStatus` | `readHfCredentialStatus()` → `read_hf_credential_status` |
| 5 | `DownloadService.SaveHFToken` | 凭据表单显式保存，经凭据状态机串行写入 | `token: string` → `ActionResult` | `saveHfToken({ token })` → `save_hf_token` |
| 6 | `DownloadService.ClearHFToken` | 凭据窗口清除按钮 | 无参 → `ActionResult` | `clearHfToken()` → `clear_hf_token` |
| 7 | `DownloadService.SetConnections` | `connections.js` 保存并发上限 | `ConnectionsRequest` → `ActionResult` | `setTaskConnections(request)` → `set_task_connections` |
| 8 | `DownloadService.ReadList` | `createListRefresh.read`；启动、用户操作、连接恢复 | 无参 → `listSnapshot` | `readTaskList()` → `read_task_list` |
| 9 | `DownloadService.SetListHidden` | 主页面 `visibilitychange` 及初始隐藏状态 | `hidden: boolean` → 无返回值 | `setListVisibility({ hidden })` → `set_list_visibility` |
| 10 | `DownloadService.Pause` | 主列表无可见勾选时，对焦点任务暂停 | `id: string` → `ActionResult` | `pauseTask({ id })` → `pause_task` |
| 11 | `DownloadService.Resume` | 主列表无可见勾选时，对焦点任务继续 | `id: string` → `ActionResult` | `resumeTask({ id })` → `resume_task` |
| 12 | `DownloadService.Retry` | 主列表单项重试；详情页重试按钮 | `id: string` → `ActionResult` | `retryTask({ id })` → `retry_task` |
| 13 | `DownloadService.CopyDiagnostic` | 详情页复制诊断 | `id: string` → `ActionResult` | `copyTaskDiagnostic({ id })` → `copy_task_diagnostic` |
| 14 | `DownloadService.LocateCompleted` | 主列表定位可见焦点的完成文件 | `id: string` → `ActionResult` | `revealCompletedFile({ id })` → `reveal_completed_file` |
| 15 | `DownloadService.ChooseDirectory` | 新增表单原生目录选择器 | `current: string` → 路径字符串；取消为空字符串，调用失败可拒绝 Promise | `chooseDownloadDirectory({ current })` → `choose_download_directory` |
| 16 | `WindowService.OpenTaskDetails` | 工具栏详情、行双击、Enter | `id: string` → 无返回值 | `openTaskDetails({ id })` → `open_task_details` |
| 17 | `WindowService.SelectTaskDetails` | 主列表焦点变化；只让已打开详情跟随 | `id: string` → 无返回值 | `selectTaskDetails({ id })` → `select_task_details` |
| 18 | `WindowService.CurrentDetails` | 详情页 `createDetailRefresh.read` | 无参 → `CurrentDetails` | `readCurrentDetails()` → `read_current_details` |

动态方法集合的来源：`downloads.js` 的 `controlTask('Pause'/'Resume'/'Retry')`；`details.js` 的 `performAction('Retry'/'CopyDiagnostic')`；`add-form.js` 的 `operation()` 返回 `Add`／`AddBatch`；`hf-credentials.js` 注入三个 HF 方法。不存在前端调用的 `DownloadService.Details`，详情通过 `WindowService.CurrentDetails` 取得。

### V2 主窗口换链

普通 HTTP 暂停或失败任务通过 `canRenew` 开放入口。主窗口调用 `renewTaskSource({ id, generation, url, restart })`，对应 `renew_task_source`。`generation` 取打开对话框时的任务代次。回执为 `ActionResult` 加 `canRestart`，成功代表已提交换链并入队。仅首次校验遇到同大小版本冲突或证据不足时允许勾选放弃断点，再点确认重下。编辑候选地址会清除确认。列表、详情、通知与错误仅传递任务状态和固定提示，地址只通过请求传入。[窗口实现](../../frontend/renew-source.js)

### V2 网盘账号与临时文件

主窗口在“设置 → 管理网盘”通过 `cloudPanel({ page })` 获取已注册服务、账号和临时副本，每页最多 50 条副本。页面用服务名称与账号摘要前缀区分同名账号，按宿主的 `pending` 提示选择仅本次提交。`cloudAction(request)` 接受登录、默认账号、移除、授权、重试、指定副本重新授权和保留。登录凭据由适配器交给应用服务，前端只处理管理字段和固定错误文案。[桥接实现](../../src-tauri/src/commands.rs) · [管理窗口](../../frontend/cloud-panel.js)

`cloudPanel` 的 `loginUnavailable` 列出已注册但暂未开放新登录的服务。管理网盘显示这些服务的状态并收起对应登录按钮。分享与个人网盘入口使用同一状态提示，仍可查看已有账号和副本记录。

### 不应误计为生产前端调用的入口

| 入口 | V1 事实 | V2 处理 |
| --- | --- | --- |
| `DownloadService.Snapshot` | 公开返回未包装 revision 的 `Snapshot`，生产前端没有调用，诊断脚本曾使用 | 不作为正常列表更新入口；诊断能力另行隔离，避免绕开列表版本规则 |
| `WindowService.OpenDetails` | 公开打开空详情，生产前端没有调用，启动诊断选项曾使用 | 不为复刻 Wails 而增加正常页面按钮；空态仍须能正确呈现 |
| `Window.Close()` | 详情页按钮、Escape 调用 Wails 运行时关闭当前详情窗口 | 集中为 `closeDetails()`；Tauri 窗口关闭 API 只出现在 bridge 中，不结束下载或主进程 |
| `DownloadService.requestClose`／`finishClose` | Go 私有方法，由 `main.go` 的原生主窗口关闭钩子调用，不是前端公开服务 | 在 `src-tauri` 拦截主窗口关闭请求，完成确认与应用服务关闭协议；不能误以为迁移 18 个 invoke 就覆盖了退出 |

如以后增加页面内退出入口，可统一到同一个 `requestAppClose()` 生命周期门面；它属于 V2 桌面适配能力，不是 V1 前端已有的第 19 个服务方法。

主窗口通过 `scheduling({ config: null })` 读取调度设置，通过 `scheduling({ config })` 整体保存并返回生效配置。`automatic` 和 `mechanical` 为布尔值。全局与各协议任务数为 1～6，`service` 和 `account` 为 1～60，`host` 和 `perTask` 为 1～48。`downloadKib`、`uploadKib` 和 `writeKib` 为 0 或 16～1048576 KiB/s。0 表示不限速。

主窗口通过 `cloudFiles(request)` 处理四家网盘。`login` 以 `provider` 选择服务，省略时默认夸克。夸克返回挑战标识与二维码点阵，阿里云盘返回挑战标识与 JPEG 二维码的 Base64 字符串，轮询返回等待或成功。UC 和迅雷云盘在临时网页窗口完成登录，主窗口接收操作结果。`browse` 返回分组标识、条目标识、相对路径组件、目录标记及字节数。`submit` 只接受本轮浏览产生的文件标识，按提交顺序返回对应条目、任务标识、重复标记及错误。通信中断时使用原请求核对回执。`bind` 携带任务标识、代次、分组和账号。任务列表的 `provider` 限定可切换账号的服务，`group` 供页面汇总，同组操作仍使用 `controlTasks`。凭据和临时取链结果由宿主管理。[选文件与分组](../../frontend/cloud-files.js)

### V2 播放与续播

主窗口通过 `playback(request)` 管理单个播放会话。每次调用均返回 `error`。`status` 和 `choose` 返回播放器程序 `player`、当前任务 `active` 和位置回传能力 `reports`。`choose` 使用原生文件选择器。`files` 携带 `id` 和 `generation`，返回 BT 任务已选择的非空文件名与原始序号。

`history` 返回最近播放的 50 个文件，每项包含 `id`、`generation`、`index`、`name` 和毫秒位置 `position`。`position` 和 `play` 通过 `id`、`generation`、`index` 定位文件。普通任务的 `index` 为 `null`，BT 任务使用原始文件序号。`play` 通过 `internal` 选择内置播放器，通过 `resume` 选择续播。重新缓冲携带 `previous` 时，宿主核对当前会话和文件身份。

启动成功返回 `session` 和 `position`。内置播放的 `address` 是带随机路径的 IPv4 回环地址，仅供主窗口媒体元素使用。外部播放的 `address` 为 `null`，宿主直接将地址交给进程。mpv 支持续播参数和时间回传，其他程序从头播放并保留上次已知位置。

内置播放通过 `save` 提交 `session`、递增 `sequence` 和 `position`。宿主丢弃迟到的旧序号，拒绝已结束会话的写入。`stop` 可指定会话。确认删除后先结束相关会话。收到 `downloads:shutdown` 的退出通知时，窗口用 `exiting` 提交最终位置。宿主最多等待 2 秒，超时沿用周期记录，明确写入失败进入重试保存流程。结束播放服务后再保存并停止下载。[播放命令](../../src-tauri/src/playback.rs) · [媒体读取](../reports/rust-v2/34-media-serving.md) · [播放验收](../reports/rust-v2/35-playback-lifecycle.md)

## 3. 应用事件与生命周期

建议保留以下语义名称，并由 bridge 将 Tauri 的事件封装解包为业务 payload。页面回调不接触 Wails 的 `event.data` 或 Tauri 的事件外壳。Tauri 调用与监听形状已按其 [invoke 参考](https://v2.tauri.app/reference/javascript/api/namespacecore/#invoke)和[event 参考](https://v2.tauri.app/reference/javascript/api/namespaceevent/#listen)核对；具体注册及权限仍以后续锁定版本实现为准。

| V1 事件 | 方向和窗口 | payload | 发送事实 | V2 建议订阅门面 |
| --- | --- | --- | --- | --- |
| `downloads:snapshot` | 后端 → 主窗口 | `listSnapshot` | `main.go` 仅向主窗口投递；活动可见时至多每 500 ms，隐藏时至多每 2 s；空闲停止，活动结束仍发终态 | `onListSnapshot(callback)` |
| `downloads:changed` | 后端 → 主窗口 | 无业务 payload | 批量新增、批量控制、并发设置、重试结束通知；退出保存失败也通知。前端合并为读取，不据事件直接猜任务状态 | `onListInvalidated(callback)` |
| `downloads:shutdown` | 后端 → 主窗口 | 无业务 payload | 确认退出后、真正等待保存前发出，前端即时显示停止并禁用冲突操作 | `onShutdownStarted(callback)` |
| `details:selected` | 后端 → 唯一详情窗口 | `DetailSelection` | 打开详情或让已存在详情跟随焦点，清除旧显示并读取新选择 | `onDetailSelection(callback)` |
| `details:closing` | 后端 → 详情窗口 | 无业务 payload | 原生详情关闭钩子发送，停止定时读取并注销监听 | `onDetailsClosing(callback)` |

另需继承浏览器本地事件：主窗口 `visibilitychange` 控制展示降频，`pagehide` 清理列表刷新与三个订阅；详情 `pagehide` 与 `details:closing` 都可清理，必须幂等。表单 `close` 只是界面隐藏，不能被翻译成取消已接收的新增任务。按钮、键盘和表单事件继续属于业务页面，不变成每个分块一个 IPC 事件。

### 版本和订阅顺序

- 列表的主动读取与推送使用**同一条 revision 序列**；`createListRefresh` 只接受更大的版本，拒绝迟到回退。不能分别为 invoke 和 event 创建互不相关的计数器。
- 详情 `revision` 是**选择版本**：切换目标或已选任务消失时变化；同一任务的持续进度读取仍可使用同一版本，前端接受 `>=`。若每次进度读取都改变选择版本，会使在途操作回执被误判为旧选择。
- 两类 revision 不跨序列比较。A→B→A 和删除后的空态不能被旧请求覆盖；详情身份、版本和投影必须属于同一次读取。
- V1 `Events.On` 同步返回取消监听函数；Tauri `listen` 返回 `Promise<UnlistenFn>`。窗口／WebView 销毁会自动清理绑定到它的监听，但页面导航或局部作用域结束仍需主动释放。bridge 保存已销毁标记，处理“作用域已结束、监听才注册成功”的竞态，并屏蔽迟到回调。
- 启动时先完成必要订阅再读取最新列表，或使用等价的版本握手，避免终态发生在注册空隙且空闲后不再推送。注销后不再安排重试或详情定时器。

相关参照：[`snapshot_feed.go`](../../V1/snapshot_feed.go)、[`list-refresh.js`](../../V1/frontend/list-refresh.js)、[`detail-refresh.js`](../../V1/frontend/detail-refresh.js)。

## 4. 请求与回执 DTO

以下是 V1 实际 JSON 字段，不是 V2 数据库 schema。建议先保留页面已使用的投影形状及字段单位，由 `opentdm-app` 产生业务 DTO，`src-tauri` 处理传输与系统集成；前端 bridge 集中归一化。Rust 内部字段命名、枚举和数据库列无须照抄 Go。

| V1 结构体 | 实际字段 | 必须保留的语义 |
| --- | --- | --- |
| `AddRequest` | `submission: string`、`url: string`、`directory: string`、`filename: string`、可省略 `connections: integer` | 稳定提交身份；文件名可空；省略并发按默认 8，显式值限定 1～32 |
| `AddResult` | `id: string`、`field: string`、`error: string` | 成功必须有任务 ID；字段错误定位到输入附近；已接收不等于已下载 |
| `BatchItem` | `key`、`url`；可省略 `filename`、`directory`、`connections` | 稳定条目身份与单项覆盖；缺省使用批次目录、并发 |
| `BatchAddRequest` | `batchID`、`directory`、可省略 `connections`、`items: BatchItem[]` | 一批最多 100 个非空条目；总输入 256 KiB、单链接 8 KiB；批次和条目身份用于重复确认 |
| `BatchItemResult` | `key`、`index: integer`、`id`、`filename`、`field`、`error` | 按 `key` 关联结果；`index` 是本次请求的零基位置，不是用户输入的原行号 |
| `BatchAddResult` | `items`、`accepted: integer`、`rejected: integer`、`field`、`error` | 整体信封拒绝与逐项拒绝分开；某项失败不回滚已接收项 |
| `ActionResult` | `error: string`、`notice: string` | 空错误表示已确认的动作结果；继续／重试成功只表示已校验入队，暂停成功须已保存断点 |
| `BatchControlRequest` | `action: "Pause"\|"Resume"\|"Retry"\|"Remove"`、`ids: string[]` | 点击时固定的可见勾选集合；删除单项也使用这个入口；当前上限 10000 个不同 ID |
| `ControlItemResult` | `id`、`error`、`notice` | `ActionResult` 在 JSON 中扁平嵌入，不能额外包一层 `actionResult` |
| `BatchControlResult` | `items: ControlItemResult[]`、`error` | 同序逐项结果含不适用项；与列表当前选择分开解释 |
| `ConnectionsRequest` | `id: string`、`connections: integer`、可选 `priority: integer` | 普通任务 1～32，网盘 1～48，下轮生效。优先级 0 低、1 普通、2 高，保存即生效，省略则沿用原值 |
| `CredentialStatus` | `configured: boolean`、`error: string` | 只说明本 profile 的密文可读取，不代表 Token 已联网验证或拥有模型权限 |

当前输入错误位置使用 `url`、`directory`、`filename`、`connections`、`urls`、`form` 等标识；页面未知标识回退表单级提示。条目回执提供安全文件名与原因，不回显原始下载 URL。

### 已知拒绝与未知结果不能混同

V1 新增闸门以 `error` 回执代表已经确定的业务拒绝；Promise 失败或缺失／不完整回执则视为结果未知，冻结原请求，并用原身份确认。因此 Rust 参数校验、同名冲突等已知拒绝不应全部直接变成 Tauri `Err`；反过来，无法确认是否提交成功的结果也不能伪装为肯定拒绝，否则页面可能放开输入并生成新提交身份。

V2-08 已交付应用批量 DTO 及与前端共用的回执样本，见[批量操作契约](batch-operations.md)；实际命令接入仍由 V2-11 完成。

建议区分应用层已知结果与桥接／执行结果未知。已知结果归一化为上述 DTO；结果未知保持 Promise 拒绝或明确未知通道，再由既有闸门保留原请求。批量回执缺项、重复 ID／key 或额外目标必须拒绝当作成功。参照 [`submission-gate.js`](../../V1/frontend/submission-gate.js)、[`control-model.js`](../../V1/frontend/control-model.js)。

## 5. 列表、详情与进度 DTO

| V1 结构体 | 实际字段 | 约束 |
| --- | --- | --- |
| `listSnapshot` | `revision`、`view: Snapshot` | 不能把 `view` 展平后丢失版本，不能返回裸数组替代信封 |
| `Snapshot` | `tasks: TaskView[]`、`defaultDirectory`、`storageError`、`closing: boolean` | 空列表是有效结果；保存错误和关闭状态是应用级事实 |
| `DetailSelection` | `id`、`revision` | 唯一详情窗口的目标及选择版本 |
| `CurrentDetails` | `id`、`revision`、`task: DetailView\|null` | `DetailSelection` 扁平嵌入；任务不存在时 `task=null` 是合法空态 |
| `DetailView` | 下表 `TaskView` 的所有字段，加 `chunks: ChunkView[]` | 无 `taskView` 包装层；只为单个任务携带完整区间数据 |
| `Chunk` | `start`、`end`、`downloaded`、`complete: boolean` | V1 展示区间为包含末字节的闭区间；长度为 `end-start+1` |
| `ChunkView` | 上述 `Chunk` 字段，加 `state`、可省略 `resourceWait` | 是运行时逻辑区间投影，不是 SQLite 行或物理文件清单 |
| `RetryStatus` | `waiting: integer`、`attempt: integer`、`limit: integer`、`at: timestamp` | 退避中区间数量、即将进行的尝试及最早时间；结束／取消后清零 |

`TaskView` 的 24 个字段按用途归组如下：

| 用途 | 字段 | 单位与解释 |
| --- | --- | --- |
| 身份与目标 | `id`、`filename`、`directory` | 稳定不透明 ID、纯文本文件名、用户保存目录；没有源 URL、Token 或短期签名地址 |
| 生命周期 | `state`、`operation`、`removing: boolean`、`notice` | 业务状态、运行时操作、持久删除责任的展示标志、可展示提示 |
| 内容与进度 | `size`、`downloaded`、`speed`、`remaining` | 字节、已写字节、字节／秒、秒；未知 ETA 为 `-1`，不能显示为零秒完成 |
| 来源能力 | `ranges: boolean`、`restart: boolean` | Range 支持与是否需要安全完整重下是不同维度；有 Range 也可能缺少可信版本而 `restart=true` |
| 优先级 | `priority` | 默认 1，范围 0～2 |
| 并发 | `connections`、`runningConnections`、`activeTransfers`、`waitingResources` | 保存上限、本轮配置、实际工作分块、等待资源分块；不是 TCP 连接计数 |
| 最近失败 | `error`、`errorAt`、`errorStage`、`errorChunk`、`errorAttempts`、`errorAttemptLimit` | 脱敏原因、发生时间、阶段、失败块编号及尝试事实；`errorChunk=0` 表示不适用／未记录，其他编号按界面为一基 |
| 当前退避 | `retry: RetryStatus` | 与最近失败分开；不能让历史失败次数冒充当前退避状态 |

V1 的 `time.Time` 输出时间字符串，零值常为 `0001-...`；页面也能处理空值。V2 可用明确的可选 UTC 时间，但不得把缺失时间或尝试上限伪造成实际记录。字节／版本字段涉及 Rust 64 位整数，编码边界必须避免超出 JS 安全整数后静默舍入；共享 DTO 实现时集中做范围检查或十进制字符串转换，不能散落到页面中隐式转换。

V2-02 已采用集中安全范围检查：数字和十进制字符串均须落在 JS 安全整数范围内，后者在校验后转为 Number；超界明确拒绝该回执／投影，不截断、不静默舍入。详情选择版本在 Rust 侧同样受上限约束，越界不改变原选择。

V2 实时 `downloaded` 应来自写入协调者已经确认的写入量；已保存断点另由同步与 SQLite 提交协议决定。网络接收量、写入量和已保存量不能在适配器中互相替代。`complete` 只描述逻辑区间内容及保存确认，不等于最终文件已发布；暂停成功及任务完成的可靠性由应用层结果保证。

源码定义：[`model.go`](../../V1/internal/tasks/model.go)、[`batch.go`](../../V1/internal/tasks/batch.go)、[`batch_control.go`](../../V1/internal/tasks/batch_control.go)、[`credentials.go`](../../V1/internal/tasks/credentials.go)、[`details.go`](../../V1/internal/tasks/details.go)、[`transfer/details.go`](../../V1/internal/transfer/details.go)、[`transfer/failure.go`](../../V1/internal/transfer/failure.go)。

## 6. 状态与单工作文件的准确表达

| V1 状态 | V2 对应状态／显示 | 保留的业务边界 |
| --- | --- | --- |
| `queued` | `queued`／排队 | 尚未取得运行槽位，不代表已建立网络请求 |
| `downloading` | `downloading`／下载中 | 可包含退避或资源等待；不得把等待额度算作有效吞吐 |
| `paused` | `paused`／已暂停 | 暂停成功应晚于写入停止、同步和持久检查点提交 |
| `merging` | **`finalizing`／完成处理中（校验与发布）** | 区间内容齐备后仍须校验、同步、不覆盖发布及提交完成记录；传输 100% 不等于完成 |
| `completed` | `completed`／已完成 | 最终文件已经可靠发布，完成事实已确认 |
| `failed` | `failed`／失败 | 保留同一任务及可恢复内容，重试不另建任务 |

V2 已确定使用目标同盘的单工作文件，不再把 `merging` 当作物理拼接过程实现，也不在 bridge 中偷偷映射回旧字符串来继续显示“合并中”。应集中更新前端的 `format.js`、`list-model.js`、并发／操作适用性及详情提示：`finalizing` 仍归入“下载中”分类，速度与 ETA 按完成阶段处理，不开放普通暂停或并发变更；删除继续由发布／删除的同一操作代次裁决。详情“分块”表显示逻辑字节区间，不能提示存在 32 个 `.part` 文件。

V1 运行时操作集合为 `""`、`pausing`、`checking`、`saveFailed`、`removing`、`removeFailed`，V2 投影保持同样可观察区分即可，不要求内部 enum 原样命名。删除意图属于持久责任，不能因 `operation` 是界面暂态就丢弃。`removing=true` 的失败项仍进入失败分类并允许重试删除，不能继续或重试下载。

V1 区间展示状态为 `waiting`、`waitingResource`、`transferring`、`retrying`、`complete`、`paused`、`stopping`、`checking`、`failed`、`stopped`。单工作文件不取消这些逻辑工作状态；资源等待文案可以准确区分 HTTP 额度、来源校验及写入背压，不能伪装成网络超时。

## 7. 集中桥接的职责

入口为 `frontend/bridge/desktop.js`，把上述语义方法和订阅方法组成一个显式门面；`contracts.js` 校验投影和回执，`lifecycle.js` 管理异步注册与清理。Tauri SDK、`invoke` 参数对象、事件解包、错误归一化、监听注销和窗口关闭集中处理；页面不取得任意字符串形式的服务调用入口。

- `opentdm-engine` 不依赖桥接和 UI DTO；`opentdm-app` 负责稳定业务结果及轻量投影；`src-tauri` 负责命令注册、窗口、系统对话框、剪贴板和 Shell。
- 焦点选择、唯一详情窗口及其选择版本属于桌面状态，不写入任务数据库，不把 Tauri 窗口对象传入应用核心。
- 下载 URL 只传给 Rust 网络层。定位只接受任务 ID，由后端解析并检查已保存目标；前端不取得通用 Shell 执行或任意文件删除能力。
- HF Token 只作为一次显式保存参数传入，不进入回执、快照、事件、通用调用日志或错误回显。凭据状态读取不验证远端权限；修改凭据后由用户手动重试失败任务。
- 监听按窗口生命周期注册一次并释放。维持单条列表更新链及单条详情读取链，保留已确认的“只更新变化值”，不在适配时恢复每帧无条件重建文字和属性。
- 主窗口与详情窗口按实际所需能力限定命令和事件目标，只有可信本地前端取得桌面权限。具体权限配置由所锁定的 Tauri 版本实现核对，不开放无关的广泛系统能力。

## 8. 不可漏掉的调用边界

1. 批量新增保留原批次／条目身份；空行和原行号属于前端草稿，不能依赖后端子集回执的数组序号恢复行号。关闭表单不撤销已提交工作。
2. 多选集合与焦点分离；点击时固定可见目标，隐藏选择不参加，混合状态逐项报告不适用。详情和文件定位仍只有一个明确目标。
3. 批量暂停必须在调度边界先保留整组意图，桥接不能在前端循环调用单项暂停来代替，否则会出现队列补位抢跑。
4. 删除确认在请求前完成，取消不产生副作用；成功晚于限定清理和记录／回执事务。失败或结果未知不从 UI 擅自移除任务，也不直接删除最终文件。
5. 关闭确认期间下载继续；确认后阻止新工作、取消并等待网络和写入、完成最后持久检查点、再退出和释放实例锁。失败保留窗口与可重试信息。
6. 主窗口、详情窗口和提交表单的迟到响应分别按版本／稳定身份处理，不能只因为 Promise 完成就覆盖新选择或重新打开已关闭窗口。

V2-02 已执行 18 个服务门面／命令登记、5 个事件 payload、监听提前关闭、版本与整数边界、批次不完整回执、`finalizing` 显示及空态检查。实际主窗口／唯一详情的权限、复用、关闭和重开通过 WebView2 验证。V2-11 已接入调度器版本通知和保存退出，真实任务及窗口回归见本页开头的桌面验证报告。
