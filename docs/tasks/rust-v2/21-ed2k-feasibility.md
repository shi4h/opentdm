# V2-21：ed2k 可行性核实与决策

状态：已完成（核实后决定本期不实施）。阶段：P9。前置：[V2-20](20-bt-protocol.md)。需求：[spec R24](../../specs/rust-v2.md)；验收：A28。

## 可演示结果

完成对 Rust 生态 ed2k／Kad2 方案的许可证、成熟度、自研复杂度与网络现状核实，输出可追溯的书面决策文档 [ed2k 可行性评估](../../design/ed2k-feasibility.md)，明确本期不实施 ed2k，不引入无实质能力的占位入口。

## 实施范围

- 核查 crates.io 与开源 Rust 生态的 eD2K／Kad2 库与客户端实现及其许可证兼容性。
- 评估自研协议栈（MD4 分片、AICH、服务器握手、LowID、Kad2、CryptLayer、对端调度与独立持久化）的工程成本与可验证性。
- 依据 ADR 0009 “先核实可行性再决定是否实施”输出决策结论，更新规格与 ticket 总表。

## 通过条件

- 可行性评估包含明确的生态与许可证证据、工程权衡与不实施边界，结论同步到 `docs/specs/rust-v2.md` 与 `docs/plans/rust-v2-tickets.md`。
- 不在产品代码或界面遗留未实现 ed2k 占位项。

## 输出与边界

交付 [docs/design/ed2k-feasibility.md](../../design/ed2k-feasibility.md) 决策记录；如后续生态条件或业务场景变化，另立 ADR 重新评估。
