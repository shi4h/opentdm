# V1-03：HuggingFace 单文件、凭据与地址恢复

日期：2026-12-02。状态：实现完成；受控集成、真实公开来源和程序化原生窗口自检通过。真实受限账号、人工键鼠及完整三档 DPI 验收未完成，不能据此宣称本项全部验收通过。

依据：[任务 V1-03](../../tasks/download-v1/03-huggingface-downloads.md)、[规格 R03](../../specs/download-v1.md)、[来源路线决策](../../adr/0003-native-huggingface-source.md)。本轮没有实现 32 路配置、批量管理或 100 GiB 验收。

## 已实现行为

| 能力 | 当前行为 |
| --- | --- |
| HF 文件输入 | 接受明确的模型 `blob`／`resolve` 文件链接，编码 revision 与子目录分别解析；拒绝仓库根、含 Token 查询及歧义路径 |
| 固定文件身份 | 新任务读取文件元数据并固定完整 commit，保存仓库、路径、原 revision、带类型摘要和大小；继续时不追随变化后的 main |
| 传输 | 通过 `transfer.Requester` 接入原引擎，继续复用实际分块、有限重试、暂停、合并和不覆盖发布；没有回环代理或独立下载子进程 |
| 临时地址 | 每个实际 Range 从固定来源获取适用签名，逐跳只用 GET；不将一个探测范围的签名复用到其他范围 |
| 过期恢复 | 数据端 403 且地址含已过期的数值 Expires 时协调重查固定身份；同一代际只解析一次，本次调度最多三个成功刷新代际，单次请求至多重取一次地址 |
| 权限反馈 | 区分未配置 Token、无效或失效 Token、权限不足、受限模型申请、来源不存在等；不回显错误正文 |
| 内容完整性 | 来源提供 LFS SHA-256 时，合并过程中同步计算并核对，匹配后才发布；Git blob OID 和 CDN ETag 不冒充原始文件 SHA-256 |
| 凭据入口 | 侧栏“HF 凭据”懒创建模态表单，支持保存／替换／清除、就近错误和配置状态；保存或关闭后撤掉输入，重开不回显 |

模块位于 `internal/huggingface/`；`internal/credentials/` 管理本 profile 凭据；任务管理器只组合来源身份与既有引擎。普通 URL 不经过 HF 认证，历史没有 `huggingFace` 字段的任务继续原下载路径，不按当前分支自动迁移。

## 凭据与响应边界

Token 使用 Windows 当前用户 DPAPI，以当前 profile 规范化路径作为附加熵，密文原子写入 `hf-token.bin`。任务库只保存来源身份，HF 任务隐式使用本 profile 的默认凭据；不读取 SDK、浏览器或环境中的既存 HF Token，也不支持本期范围外的每任务独立账号。

DPAPI 不使用机器级共享标志，并禁止系统交互提示；系统返回缓冲复制后清理并释放。原子替换失败保留旧设置，解密／格式异常只返回受控错误。由于绑定 profile 路径和当前用户，移动数据目录或换用户后可能需要重新设置。实现依据：[Microsoft CryptProtectData](https://learn.microsoft.com/en-us/windows/win32/api/dpapi/nf-dpapi-cryptprotectdata)、[CryptUnprotectData](https://learn.microsoft.com/en-us/windows/win32/api/dpapi/nf-dpapi-cryptunprotectdata)。

每次可信 HF origin 请求读取当前设置，替换／清除对后续请求生效；已经建立的响应可以完成，清除本地设置不等于向服务端撤销令牌。数据端不附加长期 Token 认证头或 Cookie，也不继承 HTTP client 的 Cookie jar；拒绝降级、URL 用户信息与无限重定向。元数据只允许精确同源跳转，正文地址逐跳重新判断认证边界。

元数据读取限 4 MiB、单次 30 秒；创建和恢复探测整体有界。正文没有新增全文件短超时，仍使用原引擎的无数据超时，避免大文件持续传输被四十秒一类总截止打断。

## 恢复与兼容

版本 1 任务库新增可缺省的 `huggingFace` 身份对象。加载只验证本地字段，不联网、不解密或自动补来源身份。新 HF 任务的 `url` 是不含凭据的固定提交直链，短期 CDN URL 不落盘。

继续时重新验证已保存的固定内容身份。确认同一内容后，可以采用新的 CDN 校验器，但保留原自定义文件名和分块；保存失败回退旧元数据。下载过程中仍严格检查当次 HTTP 校验器，若 CDN 更换验证器而不能在当前传输继续，明确停止并由手动重试重新校验，不直接混用不同响应。

刷新失败在当前调度中共享，后续调用不会反复请求同一失效地址；手动重试创建新来源会话。普通 403、未知过期格式、新地址仍被拒绝、权限撤销或固定身份变化都不会无界刷新。当前自动过期识别明确限定为数值 `Expires`，不是任意签名格式的通用修复器。

## 自动化与公开来源验证

| 验证 | 结果 |
| --- | --- |
| 真实 DPAPI 保存、重载、替换、清除与 profile 隔离 | 通过；假 Token 不出现在密文文件中，损坏／超大文件受控报错 |
| 正式 HF 来源八路同时过期 | 通过；初始解析加一次刷新共两次元数据读取，八个旧地址拒绝，原有效前缀保留，最终字节一致 |
| 范围签名与认证隔离 | 通过；夹具逐 Range 签发，错误范围会失败；CDN 没有 Authorization 或 Cookie |
| 固定身份变化、撤权、普通 403 与刷新取消 | 通过；不改写旧前缀，不出现刷新风暴，取消结束所有等待 |
| 正式管理器新增、暂停、重载、替换和清除凭据 | 通过；启动不联网，旧任务身份、自定义名称及有效进度保留，main 变化不影响固定版本 |
| 长度正确但内容损坏 | 通过；LFS SHA-256 不匹配时不发布最终文件 |
| 全包 Go 竞态与静态检查 | `./scripts/test.ps1 -Race` 通过 |
| 前端语法与行为 | `./scripts/test-frontend.ps1`，14 项通过 |

证据：[Go 检查](../../../artifacts/download-v1/03-huggingface/go-race.txt)、[最终保护场景](../../../artifacts/download-v1/03-huggingface/final-targeted-tests.txt)、[前端检查](../../../artifacts/download-v1/03-huggingface/frontend-tests.txt)。测试夹具 `internal/hftest/` 仅被测试引用，不进入产品来源逻辑；没有使用 V1-02 的候选回环桥替代正式请求。

实际公开来源通过正式 `Manager.Add` 下载：

- 仓库 `hf-internal-testing/tiny-random-bert`，文件 `pytorch_model.bin`。
- 固定提交 `f171d7baecaf37b5da5a3616d8833b9969753535`。
- 实际长度 **540,217 字节**，最终 SHA-256 与来源 LFS 摘要同为 `9922e8996d0c7e24c7f4e7a5d9c5b7303549f4ee94de0f1138b103014b51be13`。
- 完成后再次执行真实固定身份恢复校验，通过；全程使用新建匿名 profile。

见 [管理器公开下载及重新校验](../../../artifacts/download-v1/03-huggingface/public-managed.json)。`mode=manager` 未装请求计数器，因此不报告请求数；时间包含元数据和核对，不作为吞吐基准。

复现：

```powershell
. ./scripts/env.ps1
$overlay = ./scripts/prepare-go-overlay.ps1 -CompilerRoot $env:GOROOT
go run -overlay $overlay ./scripts/hf-validation -managed -output artifacts/download-v1/03-huggingface/public-managed.json
```

## 原生窗口自检与修复

先尝试 Orca 的后台控件操作；“HF 凭据”入口没有可用后台动作，Windows 随后拒绝将测试窗口置前，工具明确没有发送鼠标输入。没有把该能力错误解释为用户未授权，也未继续重复前台点击。

随后使用独立 Go overlay，仅在专属 QA profile 注入[页面自检脚本](../../../artifacts/download-v1/03-huggingface/desktop-selftest.js)和[自检启动器](../../../artifacts/download-v1/03-huggingface/probe-selftest.go.txt)。脚本触发真实页面按钮事件、表单提交与正式 Wails 绑定，读取真实原生窗口截图；没有 mock 后端，也没有修改正式 `probe.go`。这证明程序化 UI 与后端联动，不等同于人工鼠标／键盘操作。

初轮自检发现快速关闭并重开时，异步旧 `close` 事件使新读取失效，窗口停在“正在处理”。已在关闭回调中识别当前已重新打开的对话框，避免旧事件清空新输入、撤销读取或抢焦点；[修复前失败](../../../artifacts/download-v1/03-huggingface/qa-before-fix.json)保留。另将清除按钮的启用依据改为真实存储状态，输入错误不再被误认为已有凭据。

最终在产品最小逻辑窗口 720×460 下执行相同自检，实际截图为 1080×690 像素；默认尺寸也做了初轮显示检查。未修改系统缩放，不能把像素比例当成三档原生 DPI 通过证明。

| 阶段 | 结果与证据 |
| --- | --- |
| 未配置 | 状态明确、清除禁用、关闭按钮有焦点；[截图](../../../artifacts/download-v1/03-huggingface/ui-final-empty.png) |
| 输入格式错误 | 就近红色错误、输入焦点恢复、清除仍禁用；[截图](../../../artifacts/download-v1/03-huggingface/ui-final-invalid.png) |
| 假 Token 保存 | 正式绑定保存成功、输入清空，自检检查密文不含假 Token 原文；[状态](../../../artifacts/download-v1/03-huggingface/qa-final-saved.json) |
| 立即关闭重开 | 配置状态恢复，不回显、不永久忙碌；[截图](../../../artifacts/download-v1/03-huggingface/ui-final-reopened.png)、[状态](../../../artifacts/download-v1/03-huggingface/qa-final-reopened.json) |
| 清除 | 正式绑定清除成功，密文文件不存在；[截图](../../../artifacts/download-v1/03-huggingface/ui-final-cleared.png)、[状态](../../../artifacts/download-v1/03-huggingface/qa-final-cleared.json) |
| 页面提交公开文件 | 清除假 Token 后匿名下载，显示完成且磁盘哈希一致；[截图](../../../artifacts/download-v1/03-huggingface/ui-final-public-completed.png)、[文件核对](../../../artifacts/download-v1/03-huggingface/qa-final-verification.json) |
| 结束 | 自检报告 passed，并通过页面正常关闭；测试进程及专属 WebView2 无残留；[清理记录](../../../artifacts/download-v1/03-huggingface/qa-cleanup.json) |

假 Token 只用于本机设置验证，在公开请求前已清除，没有把它发送给真实 HF 来源。初轮失败 profile 的假凭据也已清理；真实用户数据与其他应用凭据未读取或修改。

完整程序化自检可通过 [run-desktop-selftest.ps1](../../../artifacts/download-v1/03-huggingface/run-desktop-selftest.ps1)重放。脚本每次创建新测试 profile，构建独立 QA EXE，逐阶段断言、抓取原生窗口并验证最终文件；不操作现用 EXE 或真实任务库。

## 构建与未完成验收

候选 `build/bin/OpenTDM-v1-03.exe` SHA-256：`65292AA4451F045D5DA088C418F6F76BD77B93B13DFE17D36AD16EE73F249972`。

独立 QA 构建 SHA-256：`51A12A971B13197CE034583E9F9F4235328242F5ABB3101DAB7FC6D12278552A`。两者业务代码和界面一致，后者额外注入测试启动器；不能将后者冒充未插桩的发布构建。现用 `OpenTDM.exe` 未替换。

仍待验证：真实私有／受限账号、真实 CDN 长时间过期、人工键鼠操作、100%／125%／150% 完整 DPI、低内存与 100 GiB 联合验收。本轮不寻找用户 Token，也不为测试自行申请权限。上述缺口与当前已通过项目分开记录，后续按 V1-08 统一补验。
