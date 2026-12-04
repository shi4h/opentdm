# V2-01 实现与短时验证记录

日期：2026-12-04。结论：V2-01 与 spec A01 完成。根工程已经可以构建并启动 Windows 桌面壳，真实启动查询、未接入反馈、权限拒绝和正常关闭已验证；下载业务尚未实现。

## 交付内容

- 根 Cargo workspace 包含 `opentdm-engine`、`opentdm-app`、`opentdm-desktop`。引擎无第三方依赖，应用层只依赖引擎，Tauri／Windows API 仅在桌面层；`V1/` 不属于 workspace。
- `.tools/rust-v2/` 保存项目内 rustup、Cargo 和 Rust MSVC 工具链，`rust-toolchain.toml` 与 `Cargo.lock` 固定版本及依赖图。未修改全局 Rust 配置或用户 PATH。
- [开发脚本](../../../scripts/rust-v2.ps1)提供 setup、build、fmt、format、check、test、metadata、run；原生命令失败会终止，避免运行旧构建冒充成功，退出恢复脚本环境。
- 调试运行必须显式指定绝对 `data-v2`；脚本默认隔离 `.scratch/rust-v2/development/data-v2`，发布缺省路径解析为 EXE 旁 `data-v2`。拒绝 Go `data`、路径回退、网络位置和已有目录链接，浏览器缓存子目录也纳入检查。
- 最小壳使用 V1 主题逐字副本和既有下载箭头，下载及任务操作禁用，状态查询来自真实 Rust 命令，不显示虚构任务或下载成功。
- 仅本地主窗口获得启动只读命令与当前窗口关闭权限；自定义命令纳入 AppManifest ACL，未开放通用 Shell、文件或下载能力。

## 实际环境

| 项目 | 本机值 |
| --- | --- |
| Rust / Cargo | 1.100.1，MSVC x86_64 |
| rustup | 1.29.3，项目内安装 |
| Tauri / tauri-build | 2.13.0 / 2.8.0 |
| MSVC | VS 2022 BuildTools，14.44.35207 |
| Windows SDK | 10.0.26100.0 |
| WebView2 | 150.0.4078.83 |
| Node | 20.19.5，仅壳集成检查使用 |

工具链安装使用 rustup 官方安装器与同源 SHA-256 校验，安装参数包含 `--no-modify-path`。依赖版本以 Cargo.lock 为准；没有将“最新版本”字符串当成可复现配置。

## 验证结果

| 检查 | 结果与证据 |
| --- | --- |
| `./scripts/rust-v2.ps1 setup` | 项目内工具链可重复核对，rustfmt／clippy 组件齐备 |
| `./scripts/rust-v2.ps1 build` | Windows 调试 workspace 构建通过，生成 `target/debug/OpenTDM-V2.exe` |
| `./scripts/rust-v2.ps1 fmt` | 格式通过；修改后已重新格式化 |
| `./scripts/rust-v2.ps1 check` | workspace 全目标 clippy 通过，告警视为失败 |
| `./scripts/rust-v2.ps1 test` | 4 项启动路径单测全部通过：发布相邻路径、开发显式目录、路径回退、UNC 拒绝；执行耗时低于一秒，不是耐久测试 |
| PowerShell Parser、`node --check` | 开发脚本与壳 JS 语法检查通过 |
| 实际 EXE 错误启动 | 缺少开发数据配置及误指向旧 `data` 均报错，退出码 1，未回退启动 |
| 实际目录链接 | 合成数据根 Junction 和 `webview2` 子目录 Junction 均在启动前拒绝，合成保护文件摘要未改变 |
| Cargo metadata | 三个 workspace 包依赖方向正确，核心库不引入 Tauri，V1 未加入构建 |
| V1 基线 | 197 个文件逐一 SHA-256 一致；主题副本与 V1 原样式字节一致 |

实际壳检查命令：`node --experimental-websocket scripts/verify-v2-shell.mjs`。该脚本通过 PowerShell `run` 入口启动 EXE，使用仅本次子进程可见的 WebView2 调试参数。检查结果见 [JSON](../../../artifacts/rust-v2/v2-01/shell-smoke.json)：

- 真实页面启动 IPC 返回 `version=2.0.0-dev`、`downloadsReady=false`，重新检查按钮可再次查询。
- 工具栏和分类中的未实现操作均处于禁用状态；`add_download` 调用被拒绝，没有假接收回执。
- 未授予的窗口改名权限被拒绝；窗口关闭按钮走宿主正常关闭 API，启动器退出码为 0。
- 默认内容视口为 1100×720；760×520 的最小内容视口检查无横向溢出，刷新和关闭按钮均可见。已人工查看实际 WebView2 渲染截图，对照原主题确认布局、字号、间距及未就绪反馈。
- 验证后检查本票 EXE 与该隔离目录对应的 WebView2 进程，无遗留测试实例。

截图：[默认视口](../../../artifacts/rust-v2/v2-01/shell-normal.png)、[最小内容视口](../../../artifacts/rust-v2/v2-01/shell-minimum-viewport.png)。截图来自实际宿主内的 WebView2，不是额外打开的模拟网页；最小视口使用调试接口模拟内容区域，不声称完成了原生窗口拖拽或多档系统 DPI 的验收。

## 边界与后续

原生 Computer Use 通道因本地管道缺失不可用，Orca 原生辅助脚本被系统防护拦截。本轮没有修改系统防护，改用微软提供的 WebView2 调试接口完成壳页面验证；标题栏原生鼠标点击未作为本轮证据，正常退出由页面按钮触发同一宿主关闭请求验证。

当前只有浏览器运行缓存，没有 SQLite、实例锁或任务写入者；完整路径并发防护、持久化及保存退出分别属于 V2-03／04／09。发布版默认路径规则有单测，但本票不交付 Release ZIP，发布配置及完整业务后续由 V2-12 验收。完整前端复制、18 个业务能力和 5 个事件在 V2-02 及后续集成中实现。

长时间耐久和大体量文件验证已按用户要求排除，不列为待补项。当前程序没有替换现用 EXE，也没有读取或修改真实 V1 任务和凭据。
