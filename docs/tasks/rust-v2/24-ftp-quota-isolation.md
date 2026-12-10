# V2-24 FTP／FTPS 独立连接配额

状态为未开始。前置为 V2-22。对应 R07、R21 和 A10、A25。规格修订与实现同票交付。[配额方案](../../design/multi-protocol-closeout.md)

按 ADR 0009 明确 R21、A25、V2-18 中“共享”的范围。给 FTP/FTPS 探测、登录、REST/RETR、重连共用一个独立池，定义全局、单主机、控制预留与等待上限。任务的连接数设置仍决定单任务并发。说明配额单位与实际 FTP 套接字数的关系。

**通过条件**

在本地夹具上用小额度占满 FTP 后，HTTP/HF/HLS 仍可取得原池额度。反向占满 HTTP 时 FTP 可继续。多个 FTP 任务对同一主机的峰值满足上限，取消等待、认证失败和传输中断后额度归还，既有 FTP 续传及凭据删除测试通过。[ADR 0009](../../adr/0009-multi-protocol-scope-and-stability-gates.md) · [V2-18](18-ftp-protocol.md)
