# 多协议收尾实施方案

2026-12-10 拟定。适用于 V2-24～26。已接受的产品范围取自 [ADR 0009 的 Q8～Q13](../adr/0009-multi-protocol-scope-and-stability-gates.md)。下面的配额分配方式、默认值和设置生效时机为本轮实施建议。

## FTP 与 HTTP 各自持有额度

R21、A25 和 V2-18 的“共享连接配额”与 ADR 0009 的“FTP 与 BT 各自独立配额”存在歧义。建议采用已接受的 ADR：所有 FTP/FTPS 任务共享一个 FTP 额度池。HTTP/HF/HLS 继续使用 HTTP 池。先在 V2-24 同步规格和票据，再把 FTP 探测及传输都接到同一个 FTP 池实例。当前 `Origin::plan` 对 FTP 传入 `engine.limiter()`，而 FTP 探测单独建立控制连接。[R21 与 A25](../specs/rust-v2.md) · [应用层来源准备](../../crates/opentdm-app/src/tasks/prepare.rs)

配额单位建议取一次 FTP 会话，覆盖控制连接及该会话的数据连接。一条并行区间独占一份额度，直至连接关闭。准备、重试与取消分别验证额度的取得和归还。可复用现有限流器的有界等待、每主机限制和控制请求预留机制。协议间隔离通过分别耗尽两个池的短测确认。[FTP 传输](../../crates/opentdm-engine/src/ftp/stream.rs) · [限流器](../../crates/opentdm-engine/src/http/limit.rs)

## BT peer 与上传带宽

`librqbit 9.1.0` 的 `SessionOptions::peer_limit` 是每个种子的默认 peer 上限。建议由 `BtService` 持有全局 peer 预算，每次加入会话前预留一份有上限的名额，并把预留数传给 `AddTorrentOptions::peer_limit`。下载和做种均占用名额。启动失败、暂停、停种、删除或停机完成时归还。实现时将磁力元数据发现阶段纳入连接边界核对，记录候选 peer 数、活跃连接数和任务数的区别。

上传按每秒字节数在 BT 会话层设置 `ratelimits`，覆盖下载中的上传和完成后做种。首轮以明确的内部默认值实现，票据记录具体数值、依据和生效时机。测试注入小预算以覆盖两个任务争用、释放和带宽限制。HTTP 请求额度继续承担 HTTP 类请求的控制职责。[BT 会话入口](../../crates/opentdm-engine/src/bt/mod.rs) · [BT 生命周期](../../crates/opentdm-app/src/bt/service.rs)

## Tracker 管理与 uTP

建议在任务级支持查看脱敏列表、添加和移除 Tracker。在新增和暂停状态编辑，运行中可暂停后修改。登记、重启和恢复使用同一份有效列表。先核对锁定库对 `.torrent` 与磁力的处理，特别是自定义列表与原始 announce 地址的合并行为。移除操作应让该地址在下一次启动时真正停止收到 announce。私有种子遵循其 Tracker 和发现限制。

展示使用本地条目标识和脱敏地址。编辑过程中输入的完整地址仅交给后端，错误、列表、日志和删除回执只提供必要信息。含 passkey 的新增持久数据沿用平台凭据保护，修改或删除任务时处理相应清理责任。涉及 schema 变更时走 V2 自身的一致备份与升级流程。[BT 设计](bt.md) · [数据隔离 ADR](../adr/0004-separate-v2-data-without-v1-import.md)

将生产会话的 `ListenerOptions` 显式设为 `TcpAndUtp`，保留 DHT 默认启用及私有种子例外。用受控 UDP 对端验证 uTP 握手及小文件传输，并验证 TCP 路径。记录 UDP 监听不可用时实际启用的传输方式。[V2-26](../tasks/rust-v2/26-bt-trackers-and-utp.md)
