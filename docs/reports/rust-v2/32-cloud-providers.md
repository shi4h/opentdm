# V2-32 UC、阿里云盘与迅雷云盘

2026-12-13，Linux x86_64，Rust 1.100.1，Node.js 24.23.0。A32 进行中。三家受控下载和 Linux 桌面入口检查通过。真实账号授权、服务端接口兼容性和线上下载待联调。[开发票](../../tasks/rust-v2/32-cloud-providers.md) · [接口调研](../../reference/gezi-cloud-drives.md)

## 逐家验证

| 网盘 | Linux 实际窗口 | 适配器模拟响应 | 受控任务与回环 HTTP |
| --- | --- | --- | --- |
| UC | 识别分享，打开并关闭官方网页登录窗口，返回空账号列表 | 分享令牌、POST 目录、备用文件字段、签名刷新、拒绝访问 | `cloud_uc_mixed` 通过 |
| 阿里云盘 | 识别分享，显示账号入口 | 授权会话二维码、分享令牌、目录、签名刷新、拒绝访问 | `cloud_aliyun_mixed` 通过 |
| 迅雷云盘 | 识别分享，打开并关闭官方网页登录窗口，返回空账号列表 | 分享根目录、提取码令牌、原文件地址、签名刷新、拒绝访问 | `cloud_xunlei_mixed` 通过 |

三家分别使用合成账号和独立数据目录。前端逐家验证同名账号隔离、过期账号过滤、按相对路径搜索和按类型筛选。适配器测试在组装请求后回放模拟响应，核对目录给出的直链能在文件复查时使用一次，刷新时采用新地址。会话、定位、大小、内容版本或有效期不符时丢弃旧地址。页面与数据库只接收各自所需的字段。

每家任务测试从个人目录和分享目录选择文件，使用回环 HTTP 服务传输 64 KiB 文件，逐字节比对四份发布结果。仅免转存时接收可直下项，跳过需转存项。账号设为仅免转存时同样生效。智能模式下首次写入等待授权，按本次提交授权后只创建一个副本。首个签名过期后成功换链。暂停并重开数据库后，拒绝访问或登录失效时仍显示原暂停进度，原账号重新登录后完成下载。模拟原分享失效时，已转存项复核本人副本后续传。受控服务确认完成后只清理该副本一次。[任务测试](../../../crates/opentdm-app/src/tasks/tests/cloud.rs) · [适配器测试](../../../crates/opentdm-app/src/metadata/cloud/provider_tests.rs)

实际服务采用保守清理。UC 使用按账号和操作标识隔离的目录，阿里和迅雷使用个人网盘根目录下的 `OpenTDM-<操作标识>`。当前三家删除接口的原子归属校验能力待确认。任务完成或删除后保留待核对记录，用户在“设置 → 管理网盘”查找目录并到对应网盘手动处理。[清理决策](../../adr/0011-cloud-sources-and-media-playback.md)

## 真实账号联调条件

- UC 与迅雷由账号持有人在独立网页窗口完成官方授权。需要确认真实账号标识、会话有效性及服务端额外验证要求。
- 阿里云盘由发布方配置已获批的公开客户端 App ID。用真实账号核对扫码、到期后重新授权以及开放平台令牌对个人文件和分享接口的适用范围。[授权与发布配置](../../reference/alipan-consumer-authorization.md)
- 每家使用有权访问的小文件验证双入口、真实摘要、范围响应与强 ETag、暂停重启、签名刷新、临时转存回执及待核对记录。

## 阿里云盘公开客户端复验（2026-12-14）

工作区构建、Clippy、24 项 Rust 网盘短测和 63 项前端测试通过。受控响应覆盖 S256 授权、官方二维码图片、二维码过期、授权码单次兑换、访问令牌到期和原账号重登。Linux 在独立数据目录下检查管理面板和分享窗口。缺少 App ID 时显示「阿里云盘登录暂未开放」。调试版配置合成 App ID 后显示登录按钮。真实扫码及取链待用获批的 OpenTDM App ID 联调。

## 短时回归

工作区构建、Clippy 和差异检查通过。应用层 25 项、引擎 1 项、前端 56 项通过。在隔离 Xwayland 和数据根检查桌面窗口，截图保存在 `artifacts/rust-v2/32-linux/`。`providers.png`、`personal.png` 记录账号入口及个人网盘选择，`*-share.png` 记录三家分享识别，`uc-cancel.png`、`xl-cancel.png` 和 `ali-config.png` 记录取消登录与配置提示。

```sh
cargo build --workspace --locked -q
cargo clippy --workspace --all-targets --locked -q -- -D warnings
cargo test --locked -q -p opentdm-app -p opentdm-engine --lib -- cloud renewal shutdown_owns_source_work_and_lock deletion_waits_between_rename_and_commit concurrent_submission_and_replayed_receipt_keep_one_task schema_five_backup
node --test --test-reporter=dot 'tests/*.test.mjs'
git diff --check
```
