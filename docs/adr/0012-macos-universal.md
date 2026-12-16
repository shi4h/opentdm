---
status: accepted
---

# macOS 使用一个 Universal DMG 支持 Intel 和 Apple Silicon

2026-12-16，用户明确要求三端打包并支持 Intel Mac。macOS 构建目标从 12 起，分别编译 x86_64 和 arm64，以 lipo 合并、验证两种架构后签名，输出一个 DMG 和 SHA-256 文件。[此前平台范围](0010-windows-and-linux-platform-support.md)

macOS 默认将 V2 元数据放在用户的 Application Support 下，便于替换签名应用包。系统钥匙串保护凭据，开发和回归使用独立目录。[macOS 使用说明](../usage/macos-dmg.md)

下载目录限定为本地 APFS。按目录句柄逐组件打开并拒绝符号链接，用卷 UUID、inode 和创建时间核对对象身份。工作文件通过独占创建和建议性锁限制写入者。发布使用 Darwin 的 RENAME_EXCL，复核改名后的身份并同步父目录。[存储协议](0006-transactional-metadata-and-single-work-file.md)
