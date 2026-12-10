# V2-28 候选版本验收记录

原 Linux 候选提交为 `51e4771d8f7d4f54ea51e7ebe113d9618f616171`。2026-12-10 已在 Linux x86_64 完成短测、打包和解包后的窗口验证。Windows x64 实机验证发现下述问题，修复后候选更新为 `9877c40b95fa7c43e1afa7ac8940fae79d915aca`。

## Linux

环境为 KDE、WebKitGTK 4.1、btrfs 临时目录、rustc 1.100.1、Node 24.23.0。所有测试使用独立数据根。本机 FFmpeg 生成的小型 H.264/AAC 分段通过 `OPENTDM_HLS_FIXTURE` 传入。

| 命令 | 结果 |
| --- | --- |
| `cargo test --workspace --locked --offline -- --test-threads=1` | 应用 123 项、桌面 2 项、引擎 55 项通过。原有 3 个进程辅助入口和 1 个吞吐基准默认忽略 |
| `node --test tests/*.test.mjs` | 47 项通过 |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 通过 |
| `CARGO_NET_OFFLINE=true bash scripts/package-linux.sh` | 生成 `target/package/opentdm-v2-2.0.0-dev-linux-x86_64.tar.gz`，解包程序成功启动 |

包 SHA-256 为 `2094db7d69df2a59a025913c32a8ac39d1fbb282b9b21945c61dc7948a1618f5`，已用 `sha256sum -c` 核对。

- 回环服务验证 FTP 和 HTTP 配额双向独立。两个本地 Tracker 提供磁力元数据对端，编辑后重启任务只向保留的地址 announce。TCP 和 uTP-only 分别传输小文件并逐字节比对。
- 用正式 schema 4 和合成任务启动解包程序，观察到升级备份及 schema 5。实际窗口完成 Tracker 编辑、保存、关闭和重启后查看。页面展示协议、主机及端口。完成回执列出嵌套路径、空文件和跳过项。[Tracker 窗口](28-linux/tracker.png) · [文件回执](28-linux/receipt.png)
- 合成目录身份不匹配时删除保留 `removing`。用文件层实际读取的隔离目录身份修正夹具后，点击“重试删除”并确认，核对库内任务消失且删除回执存在。KDE 原生确认选择 Yes 后，程序正常退出。[删除结果](28-linux/deleted.png) · [保存退出](28-linux/exit.png)

## Windows x64

2026-12-10 在 Windows 11 专业版 x64 26200、固定 NTFS、MSVC x64、Rust 1.100.1、Node 20.19.5 和 WebView2 150.0.4078.83 下执行。独立工作树检出候选，所有下载、凭据和数据库均为隔离夹具。

原候选在初始校验时暂停 BT 后会一直等待初始化，导致暂停或保存退出阻塞。修复采用引擎的暂停回执，并由移出会话的存储操作同步句柄。另修复 Windows 条件导入及发布脚本的第三方许可收集。FTP 拒绝登录的测试服务现先读取完整 USER 命令，避免关闭尚有未读数据的连接时丢失 530 回包。这些修复分别见 `610a081` 与 `9877c40`。

| 在最终候选运行的命令 | Windows 实测结果 |
| --- | --- |
| `./scripts/rust-v2.ps1 test` | 应用 120、桌面 2、引擎 55，共 177 项通过。3 个进程辅助入口、1 个吞吐基准按原设置忽略。设定 `RUST_TEST_THREADS=1`，通过 `OPENTDM_HLS_FIXTURE` 提供三段 H.264/AAC 和拼接 TS，每次使用独立转换输出目录 |
| `./scripts/rust-v2.ps1 check` | 工作区全目标 Clippy 通过，告警作为错误处理 |
| `./scripts/rust-v2.ps1 test-frontend` | 47 项通过 |
| `./scripts/rust-v2.ps1 package` | ZIP 共 713 个文件，包内构建信息指向干净工作树的 `9877c40`。外部摘要及包内逐文件清单校验通过 |

ZIP SHA-256 为 `f150b432571c665a5829aa54047b86cde51c20307979026484ea8f80e439f141`，交付副本已用 `Get-FileHash` 核对。[Windows ZIP](../../../dist/rust-v2/9877c40/OpenTDM-2.0.0-dev-windows-x64.zip) · [摘要文件](../../../dist/rust-v2/9877c40/OpenTDM-2.0.0-dev-windows-x64.zip.sha256)

- 从解包目录启动，使用按候选工作树 SQL 原始字节创建的 schema 4。备份版本为 4，工作库升到 5，两者的 SQLite 完整性检查均返回 `ok`。当前校验逐字比较建表 SQL，夹具将 CRLF 改写为 LF 后开库被拒。跨换行格式的数据根未纳入本次通过范围。
- 经系统文件选择器添加本地小种子，暂停后编辑带私有路径的 Tracker。原生确认保存退出，退出码为 0。重新启动后回读 DPAPI 保护的 Tracker，窗口仅展示协议、主机和端口。继续后从本地 libtorrent 对端下载，65,536 字节的文件与源逐字节相同。[Tracker 窗口](28-windows/tracker.png)
- 文件回执显示已完成文件、0 字节文件及跳过项。完成后开启并停止做种，再确认删除。重新读取磁盘，BT 任务为 0 条，删除回执为 1 条，宿主正常退出。[文件回执](28-windows/receipt.png) · [删除结果](28-windows/deleted.png)
- Rust 短测覆盖替换 NTFS 文件后拒绝写入及删除、重试清理、FTP 合成凭据保存和删除、HLS 转封装发布及拒绝覆盖，以及 BT 暂停恢复和 TCP、uTP-only 回环传输。

## Linux 接续

在 Linux x86_64 检出 `9877c40`，按上表 Linux 验收命令重跑短测、Clippy 和打包，在解包窗口复核初始校验期间的暂停、恢复和保存退出，补入新包摘要后关闭 V2-28。本机没有配置可执行该桌面验收的 Linux 环境。

FTPS 显式和隐式握手仍缺本地 TLS 服务端实测。公网 Tracker、DHT 发现与跨 NAT 互操作沿用原票的验证边界。
