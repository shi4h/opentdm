# V2-22 固定审查修复版的提交与证据

状态为已完成。前置为 V2-18～20。覆盖 R03、R04、R10、R14、R21～23，关联 A03、A05、A14、A18、A25～27。

以 `5a8e172` 为起点，将上轮 12 项修复、schema 4 升级 SQL、BT 文件归属和句柄存储模块、回归测试与说明纳入可复现的修复提交。检查未跟踪文件与 `Cargo.lock`，将本轮后续规划与修复的提交范围写清楚。

**通过条件**

从该提交的独立工作目录使用锁定依赖构建成功。在支持的 Linux 本地文件系统指定临时 `TMPDIR` 和隔离的 `OPENTDM_V2_DATA_DIR`，核对 schema 3→4、BT 文件替换拒绝、删除重试和 HLS 转换。记录提交 SHA、测试命令与结果。上一轮工作区已有 Rust 172 项通过、4 项忽略，Node 46 项通过及窗口检查记录，可按差异复用。[BT 升级说明](../../design/bt.md) · [HLS 修订说明](19-hls-vod-and-transmux.md)

2026-12-10 从 `479a65974f09982aaae16fd590fffecc5f3c9d54` 单独检出，在 Linux x86_64、本地 btrfs 临时目录和独立数据根运行 `cargo test --workspace --locked --offline -- --test-threads=1`。启用 `OPENTDM_HLS_FIXTURE` 后，应用 119 项、桌面 2 项、引擎 51 项通过，3 个进程辅助入口及 1 个吞吐基准默认忽略。`node --test tests/*.test.mjs` 通过 46 项，`cargo build --bin OpenTDM-V2 --locked --offline` 构建成功。后续规划单列于 `eb32763`。
