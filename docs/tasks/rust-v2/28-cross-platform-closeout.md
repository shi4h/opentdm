# V2-28 同一候选提交的双平台短测与交付

状态为已完成。2026-12-13，Windows x64 和 Linux x86_64 均已通过 `9877c40` 验收。前置为 V2-23～27。对应 R15～18、R21～23，关联 A19～22、A25～27。[平台约定](../../adr/0010-windows-and-linux-platform-support.md)

V2-22 固定后即可先在 Windows x64 核对 schema 4、NTFS 文件句柄、BT 暂停／删除／退出、FTP 凭据清理及 HLS 临时文件发布。最终记录以纳入所有收尾票的同一 SHA 为准。使用独立的 `data-v2`、临时下载目录、本地对端和合成凭据。

**通过条件**

- Windows x64 和 Linux x86_64 分别构建并运行 `cargo test --workspace --locked`、`cargo clippy --workspace --all-targets --locked -- -D warnings`，记录各平台结果及忽略项。对相同前端输入记录 `node --test tests/*.test.mjs` 结果。
- 两平台按既有脚本构建 Windows ZIP 与 Linux tar.gz，记录产物 SHA-256。分别解压到隔离位置，启动实际窗口，用小种子检查 Tracker 编辑、完成回执和删除流程，核对停止做种及正常退出。
- 在 `docs/reports/rust-v2/` 归档提交、环境、命令、包校验值、窗口结果和已知限制。FTPS 握手及公网互操作按已有证据分别记录。发现平台特有失败则在对应票内修复，更新候选 SHA 与受影响的验证证据。

报告记录双平台候选包校验值、后续新版界面 `6f3817b` 的 Linux 复验和初始校验暂停时的进度偏差。[候选验收报告](../../reports/rust-v2/28-platform-closeout.md)
