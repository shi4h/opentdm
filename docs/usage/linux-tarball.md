# Linux 使用说明（tar.gz）

- 平台：x86_64 Linux，需 WebKitGTK 4.1、xdg-desktop-portal（目录选择与确认框）与 Secret Service（KWallet 的 ksecretd 或 gnome-keyring）。
- 解压后运行 `./OpenTDM-V2`。
- 数据目录：程序旁存在 `data-v2/` 时为便携模式；否则使用 `$XDG_DATA_HOME/opentdm-v2/data-v2`（缺省 `~/.local/share/opentdm-v2/data-v2`）。`OPENTDM_V2_DATA_DIR` 可显式指定，必须以 `data-v2` 结尾。
- 数据目录与下载目录须在 ext4、btrfs、xfs 或 ntfs3 上；tmpfs、NFS、SMB、FUSE 会被拒绝。
- HF 令牌保存在 Secret Service 中，磁盘仅存占位标记；服务不可用或被锁定时保存与读取失败，不会写入明文。
- 已知差异：Linux 上“打开所在位置”只打开目录；实例锁为建议性锁，保证弱于 Windows。
- 与 Windows 版及 V1 数据互不接管。
- 解压目录中的 `LICENSE` 是项目许可证。第三方组件清单和许可原文见 `THIRD-PARTY.md` 和 `licenses/`。
