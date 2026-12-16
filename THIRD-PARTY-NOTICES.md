# 第三方许可声明

OpenTDM 自有代码以 MIT 许可发布。第三方代码、库和资源的版权归各自权利人所有，适用各自的许可条款。[项目许可证](LICENSE) · [项目致谢](ACKNOWLEDGEMENTS.md)

## 源码与历史版本

根目录的 MIT 许可证保留 Naman Balaji（2024）和 shi4h（2026）的版权声明。仓库中的 Go V1 包含经适配的 tdm 引擎。V1 的第三方组件、原始版权和许可全文随基线保留。[V1 许可声明](V1/THIRD-PARTY-NOTICES.md)

V2 的依赖版本由 Cargo.lock 锁定。打包脚本根据桌面应用的目标平台收集普通依赖和构建依赖，macOS 合并 Intel 与 Apple Silicon 两套清单。[锁定版本](Cargo.lock) · [收集脚本](scripts/release_notices.py)

## 在发行包中查阅许可

Windows ZIP 和 Linux tar.gz 解压后，在程序旁查看下列文件。macOS 在 Finder 中对应用选择“显示包内容”，打开 `Contents/Resources/`。

| 文件 | 内容 |
| --- | --- |
| `LICENSE` | 项目 MIT 许可和版权声明 |
| `THIRD-PARTY.md` | 组件名称、版本、许可标识及对应版本源码下载链接 |
| `licenses/<名称>-<版本>/` | 组件的许可、版权、NOTICE 和例外条款等文件 |
| `licenses/Rust/` | Rust 标准库版权声明 |
| `licenses/WebView2-SDK/` | Windows 版使用的 WebView2 SDK 加载器许可与声明 |

例如，rqbit 使用 Apache-2.0，selectors 使用 MPL-2.0。可在发行包的 `THIRD-PARTY.md` 中按组件名查找对应版本的源码。SQLite 随 libsqlite3-sys 编译。[SQLite 版权说明](https://sqlite.org/copyright.html)

## 维护与再分发

分发时保留适用的版权、许可和 NOTICE，并按组件条款提供相应源码或获取方式。直接引入源码、图标或字体时，在此记录上游版本、使用范围、修改情况及授权文件位置。升级依赖时核对许可变更，检查各目标清单和随包原文。

部分 crate 的发布归档省略了上游工作区的许可文件。打包脚本从仓库补齐这些文本，缺少可用文本时会中止打包。[补充许可目录](docs/reference/release-licenses/)

- commoncrypto 和 commoncrypto-sys 共用上游 v0.2.0 的 MIT 许可。[原文](https://github.com/malept/rust-commoncrypto/blob/v0.2.0/LICENSE)
- dlopen2 和 dlopen2_derive 共用上游提交 `cc80e4a` 的 MIT 许可。[原文](https://github.com/OpenByteDev/dlopen2/blob/cc80e4a0a90d499b677fdf7743699b4b3a43a989/LICENSE)
- objc2 工作区相关组件选用 MIT。随包保留工作区的授权说明和早期版本中的 MIT 全文及版权声明。[工作区说明](https://github.com/madsmtm/objc2/blob/d7d2fa23ceaa5e6096c923b081040e5d81b3b9df/LICENSE.md) · [历史许可原文](https://github.com/madsmtm/objc2/blob/objc2-0.5.2/LICENSE.txt)
