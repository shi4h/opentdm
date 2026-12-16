# OpenTDM V2 · macOS

同一个 Universal DMG 包含 Intel x86_64 和 Apple Silicon arm64 两种原生程序。构建的最低系统版本为 macOS 12。

1. 将 DMG 和同名的 .sha256 放在同一目录，运行 `shasum -a 256 -c OpenTDM-*-macos-universal.dmg.sha256` 核对下载内容。
2. 打开 DMG，把 OpenTDM V2.app 拖进 Applications，在应用程序中启动。当前构建使用本地临时签名，尚未经过 Apple 公证。通过网络获取的副本可能被 Gatekeeper 拦截。
3. 选择本地 APFS 下载目录，按系统提示授权访问。关闭主窗口或按 ⌘Q 时，应用会保存任务进度。

应用将任务库放在 `~/Library/Application Support/opentdm-v2/data-v2/`。开发运行可设置 `OPENTDM_V2_DATA_DIR`，使用以 `data-v2` 结尾的本地绝对路径。凭据由登录钥匙串保护，下载文件与任务库分开存放。

在 Finder 中右键点击应用，选择“显示包内容”，进入 `Contents/Resources/`。项目许可证见 `LICENSE`，两种架构的依赖清单和许可原文见 `THIRD-PARTY.md` 和 `licenses/`。
