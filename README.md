<div align="center">

<img src="src-tauri/icons/icon.png" alt="" width="88" />

# OpenTDM

A desktop download manager for Windows, macOS and Linux, built with Rust and Tauri 2.

**English** · [简体中文](README.zh-CN.md)

[![Release](https://img.shields.io/github/v/release/shi4h/opentdm?label=Download)](https://github.com/shi4h/opentdm/releases/latest)
[![Build](https://github.com/shi4h/opentdm/actions/workflows/package.yml/badge.svg)](https://github.com/shi4h/opentdm/actions/workflows/package.yml)
[![License](https://img.shields.io/badge/license-MIT-blue)](LICENSE)

[Download](#download) · [Quick start](#quick-start) · [Build from source](#build-from-source) · [Report an issue](https://github.com/shi4h/opentdm/issues)

</div>

Paste a link, queue a batch or pick files from a torrent. OpenTDM saves progress locally and lets you start watching supported videos while they download. The desktop interface is in Simplified Chinese.

![OpenTDM desktop showing the task list and download controls](docs/reports/rust-v2/28-linux/6f3817b/main.png)

## Download

Choose a package from [OpenTDM 2.0.0](https://github.com/shi4h/opentdm/releases/tag/v2.0.0). Each archive has a matching `.sha256` file.

| Platform | Package | Getting started |
| --- | --- | --- |
| Windows 11 x64 | [Portable ZIP](https://github.com/shi4h/opentdm/releases/download/v2.0.0/OpenTDM-2.0.0-windows-x64.zip) | Extract to a writable folder and run `OpenTDM-V2.exe`. Requires WebView2. |
| macOS 12+ · Intel & Apple Silicon | [Universal DMG](https://github.com/shi4h/opentdm/releases/download/v2.0.0/OpenTDM-2.0.0-macos-universal.dmg) | Drag the app to Applications. The build is ad hoc signed and has no Apple notarization. Gatekeeper may block it. |
| Linux x86_64 | [tar.gz](https://github.com/shi4h/opentdm/releases/download/v2.0.0/opentdm-v2-2.0.0-linux-x86_64.tar.gz) | Extract and run `./OpenTDM-V2`. Requires WebKitGTK 4.1, xdg-desktop-portal and Secret Service. |

> [!IMPORTANT]
> **Upgrading from 1.x?** Version 2 starts with an empty library. Keep [1.0.0](https://github.com/shi4h/opentdm/releases/tag/v1.0.0) and its data to finish existing downloads. Tasks, partial files and credentials stay with V1. Enter your Hugging Face token again in V2.

## Quick start

1. Click **新建下载** (New download). Paste a URL, a magnet link or up to 100 ordinary links, one per line. You can also open a local `.torrent` file.
2. Choose an existing local folder on NTFS for Windows, APFS for macOS, or ext4, btrfs, XFS or ntfs3 for Linux. Select the files you want for a torrent.
3. Click **开始下载** (Start download). Pause and resume from the task list. If the source changes, OpenTDM checks whether it can reuse the saved progress.

## Features

- **Direct downloads** — HTTP, HTTPS, FTP, HLS (`.m3u8`) and Hugging Face model files. Adjust connections and retry failed items individually.
- **BitTorrent** — Open magnets and torrent files, select individual files and manage trackers.
- **Cloud drives** — Browse personal files and shared folders with Quark, UC and Xunlei. Access depends on the provider and your account. Alipan sign-in requires a build with an approved `OPENTDM_ALIPAN_CLIENT_ID`.
- **Media playback** — Watch supported media in the built-in player or use mpv. Resume from playback history.
- **Recovery** — SQLite tracks saved progress. Keep the download folder as well as `data-v2` when backing up. The database alone cannot restore file contents.

## Build from source

Clone the repository and run the commands for your platform from the repository root. The Rust toolchain and dependencies are pinned in [rust-toolchain.toml](rust-toolchain.toml) and [Cargo.lock](Cargo.lock).

| Platform | Prerequisites | Package command |
| --- | --- | --- |
| Windows | PowerShell 7, MSVC x64, Windows SDK, Python 3.11+ | Run `./scripts/rust-v2.ps1 setup`, then `./scripts/rust-v2.ps1 package` |
| macOS | rustup, Xcode Command Line Tools, Python 3.9+ | Run `rustup target add x86_64-apple-darwin aarch64-apple-darwin`, then `bash scripts/package-macos.sh` |
| Linux | rustup, Python 3.9+, [Ubuntu build dependencies](.github/workflows/package.yml) | `bash scripts/package-linux.sh` |

Windows packages go to `dist/rust-v2/`. macOS and Linux packages go to `target/package/`. The root workspace contains V2. [V1/](V1/) preserves the Go implementation for reference.

[Development guide](docs/usage/rust-v2-development.md) · [Architecture](docs/design/rust-v2-architecture.md) · [Design decisions](docs/adr/) · [Glossary](GLOSSARY.md) (in Chinese)

## License and credits

OpenTDM is distributed under the [MIT License](LICENSE). Thanks to Naman Balaji for **tdm**, the foundation of the V1 download engine, and to the projects listed in our [acknowledgements](ACKNOWLEDGEMENTS.md). Third-party components retain their own [licenses and notices](THIRD-PARTY-NOTICES.md).
