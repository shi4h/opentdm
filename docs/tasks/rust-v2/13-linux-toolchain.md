# V2-13：Linux 工具链与跨平台可编译性

状态：已完成（范围限于工具链与可编译性）。阶段：P7。前置：[V2-12](12-package-and-acceptance.md)。需求：[spec R16](../../specs/rust-v2.md)；验收：A20。

## 可演示结果

在 Linux x86_64 环境下使用去除了固定主机三元组的 `rust-toolchain.toml` 编译根 workspace，平台无关测试通过，并将 `src-tauri` 原生能力拆分为 Windows 与 Linux 双实现。

## 实施范围

- 将 `rust-toolchain.toml` 从固定 `x86_64-pc-windows-msvc` 改为仅锁定工具链通道。
- 将 `src-tauri` 的原生能力拆分为 `native/windows.rs` 与 `native/linux.rs`（Linux 经 xdg-desktop-portal、`arboard`、`xdg-open` 与 XDG 目录实现），并将 `windows` crate 迁入 `cfg(windows)` 依赖。
- 补充由 `icon.svg` 生成的 `src-tauri/icons/icon.png`。
- 明确跨平台差异与下一票（V2-14）待解的文件层 `cfg(windows)` 边界。

## 通过条件

- Linux 上 `opentdm-engine` 编译且平台无关测试通过。
- `src-tauri` 原生能力完成双平台拆分，不破坏 Windows 既有实现。
- 如实记录 Linux 与 Windows 的已知行为差异（如 Linux 打开目录不选中单文件）及尚未完成实机对话框验证的限制。

## 输出与边界

交付跨平台工具链配置与桌面原生层拆分，详细阶段记录见 [ticket 总表](../../plans/rust-v2-tickets.md)。完整文件层与 Linux 凭据由 V2-14、V2-15 承接。
