# V2-23 普通任务与 BT 共用 10,000 条名额

状态为已完成。前置为 V2-22。对应 R03、R10 和 A04。[ADR 0008](../../adr/0008-task-capacity-and-durable-deletion-receipts.md)

在 SQLite 单写者的接收事务内复用同一容量检查，统计 `tasks` 与 `bt_tasks` 的现存记录。幂等重放先查提交记录和删除回执，再为新增任务判定名额。已完成及 `removing` 记录继续占用名额，删除事务成功后释放。既有混合库如已超限，保留全部记录，允许读取、控制、删除和幂等重放，降到上限以下再接收新增。[普通接收](../../../crates/opentdm-app/src/metadata/transactions.rs) · [BT 接收](../../../crates/opentdm-app/src/metadata/bt.rs)

**通过条件**

用合成元数据构造两表合计 9,999 条，并发提交一项普通任务和一项 BT，恰好一项成功。覆盖满额重放、删除中、成功删除后接收下一项，以及既有超限库重开。两类新增都能向桌面返回可识别的容量错误。

混合名额回归 `mixed_tasks_compete_for_last_slot_and_preserve_overfull_database` 覆盖两类提交竞争、满额重放、持久化删除中状态、10,001 条记录重开、删除回执重放和名额释放。两种新增在桌面都显示“任务数达到上限。”
