# V2-14：双平台文件层与行为契约

状态：已完成。阶段：P7。前置：[V2-13](13-linux-toolchain.md)。需求：[spec R17](../../specs/rust-v2.md)；验收：A21。

## 可演示结果

`opentdm-app` 文件层拆分为 `files/platform/windows.rs` 与 `files/platform/unix.rs`，在 Windows NTFS 与 Linux 受支持本地文件系统上共用同一份不覆盖发布、不跟随链接、身份核对与清理契约测试。

## 实施范围

- 将原 `files/platform.rs` 拆分为 `platform/windows.rs` 与 `platform/unix.rs`，移除 `lib.rs` 与 `metadata` 对 `cfg(windows)` 的限制。
- Unix 侧以 `openat2(RESOLVE_NO_SYMLINKS|RESOLVE_NO_MAGICLINKS)`、`O_EXCL`、`flock`、`fallocate`、`statx btime` 与 `renameat2(RENAME_NOREPLACE)` 实现同等级安全语义。
- Unix 数据根与目标目录校验文件系统白名单（ext4、btrfs、xfs、ntfs3），拒绝 tmpfs、NFS、SMB、CIFS、FUSE、9p。
- 按平台明确锁语义差异（Linux `flock` 为建议性锁，允许改名）与文件名校验规则。

## 通过条件

- 两平台均通过 `cargo check --workspace` 与共用文件行为契约测试（Linux 需将 `TMPDIR` 指向非 tmpfs 本地盘）。
- 未在某文件系统或平台实际运行的项目如实标明限制（Linux 侧实测 btrfs／ntfs3／tmpfs，ext4／xfs 未实测）。

## 输出与边界

交付双平台文件封装与共用契约测试；凭据保护与 Linux 打包由 V2-15 完成。
