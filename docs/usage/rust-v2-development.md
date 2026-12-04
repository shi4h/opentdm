# Rust V2 开发与桌面壳启动

根工程提供 Windows 11 x64 桌面应用、隔离开发启动和便携 ZIP 构建入口。安装与数据备份见[便携版使用说明](windows-zip.md)。

## 本机前提与项目工具链

首发目标为 Windows 11 x64。需要 MSVC x64 BuildTools、Windows SDK 和 WebView2；Tauri 的平台要求见[官方前置条件](https://v2.tauri.app/start/prerequisites/)。本项目锁定 `rust-toolchain.toml` 和 `Cargo.lock`，工具链安装在 `.tools/rust-v2/`，构建输出在 `target/`。

在仓库根目录使用 PowerShell 7：

```powershell
./scripts/rust-v2.ps1 setup
./scripts/rust-v2.ps1 build
./scripts/rust-v2.ps1 run
```

`setup` 校验 rustup 下载摘要并安装锁定的最小 MSVC 工具链、rustfmt 和 clippy，不修改用户全局 PATH 或 Rust 默认配置。脚本只在执行期间设置 `CARGO_HOME`、`RUSTUP_HOME` 等进程环境并在结束时恢复；目录语义依据 [rustup 官方说明](https://rust-lang.github.io/rustup/installation/index.html)。

## 短时检查入口

```powershell
./scripts/rust-v2.ps1 fmt
./scripts/rust-v2.ps1 check
./scripts/rust-v2.ps1 test
./scripts/rust-v2.ps1 test-frontend
```

`fmt` 只检查格式，`format` 才写入格式化结果。`check` 执行 workspace 全目标 clippy 并将告警视为失败。`test` 运行 Rust 短测，`test-frontend` 运行根 `tests/` 的前端与桥接短测，不运行 V1 基线。所有 Cargo 构建／检查使用 `--locked`，更新依赖需明确修改清单并重新生成锁文件，不在日常构建时自动更新。

构建 Windows x64 便携包需要 Git、Python 3.11 或更新版本和上述工具链。包位于 `dist/rust-v2/`。打包脚本核对 PE 架构、版本、锁定依赖图和许可证，写出 ZIP 与 SHA-256 文件。源码有未提交改动时，包内会记录构建基点和实际输入摘要。

```powershell
./scripts/rust-v2.ps1 package
node --experimental-websocket scripts/verify-v2-desktop.mjs artifacts/rust-v2/v2-12 dist/rust-v2/OpenTDM-2.0.0-dev-windows-x64.zip
```

桌面验收使用 Node 20.19 或更新版本，ZIP 资源采样另需 Python 的 `psutil`。脚本从独立目录启动解压后的程序，验证普通下载、批量回执、凭据、删除和保存退出，并记录宿主与 WebView2 的进程快照。省略 ZIP 参数时使用 `build` 生成的调试 EXE 和隔离数据根。调试端口只为本次测试子进程配置。[桌面检查脚本](../../scripts/verify-v2-desktop.mjs)

## 数据路径与退出

通过脚本运行时，默认显式使用 `.scratch/rust-v2/development/data-v2`。也可指定另一个隔离的绝对路径：

```powershell
./scripts/rust-v2.ps1 run -DataDirectory 'C:\temp\opentdm-check\data-v2'
```

目录必须以 `data-v2` 结尾，且使用本地盘符路径；相对路径、回退段、现用 Go `data`、网络驱动器及已有目录链接会被拒绝。调试 EXE 没有 `OPENTDM_V2_DATA_DIR` 时直接报错；直接运行发布 EXE 且没有显式配置时，使用 EXE 旁的 `data-v2`。没有向 Go 路径回退的逻辑。

该目录保存 SQLite 元数据 `metadata.sqlite3`、系统锁文件 `instance.lock` 和隔离 WebView2 缓存。V2-03 已实现库身份、单写者、事务及跨进程互斥；锁文件保留是正常情况，不要删除它来尝试解锁。同一数据根的第二实例明确失败，进程结束后系统释放锁。未知／坏库、孤立日志及无法识别的版本保留报错，不覆盖为空库；无 V1 导入。详细边界见[事务契约](../design/metadata-transactions.md)。

V2-04 已提供本地 NTFS 工作文件底层接口：目录与文件句柄身份保护、独占创建、偏移写入、同步、不覆盖发布和限定清理。工作对象关闭后保留文件，不能用名称前缀扫描清理；调用方须按[文件生命周期契约](../design/file-lifecycle.md)组织持久意图。真实下载服务已由 V2-06／V2-07 复用，桌面操作经任务服务调用。

V2-05 已在引擎提供 HTTP 探测、范围接收、完整重下、计划槽位、有界重试和共享额度，见[传输契约](../design/http-transfer.md)。V2-06 已接通真实工作文件、单写者、缓冲预算和 SQLite 检查点，见[写入契约](../design/writer-and-checkpoints.md)。`test` 会启动临时回环 HTTP 服务和独立中断测试子进程；长等待使用受控时钟。传输事件的字节数不能直接作为已保存进度，界面分别显示下载和已保存进度。

V2-07 已提供后端 `TaskService`／`TaskClient`，连接可靠接收、三任务调度、四路准备、单项控制与离线恢复，见[任务生命周期](../design/task-lifecycle.md)。当前库版本为 schema 2；识别到合法 schema 1 时先创建一致备份再事务升级，保留任务／范围／回执，不接管 V1。缺工作登记的旧记录仍保留并明确拒绝猜测恢复。桌面启动会打开任务服务。

V2-08 新增 `add_batch`／`control_batch`，支持稳定回执、整组暂停及有界继续／重试；Remove 已由 V2-09 接入应用服务，详见[批量契约](../design/batch-operations.md)。新增真实应用／前端共享回执样本，短测命令不启动可交互页面。

关闭主窗口时，宿主等待来源工作、写入和元数据保存。保存失败保留窗口与实例锁，修复后可重试。详情窗口可单独关闭。

## 界面及权限依据

根 `frontend/` 是 V1 前端的独立副本，`styles.css` 保留原主题，主列表、详情、表单及呈现逻辑沿用。`bridge/desktop.js` 是唯一平台 SDK 入口；原最小 bootstrap 壳已被替换。没有 Node 包管理或前端开发服务器依赖，静态资源由 Tauri 嵌入。

18 个服务命令已接入下载、批量、凭据与窗口功能。另有启动状态、关闭详情、请求关闭主窗口三个生命周期命令。AppManifest 与两个 capability 分别约束 `main`／`details`，详情无法调用新增或关闭主窗口；只允许监听／注销事件，没有任意事件发送、窗口操作、通用文件或 Shell 权限。权限机制依据见 [Tauri capabilities](https://v2.tauri.app/security/capabilities/)。

开发验收使用短时功能和实际界面检查，长时耐久及大体量文件验证已移出计划，相关表现转由本地使用反馈。
