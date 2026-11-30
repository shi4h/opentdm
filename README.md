# OpenTDM

Windows 桌面 HTTP 下载管理器。任务 01～07 已完成本机验收：最终构建空闲峰值 136.18 MiB、八路下载加详情峰值 209.63 MiB；30 分钟 30 次详情开关峰值 211.11 MiB，同状态增量与趋势均低于既定调查阈值。真实 2 GiB 文件、暂停续传、退出重启和完整回归通过。见 [验收报告](docs/reports/ticket-07-acceptance.md) 和 [使用说明](docs/usage/desktop-v0.md)。

任务 06 已统一筛选与计数，保留选择和分类滚动位置，并支持在资源管理器中选中完成文件；文件被移走时明确提示。真实长列表、键盘、最小窗口及特殊文件名定位已验证；最终构建六进程组空闲中位值 134.3 MiB、峰值 136.9 MiB，通过 150 MiB 预算，见 [任务 06 验收报告](docs/reports/ticket-06-filter-locate.md)。

任务 05 已接入真实分块条、字节区间及状态表，打开的详情可随主列表选择切换；关闭详情保持下载。真实 32 块、小文件 7 块和无 Range 单块场景已校验；最终构建空闲中位值 136.0 MiB、峰值 137.9 MiB，通过 150 MiB 预算，见 [任务 05 验收报告](docs/reports/ticket-05-chunk-details.md)。

任务 04 已验证失败详情、脱敏诊断复制、错误重启保留及原任务断点重试，16 MiB 完成文件 SHA-256 一致；详见 [任务 04 验收报告](docs/reports/ticket-04-failure-retry.md)。

任务 04 后的空闲资源回归已定位并修复：WebView2 网页子资源过滤规则索引曾造成 156.5 MiB 峰值。当前构建七分钟复测中，稳定中位值 132.0 MiB、峰值 134.1 MiB，通过 150 MiB 预算，真实下载和竞态回归通过；见 [峰值修复报告](docs/reports/ticket-04-memory-recovery.md)。

任务 03 已验证暂停续传、异常中断恢复、退出保存及竞态检查。该阶段构建空闲中位值 139.1 MiB、峰值 142.3 MiB，通过 150 MiB 预算；详见 [任务 03 验收报告](docs/reports/ticket-03-pause-recovery.md)。

任务 02 已验证真实八连接下载、64 MiB 文件 SHA-256 一致及竞态检查。最终发布构建空闲中位值 134.0 MiB、峰值 137.0 MiB，低于 150 MiB；详见 [任务 02 验收报告](docs/reports/ticket-02-download.md)。

任务 01 空闲中位值 139.2 MiB、峰值 141.1 MiB，低于 150 MiB。真实窗口交互、键盘、三档 DPI 与最小尺寸检查通过；详见 [任务 01 验收报告](docs/reports/ticket-01-baseline.md)。该结论限于骨架，完整下载性能仍需最终验收。

## 构建和启动

需要 Windows x64、可用的 Go 命令（用于首次准备项目专属 Go 1.26.11），以及本机 WebView2 Runtime。本次锁定 Wails v3.1.0；前端是嵌入 EXE 的 HTML/CSS/JavaScript，不需要 Node 或开发服务器。

在项目根目录执行：

```powershell
./scripts/build.ps1
./build/bin/OpenTDM.exe
```

可直接双击 `build/bin/OpenTDM.exe`。请保留项目目录结构，当前验证版按项目根定位数据。构建脚本为当前进程设置项目内工具缓存，不修改系统环境变量。

默认构建使用软件渲染和带哈希校验的 Go 内存补丁，避免 Windows 为未使用的熵缓冲区提交 32 MiB。补丁只在构建时通过 overlay 生效，系统及项目工具链原文件保持不变。选择理由、测试和维护条件见 [Windows 内存控制决策](docs/design/windows-memory.md)。二进制哈希、Go 版本及补丁状态见 `build/bin/build-info.json`。

软件渲染默认将辅助工作放入浏览器进程以降低固定开销，网页渲染器仍独立。该选择减少一层故障隔离，并依赖当前已测试的 WebView2 参数；运行时升级和最终交付前必须重新验收，不能把本次结果视为长期支持保证。

WebView 仅承载嵌入的本地界面，默认关闭未使用的网页子资源过滤，避免规则索引造成空闲瞬时峰值；其他组件更新保留。以后若引入外部网页，需要重新评估此配置，见 [峰值定位与修复](docs/reports/ticket-04-memory-recovery.md)。

主窗口可新增 HTTP/HTTPS 下载、选择保存目录及自定义文件名，显示实际进度、速度和预计时间。每个文件最多八个连接、三十二个分块，最多三个任务同时下载。最终文件校验分块长度并成功合并后才显示完成，同名文件不会被覆盖。

详情同时只保留一个，展示元数据、总进度、真实分块及最近一次失败。切换主列表选择会更新已打开的详情，关闭详情不停止任务。可暂停排队或下载中的任务、手动继续已暂停任务或重试失败任务；重启不会自动传输。

“下载中”分类和底部数量都包括排队、传输及合并；总速度只累计实际传输。筛选保留原选择，但不能操作当前分类隐藏的任务。完成任务可“打开所在目录”，在资源管理器中选中实际文件；外部移动或删除后提示原位置不存在并保留记录。键盘方向键、Home、End 可切换可见任务，Enter 打开详情，见 [列表与定位说明](docs/design/filter-locate.md)。

短暂网络故障按每分块最多三次总尝试自动重试，界面显示真实等待；持续失败可查看阶段、时间和原因并复制脱敏诊断。手动重试沿用原任务及有效分块，成功后清除错误。错误快照重启保留，运行日志最多 1 MiB，见 [失败与重试说明](docs/design/failure-retry.md)。

关闭主窗口时若有工作会先确认；取消继续下载，确认后等待停止并保存。保存失败或超时保留窗口与数据锁，可处理问题后再次关闭重试。

启动和继续前都会核对实际分块长度。有效断点会复用；不支持 Range 或缺少源版本标识时明确提示从头下载。源版本变化、异常超长分块和目标冲突会停止恢复并保留文件。细节见 [暂停与恢复说明](docs/design/pause-recovery.md)，验证见 [任务 03 报告](docs/reports/ticket-03-pause-recovery.md)。

## 资源与窗口验证

发布构建不开放开发者工具。运行实例后在另一个 PowerShell 中采样：

```powershell
$appProcess = Get-Process OpenTDM
./scripts/measure-memory.ps1 -AppProcessId $appProcess.Id
```

上述按名称取得 PID 的示例要求只有一个 OpenTDM 实例，主窗口保持可见、详情关闭。默认预热 60 秒，再逐秒采样 180 秒。输出环境信息、逐进程原始数据、进程组汇总及预算结论到 `artifacts/ticket-01/`。独立 profile 同机对照时必须明确指定单个 PID，核对采样记录中的命令行、profile、父子关系与创建时间，并在报告说明其他实例；不能将多个进程 ID 或多个 profile 混成一个场景。查看汇总不能替代人工核对场景是否满足条件。

用于单独对照的启动选项：

```powershell
./build/bin/OpenTDM.exe -details
./build/bin/OpenTDM.exe -software-rendering=false
./build/bin/OpenTDM.exe -shared-software-renderer=false
./build/bin/OpenTDM.exe -browser-subresource-filter=true
./build/bin/OpenTDM.exe -verify-windows
```

- `-details`：直接打开主窗口和空详情，可用采样脚本的 `-Scenario details` 记录增量。
- `-software-rendering=false`：切换到 GPU 硬件加速作对照；默认使用软件渲染。完整下载时的 CPU 和视觉效果仍需验收。
- `-shared-software-renderer=false`：对照独立软件渲染辅助进程；此诊断配置不保证本次默认配置的空闲预算结果。
- `-browser-subresource-filter=true`：重新启用网页子资源过滤，用于规则索引峰值的诊断对照；不保证默认配置的空闲预算结果。
- `-verify-windows`：在本应用内部执行 3 次详情创建、重复打开、关闭循环，最后带详情关闭主窗口；结果写入 `artifacts/ticket-01/window-lifecycle.json`。此检查不代替真实鼠标、键盘、中文和 DPI 视觉验收。

同一数据目录只允许一个实例，重复启动会显示原生错误提示。验收时可用 `-test-profile ticket-02-gui` 将应用数据隔离到 `artifacts/ticket-02-gui/app-data/`，不会混入常规任务。内存采样可加 `-EvidenceGroup ticket-02` 保存到本阶段证据目录，仍须只有被测主窗口可见且满足指定场景。

需要重做内存补丁的加密回归时：

```powershell
. ./scripts/env.ps1
$overlayFile = ./scripts/prepare-go-overlay.ps1 -CompilerRoot $env:GOROOT
go test -overlay $overlayFile -count=1 crypto/rand crypto/tls
```

`./scripts/build.ps1 -WithoutMemoryFix` 可生成未修补对照，会替换 `build/bin/OpenTDM.exe`；之后重新执行正常构建即可恢复默认版本。

功能与并发回归可以运行 `./scripts/test.ps1`；项目内 C 编译器准备后可运行 `./scripts/test.ps1 -Race`。工具来源、版本和校验值见 [任务 02 报告](docs/reports/ticket-02-download.md)。

前端生命周期和列表行为回归运行 `./scripts/test-frontend.ps1`，需要可用的 Node，使用其内置测试运行器；应用发布和构建仍不依赖 Node。

## 目录

- `docs/`：已确认设计、规格、计划和验收报告。
- `.scratch/desktop-v0/issues/`：7 个独立任务的状态及验收条件。
- `frontend/`：轻量界面；共享样式变量以已确认的浅色工具风格为依据。
- `data/`：独立任务库、临时分块、默认下载、WebView2 数据和启动日志，不访问旧 TDM 任务。
- `.cache/`、`.tools/`、`build/bin/`：项目内工具缓存及构建产物。
- `artifacts/ticket-01/`：基线测试原始记录。
- `artifacts/ticket-02/`：真实下载测试、桌面截图、文件校验和资源复测证据。
- `artifacts/ticket-03/`：暂停续传、异常中断、退出恢复及资源复测证据。
- `artifacts/ticket-04/`：失败详情、重试恢复、诊断脱敏及资源复测证据。
- `artifacts/ticket-04-memory/`：空闲峰值归因、修复后的原始采样与回归证据。
- `artifacts/ticket-05/`：真实分块、窗口切换、最小尺寸、文件校验和资源复测证据。
- `artifacts/ticket-06/`：真实筛选、滚动与键盘、完成文件定位和资源复测证据。

HTTP 引擎来源和存储边界见 [接入说明](docs/design/http-engine.md)。完整功能和活动场景 250 MiB 硬预算已有任务 07 证据；30 分钟稳定性调查仍未关闭，当前结果不能称为最终验收通过。
