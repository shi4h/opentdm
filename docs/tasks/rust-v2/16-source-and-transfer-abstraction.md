# V2-16：来源抽象与传输计划接口

状态：已完成（范围按实际需要缩减为固定字节区间计划）。阶段：P8。前置：[V2-15](15-linux-credentials-and-package.md)。需求：[spec R19](../../specs/rust-v2.md)；验收：A23。

## 可演示结果

在 `opentdm-engine` 中抽出协议无关的 `transfer` 接口（`RangedPlan` 与 `RangeStream`），HTTP 下载完全迁移至该抽象且保持既有行为与测试全绿。

## 实施范围

- 在 `opentdm_engine::transfer` 定义 `RangedPlan`（区间布局、来源身份、恢复能力、并发槽位、`open_range`）与 `RangeStream`（拉取流与重启确认）。
- 由 HTTP `DownloadPlan` 与 `Transfer` 实现这两个 trait；应用层下载运行器、调度采样与失败事实仅依赖抽象接口。
- 避免无调用方的过度抽象：本票先落地 HTTP 与 FTP／HLS 共用的区间计划，BT 独立存储模型留待 V2-20 按实际需求定义。

## 通过条件

- `cargo test --workspace` 全绿，HTTP 全部既有生命周期、恢复、重试与并发行为无回归。
- 引擎层与应用层依赖边界清晰，未引入推测性空实现。

## 输出与边界

交付 `opentdm_engine::transfer` 抽象与 HTTP 迁移，为 V2-17 拆分窃取及 V2-18／V2-19 多协议接入奠定接口。
