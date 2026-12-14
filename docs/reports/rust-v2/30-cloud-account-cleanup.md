# V2-30 网盘账号、转存授权与独立清理

2026-12-13，在 `feature/rust-v2` 更新至 `0e7b6ed` 后验证。Linux x86_64，Rust 1.100.1，Node.js 24.23.0。使用隔离数据根、实际 SQLite 文件、受控网盘适配器和 Tauri 调试窗口。[任务与通过条件](../../tasks/rust-v2/30-cloud-account-cleanup.md) · [ADR 0011](../../adr/0011-cloud-sources-and-media-playback.md)

## 验收结果

- 账号由服务名和服务端账号 ID 共同确定。同名账号可共存。默认账号变更后已有任务仍用原账号。换号先核对权限、大小和版本。续期失败保留任务与断点，移除账号清除本机登录及授权，旧副本等待原账号重登并重新授权。[账号服务](../../../crates/opentdm-app/src/metadata/cloud/accounts.rs)
- 智能模式优先免转存。未授权、仅免转存、容量不足时，受控服务记录的写入次数均为零。仅本次提交授权按任务绑定的提交 ID 核对，会话和提交授权随连接关闭失效，长期授权跨重启保留。并发准备同一任务只创建一份副本。[转存与清理](../../../crates/opentdm-app/src/metadata/cloud/copies.rs)
- 转存前持久登记意图。回执丢失后按原意图核对。暂停时保留副本，发布完成、任务删除和换号时释放原副本。清理前复核原账号、目录、创建回执、对象 ID、大小及版本。移动、替换、原有文件和归属存疑的情况进入人工核对。用户可提前选择保留，恢复下载后仍能使用该副本，任务删除后的云端删除次数为零。清理失败可重启后重试。[受控测试](../../../crates/opentdm-app/src/metadata/cloud/tests.rs)
- schema 5 升至 6 前生成一致备份。测试逐一核对备份版本、备份中的 3 字节断点和升级后同一任务的 3 字节断点。schema 1、2 的升级及故障回滚短测通过。[升级逻辑](../../../crates/opentdm-app/src/metadata/database.rs) · [新增表与触发器](../../../crates/opentdm-app/src/metadata/schema-v6.sql)

## 短测命令

```sh
cargo build --workspace --locked -q
cargo clippy --workspace --all-targets --locked -q -- -D warnings
cargo test --locked -q -p opentdm-app -p opentdm-engine --lib -- metadata::cloud:: schema_five_backup schema_one_upgrade schema_upgrade_write_failure schema_two_upgrades renewal shutdown_owns_source_work_and_lock deletion_waits_between_rename_and_commit magnet_has_redundant_bootstrap_hosts
node --test 'tests/*.test.mjs'
git diff --check
```

工作区构建、Clippy 和差异检查通过。Rust 应用层 17 项、引擎 2 项及前端 53 项通过。测试使用独立进程内密钥，覆盖 AES-GCM 加解密和跨账号、跨服务密文拒绝。发布版本由 Linux Secret Service 保护密钥，Windows 使用 DPAPI。平台凭据服务实机验证归入双平台验收。[凭据封装](../../../crates/opentdm-app/src/metadata/credentials/vault.rs)

## 实际窗口与接续

在独立 Xwayland 显示中打开“设置 → 管理网盘”，检查空账号、空副本、刷新、完成和返回设置。截图位于 `artifacts/rust-v2/30-linux/settings.png` 和 `artifacts/rust-v2/30-linux/cloud.png`。当前桌面按注册的适配器显示登录入口。首个生产适配器、真实授权与下载流程由 V2-31 接入夸克，后续服务由 V2-32 接入。适配器须支持按意图核对创建结果，只有能按归属证据执行条件删除时才可自动清理。[夸克双入口与任务分组](../../tasks/rust-v2/31-quark-groups.md)
