# Rust V2 开发边界

- 仓库根目录是 Rust V2 工程。新增实现、前端适配、测试和设计文档放在根工程，不放入 `V1/`。
- `V1/` 是 `v1.0.0`（`aa5c9a891e1e1b75984922295456b1ffab2af076`）的只读 Go 参照。保持其源码、前端、测试、构建文件及文档内容不变；需要复用时复制到 V2 再修改。
- 需要核对旧行为、序列化格式或回归案例时，读取 `V1/` 与 `docs/reference/v1-baseline.json`。运行对照时使用独立临时副本或测试数据，保持基线文件不变。
- 进行架构或兼容决策时，先读 `docs/plans/design-review.md` 与已接受的 ADR；原始重构提案仍含过时基线，不作为未经确认的实施指令。
- 实现持久化、恢复或 HF 凭据时，读取 `docs/adr/0004-separate-v2-data-without-v1-import.md`：V2 不接管 Go V1 存量，旧数据仍需保留。
- 实现下载写入、检查点、发布、删除或退出时，先读 `docs/design/storage-and-download.md` 与 `docs/adr/0006-transactional-metadata-and-single-work-file.md`；工程职责与推进顺序见 `docs/design/rust-v2-architecture.md`、`docs/plans/rust-v2-implementation.md`。
- 本机 `data/`、`build/bin/` 等运行产物保留原路径；目录重排不授权迁移、清理真实任务或凭据。`docs/specs/desktop-v0.md` 是旧 EXE 的兼容启动标记。
- 验收只安排必要短时回归与实际界面检查；长时间耐久和大体量文件验证已从本期计划及交付门槛移除，转由用户本地实际使用观察反馈，不列为待补验收。常规实现不增加逐步审批流程。

## 开源许可与来源

- 调研外部项目时，先提炼行为、接口约束和测试用例，再按 V2 架构独立实现。在调研文档记录上游链接、版本或提交及参考范围，在 [致谢](ACKNOWLEDGEMENTS.md) 中链接该记录。
- 复制、翻译或移植代码（含 AI 改写），以及引入图标、字体等资源前，核对原始许可与 V2 自有代码的 MIT 分发方式。授权不明或 GPL、AGPL 等条款与预期分发方式冲突时，说明涉及的文件，优先独立实现或改用授权兼容的组件。
- 新增或升级依赖、复用第三方材料时，按 [第三方声明](THIRD-PARTY-NOTICES.md) 保留适用的版权、许可和 NOTICE。检查受影响平台的发行包，确认能从组件清单找到对应原文。
