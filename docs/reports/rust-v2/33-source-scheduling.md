# V2-33 来源额度与动态并发验收

2026-12-13，Linux x86_64，Rust 1.100.1，Node.js 24.23.0。A33 通过。测试使用临时数据根、合成账号和回环来源。真实账号联调由 V2-31、V2-32 跟踪。[开发票](../../tasks/rust-v2/33-source-scheduling.md) · [调度决策](../../plans/cloud-download-review.md)

## 并发与恢复

- 3 MiB 网盘任务使用手动模式和 48 个区间。每段发送 64 字节后暂停响应。两个主机各保有 24 个响应，HTTP 正文额度和任务活动数均为 48。这个数值用于确定网盘任务的可配置上限，实际并发受主机数、来源能力、限流和磁盘压力约束。
- 运行时保存 40 路和高优先级，本轮仍为 48 路。暂停后正文占用归零，共保存 3072 字节。重开数据库和服务后，优先级、配置和前缀恢复，以 40 路继续，完成文件与原始字节逐一相同。
- 将第 6 版数据库升级至第 7 版，核对原有 32 个区间的序号、边界、前缀与网盘绑定。普通任务并发仍为 1～32 路，默认 8 路。

## 额度与调节

- 全局及各协议任务数默认 3，可设 1～6。网盘服务、账号、主机及任务的默认正文上限分别为 56、48、32、48。HTTP 池总量 64，预留 4 个控制位置。单主机另预留 4 个控制位置。FTP 采用独立请求池。共享读写缓冲预算为 18 MiB。
- 多任务测试将服务、账号、主机和单任务分别限制在 3、2、2、1 路，核对控制预留、排队、取消和释放。429、503 的 Retry-After 按网盘服务与账号或普通主机共享。超过 600 秒等待预算时返回等待超限。虚拟时钟验证不同服务的同名账号及其他主机可继续下载。
- 自动模式以 12 路窗口起步，并受本轮偏好限制。采样测试观察到吞吐增长、骤降、错误与写入压力下窗口依次变为 16、14、7、3。机械盘标志将窗口限制到 4 路。此项使用模拟信号，实际窗口检查平台为 Linux，Windows 及实体机械盘识别仍待实机验证。
- 单槽五任务实测两个高优先级任务先补位，第四次分配由最早排队的普通任务取得，随后下一个高优先级任务开始写入。正文额度每八次按到达顺序授予可运行请求。
- 下载及写入默认不限速。普通任务按两者中更严格的非零值共享节流，两个写入者各传 32 KiB，在 64 KiB/s 预算下合计至少用时 1 秒。BT 会话单独应用下载限速，BT 上传默认 1024 KiB/s。写入限速覆盖普通任务的单工作文件。BT 下载占用全局及 BT 任务槽，满额时需释放槽位后手动继续。做种保留独立 peer 额度。

## 实际窗口与回归

Linux Xwayland 下打开设置中的下载调度，确认默认自动模式。保存全局 4、主机 20 后重开核对。回环任务从 8 路普通改为 16 路高优先级，本轮显示 8 路，暂停再继续后显示 16 路活动。截图位于 `artifacts/rust-v2/33-linux/`，对应 `settings.png`、`saved.png`、`priority.png`、`priority-saved.png`、`resumed.png`。

应用层 37 项、引擎 10 项、前端 57 项通过。工作区构建、Clippy 和差异检查通过。

```sh
cargo test --locked -q -p opentdm-app -p opentdm-engine --lib -- scheduling schema_ cloud three_task_scheduler pause_save_failure application_connections idle_workers_split cancellation_waits_for_real_write quotas_reserve quota_waiters retry_after live_retry_diagnostics same_host_sessions session_upload_budget selected_file_downloads pause_resume_and_stop downloads_seeding_and_magnet_resolution ftp_task_with_login relative_segments_and_redirects
node --test --test-reporter=spec tests/*.test.mjs
cargo clippy --workspace --all-targets --locked -q -- -D warnings
cargo build --workspace --locked -q
git diff --check
```
