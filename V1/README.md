# OpenTDM

面向 Windows 的桌面下载管理器，支持 HTTP / HTTPS 多连接下载、断点续传和分块进度查看。

OpenTDM 使用 Go 和 Wails 构建，将任务列表、下载控制和传输详情集中在一个桌面应用中。界面资源随程序嵌入，运行时无需 Node.js 或前端开发服务器。

当前版本为 **V1.0.0**，已在 Windows 11 x64 上进行功能验证，进入实际使用反馈阶段。

## 下载运行

从 [V1.0.0 发布页](https://github.com/shi4h/opentdm/releases/tag/v1.0.0)下载 Windows x64 ZIP，完整解压到可写目录后双击根目录的 `OpenTDM.exe`。需要 WebView2 Runtime，运行不需要 Go 或 Node.js。请保留包内目录，详见[版本说明](docs/releases/v1.0.0.md)。

## 功能

- **多连接下载**：最多同时下载 3 个任务，每任务默认 8 路，可设置 1～32 路上限，最多 32 个分块；实际工作受来源能力及共享额度限制，修改在下次开始／继续生效。
- **暂停与续传**：支持暂停、手动继续和退出保存；下载源支持安全续传时复用已有分块。
- **批量新增**：一次粘贴最多 100 条链接，逐项显示接收结果；未接收项可重试或单独修正，同一提交重复确认不会重复创建任务。完整 DPI 验收边界见 [V1-05 报告](docs/reports/download-v1/05-batch-add.md)。
- **进度与详情**：查看下载速度、预计剩余时间，以及每个分块的字节范围、进度和状态。
- **失败重试**：短暂网络故障自动有限重试；持续失败后可查看原因、手动重试或复制脱敏诊断。
- **HuggingFace 单文件**：支持模型文件页面和直链，固定版本下载；可选 HF Token 由当前 Windows 用户保护，来源提供 LFS SHA-256 时自动核对。真实受限账号等验证边界见 [V1-03 报告](docs/reports/download-v1/03-huggingface-downloads.md)。
- **任务管理**：按状态筛选、勾选及全选当前可见任务，批量暂停／继续／重试并查看逐项回执；详情和完成文件定位仍使用单个焦点任务。验证边界见 [V1-06 报告](docs/reports/download-v1/06-batch-control.md)。
- **删除任务**：确认后移除单个或多个任务及对应临时分块，保留最终文件；失败项可重试，旧提交不会复活已删除任务。升级及验收边界见 [V1-07 报告](docs/reports/download-v1/07-task-removal.md)。
- **文件保护**：不会覆盖已有同名文件；只有分块长度校验和合并成功后，任务才会标记为完成。

一期功能开发与内存重复更新修复已完成，按用户决定转入实际使用反馈，不再继续长时间验证。前期候选已完成真实 100 GiB 恢复及 SHA-256 校验；尚未完成的耐久、DPI 和受限账户验收保留原状态。详见 [联合验收记录](docs/reports/download-v1/08-acceptance.md)与[内存修复记录](docs/reports/download-v1/08-memory-stability-fix.md)。

## 从源码运行

### 环境要求

- Windows x64；当前验证平台为 Windows 11。
- 可用的 Microsoft Edge WebView2 Runtime。
- Git、PowerShell 和可用的 Go 命令；首次构建需要联网获取工具链及依赖。

项目锁定 Go `1.26.11` 和 Wails `v3.1.0`。构建脚本会准备项目专属 Go 工具链，将工具与缓存放在 `.tools/` 和 `.cache/` 中，不修改系统环境变量。

### 构建与启动

在 PowerShell 中执行：

```powershell
git clone https://github.com/shi4h/opentdm.git
cd opentdm
./scripts/build.ps1
./build/bin/OpenTDM.exe
```

构建完成后，也可以直接双击 `build/bin/OpenTDM.exe` 启动。运行已构建程序无需 Go 或 Node.js。

**请保留完整目录结构。** 发布 ZIP 可整体解压到其他位置运行，但不能只复制单个 EXE；从源码构建时继续使用 `build/bin/OpenTDM.exe`。目前没有安装器或自动更新流程。

## 开始下载

1. 点击“新增下载”，填写 HTTP 或 HTTPS 链接。
2. 选择已有且可写的保存目录，可按需填写文件名，然后点击“开始下载”。
3. 在任务列表中选择任务，使用暂停、继续或重试操作。
4. 双击任务或按 Enter 打开详情，查看分块传输情况；关闭详情不会停止下载。
5. 下载完成后，点击“打开所在目录”在资源管理器中定位文件。

有下载工作时关闭主窗口，应用会询问是否保存并退出。再次启动后，任务由你手动继续，不会自动恢复传输。

断点续传需要下载源支持 Range 并提供有效的源版本标识。新建的无版本来源任务采用单块完整读取，重试时从头下载；历史无版本分块无法确认一致性时保留原文件并报错，不静默清空。源文件变化或目标文件冲突时也会明确报错。

更多操作和键盘快捷键见 [使用说明](docs/usage/desktop-v0.md)。

## 数据存储

默认运行数据保存在项目的 `data/` 目录中：

| 路径 | 用途 |
| --- | --- |
| `data/tasks.json` | 任务记录与恢复信息 |
| `data/chunks/` | 未完成下载的临时分块 |
| `data/downloads/` | 默认下载目录；也可在新增任务时选择其他位置 |
| `data/webview2/` | 界面运行时数据 |
| `data/desktop.log` | 当前运行的诊断日志 |
| `data/hf-token.bin` | 可选 HF Token 的 DPAPI 密文；清除凭据后移除 |

为支持恢复下载，原始下载链接会保存在本地任务库中；复制的诊断信息会进行脱敏。`data/` 已被 Git 忽略。

## 当前范围

当前专注于 HTTP / HTTPS 文件下载，暂不支持 BT、视频解析、浏览器接管、托盘常驻或删除最终文件，也不导入旧 TDM 的任务数据。

网络共享目录及其他 Windows 版本尚未进行专项验证。当前验证范围见 [V1 联合记录](docs/reports/download-v1/08-acceptance.md)及[内存修复记录](docs/reports/download-v1/08-memory-stability-fix.md)，历史初版数据见 [初版验收报告](docs/reports/ticket-07-acceptance.md)。

## 开发与测试

完成首次构建后，在项目根目录执行：

```powershell
# Go 功能测试与静态检查
./scripts/test.ps1

# 前端语法与行为测试，需要本机已安装 Node.js
./scripts/test-frontend.ps1
```

并发竞态检查可运行 `./scripts/test.ps1 -Race`，需要额外准备项目内的 w64devkit C 编译器，安装来源和校验值见 [测试环境说明](docs/reports/ticket-02-download.md)。

默认构建包含 Windows 内存优化配置及 Go 构建补丁，补丁通过 overlay 应用，不修改工具链原文件。实现依据与维护约束见 [Windows 内存控制说明](docs/design/windows-memory.md)。

| 目录 | 内容 |
| --- | --- |
| `frontend/` | 嵌入应用的 HTML、CSS 与 JavaScript 界面 |
| `internal/transfer/` | HTTP 传输、分块、恢复与合并逻辑 |
| `internal/tasks/` | 任务调度、状态管理与持久化 |
| `internal/diagnostics/` | 诊断信息脱敏 |
| `scripts/` | 构建、测试与性能分析脚本 |
| `tests/` | 前端行为测试 |
| `docs/` | 使用说明、设计文档与验证记录 |

## 开源许可与致谢

OpenTDM 采用 [MIT 许可证](LICENSE)。允许使用、修改、商用和再分发，包括闭源再分发；分发时须保留适用的版权声明与许可文本。以上为中文摘要，完整条款见 LICENSE。

HTTP 下载引擎基于 [NamanBalaji/tdm](https://github.com/NamanBalaji/tdm) 的 MIT 授权代码及本地断流修复进行适配，感谢原作者 Naman Balaji 的工作。上游代码版权归原作者所有，OpenTDM 新增与修改部分的版权声明使用 `shi4h`，具体适配范围见 [引擎来源说明](docs/design/http-engine.md)。

第三方组件继续适用各自的许可证，项目的 MIT 许可不替代这些条款；原始版权与许可文本见 [第三方声明](THIRD-PARTY-NOTICES.md)。

## 问题反馈

欢迎通过 [GitHub Issues](https://github.com/shi4h/opentdm/issues) 反馈问题或提出建议。报告问题时，请附上系统版本、复现步骤、预期行为和实际结果；下载失败可附上从详情窗口复制的脱敏诊断。

请勿公开包含访问令牌的下载链接或完整任务库。
