# V2-35 内置播放与任务生命周期验收

2026-12-13，Linux x86_64，Rust 1.100.1，Node.js 24.23.0，mpv 0.42.0。A35 的短时回归和实际窗口检查通过。[开发票](../../tasks/rust-v2/35-playback-lifecycle.md) · [桌面协议](../../design/desktop-bridge-contract.md#v2-播放与续播)

## 实际窗口

在 Xwayland 上运行调试构建，使用独立 V2 数据根、下载目录和播放器配置。回环 HTTP 来源按范围提供 24 秒的 H.264/AAC MP4，共 3,869,645 字节。通过限制可下载范围、恢复传输和返回 HTTP 404 控制状态。下表的截图位于 `artifacts/rust-v2/35-linux/`。

| 操作 | 观测结果 | 窗口证据 |
| --- | --- | --- |
| 暂停和关闭内置播放器 | 暂停播放时位置保持在 467 毫秒，下载从 1,533,038 字节增至 2,500,450 字节。关闭播放后下载完成 | `video-paused.png`、`closed.png`、`after-close.png` |
| 暂停下载、退出、重启 | 下载暂停在 39.6%，已取得内容可继续播放。正常关窗后重启，仍有 1,533,038 字节，历史位置 4,887 毫秒。续播到 6,362 毫秒时下载仍暂停 | `paused.png`、`partial-history.png`、`partial-continue.png`、`partial-play.png` |
| 恢复下载和发布 | 在缺口处继续下载，任务完成后播放推进至 9,845 毫秒。最终文件与来源逐字节一致 | `partial-resume.png`、`partial-complete.png` |
| 来源断开、重试和补齐 | HTTP 404 后面板提示重试。等待期间保留 6,464 毫秒，重试后为 6,501 毫秒，收到更多字节后推进至 7,772 毫秒，发布后到 12,265 毫秒 | `failed.png`、`retry.png`、`published.png` |
| 已完成任务重启和删除 | 保存约 10.68 秒，重启从历史进入后播放到约 12.88 秒。取消删除后继续播放，确认后会话关闭，任务和历史清除，已发布文件与来源逐字节一致 | `continue.png`、`restarted.png`、`confirm.png`、`cancel.png`、`removed.png` |
| 外部播放器 | 使用独立配置启动 `/usr/bin/mpv`，音频输出置空。退出保存 10,292 毫秒，重启再选外部播放后回传 13,000 毫秒。无回传路径用 `/usr/bin/true` 模拟仅接收地址的进程，保留原 3,250 毫秒记录 | `mpv-continue.png`、`mpv-resumed.png` 和 Rust 测试 `media_history_survives_restart_and_rejects_deleted_file` |

第一次模拟下载失败时，WebView 在恢复跳转前报告了靠近开头的位置。修正后，加载、跳转、解码错误和提前结束期间保留最后有效位置，正常播完再清零。内置播放预读到暂停文件的缺口时等待会话切换或连接关闭，外部读取仍沿用原有超时。

## 实现选择与环境

V2 元数据升级到第 9 版，先备份已识别的旧版库。每个任务文件保存一条位置，历史列表显示最近 50 个文件。普通任务按来源及工作文件身份核对，BT 按来源、文件序号与路径核对。删除任务时清除对应记录。播放时约每秒保存，暂停、拖动结束、关闭和退出时也提交位置。退出时等待内置播放器最终回执最多 2 秒，窗口失去响应时使用最近记录。mpv 按程序名识别，依赖其终端时间字段。其他外部程序仅接收播放地址。

本机 WebKit 初次启动缺少 `autoaudiosink`，通过临时 `GST_PLUGIN_PATH` 加载 `gst-plugins-good` 后完成检查。Linux 内置播放依赖 GStreamer 输出和对应格式的解码插件。宿主可用 `gst-inspect-1.0` 探测音频输出组件，缺失时提示安装或选择外部播放。Windows 实机窗口由 V2-36 跟踪。真实网盘账号联调由 V2-31、V2-32 跟踪。

## 短时回归

应用层 24 项、引擎 2 项、桌面 1 项和前端 61 项通过。覆盖第 8 版升级、BT 多文件位置隔离、过期写入、关闭等待连接、播放器时间解析、媒体地址边界及位置回退。工作区构建和 Clippy 通过。HLS 真实转封装用例使用 `OPENTDM_HLS_FIXTURE` 指向 V2-34 的隔离媒体样本目录。

```sh
cargo build --workspace --locked -q
cargo clippy --workspace --all-targets --locked -q -- -D warnings
cargo test --locked -q --lib -p opentdm-app -p opentdm-engine -- media_ playback schema_ scheduling_cloud_48 hf_task_publishes ftp_task_with_login aes_segments_decrypt real_transport_stream_is_converted pause_save_failure selected_file_downloads pause_resume_and_stop
cargo test --locked -q -p opentdm-desktop -- close_confirmation playback
node --test --test-reporter=spec tests/*.test.mjs
git diff --check
```
