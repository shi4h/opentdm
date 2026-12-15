# V2-26 BT Tracker 管理与默认 uTP

状态为已完成（Windows x64 与 Linux x86_64 双平台通过 `9877c40`）。前置为 V2-22。对应 R13、R23，补充 A17、A27。[Tracker 与 uTP 方案](../../design/multi-protocol-closeout.md)

接入任务级 Tracker 列表、增删、保存与恢复，补齐桌面命令、主窗口权限、前端契约和脱敏显示。对 `.torrent` 与磁力分别验证生效列表。生产监听使用 TCP 和 uTP，核对 DHT 默认设置及私有种子行为。实施时将实际交付行为同步进 R23 与验收映射。

**通过条件**

使用两个本地 Tracker 和合成 passkey，验证新增、暂停编辑、移除、重启后实际 announce 的目标。核对日志、错误和页面只出现脱敏值。在仅允许 uTP 的回环对端完成小文件互传并核对内容，再检查 TCP 仍可连接。实际窗口走一次编辑及保存流程。

暂停和失败任务均可编辑 Tracker，保存后下次启动生效。`.torrent` 和磁力的预览按解析顺序过滤无效地址并去重，遇到第 129 个有效地址时提示用户只保存前 128 个。提示只包含限额信息。schema 5 保存加密列表，Linux 由 Secret Service 保护数据空间密钥，Windows 使用 DPAPI。移除旧地址后以原始 info 字节重建种子信封。默认同时监听 TCP 和 uTP，UDP 监听失败时库保留 TCP。私有种子使用库的私有发现规则及首个 Tracker。旧库按需读取原种子，编辑后使用清理过的信封。[候选验收报告](../../reports/rust-v2/28-platform-closeout.md)
