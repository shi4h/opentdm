# V2-31 夸克双入口与任务分组

2026-12-13，Linux x86_64，Rust 1.100.1，Node.js 24.23.0，`feature/rust-v2` 工作区。A31 进行中。官方扫码入口已显示，真实账号登录后的联调需要账号持有人扫码。下载、转存和清理使用受控来源验证。[开发票](../../tasks/rust-v2/31-quark-groups.md)

## 接收与恢复

- 新建下载支持粘贴夸克分享文本、识别或补填提取码，从“夸克网盘”进入个人目录。搜索和类型筛选作用于已读取的文件列表，点“含子目录”可扩大检索范围。勾选文件夹时递归获取文件并保留路径组件。
- 同一轮选择按每批至多 100 个文件接收。逐项核对提交回执、全局任务名额、目标卷可用空间、目录身份和文件占用。任务、目标预约、来源和账号绑定在同一事务登记。现有 schema 6 保存分组、策略与加密来源定位。登录凭据由账号保险库管理，下载链接只在内存中使用。
- 适配器使用服务端内容摘要与大小核对版本。目录缺少摘要时按选中的文件取链复查。非空文件需要真实范围响应和强 ETag。多个区间同时遇到地址过期时共用刷新结果。下载时再次校验版本、范围与长度。
- 夸克临时转存使用按账号和操作标识隔离的专用目录。保存回执丢失、对象或目录变化时进入人工核对。当前核对到的夸克删除接口只接受文件标识，无法同时约束目录、版本和创建归属。夸克副本在本地发布或任务删除后保留清理记录，用户可在“设置 → 管理网盘”查看位置并手动处理。[清理决策](../../adr/0011-cloud-sources-and-media-playback.md)

## 短时验证

```sh
cargo build --workspace --locked -q
cargo clippy --workspace --all-targets --locked -q -- -D warnings
cargo test --locked -q -p opentdm-app -p opentdm-engine --lib -- cloud renewal shutdown_owns_source_work_and_lock deletion_waits_between_rename_and_commit concurrent_submission_and_replayed_receipt_keep_one_task schema_five_backup
node --test --test-reporter=dot 'tests/*.test.mjs'
git diff --check
```

构建和 Clippy 通过。应用层 19 项、引擎 1 项、前端 55 项通过。测试使用独立 btrfs 目录、测试密钥、进程内网盘适配器与回环 HTTP 服务。

- 个人入口验证目录缺少版本时的复核、过期链接刷新、逐字节发布比对、重复提交、非法路径及磁盘空间不足。仅免转存、智能选择、临时转存与账号授权分别由任务及账号服务用例覆盖。
- 分享入口使用子目录下 101 个 64 KiB 文件。第 101 项命中已有文件，原内容保留。移开冲突文件后重放，100 项返回已接收，新增 1 项。首次等待授权后选择仅本次提交，两个批次各抽一项实际传输。暂停并重开数据库后核对同组 101 项和已保存进度，续传首项并逐字节比对，验证受控副本清理和删除任务后保留已发布文件。

## 实际窗口

在独立 Xwayland 显示和数据根运行 Tauri。工作区构建打开“设置 → 管理网盘 → 登录夸克网盘”后显示官方接口返回的扫码挑战。截图 `artifacts/rust-v2/31-linux/production.png` 记录登录入口，二维码仅在窗口内显示。

另在临时工程副本注入受控账号和回环服务，使用同一前端、调度器、数据库、文件写入及发布流程。在 `artifacts/rust-v2/31-linux/` 中记录以下操作。

- `browse.png`、`share-browser.png` 展示个人目录和分享选择。`group.png`、`pause.png`、`resume.png` 展示 6 个 2 MiB 文件分组、大小、进度、速度、剩余时间、折叠、整组暂停与继续。
- `confirm.png`、`removed.png` 记录整组删除确认及 6 项成功回执。已发布的 3 个文件在下一次提交时触发冲突，`partial.png`、`retried.png` 记录移开冲突文件后仅补交 3 项。
- `failed.png`、`retry.png` 记录受控来源返回 404，恢复来源后单独重试一项，再使用分组“重试失败项”，剩余 5 项全部入队。

后续由账号持有人通过官方扫码登录，使用有权访问的小文件核对个人目录、带码分享、真实签名地址的响应头、临时转存回执与待核对记录。Windows 窗口验证归入 V2-36。
