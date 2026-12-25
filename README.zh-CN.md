<div align="center">

<img src="src-tauri/icons/icon.png" alt="" width="88" />

# OpenTDM

使用 Rust 和 Tauri 2 构建的桌面下载管理器，支持 Windows、macOS 和 Linux。

[English](README.md) · **简体中文**

[![正式版](https://img.shields.io/github/v/release/shi4h/opentdm?label=Download)](https://github.com/shi4h/opentdm/releases/latest)
[![构建状态](https://github.com/shi4h/opentdm/actions/workflows/package.yml/badge.svg)](https://github.com/shi4h/opentdm/actions/workflows/package.yml)
[![许可证](https://img.shields.io/badge/license-MIT-blue)](LICENSE)

[下载](#下载) · [快速上手](#快速上手) · [从源码构建](#从源码构建) · [反馈问题](https://github.com/shi4h/opentdm/issues)

</div>

粘贴链接、批量添加任务，或从种子中选择需要的文件。OpenTDM 在本地保存进度，支持部分视频边下边播。桌面界面使用简体中文。

![OpenTDM 桌面任务列表与下载入口](docs/reports/rust-v2/28-linux/6f3817b/main.png)

## 下载

在 [OpenTDM 2.0.0 发布页](https://github.com/shi4h/opentdm/releases/tag/v2.0.0) 选择对应平台的安装包，每个包都附有同名的 `.sha256` 校验文件。

| 平台 | 下载 | 启动方式 |
| --- | --- | --- |
| [Windows 11 x64](docs/usage/windows-zip.md) | [便携 ZIP](https://github.com/shi4h/opentdm/releases/download/v2.0.0/OpenTDM-2.0.0-windows-x64.zip) | 解压到可写目录，运行 `OpenTDM-V2.exe`。需要 WebView2。 |
| [macOS 12 及以上 · Intel 与 Apple Silicon](docs/usage/macos-dmg.md) | [通用 DMG](https://github.com/shi4h/opentdm/releases/download/v2.0.0/OpenTDM-2.0.0-macos-universal.dmg) | 将应用拖入“应用程序”。当前使用临时签名，未经 Apple 公证，Gatekeeper 可能拦截。 |
| [Linux x86_64](docs/usage/linux-tarball.md) | [tar.gz](https://github.com/shi4h/opentdm/releases/download/v2.0.0/opentdm-v2-2.0.0-linux-x86_64.tar.gz) | 解压后运行 `./OpenTDM-V2`。需要 WebKitGTK 4.1、xdg-desktop-portal 和 Secret Service。 |

> [!IMPORTANT]
> **从 1.x 升级时请保留旧版和数据。** V2 使用独立的空任务库，不导入 V1 的任务、断点或凭据。未完成的下载请在 [1.0.0](https://github.com/shi4h/opentdm/releases/tag/v1.0.0) 中继续。Hugging Face 令牌需要在 V2 中重新配置。

## 快速上手

1. 点击 **新建下载**，粘贴单个网址、磁力链接，或一次粘贴最多 100 条普通链接，每行一条。也可以直接打开本地 `.torrent` 文件。
2. 选择已有的本地目录。Windows 支持 NTFS，macOS 支持 APFS，Linux 支持 ext4、btrfs、XFS 和 ntfs3。种子任务可按需勾选文件。
3. 点击 **开始下载**。可在任务列表中暂停或继续。下载地址变化时，程序会核对文件版本，判断能否沿用已有进度。

## 主要功能

- **直链下载** 支持 HTTP、HTTPS、FTP、HLS（`.m3u8`）及 Hugging Face 模型文件。可调整连接数，单独重试失败项。
- **BitTorrent** 支持磁力链接与种子文件，可选择文件并管理 Tracker。
- **网盘下载** 支持夸克、UC 和迅雷云盘的个人文件及分享目录，实际可用性取决于服务商和账号权限。阿里云盘登录需要在构建时配置获批的 `OPENTDM_ALIPAN_CLIENT_ID`。
- **边下边播** 可使用内置播放器或 mpv 播放支持的媒体，通过播放历史续播。
- **进度恢复** 使用 SQLite 记录已保存进度。备份时请同时保留 `data-v2` 和下载目录，单独备份数据库无法恢复文件内容。

## 从源码构建

克隆仓库后，在根目录执行对应平台的命令。[rust-toolchain.toml](rust-toolchain.toml) 和 [Cargo.lock](Cargo.lock) 分别锁定 Rust 工具链与依赖版本。

| 平台 | 构建环境 | 打包命令 |
| --- | --- | --- |
| Windows | PowerShell 7、MSVC x64、Windows SDK、Python 3.11+ | 先运行 `./scripts/rust-v2.ps1 setup`，再运行 `./scripts/rust-v2.ps1 package` |
| macOS | rustup、Xcode Command Line Tools、Python 3.9+ | 先运行 `rustup target add x86_64-apple-darwin aarch64-apple-darwin`，再运行 `bash scripts/package-macos.sh` |
| Linux | rustup、Python 3.9+、[Ubuntu 构建依赖](.github/workflows/package.yml) | `bash scripts/package-linux.sh` |

Windows 包输出到 `dist/rust-v2/`，macOS 和 Linux 包输出到 `target/package/`。仓库根目录为 V2 工作区，[V1/](V1/) 保留 Go 版本的只读参照。

[开发与调试](docs/usage/rust-v2-development.md) · [工程架构](docs/design/rust-v2-architecture.md) · [设计决策](docs/adr/) · [术语表](GLOSSARY.md)

## 开源许可与致谢

OpenTDM 自有代码采用 [MIT 许可证](LICENSE)。感谢 Naman Balaji 的 **tdm** 为 V1 下载引擎提供基础，也感谢[致谢名单](ACKNOWLEDGEMENTS.md)中的开源项目。第三方组件各自适用上游许可，详见[第三方声明](THIRD-PARTY-NOTICES.md)。
