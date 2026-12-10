# V2-28 候选版本验收记录

候选提交为 `51e4771d8f7d4f54ea51e7ebe113d9618f616171`。2026-12-10 已在 Linux x86_64 完成短测、打包和解包后的窗口验证。Windows x64 的同版本验证待执行。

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

## Windows x64 接续事项

1. 在安装 MSVC、WebView2 的 Windows x64 主机检出候选 SHA，指定独立 NTFS 临时目录和 `OPENTDM_V2_DATA_DIR`。运行 `cargo test --workspace --locked`、`cargo clippy --workspace --all-targets --locked -- -D warnings` 和前端测试。
2. 核对 schema 4→5 备份、DPAPI Tracker 与 FTP 凭据、NTFS 对象替换、BT 暂停与删除、HLS 临时文件发布。用 `scripts/rust-v2.ps1 -Action package` 生成 ZIP 并记录 `Get-FileHash -Algorithm SHA256` 的结果。
3. 从该 ZIP 解压启动，用本地小种子走 Tracker 编辑、文件回执、停止做种、删除与保存退出。在本报告补入 Windows 环境、测试计数、ZIP 校验值及窗口结果后关闭 V2-28。

FTPS 显式和隐式握手仍缺本地 TLS 服务端实测。公网 Tracker、DHT 发现与跨 NAT 互操作沿用原票的验证边界。
