# 项目致谢

感谢以下项目的作者和贡献者。各组件的授权和发行包中的许可文件位置见 [第三方声明](THIRD-PARTY-NOTICES.md)。

## 早期版本

OpenTDM V1 的 HTTP 分块引擎基于 Naman Balaji 的 tdm 和本地断流修复适配。V2 使用 Rust 重建下载核心，并沿用 V1 前端的独立副本。[tdm 基础版本](https://github.com/NamanBalaji/tdm/tree/2ca4507b0c5f6a96016e631902c0b8f563a07b85) · [V1 引擎来源](V1/docs/design/http-engine.md) · [V2 前端复用决定](docs/adr/0003-tauri-desktop-and-reused-frontend.md)

## 技术调研

- GeZi-downloader（Yi Yuan）帮助我们了解四家网盘的分享取链、临时转存、续传和播放流程。调研涉及早期提交 `b6ff5f3` 和 v2.4.5 的 `3fbdc86`。上游采用 GNU AGPL，相关源文件注明第 3 版或后续版本。[调研记录](docs/reference/gezi-cloud-drives.md) · [上游许可证](https://github.com/huaotem-bot/GeZi-downloader/blob/3fbdc862637c6de8da2e3d5fd22b66d237721ec8/LICENSE)
- 阿里云盘 iOS SDK 提供了公开客户端扫码授权和 PKCE 流程的交叉核对依据。[授权调研](docs/reference/alipan-consumer-authorization.md) · [上游项目](https://github.com/alibaba/aliyunpan-ios-sdk)
- Gopeed 为 HTTP 分片、并发调度和写入策略的性能对比提供了参照。[对比版本](https://github.com/GopeedLab/gopeed/tree/7b48514fb3a9c1bb2fd16b0a9c751f6919716c34)

## V2 使用的开源组件

- 桌面窗口与前端桥接使用 [Tauri](https://github.com/tauri-apps/tauri)。
- 异步运行时、HTTP 和 FTP 传输使用 [Tokio](https://github.com/tokio-rs/tokio)、[reqwest](https://github.com/seanmonstar/reqwest) 和 [suppaftp](https://crates.io/crates/suppaftp)。
- BitTorrent 下载使用 [rqbit](https://github.com/ikatson/rqbit)。HLS 播放列表解析和转封装使用 [m3u8-rs](https://github.com/rutgersc/m3u8-rs) 和 [hls-transmux](https://github.com/Logosww/hls-transmux)。
- 任务元数据通过 [rusqlite](https://github.com/rusqlite/rusqlite) 写入 [SQLite](https://sqlite.org/)。
