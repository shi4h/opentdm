# V1 行为参照与 Rust V2 回归场景

V2-01～V2-12 已完成。下表保留各阶段验证的场景和 V1 行为来源。实际覆盖、硬件限制和发行包证据见[联合验收报告](../reports/rust-v2/12-package-and-acceptance.md)。

本表承接[实施清单](../plans/rust-v2-implementation.md)与[桥接契约](../design/desktop-bridge-contract.md)。V1 的源码和测试只提供行为参照；V2 按新存储协议建立自己的小型合成数据，不导入 Go 任务库，也不复用真实 `data/` 或凭据。

## 继承的行为

| 场景 | 只读 V1 参照 | V2 需要证明的结果 | 阶段 |
| --- | --- | --- | --- |
| 普通下载及区间响应 | `V1/internal/transfer/download_test.go`、`reliability_test.go` | 小型本地来源的最终字节一致；错误范围、短响应和内容版本变化不得混拼；无可信版本时完整重下 | P3 |
| 重试及等待 | `V1/internal/transfer/retry_test.go`、`reliability_test.go` | 保留尝试上限、无进展停止及累计等待限制；遵守 Retry-After；用受控时间验证长等待规则 | P3 |
| 请求总额度 | `V1/internal/requestlimit/limit_test.go`、`shared_test.go` | 总额度 64、单主机 36及控制请求预留覆盖响应体生命周期，取消后归还额度 | P3、P5 |
| 1～32 路并发 | `V1/internal/transfer/connections_test.go`、`V1/internal/tasks/connections_test.go` | 边界值与默认 8 路正确；修改偏好仅影响下轮，不重新切分已保存区间 | P3、P4 |
| 暂停与恢复 | `V1/internal/tasks/control_test.go` | 暂停成功晚于保存；重启不自动续传；损坏内容、来源变化和目标冲突不被冒充可恢复 | P3、P4 |
| 接收与批量新增 | `V1/internal/tasks/batch_test.go`、`V1/tests/batch-add.test.mjs` | 稳定身份去重、逐项结果、部分成功及未知回执冻结；重复确认不创建第二个任务 | P4、P6 |
| 批量控制 | `V1/internal/tasks/batch_control_test.go`、`V1/tests/batch-control.test.mjs` | 三任务调度与整组选中任务暂停协调，避免队列补位抢跑；混合状态逐项返回结果 | P4、P6 |
| 删除及旧请求重放 | `V1/internal/tasks/removal_test.go` | 删除先保存意图；失败保留责任；成功后旧新增请求不复活；已发布文件保留 | P2、P4 |
| 路径与最终文件保护 | `V1/internal/tasks/permissions_windows_test.go`、`removal_test.go`、`locate_test.go` | 拒绝越界清理、目录链接及目标覆盖；定位仅解析已完成任务的记录 | P2、P4、P6 |
| 保存失败与退出 | `V1/internal/tasks/control_test.go` | 退出取消时下载继续；确认后停止新工作，等待 I/O 与保存；失败保留窗口及锁 | P4、P6 |
| HF 身份与授权 | `V1/internal/huggingface/client_test.go`、`identity_test.go`、`redirect_test.go`、`V1/internal/tasks/huggingface_test.go` | 固定内容身份、有界共享刷新、正确权限分类；短期地址过期不改变长期身份；可信摘要失败不发布 | P5 |
| 凭据及脱敏 | `V1/internal/credentials/vault_windows_test.go`、`V1/internal/diagnostics/redact_test.go`、`V1/tests/credential-state.test.mjs` | V2 凭据独立且受用户保护，配置状态不等于远端授权；Token 与签名参数不进入可见诊断或快照 | P5、P6 |
| 列表与详情版本 | `V1/tests/list-refresh.test.mjs`、`detail-refresh.test.mjs`、`V1/snapshot_feed_test.go` | 迟到响应不回退；选择 A→B→A、删除空态正确；活动结束仍发终态，空闲停止推送 | P1、P4、P6 |
| 界面操作与显示 | `V1/tests/list-model.test.mjs`、`control-presentation.test.mjs`、`connections.test.mjs`、`retry-format.test.mjs` | 焦点和可见多选分离；`finalizing` 显示为完成处理，操作限制正确；沿用样式与仅更新变化值规则 | P1、P6 |

参照栏中省略目录的文件名与该单元格前一完整路径同目录。这些路径表示场景来源，不表示原测试可以直接验证 Rust。

## V2 存储模型新增的检查

| 场景 | 可控触发方式 | 必须保留的结果 | 阶段 |
| --- | --- | --- | --- |
| 数据目录互斥与库身份 | 两个进程打开同一合成目录；放入未知版本或损坏库 | 拒绝第二写者或错误格式，保留原文件，不回退旧库或覆盖为空库 | P2 |
| 下载目标范围与设备身份 | 本地 NTFS、非 NTFS、网络路径，以及移动盘不可用或同盘符对象变化 | 仅接受已确认范围并核对实际对象；不支持或身份不符时拒绝写入、保留内容，不自动改目录 | P2、P4 |
| 任务容量与长期回执 | 合成 10000 条现存记录及超过 100000 条最小回执；并发接收与删除 | 达任务上限拒绝新接收；重复确认不另占名额；回执数量不阻止新删除，旧请求仍不复活；存储失败不丢责任 | P2、P4 |
| 写入、同步与事务顺序 | 分别在写入后、同步后、事务提交前后中断测试子进程 | 只恢复已提交范围；预设长度和未提交内容不提升进度 | P2、P3 |
| 单文件多区间写入 | 乱序交付不同区间；注入短写、旧代次和越界消息 | 独立区间字节正确；拒绝陈旧或越界写入；回退一区间不截断其他区间 | P3 |
| 背压与取消 | 降低写入速度并耗尽小型缓冲预算 | 缓冲保持有界；等待磁盘不冒充来源超时；取消等待实际写入结束 | P3 |
| 同步或数据库保存失败 | 在文件同步与检查点提交处分别注入失败 | 不回报暂停保存成功；旧保存点仍可识别，错误可见且可重试 | P2～P4 |
| 发布与完成事务之间中断 | 保存发布意图后，在改名及完成事务边界中断 | 通过身份和内容事实判定；同名同大小不足以认领完成；不覆盖用户目标 | P2、P4 |
| 发布与删除竞争 | 控制两种操作先后到达，并在发布后提交删除 | 删除先行则不发布；发布先行则保留最终文件，不能由旧工作句柄删除它 | P2、P4 |
| 异步桥接监听注销 | 窗口先销毁、监听随后注册成功；事件先于读取返回 | 迟到监听立即释放，读取与推送按版本裁决，不漏掉最终状态 | P1、P6 |

这些场景的权威约束是[存储与恢复协议](../design/storage-and-download.md)，不是 V1 的物理分块布局。Go 历史版本导入与旧分块接管不列入 V2 测试目标。

## 执行与证据边界

- 默认使用本地受控 HTTP 来源、临时目录、小文件与短时测试；需要 V1 对照时复制到独立临时工程运行。
- 数据内容以字节或可信摘要比对，存储结果以重开数据库及真实文件事实证明；不能只断言 UI 状态或模拟调用次数。
- 场景落地时在对应阶段记录命令、结果及未验证项；P0 仅完成映射和只读基线校验，没有宣称这些业务场景通过。
- P6 对照 V1 样式检查实际 Windows 窗口的主列表、详情、表单、错误、等待与关闭状态。构建通过不替代视觉检查。
- 长时间耐久、大体量文件及公网全量模型验证不列入本期验收或待补项，相关表现由用户本地实际使用反馈；真实受限账户测试仍需明确授权与资源条件。
