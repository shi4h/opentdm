# 既有 Go V1 启动定位标记

此文件用于保持本机原有 `build/bin/OpenTDM.exe` 的数据根定位。源码目录重排后，现用 Go 程序仍使用原根目录的 `data/`，避免改变已有下载路径和凭据绑定。

完整 Go V1 规格保存在 [V1 原始规格](../../V1/docs/specs/desktop-v0.md)。Rust V2 的设计入口是 [方案审查与决策记录](../plans/design-review.md)，本文件不定义 V2 的行为或数据位置。
