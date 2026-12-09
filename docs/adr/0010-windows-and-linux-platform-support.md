---
status: accepted
---

# V2 同时支持 Windows 11 x64 与 Linux x86_64

2026-12-09，用户推翻平台范围：V2 除 Windows 11 x64 外，同时支持其当前使用的 Linux 系统（CachyOS，x86_64，Wayland，KDE 钱包与 `secret-tool` 可用）。本决定部分取代 [ADR 0002](0002-v2-goals-and-first-release-scope.md) 的“首发 Windows 11 x64”与 [ADR 0007](0007-local-ntfs-download-targets.md) 的“仅本地 NTFS”范围；ADR 0006 的事务、单工作文件与检查点原则不变，文件对象的具体打开、同步、不覆盖发布和限定清理需要在 Linux 上提供等价实现。

## Consequences

- 现有文件层 `files/platform.rs` 直接使用 NT 原生 API，凭据层使用 DPAPI，工具链固定为 `x86_64-pc-windows-msvc`，均需拆出平台接口并补 Linux 实现；引擎层与 HTTP 逻辑保持平台无关。
- 两个平台共用同一份行为契约测试；各平台在本机实际验证，未在某平台运行的结论不得写成已通过。
- 本机项目目录位于 `ntfs3` 挂载，不能代表 Linux 原生文件系统的行为。

## 随后确认（Q14～Q20，均按建议）

- **目标文件系统**：Linux 首批验证 ext4、btrfs、xfs 与 NTFS（含 `ntfs3`），仅限本地盘，拒绝 NFS、SMB、FUSE 网络盘。以实际路径能力探测为准（`fsync`、`renameat2` 的 `RENAME_NOREPLACE`、`openat2` 的 `RESOLVE_NO_SYMLINKS`），不满足则明确报错，不降级。
- **文件层**：`files/platform.rs` 拆为 `platform/windows.rs` 与 `platform/unix.rs`，共用同一接口与行为契约测试；Unix 侧以 `openat`、`O_NOFOLLOW`、`O_EXCL`、`renameat2` 复刻“逐组件相对打开、不跟随链接”。
- **凭据**：Linux 用 Secret Service（D-Bus）；服务不可用时不写明文，仅会话内有效并明确提示。Windows 继续 DPAPI，两者实现同一 trait。
- **数据目录**：Windows 沿用程序旁 `data-v2/`；Linux 默认 `$XDG_DATA_HOME/opentdm-v2/`；可执行文件旁存在 `data-v2/` 时两端均按便携模式使用，不互相迁移。
- **交付**：Linux 首版交付便携 `tar.gz`，运行依赖 WebKitGTK 4.1 写入使用说明；AppImage、`.deb`、PKGBUILD 后置。
- **验证口径**：`rust-toolchain.toml` 去掉固定的 `windows-msvc` 主机三元组；Linux 在本机运行，Windows 由用户在 Windows 机器运行，验收报告分平台记录，未运行者不写通过。
- **推进顺序**：先做 Linux 编译与现有测试通过，再抽出来源 trait 与传输计划类型，再做吞吐基准与工作窃取，之后才进入 FTP。

## Linux 文件层语义（Q21～Q27，均按建议）

- **身份**：持久化“文件系统 UUID + inode + `btime`”，btrfs 另含子卷 ID；`st_dev` 仅用于本次运行内校验。Linux 使用独立的 `identity_key` 前缀，Windows 旧格式不变。
- **发布**：`renameat2(RENAME_NOREPLACE)`，改名后核验最终名字身份并对父目录 `fsync`；不采用 `/proc/self/fd` 的 `linkat`（会产生同一文件两个名字的崩溃中间态）。残余风险是同一用户在核验与改名之间篡改下载目录。
- **单一写入者**：`O_EXCL` 创建并持有 `flock(LOCK_EX|LOCK_NB)`。这是建议性锁，保证弱于 Windows 独占共享模式；跨进程互斥主要依赖数据目录实例锁。
- **符号链接**：用户选择目录时 `realpath` 一次并保存规范路径；此后以 `openat2(RESOLVE_NO_SYMLINKS|RESOLVE_NO_MAGICLINKS)` 逐级打开并核对每级 `(dev, inode)`。目录所在文件系统须在白名单（ext4、btrfs、xfs、ntfs3），tmpfs、NFS、SMB、FUSE（含 ntfs-3g）一律拒绝。
- **文件名**：Windows 与 NTFS 目标沿用 Windows 规则；Linux 原生文件系统只拒绝 `/`、NUL、`.`、`..` 与超过 255 字节的名字。
- **预分配与同步**：Linux 用 `fallocate` 提前暴露空间不足，仅 `EOPNOTSUPP` 时退回稀疏并在诊断中标注；创建、发布、删除之后对父目录 `fsync`。
- **测试**：共用契约（不覆盖、不跟随链接、身份不符拒绝、边界、未同步不发布、单一写入者）两平台同跑；平台专属另列。测试目录须在受支持文件系统上，`/tmp`（tmpfs）不可用。本机验证 btrfs 与 ntfs3，ext4、xfs 未验证。
- 探针实测（btrfs、ntfs3、tmpfs）：`O_EXCL`、`flock`、`fallocate`、`fsync`、`statx btime`、`RENAME_NOREPLACE`、`openat2` 均可用。
