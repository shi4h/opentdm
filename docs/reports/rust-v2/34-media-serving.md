# V2-34 本机媒体读取与外部播放验收

2026-12-13，Linux x86_64，Rust 1.100.1，Node.js 24.23.0。A34 受控来源和 mpv 窗口验证通过。[开发票](../../tasks/rust-v2/34-media-serving.md) · [设计决策](../../adr/0011-cloud-sources-and-media-playback.md)

## 实际播放

在独立数据根中预置 `/usr/bin/mpv`，通过设置和任务播放弹窗核对程序路径。用桌面新增入口下载 24 秒、3,869,645 字节的 H.264/AAC 文件，回环来源在 12.5% 处暂缓后续数据。点击外部播放后 mpv 显示画面，读取播放位置为 1.54 秒。通过 mpv 测试接口精确跳至第 20 秒，观察到播放器进入等待，来源收到目标区间请求。放行数据后播放推进至 21.29 秒，最终文件逐字节一致。关闭 mpv 前本机地址响应 200，关闭后连接被拒绝。

截图保存在 `artifacts/rust-v2/34-linux/`，`settings.png` 和 `player.png` 记录配置与启动入口，`started.png`、`waiting.png` 和 `seek.png` 记录起播、等待与恢复。测试播放器使用独立进程和空音频输出，核对了 AAC 解码信息。Windows 窗口及系统文件选择器待实机检查，真实网盘账号联调由 V2-31 和 V2-32 跟踪。

## 读取与调度

- HTTP(S)、HF、网盘、FTP 和 HLS 点播共用单工作文件。每次读取最多 64 KiB，由写入线程根据已确认的连续范围裁剪。暂停和失败时仅提供保存在账本中的内容。发布时核对同一来源、文件对象和相邻代次后接续最终文件。单连接测试覆盖后缀请求、预分配空洞、暂停缺口、旧代次拒绝、跨发布读取和关闭回收。
- HF、网盘、FTP 使用合成 PCM 音频核对已发布内容。HLS 逐字节比对 AES 解密结果及三个实际 TS 视频分段。BT 仅开放选中的文件，运行时通过 librqbit 的已校验流读取，脱离引擎后从已登记文件复核整个分片的 SHA-1。测试覆盖运行中读取、未选文件、空文件、跨分片读取及内容被改写。
- 播放器的起播、索引和拖动请求决定优先位置。前方 512 KiB 内出现缺口时临时提高请求权重，可恢复来源最多让出一个任务内槽位给目标区间。区间内部按已确认前缀依次补齐。缓冲充足或结束请求后恢复用户设置，测试验证普通任务取得下一空位，关闭播放后原低优先级下载继续完成。
- 桌面当前维护一个播放会话。监听 `127.0.0.1` 的随机端口，每次生成独立路径，校验 Host、任务代次及文件身份。仅接受 HEAD 和 GET，支持单段 Range，每个会话最多 8 个连接。活动下载每次缺口最多等待 15 秒，响应前超时返回 503，响应中超时则断开供播放器重试。应用日志及前端回执省略地址。会话跟随启动的播放器进程，适用于直接接收 URL 并保持运行的程序。
- V2 数据库第 8 版只新增外部播放器程序路径。升级测试覆盖第 7 版调度偏好及程序路径在重开后读回。内置播放器、历史和续播由 V2-35 跟踪。

## 短时回归

应用层 27 项、引擎 9 项、前端 58 项通过。工作区构建、Clippy 及差异检查通过。运行时将 `OPENTDM_HLS_FIXTURE` 指向包含 `seg0.ts`、`seg1.ts`、`seg2.ts` 的临时目录。

```sh
cargo test --locked -q -p opentdm-app -p opentdm-engine --lib -- media_ scheduling schema_ hf_task_publishes ftp_task_with_login aes_segments_decrypt real_transport_stream_is_converted three_task_scheduler pause_save_failure application_connections idle_workers_split cancellation_waits_for_real_write quotas_reserve quota_waiters retry_after selected_file_downloads pause_resume_and_stop relative_segments_and_redirects
node --test --test-reporter=spec tests/*.test.mjs
cargo build --workspace --locked -q
cargo clippy --workspace --all-targets --locked -q -- -D warnings
git diff --check
```
