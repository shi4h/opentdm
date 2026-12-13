# V2-28 候选版本验收记录

2026-12-13，V2-28 按 Windows x64 和 Linux x86_64 共同验收的 `9877c40b95fa7c43e1afa7ac8940fae79d915aca` 关闭。两平台均通过短测、打包及解包窗口检查。Windows 结果来自 `8b65def` 归档的实机报告。

后续提交 `6f3817b2c2f86fd3d74ee6951018b912e306b1d6` 合并下载与 BT 入口，并调整空闲退出行为。该版已在 Linux x86_64 复验，Windows ZIP 对应 `9877c40` 的旧界面。[新版主窗口](28-linux/6f3817b/main.png) · [新版 Linux 包](../../../dist/rust-v2/6f3817b/opentdm-v2-2.0.0-dev-linux-x86_64.tar.gz)

## Linux x86_64 复验（2026-12-13）

在独立工作树检出各提交，使用 KDE Wayland、嵌套 Xwayland、WebKitGTK 2.54.4、rustc 1.100.1、Node 24.23.0。`TMPDIR`、下载目录与各自的 `OPENTDM_V2_DATA_DIR` 位于本机 btrfs 临时目录。`OPENTDM_HLS_FIXTURE` 指向 FFmpeg 生成的三段 H.264/AAC 和拼接 TS，每轮使用独立输出目录。

| 命令 | `6f3817b` 新版界面 | `9877c40` 双平台候选 |
| --- | --- | --- |
| `cargo test --workspace --locked --offline -- --test-threads=1` | 应用 123、桌面 3、引擎 55，共 181 项通过 | 应用 123、桌面 2、引擎 55，共 180 项通过 |
| `node --test tests/*.test.mjs` | 50 项通过 | 47 项通过 |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 通过 | 通过 |
| `CARGO_NET_OFFLINE=true bash scripts/package-linux.sh` | 解包启动通过 | 解包启动通过 |

两轮 Rust 测试均按原设置忽略 3 个进程辅助入口及 1 个吞吐基准。交付目录下的 `opentdm-v2-2.0.0-dev-linux-x86_64.tar.gz` 均通过 `sha256sum -c`。

- `6f3817b` SHA-256 `1b66c2963a31654313f98f4d7d40a9813872fb7b61e7fcf4fc515722f1995f3d`。[摘要文件](../../../dist/rust-v2/6f3817b/opentdm-v2-2.0.0-dev-linux-x86_64.tar.gz.sha256)
- `9877c40` SHA-256 `3508d8740d2d7b79ac10247e6314dac93bdbcdbd4cc8360f7cebd60c9e1ebcf1`。[候选包](../../../dist/rust-v2/9877c40/opentdm-v2-2.0.0-dev-linux-x86_64.tar.gz) · [摘要文件](../../../dist/rust-v2/9877c40/opentdm-v2-2.0.0-dev-linux-x86_64.tar.gz.sha256)

### 解包窗口与数据库

两版均从各自 SQL 创建的 schema 4 启动。升级备份为 4，工作库为 5，SQLite `integrity_check` 均返回 `ok`。通过 AT-SPI 操作真实窗口，从磁力链接解析本地三文件种子。新版使用“新建下载”和统一任务列表。KDE 文件选择器位于主桌面，本轮 Linux 窗口验证覆盖磁力入口。

为稳定命中初始校验，在首次启动的解包进程中用 `LD_PRELOAD` 将测试文件 `sub/check28.bin` 的首次 `pread` 延迟 3 秒。两次操作分别在新建和继续时触发延迟。时间以各次读取开始为零点，根据读取日志、窗口事件和宿主退出时间计算。

| 提交 | 点击暂停 | 窗口显示继续，数据库为 `paused` | 再次校验中确认保存退出 | 宿主退出 |
| --- | --- | --- | --- | --- |
| `6f3817b` | 0.221 秒 | 3.016 秒 | 1.053 秒 | 3.046 秒，退出码 0 |
| `9877c40` | 0.158 秒 | 3.094 秒 | 1.051 秒 | 3.034 秒，退出码 0 |

暂停后将 Tracker 从回环端口 19181 换到 19182。移除延迟后重启，任务保持暂停，Tracker 只显示协议、主机和新端口。继续时只有新地址收到 announce。`cmp` 核对下载的 65,536 字节与源一致。文件回执列出嵌套路径、空文件及跳过项。开启再停止做种后，库内 `seed` 从 0 到 1 再到 0。确认删除并退出后，任务数为 0，删除回执可按原任务 ID 查到。新版空闲时直接退出，退出码 0。

- `6f3817b` [统一列表暂停](28-linux/6f3817b/paused.png) · [Tracker](28-linux/6f3817b/tracker.png) · [文件回执](28-linux/6f3817b/receipt.png) · [停止做种](28-linux/6f3817b/stopped.png) · [删除结果](28-linux/6f3817b/deleted.png)
- `9877c40` [暂停](28-linux/9877c40/paused.png) · [Tracker](28-linux/9877c40/tracker.png) · [退出确认](28-linux/9877c40/exit.png) · [文件回执](28-linux/9877c40/receipt.png) · [删除结果](28-linux/9877c40/deleted.png)

**已知进度偏差**。两版初始校验期间暂停后均显示 16 KiB / 64 KiB（25%），库内 `saved_bytes` 为 16384。此时对端仅提供了元数据，重启后才收到全部四个分片请求。librqbit 9.1.0 在 `Initializing` 时把 `checked_bytes` 放入 `progress_bytes`，`Torrent::progress()` 将该字段直接映射为 `saved`。这次暂停时记录的是校验量，分片恢复另由 Rust 重启续传测试覆盖。

## Linux 初验（2026-12-10）

原候选提交为 `51e4771d8f7d4f54ea51e7ebe113d9618f616171`。Windows x64 实机验证发现下述问题后，候选更新为 `9877c40`。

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

## 其他验证边界

FTPS 显式和隐式握手仍缺本地 TLS 服务端实测。公网 Tracker、DHT 发现与跨 NAT 互操作沿用原票的验证边界。
