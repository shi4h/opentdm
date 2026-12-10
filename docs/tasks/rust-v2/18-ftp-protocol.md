# V2-18：FTP／FTPS 下载支持

状态：已完成（有限制，见阶段记录）。阶段：P9。前置：[V2-17](17-work-stealing-and-benchmark.md)。需求：[spec R21](../../specs/rust-v2.md)；验收：A25。

## 可演示结果

支持通过 `ftp://`、`ftpes://`、`ftps://`（含内联账号口令）下载文件，支持多区间 `REST+RETR` 续传与工作窃取，接入 FTP／FTPS 共享的独立会话池，凭据按任务加密保存并在日志与界面脱敏。

## 实施范围

- 在 `opentdm-engine` 新增 `ftp` 模块（基于 `suppaftp` + `native-tls`），实现 `RangedPlan` 与 `RangeStream`，复用 HTTP 的重试预算、工作窃取与 `RequestLimiter` 实现。V2-24 起使用独立实例管理 FTP 探测与传输。
- 账号口令从 URL 剥离，不写入 SQLite 的 `source_locator`；口令按任务单独保存（Windows 为 DPAPI 加密文件，Linux 为 Secret Service），删除任务时同步清除。
- 应用层以 `Origin` 枚举统一 HTTP 与 FTP 的探测、登记与恢复；前端通过链接输入框提示支持 `ftp://` 写法。

## 通过条件

- 本机 `libunftp` 服务端测试覆盖探测、16 区间并行重组、前缀续传、带账号端到端完成（任务视图不含口令）及删除任务清除保存口令。
- 如实记录未验证项与限制：FTPS 显式／隐式 TLS 握手缺自签服务端实测、暂停恢复由引擎层用例覆盖、仅支持被动模式、未对真实商用 FTP 服务端实测。

## 输出与边界

交付 FTP／FTPS 引擎与应用层接入及平台凭据隔离实现；主动模式与独立账号表单不在本期范围。
