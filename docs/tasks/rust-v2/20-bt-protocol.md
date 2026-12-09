# V2-20：BT 下载（`.torrent`、磁力与多文件选择）

状态：已完成（本地受控闭环与桌面界面已通，公网／DHT／tracker 未实测）。阶段：P9。前置：[V2-17](17-work-stealing-and-benchmark.md)。需求：[spec R23](../../specs/rust-v2.md)；验收：A27。

## 可演示结果

用户可在桌面窗口通过本地 `.torrent` 文件或磁力链接预览文件清单、勾选所需文件与保存目录，创建独占子目录 BT 任务，查看进度并执行开始／暂停／重试／做种开关／删除操作，重启后自动恢复为暂停并支持校验已有分片续传。

## 实施范围

- 引擎层新增 `opentdm_engine::bt`，基于 `librqbit` 9.1.0（`default-features = false`，禁用 `rust-tls` 以避免 `aws-lc-sys` 链接冲突，启用 `sha1-crypto-hash`），暴露预览、添加、选文件、暂停、继续、进度与移出会话窄接口。
- 应用层新增独立 `BtService` 及 SQLite schema v3 专属表（`bt_tasks`、`bt_files`、`bt_submissions`），不侵入 ADR 0006 的单工作文件账本；独占创建子目录不覆盖已有内容，完成后默认移出会话停止做种，两阶段删除仅清理登记文件并保留报告未登记文件。
- 桌面层新增 5 个独立 Tauri 命令（`bt_choose_torrent`、`bt_preview`、`bt_add`、`bt_list`、`bt_control`）、`bt:changed` 事件、退出前最多 10 秒暂停保存钩子及 Windows／Linux 原生 `.torrent` 文件选择器。
- 前端新增独立 BT 区块、新增对话框（磁力解析、选种子、文件勾选、目录选择）、桥接契约校验与按需轮询，不混入 `read_task_list` 的既有 `taskView` 校验。

## 通过条件

- 引擎层、应用层回环测试覆盖预览、多文件选择、幂等重试、已有目录拒绝、暂停／继续／停机暂停、重启后 `recover()` 加 `start()` 校验续传、删除保留未知文件（跨平台路径归一化）及前端契约与轮询测试。
- 实机窗口核对 BT 区块与对话框可用；如实记录未验证项（公网种子、DHT、多 tracker、与 HTTP 共享限速／额度）。

## 输出与边界

交付 BT 引擎、独立应用服务、桌面命令与前端界面，详细设计与限制见 [BT 设计文档](../../design/bt.md)。
