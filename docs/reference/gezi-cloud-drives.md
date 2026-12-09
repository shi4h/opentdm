# GeZi 四网盘下载调研

2026-12-04 核对上游提交 `b6ff5f3`。以下记录来自静态阅读，未使用真实网盘账号验证分享、下载或限流。上游按 AGPL-3.0 发布。[项目说明](https://github.com/huaotem-bot/GeZi-downloader/blob/b6ff5f3bb0b08cdce0ba9d0414713ab609b69149/README.md) · [许可证](https://github.com/huaotem-bot/GeZi-downloader/blob/b6ff5f3bb0b08cdce0ba9d0414713ab609b69149/LICENSE)

## 分享链接与取链

GeZi 从分享文本识别网盘、分享标识和提取码。适配器分别负责列目录和为所选文件取链。能识别链接、能列目录和能下载应分别验收，后两项还取决于分享权限与账号状态。[链接解析](https://github.com/huaotem-bot/GeZi-downloader/blob/b6ff5f3bb0b08cdce0ba9d0414713ab609b69149/src/GeZi.Providers/Shared/PanUrlParser.cs) · [网盘接口](https://github.com/huaotem-bot/GeZi-downloader/blob/b6ff5f3bb0b08cdce0ba9d0414713ab609b69149/src/GeZi.Core/Api/PanProvider.cs)

| 网盘 | 上游分享文件的实际取链路径 | 登录条件与边界 |
| --- | --- | --- |
| 夸克 | 凭分享标识、分享令牌和所选文件的令牌请求下载链接，可免转存 | 依赖本人的登录会话。[适配器](https://github.com/huaotem-bot/GeZi-downloader/blob/b6ff5f3bb0b08cdce0ba9d0414713ab609b69149/src/GeZi.Providers/Quark/QuarkProviderAdapter.cs#L137-L169) |
| UC | 列分享目录后用文件令牌取下载链接，可免转存 | 依赖 UC 登录会话，客户端处理请求校验。[UC 取链](https://github.com/huaotem-bot/GeZi-downloader/blob/b6ff5f3bb0b08cdce0ba9d0414713ab609b69149/src/GeZi.Providers/Uc/UcDriveClient.cs#L227-L315) |
| 阿里云盘 | 优先转存并从本人网盘取链，转存失败后才尝试分享直链 | 需要账号授权。分享直链受分享设置、账号和服务端行为影响，尚不能据此承诺稳定免转存。[实际调用顺序](https://github.com/huaotem-bot/GeZi-downloader/blob/b6ff5f3bb0b08cdce0ba9d0414713ab609b69149/src/GeZi.Providers/Aliyun/AliyunClient.cs#L850-L944) |
| 迅雷云盘 | 先转存至本人网盘的临时目录，用新文件标识取链，并将副本标识交给任务终态清理 | 依赖本人登录和服务端验证。下载过程中删除副本可能令 CDN 后续请求失败。[迅雷取链与清理时机](https://github.com/huaotem-bot/GeZi-downloader/blob/b6ff5f3bb0b08cdce0ba9d0414713ab609b69149/src/GeZi.Providers/Xunlei/XunleiClient.cs#L514-L604) |

注册表将四家都标记为 `TransferFree`，与阿里、迅雷的调用顺序存在差异。OpenTDM 如提供“免转存下载”操作，应保证该操作不会写入个人网盘。临时转存涉及账号容量、下载中保留副本及删除权属，需要作为单独的产品选项决定。[能力注册表](https://github.com/huaotem-bot/GeZi-downloader/blob/b6ff5f3bb0b08cdce0ba9d0414713ab609b69149/src/GeZi.Providers/PanProviderRegistry.cs#L148-L198)

## 传输、恢复与播放

- **多连接下载。** GeZi 的下载引擎按字节范围分片，并校验响应范围和文件身份。OpenTDM 可以让各网盘返回短期 URL 与必要请求头，由现有 HTTP 引擎探测 Range 支持、分配并发和执行重试。上游各家的并发默认值只反映其测试条件。[下载引擎](https://github.com/huaotem-bot/GeZi-downloader/blob/b6ff5f3bb0b08cdce0ba9d0414713ab609b69149/src/GeZi.DownloadEngine/Fusion/FusionDownloader.cs)
- **断点续传。** GeZi 恢复任务时区分个人文件和分享文件，按原网盘、分享标识和文件标识重新取链。OpenTDM 的网盘任务也需要保存稳定来源，并在换链后核对内容身份；身份无法确认时要阻止旧分片与新内容拼接。[任务恢复与刷新](https://github.com/huaotem-bot/GeZi-downloader/blob/b6ff5f3bb0b08cdce0ba9d0414713ab609b69149/src/GeZi/MainWindow.Pending.cs#L1946-L1991)
- **边下边播。** GeZi 在下载期间把本地文件交给外部 VLC。媒体头尚未完整到达或 MP4 索引在尾部时，启动播放器仍可能失败。OpenTDM 应根据实际写入且连续可读的区间判断何时开放预览，并核对播放器持有文件时暂停、发布和删除的行为。[播放入口](https://github.com/huaotem-bot/GeZi-downloader/blob/b6ff5f3bb0b08cdce0ba9d0414713ab609b69149/src/GeZi/MainWindow.Browse.cs#L1744-L1785) · [播放器启动](https://github.com/huaotem-bot/GeZi-downloader/blob/b6ff5f3bb0b08cdce0ba9d0414713ab609b69149/src/GeZi/ShellLaunch.cs#L136-L178)

## OpenTDM V2 接入顺序建议

1. 在已有新增任务窗口识别分享文本和提取码，展示分享里的文件夹和文件。用户选定文件后，再为每个文件创建独立任务。同一分享中的不同文件需要独立的提交身份，才能复用批量新增的部分成功与重试语义。[新增表单](../../frontend/add-form.js) · [任务准备](../../crates/opentdm-app/src/tasks/prepare.rs)
2. 先用夸克打通选文件、取链、下载、暂停及重启恢复，再接入 UC。为网盘任务记录网盘、账号标识、分享及文件标识，另存可验证的内容版本。Cookie 和刷新令牌按账号保护，带签名的 CDN 地址只用于当前传输。多个分片同时遇到链接过期时共用一次刷新，刷新后核对内容版本和大小。现有普通 HTTP 来源摘要包含最终 URL，直接把临时直链提交为普通任务会影响换链恢复。[来源摘要](../../crates/opentdm-engine/src/http/types.rs) · [已有 HF 刷新逻辑](../../crates/opentdm-engine/src/http/hf/mod.rs)
3. 复用现有真实 Range 探测、默认 8 路与可配 1～32 路、工作文件及 SQLite 检查点。按来源能力决定实际并发。用两个签名地址指向同一小文件验证恢复，再换成同大小但内容版本不同的文件，验证旧分片得到保护。[HTTP 传输](../design/http-transfer.md) · [下载与恢复](../../crates/opentdm-app/src/download/run.rs)
4. 边下边播建议由 VLC 访问仅绑定本机的临时播放地址。工作文件在 Windows 上由下载任务独占并可预设为最终长度。由持有句柄的任务按已确认写入的有效区间供数，播放器请求空洞时等待相应分片，必要时优先调度视频头或尾部索引。短时验收覆盖开始播放、拖到未下载位置、暂停以及播放中完成发布。[文件句柄](../../crates/opentdm-app/src/files/platform.rs) · [工作文件](../../crates/opentdm-app/src/files/mod.rs) · [写入与检查点](../design/writer-and-checkpoints.md)
