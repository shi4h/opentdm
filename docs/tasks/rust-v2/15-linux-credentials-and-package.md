# V2-15：Linux 凭据、数据目录与便携包

状态：已完成。阶段：P7。前置：[V2-14](14-platform-file-layer.md)。需求：[spec R18](../../specs/rust-v2.md)；验收：A22。

## 可演示结果

Linux 端接入 Secret Service 凭据保护与 XDG／便携数据目录规则，提供可复现的 `scripts/package-linux.sh` 便携 `tar.gz` 构建脚本与使用说明。

## 实施范围

- Linux 凭据通过 `keyring` 接入 Secret Service，磁盘仅存占位标记，服务不可用时报错且不落明文，清除同步移除钥匙串条目；Windows 继续沿用 DPAPI。
- 数据目录按 ADR 0010 统一：程序旁存在 `data-v2` 时为便携模式，否则 Linux 默认 `$XDG_DATA_HOME/opentdm-v2/data-v2`，Windows 默认程序旁 `data-v2`。
- 新增 `scripts/package-linux.sh` 与 `docs/usage/linux-tarball.md`，记录 WebKitGTK 4.1 依赖、便携包结构与校验摘要。

## 通过条件

- Linux 上 HF 凭据测试在 Secret Service 可用环境下通过；发布二进制在隔离数据目录启动无报错。
- 如实记录限制：仅验证 KDE ksecretd、未验证 gnome-keyring，tar.gz 暂无第三方许可证汇总清单。

## 输出与边界

交付 Linux 凭据适配、数据目录规则、便携包构建脚本与使用文档；AppImage／`.deb`／PKGBUILD 不在本期范围。
