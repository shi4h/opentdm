# OpenTDM V2 阿里云盘用户授权

核查日期 2026-12-14。阿里云盘开放平台提供桌面可用的 OAuth 2.0 + PKCE 公开客户端模式。发布方注册 OpenTDM 的应用并启用公开客户端，发行包配置该应用的 `client_id`（App ID）。普通用户扫码并确认权限即可，无需填写开发者凭据。此模式无需部署业务后端，访问令牌默认有效 30 天，平台不签发 `refresh_token`，到期后需重新授权。[官方公开客户端说明](https://www.yuque.com/aliyundrive/zpfszx/eam8ls1lmawwwksv/markdown)

## 官方授权流程

- **扫码**。使用 `client_id`、已获批 `scopes` 和 S256 PKCE challenge 请求 `/oauth/authorize/qrcode`，PKCE 模式省略 `client_secret`。OpenTDM 通过 `/oauth/qrcode/{sid}` 获取官方 JPEG，再轮询 `/oauth/qrcode/{sid}/status`。用户可用阿里云盘 App 或微信扫码。二维码默认有效 3 分钟，取消或收到 `QRCodeExpired` 时结束轮询，允许重新取码。用户确认后取得单次 `authCode`，在 10 分钟内用 `client_id`、授权码和原始 `code_verifier` 调用 `/oauth/access_token`。[官方扫码说明](https://www.yuque.com/aliyundrive/zpfszx/ttfoy0xt2pza8lof/markdown) · [官方公开客户端说明](https://www.yuque.com/aliyundrive/zpfszx/eam8ls1lmawwwksv/markdown)
- **浏览器**。官方另支持桌面通过 `/oauth/authorize` 打开授权页，再通过回调取得授权码。内置系统浏览器入口时，按 RFC 8252 使用外部浏览器、每次生成高熵 verifier、校验 `state`，并以开放平台允许登记的回调地址为准。官方 iOS SDK 也实现扫码、用户确认、直接用 verifier 换令牌，可作交叉核对。[官方公开客户端说明](https://www.yuque.com/aliyundrive/zpfszx/eam8ls1lmawwwksv/markdown) · [RFC 8252](https://www.rfc-editor.org/rfc/rfc8252.html) · [官方 iOS SDK](https://github.com/alibaba/aliyunpan-ios-sdk/blob/66cdb2679e9cbacd7f682e43e784cf481f200a5a/Sources/AliyunpanSDK/AliyunpanCredentials/AliyunpanQRCodeCredentials.swift#L68-L101)
- **自动续期**。如要在访问令牌到期后自动续期，采用密钥授权，由发布方运营最小 HTTPS 授权服务，保管 `client_secret`、发起需密钥的扫码会话或接收网页登录回调，并代理换码与续期。用短期的一次性会话关联发起授权的桌面端。后端可将短期 `access_token` 发回桌面端直连云盘，保管与用户会话绑定的 `refresh_token`，无需代理文件。按 `expires_in` 判定有效期。`refresh_token` 有效期 90 天且只能使用一次，每次续期返回新值，按账号串行刷新并原子保存新值，超期或撤权则重新授权。[官方令牌说明](https://www.yuque.com/aliyundrive/zpfszx/efabcs/markdown) · [官方最佳实践](https://www.yuque.com/aliyundrive/zpfszx/rgg2p1qnsfdux61r/markdown)

## 发布条件

发布方需按开发者门户要求完成账号实人认证、提交应用和使用场景接受审核、创建应用并申请所需 scope。在应用管理后台启用公开客户端后，用获准的 OpenTDM App ID 做一次真实 Windows 扫码、列目录和取下载链接验证，覆盖过期和撤权提示。文档明确开放接入路径，当前核查只读了文档和源码，未登录开发者后台或联调，因此入驻受理状态、具体材料和权限以门户及审核结果为准。[开发者门户](https://www.alipan.com/developer/f) · [官方接入流程](https://www.yuque.com/aliyundrive/zpfszx/btw0tw/markdown) · [开发者服务协议](https://terms.alicdn.com/legal-agreement/terms/c_end_product_protocol/20230417091441833/20230417091441833.html)

发布方在运行 Windows 或 Linux 打包脚本前设置构建环境变量 `OPENTDM_ALIPAN_CLIENT_ID`，填写获批的 OpenTDM App ID。编译将该公开标识写入程序。用户解压后从「设置 → 管理网盘 → 登录阿里云盘」扫码。调试构建也支持通过同名运行时环境变量覆盖 App ID。未提供 App ID 的构建显示「阿里云盘登录暂未开放」。

GeZi 当前通过 WebView2 打开阿里云盘官网，从网页登录会话读取网站令牌，并重用浏览器资料续期。这依赖网站会话。开放平台把使用非官方开放 API 列为应用降级条件，OpenTDM 的发行路径应使用项目自己的获批应用和官方 OAuth。[GeZi 登录源码](https://github.com/huaotem-bot/GeZi-downloader/blob/3fbdc862637c6de8da2e3d5fd22b66d237721ec8/src/GeZi/MainWindow.QrLogin.cs#L522-L571) · [GeZi 续期源码](https://github.com/huaotem-bot/GeZi-downloader/blob/3fbdc862637c6de8da2e3d5fd22b66d237721ec8/src/GeZi/MainWindow.AliyunRenew.cs#L14-L33) · [官方应用分级](https://www.yuque.com/aliyundrive/zpfszx/mqocg38hlxzc5vcd/markdown)
