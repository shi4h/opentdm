# V2-36 网盘下载与边下边播联合验收

2026-12-13，A36 进行中。Linux x86_64 通过 99 项 Rust 短测、62 项前端测试和实际窗口检查。Windows 11 x64 待实机复验。四家真实账号的联调进度由 V2-31、V2-32 跟踪。[开发票](../../tasks/rust-v2/36-cloud-media-acceptance.md) · [平台约定](../../adr/0010-windows-and-linux-platform-support.md)

## 同一候选版本

OpenTDM `2.0.0-dev`，基于 `0e7b6ed8c855f29dc806ca9f08c33ec4ef1c4a43` 加本轮工作区改动。`artifacts/rust-v2/36-source.zip` 收录 191 个工程文件及 `fixtures/` 下的 MP4 和 3 段 TS。解压后逐文件核对工程内容，`cargo metadata --locked --offline --no-deps --format-version 1` 和前端 62 项通过。源码包 SHA-256 为 `72e6cbcea0bb9690c39e1dc57c283650a1e12e3f48981154506eade2aea3c9c5`。

| 平台 | 环境与结果 |
| --- | --- |
| Linux x86_64 | CachyOS 7.3.8，Rust 1.100.1，Node.js 24.23.0，Tauri 调试构建，Xwayland，mpv 0.42.0。独立 btrfs 数据根、下载目录和播放器设置。通过临时 `GST_PLUGIN_PATH` 加载 `gst-plugins-good`，mpv 使用空音频输出。可执行文件 SHA-256 为 `3c5b2983bf16059cd8cb114f2d9b3a8a18ff2defb6fe20818f2a8582f2ca0489` |
| Windows 11 x64 | 当前执行环境只有 Linux。待 Windows 实机运行下方短测和 WebView2 窗口检查，记录系统、工具链、播放器版本及结果 |

## 四家网盘

本轮在 Linux 主窗口分别输入合成分享链接、切换个人网盘、打开管理账号面板。下载测试使用合成账号、受控适配器、回环 HTTP 和独立 SQLite。各家都选取个人和分享文件，另对每家执行 101 项递归分享测试。窗口截图及命令输出位于 `artifacts/rust-v2/36-linux/`。[受控用例](../../../crates/opentdm-app/src/tasks/tests/cloud.rs) · [账号入口](../../../artifacts/rust-v2/36-linux/accounts.png)

| 服务 | 受控短测 | 本轮分享与个人入口截图 | 真实账号 |
| --- | --- | --- | --- |
| 夸克 | 双入口、版本复核、换链、路径与空间拒绝、101 项跨批通过 | `quark.png`、`personal.png` | 前票已显示官方二维码，待持有人扫码联调 |
| UC | 双入口、直下与转存、换链、权限失败恢复、101 项跨批通过 | `uc.png`、`personal-uc.png` | 前票打开官方网页登录窗口，待授权联调 |
| 阿里云盘 | 双入口、直下与转存、换链、权限失败恢复、101 项跨批通过 | `aliyun.png`、`personal-aliyun.png` | 待配置 `OPENTDM_ALIPAN_CLIENT_ID`、`OPENTDM_ALIPAN_CLIENT_SECRET` 并扫码联调 |
| 迅雷云盘 | 双入口、直下与转存、换链、权限失败恢复、101 项跨批通过 | `xunlei.png`、`personal-xunlei.png` | 前票打开官方网页登录窗口，待授权联调 |

每家第 101 项与已有文件冲突。移开冲突文件再提交，100 项复用原回执，补交 1 项。两个批次各抽一项传输，暂停重启后核对同组 101 项及写入进度。恢复首项后逐字节比对，核对受控清理次数，删除分组后保留已发布文件。[夸克 A31](31-quark-groups.md) · [其余三家 A32](32-cloud-providers.md)

共享账号测试覆盖按服务与账号隔离、移除后清除登录和授权、原账号重登重新授权、清理失败重试、移动和替换对象转人工核对。加密测试使用测试密钥。四家生产接口的临时副本均保留待核对记录，用户到对应网盘手动清理。真实账号后续逐家核对个人与带码分享下载、签名更新、授权转存回执及待核对目录。[账号与清理 A30](30-cloud-account-cleanup.md) · [清理决策](../../adr/0011-cloud-sources-and-media-playback.md)

## 下载、调度和播放

- HTTP 同版本换签续传及版本冲突保留断点通过。HF 多区间共享刷新、FTP 前缀恢复、HLS 断线重试和真实 TS 转封装、BT 已选文件校验及暂停恢复通过。[来源 A29](29-source-renewal.md)
- 两主机各占 24 路，暂停后释放全部正文额度，重启保留 3,072 字节并按 40 路继续。新增断言核对模拟播放记录在重启、代次更新及发布后仍指向同一文件。限额退避、自动窗口调整、单槽播放抢占和缓冲后普通任务获得下一槽均通过。[调度 A33](33-source-scheduling.md) · [媒体读取 A34](34-media-serving.md)
- 实际窗口中，24 秒 H.264/AAC 文件下载到 39.6% 时内置起播。首次拖到缺口时 WebKit 提前报告跳转完成，状态栏误示播放中。修正后拖到 19.320 秒显示正在缓冲，放行数据后播放到 21.473 秒。最终文件 3,869,645 字节，与源逐字节一致。[等待数据](../../../artifacts/rust-v2/36-linux/waiting.png) · [完成发布](../../../artifacts/rust-v2/36-linux/published.png)
- 关窗保存 21.813 秒，重启从历史选 mpv，实测 22.250 秒。通过 mpv 测试接口回拖至 5 秒，正常退出保存 7.583 秒。再次启动从历史选内置播放，位置推进至 10.067 秒。三次关窗均返回退出码 0。[mpv 续播](../../../artifacts/rust-v2/36-linux/mpv-resumed.png) · [内置续播](../../../artifacts/rust-v2/36-linux/back-internal.png) · [生命周期 A35](35-playback-lifecycle.md)

## 复验命令

Linux 使用独立 `CARGO_TARGET_DIR`、`TMPDIR` 和 `CARGO_PROFILE_DEV_DEBUG=0`。`OPENTDM_HLS_FIXTURE` 指向解压后的 `fixtures` 绝对目录。`final-regression.log` 记录应用层 60 项和引擎 36 项，`final-desktop.log` 记录桌面 3 项，`frontend.log` 记录前端 62 项。构建、Clippy 和差异检查通过。

```sh
cargo build --workspace --locked --offline -q
cargo clippy --workspace --all-targets --locked --offline -- -D warnings
cargo test --locked --offline --lib -p opentdm-app -p opentdm-engine -- --test-threads=2 cloud renewal schema_ scheduling media_ http::tests:: hf_task_publishes ftp_task_with_login open_range_resumes_after_the_confirmed_prefix changed_source_refuses_resume same_host_sessions aes_segments_decrypt real_transport_stream_is_converted relative_segments_and_redirects selected_file_downloads pause_resume_and_stop session_upload_budget pause_save_failure deletion_waits_between_rename_and_commit shutdown_owns_source_work_and_lock restart_is_offline batch_retry_and_resume_share_single_task_source_rules three_task_scheduler application_connections idle_workers_split cancellation_waits_for_real_write
cargo test --locked --offline -p opentdm-desktop
node --test --test-reporter=spec 'tests/*.test.mjs'
git diff --check
```

Windows 11 x64 在本地 NTFS 新目录解压候选包，从工程根目录使用 PowerShell 设置隔离路径。首次构建先获取依赖，再运行上面的 Cargo 和 Node 命令。

```powershell
$runDir = Join-Path $env:TEMP ([guid]::NewGuid().ToString())
New-Item -ItemType Directory -Path $runDir | Out-Null
$env:OPENTDM_V2_DATA_DIR = Join-Path $runDir 'data-v2'
$env:OPENTDM_HLS_FIXTURE = (Resolve-Path .\fixtures).Path
cargo fetch --locked
```

通过 `cargo run --locked -p opentdm-desktop` 启动。使用新目录保存受控下载，检查四家分享和个人入口、账号管理、下载过程中拖到缺口、发布后继续播放、关闭重启、内置与 mpv 双向续播。记录 Windows 原生播放器选择器、WebView2 媒体解码和窗口结果。
