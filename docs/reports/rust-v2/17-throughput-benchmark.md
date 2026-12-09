# V2-17 吞吐基准与工作窃取

日期：2026-12-09。环境：CachyOS x86_64 本机回环，`scripts/bench/server.py` 受控服务（256 MiB，每连接限速 8 MB/s），工具版本：aria2 1.37.0（`-x16 -s16 -k1M`）、Gopeed v2.0.0 Web（`connections=16`）、curl、OpenTDM（release，16 路，全链路含写入协调者、同步与 SQLite 检查点）。入口：`scripts/bench/run.sh <场景> <size-mib> <rate> <slow-every> [连接数]`。

| 场景 | OpenTDM | aria2 | Gopeed | curl（单连接） |
| --- | --- | --- | --- | --- |
| uniform（所有连接 8 MB/s） | 2.03 s／126 MB/s | 2.36 s／108 MB/s | 2.09 s／123 MB/s | 32.0 s |
| slow-tail（每 4 个连接有 1 个降到 0.5 MB/s） | 4.02 s／64 MB/s | 4.89 s／52 MB/s | 6.53 s／39 MB/s | 32.2 s |

改动前（仅固定区间、无窃取）slow-tail 为 9.52 s；加入窃取、剩余时间选择与按速度比例切分后为 4.02 s。

限制：单次运行，无重复与方差；仅本机回环与模拟限速，不代表真实 CDN、TLS、高延迟或丢包；慢连接按“服务端连接序号”分配，各工具的请求数不同，被判为慢的请求并不完全对应；内容仅抽样 4 处核对（`benchmark_throughput`），aria2／Gopeed 结果未核对内容。不得据此宣称真实网络下的优势。
