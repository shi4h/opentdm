# V1-02：HuggingFace 单文件路线验证

日期：2026-12-02。状态：完成路线验证与选择；桌面 HF 来源、Token 设置和地址刷新尚未实现，属于 V1-03。

结论：采用现有 Go 下载引擎的 HF 单文件来源适配，不直接包装未修改的官方 `hf download`。实际公开小文件下载和候选协议测试已通过；该结论不包含官方 CLI 的性能排名，也不等于已完成 HF 私有文件或 100 GiB 下载验收。

依据：[任务 V1-02](../../tasks/download-v1/02-huggingface-validation.md)、[固定官方源码核查](02-huggingface-primary-sources.md)、[ADR 0003](../../adr/0003-native-huggingface-source.md)。

## 1. 两条路线的比较

| 约束 | Go 来源适配 | 未修改的官方 Hub/Xet 高层下载 |
| --- | --- | --- |
| GET／POST | 当前引擎与验证程序只发 GET；元数据可采用 GET 或官方 POST 文件信息接口 | 固定 SDK 单文件元数据路径明确发 HEAD，不符合项目限制 |
| 有效断点 | 继续使用现有 `.part`、实际长度核对、原任务恢复与不覆盖发布 | 固定版本的 UUID `.incomplete` 在失败路径清理，不能直接作为本应用跨重启断点 |
| 并发 | 来源请求由应用工作线程与后续统一资源额度控制；候选调用者映射有实测 | Xet 可配置传输流并发，但 CLI 文件并发与单文件／全部 HTTP 请求额度不同 |
| 凭据 | 凭据只用于可信来源解析，数据请求不携带长期 Token；原型已验证隔离边界 | SDK 支持环境输入，但默认文件存储不等于 Windows 凭据保护，还需隔离其配置行为 |
| 取消与退出 | 复用应用上下文；候选刷新及等待者取消测试通过 | 有调用内重试与中止机制，不能据源码直接证明符合本应用重启恢复语义 |
| 依赖与缓存 | 无新增第三方依赖或后台进程；传输仍只使用本应用分块与合并文件 | 需要额外 SDK／Xet 运行和缓存管理；实际 Windows 内存、取消及缓存命中未测 |

比较固定在 `huggingface_hub 2.5.0`（提交 `58c96d05d1e7e5f2b0c9580954a73a896425d47d`）及 `hf-xet 1.8.0`（提交 `e551f0a75f989b8ee1a474c5f83c80ad4903f84d`）。[官方 HEAD 请求源码](https://github.com/huggingface/huggingface_hub/blob/58c96d05d1e7e5f2b0c9580954a73a896425d47d/src/huggingface_hub/file_download.py#L1684-L1687)及[临时文件生命周期](https://github.com/huggingface/huggingface_hub/blob/58c96d05d1e7e5f2b0c9580954a73a896425d47d/src/huggingface_hub/file_download.py#L1986-L2063)已足以否决原样包装本期高层 CLI，无须为了这一决定安装它或使用真实 Token。

这不表示 Xet 没有价值、没有并发设置或完全不支持重试。当前选择是为了满足本应用已确认的接口、存储和资源约束；不维护一份仅为替换 HEAD 和改写断点语义而存在的 SDK 分叉。

## 2. 真实公开来源实验

使用匿名 GET 获取固定公开测试仓库元数据，选择有 LFS SHA-256 的小文件，然后直接调用当前正式 `transfer.Engine.Probe`、`Run` 和最终文件发布路径。没有读取环境中的 HF Token、SDK 凭据文件或真实任务库，没有加载执行模型内容。

| 项目 | 实测 |
| --- | --- |
| 仓库 | `hf-internal-testing/tiny-random-bert` |
| 文件 | `pytorch_model.bin` |
| 固定提交 | `f171d7baecaf37b5da5a3616d8833b9969753535` |
| 预期／实际长度 | 540,217 字节 |
| 官方 LFS SHA-256／实际 SHA-256 | `9922e8996d0c7e24c7f4e7a5d9c5b7303549f4ee94de0f1138b103014b51be13`，完全一致 |
| 初始 resolve 响应 | HTTP 302，提供 X-Repo-Commit、X-Linked-ETag、X-Linked-Size |
| 本次重定向主机 | `us.aws.cdn.hf.co`，证据未保存完整签名地址 |
| 正式引擎 | 32 个分块，沿用当前最多 8 路工作线程 |
| 引擎阶段已发送请求 | httptrace 计 66 次，包含探测与正文的重定向；不含此前元数据读取和独立头检查 |
| 整个验证耗时 | 4.377 秒，包含元数据、探测、下载和哈希；不作为吞吐基准 |

证据：[public-download.json](../../../artifacts/download-v1/02-huggingface/public-download.json)。文件下载在项目 `.cache/hf-validation/public-*` 的专属目录；未替换现用 EXE，未接触 `data/`。

### 必须分开的三种标识

本样本的来源 `X-Linked-ETag` 与 LFS SHA-256 相同，而最终 CDN ETag 是 `75402e74462600f62ca4a08b91c9218f36075860d5f6d7eb07f4c29ed7fa4ad6`。后者在本次探测中与 `X-Xet-Hash` 相同，**不是最终文件 SHA-256**。不能把这个样本关系推广为所有 CDN 的固定契约。

V1-03 分别保存：仓库／文件／固定提交的稳定身份、带类型的内容摘要（若来源提供），以及终端 HTTP 响应的传输验证器。普通 Git blob OID、LFS SHA-256 和 Xet 哈希不能混为一种摘要。官方也分别读取来源头和 Xet 元数据，见[来源字段](https://github.com/huggingface/huggingface_hub/blob/58c96d05d1e7e5f2b0c9580954a73a896425d47d/src/huggingface_hub/file_download.py#L1690-L1704)与[Xet 元数据](https://github.com/huggingface/huggingface_hub/blob/58c96d05d1e7e5f2b0c9580954a73a896425d47d/src/huggingface_hub/utils/_xet.py#L48-L79)。

本样本的签名策略观察到时间限制，没有观察到字节范围条件。它证明一条实际普通 HTTP 路径可用，不能证明所有 HF 链接都没有范围签名限制，也不能把“破解 CDN 签名”当作已完成能力。

## 3. 受控候选协议验证

原型只放在测试文件中，通过进程内回环桥把候选来源接到未修改的正式传输引擎；桥用于验证，不作为生产架构，也不增加产品后台服务。解析端使用明确的假 Token，数据端是不同 origin。短期地址仅存在于测试内存。

| 场景 | 通过证据 |
| --- | --- |
| 八路旧签名同时失效 | 服务端观察 8 个旧地址请求；只进行 1 次来源解析；32 个有效范围完成下载 |
| 有效断点复用 | 首块先保留 4 字节，经正式 Reconcile 后恢复；新正文请求无零起点，最终内容哈希匹配 |
| 同名目标保护 | 完整块再次发布遇到原目标时失败，不覆盖；也没有额外正文请求 |
| 来源内容改变 | commit／内容摘要／大小不同即拒绝更新来源身份，原代际保留 |
| 解析权限撤销 | 并发等待者共享本周期的失败结果，只请求解析端一次 |
| 普通未过期 403 | 直接反馈，不触发签名刷新 |
| 凭据边界 | 数据端收到的 Authorization 始终为空；解析端的外部重定向不被跟随 |
| 刷新取消 | 负责刷新及等待刷新的调用者均在取消后结束；服务端关闭不遗留工作 |
| 并发映射 | 1／8／16／32 个调用者对应服务端正文活动峰值 1／8／16／32，无隐藏下载线程 |

证据：[contract-tests.txt](../../../artifacts/download-v1/02-huggingface/contract-tests.txt)。上述测试及链接规范化测试通过 `-race`，专项 `go vet` 通过；加入验证包后的全仓 Go 测试与静态检查通过，见 [集成检查](../../../artifacts/download-v1/02-huggingface/integrated-go-tests.txt)。

并发映射是候选请求层的服务端活动数，不是 TCP 连接抓包，也不是已实现的桌面并发设置。单次地址刷新可能增加元数据请求；V1-04 必须将其纳入应用总额度和可取消等待，不能只数正文工作协程。三任务联合调度仍待产品整合后验收。

## 4. V1-03 的链接契约

拟支持下列明确模型文件入口，协议原型已经覆盖规范化及拒绝分支：

```text
https://huggingface.co/<仓库>/resolve/<revision>/<文件子路径>
https://huggingface.co/<仓库>/blob/<revision>/<文件子路径>
```

仓库可以是 `owner/name` 或单段历史仓库名。`blob` 转成 `resolve`；页面锚点及 `download=true/false` 不作为长期资源身份。包含斜杠的 revision 需以单个编码路径段输入，例如 `refs%2Fpr%2F1`，不得误拆成文件目录。仓库名和模式词造成多个有效路径解释时，原型拒绝猜测；生产解析需要取得明确仓库身份后才能处理这类歧义。

仅将精确 `https://huggingface.co` 识别为本期 HF 来源；拒绝用户信息、任意端口、相似恶意域名、路径穿越、含 Token 查询的 HF 特殊入口以及没有明确文件的仓库／目录地址。首次只覆盖模型，不扩展 datasets、spaces 或 `hf://`。

CDN 签名直链可以继续按普通 HTTP 链接处理，但不能仅从临时 CDN 路径推导仓库、commit 或自动刷新能力。普通文件直链功能不因本期 HF 来源识别而取消。

### 固定身份、重定向与签名

1. 新任务解析用户 revision，取得可信完整 commit 和目标文件信息，再固定到该提交；后续继续和签名刷新不得悄悄跟随变化后的 `main`。
2. 使用 GET 元数据或 GET Range 探测，逐跳保留来源版本信息。HF Token 只发送到精确可信 origin；离开该 origin 时剥离认证与 Cookie，拒绝降级、用户信息或无界跳转。
3. 终端 CDN ETag 用作 If-Range；内容摘要另存并保留其算法类型。若传输 ETag 变化，不能在未核实固定内容身份前直接替换已保存校验器。
4. 已知过期的旧地址遭拒时，按来源身份与地址代际协调一次刷新，再核对版本。没有过期证据的 403 不自动刷新；无法确认的失效、权限错误或新地址再次失败有界停止。
5. 地址签名是否允许其他 Range 不能靠文件大小猜测。生产实现须按签名适用范围缓存；范围绑定或不明时为具体请求取得地址。测试中的“一次刷新供八路复用”只证明同一可共享签名代际，不承诺八个不同范围的签名永远只需一次签发。
6. 同一恢复周期共享刷新失败；手动重试可建立新的来源会话。来源刷新与普通重试共用有限预算，暂停退出取消网络和等待，不叠加隐蔽的无限重试。

## 5. 接入及兼容约束

V1-03 增加任务级来源适配接口，普通 HTTP 仍走现有逻辑；HF 在同一引擎的请求边界提供身份验证和临时地址解析。来源模块不另开任务队列、不拥有另一个最终文件缓存、不引入测试用回环桥。

任务只持久化非敏感来源身份及凭据引用；Token 由 Windows 凭据保护机制负责。可共享解析状态的锁只保护代际和等待通知，不持锁执行网络。生产实现还需完成准确的异常分类、重定向校验、请求资源额度及任务退出归属；测试原型不能直接当作完整产品模块复制。

旧普通 URL 任务不自动补上当前 `main` 的 commit，也不把最终 CDN ETag猜作 LFS 摘要。优先保留原入口和断点校验；只有能够证明来源身份时才建立新映射，不能借新适配清空旧数据。格式新增字段、凭据替换／清除、刷新过程重启及写入失败，均由 V1-03 按已确认兼容 ADR 联合验证。

磁盘仍由本应用管理：当前分块加最终合并逻辑在同盘时需要接近两份文件的逻辑空间，另计文件系统开销。没有新增 HF SDK 下载缓存；本次小文件不能证明 100 GiB 空间、吞吐或内存达标。

## 6. 复现入口

在项目根目录执行，公开下载程序只会取固定测试仓库中至多 4 MiB 的单文件：

```powershell
. ./scripts/env.ps1
$hfOverlay = ./scripts/prepare-go-overlay.ps1 -CompilerRoot $env:GOROOT
go run -overlay $hfOverlay ./scripts/hf-validation
go test -overlay $hfOverlay ./scripts/hf-validation -count=1 -timeout=30s -v
```

竞态验证使用项目已有 C 编译器，过程与 `scripts/test.ps1 -Race` 相同。`go test ./...` 只运行本地受控测试，不会执行公开下载程序的 `main`。原型源码：[公开下载入口](../../../scripts/hf-validation/main.go)、[来源协议测试](../../../scripts/hf-validation/source_contract_test.go)、[链接契约测试](../../../scripts/hf-validation/link_contract_test.go)。

## 7. 未验证范围

- 没有真实私有／受限账户测试，也未查找用户本机 Token。受控权限测试不替代真实 HF 验收。
- 没有等待真实 CDN 地址数小时过期；刷新行为来自受控失效测试。真实刷新和不同签名约束由 V1-03 补验。
- 没有安装或运行官方 CLI／Xet，因此没有其 Windows 内存、取消、缓存命中或速度比较；否决依据是固定源码中的硬约束冲突。
- 没有新增产品 Token 入口、32 路设置或高并发资源预算验收，也没有执行 100 GiB 下载。

上述限制不阻止本期选择 Go 来源适配，但必须保留在后续实现和验收清单中，不能将 V1-02 标记完成解释为 V1-03 已交付。
