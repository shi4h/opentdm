# V2-29 来源身份与换链

2026-12-13，Linux x86_64，Rust 1.100.1，Node.js 24.23.0。使用回环 HTTP 服务、合成内容、隔离的 V2 数据根和下载目录。[任务与通过条件](../../tasks/rust-v2/29-source-renewal.md) · [HTTP 换链契约](../../design/http-transfer.md#手动换链与共享刷新)

## 短测

```sh
cargo build --workspace --locked -q
cargo clippy --workspace --all-targets --locked -q -- -D warnings
cargo test --locked -p opentdm-app -p opentdm-engine --lib -q -- renewal http::tests:: open_range_resumes_after_the_confirmed_prefix changed_source_refuses_resume restart_is_offline batch_retry_and_resume_share_single_task_source_rules failed_transfer_retry_keeps_id_and_hands_off_finalization
node --test 'tests/*.test.mjs'
git diff --check
```

工作区构建和 Clippy 通过。Rust 应用层 8 项、引擎 29 项及前端 51 项通过。

- 先真实写入、暂停，再轮换签名。验证新增进度、旧代次失效、提交回执重放、关闭重开后的断点和最终文件逐字节一致。
- 同大小异版本、业务参数变化及大小变化保留原地址、代次与断点。模拟服务端复用强 ETag 并更换内容，区间末尾抽样发现差异并拒绝续传。重下时重建零前缀区间，最终文件与替换内容逐字节一致。校验在途时暂停或删除会取消换链，删除回执仍有效。[应用层短测](../../../crates/opentdm-app/src/tasks/tests/renewal.rs)
- HF 两区间同时过期共享一次固定身份复核，覆盖取消、预算上限、重开固定来源后读取后缀以及诊断脱敏。FTP 从已确认前缀恢复。[HF 回环测试](../../../crates/opentdm-engine/src/http/tests/hf.rs) · [FTP 回环测试](../../../crates/opentdm-engine/src/ftp/server_tests.rs)

## 桌面窗口

在隔离 Xwayland 显示中运行 Tauri 调试程序。新建 `check.bin`，回环服务对探测返回 206，对旧签名正文返回 403。点击失败任务的“更换下载地址”，先换入 65,535 字节的候选地址，窗口直接提示另建任务。改用 65,536 字节且 ETag 已变化的地址，窗口提供另建任务、稍后处理、校验并继续和默认未选的放弃断点选项。勾选后点击“确认重下”，任务显示已完成。读取最终文件，65,536 字节均为预期值 `0x02`。

本地截图在 `artifacts/rust-v2/29-linux/`，依次为 `size.png`、`conflict.png`、`confirm.png`、`finished.png`。本票覆盖普通 HTTP 手动换链和 HF 使用的共享刷新机制。网盘接入由 V2-31～32 验证，双平台联合验收见 V2-36。下一票为账号、转存授权和清理责任。[V2-30](../../tasks/rust-v2/30-cloud-account-cleanup.md)
