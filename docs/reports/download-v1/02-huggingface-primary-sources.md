# V1-02：HuggingFace 官方资料与固定版本源码核查

日期：2026-12-02。本文是路线验证的一手资料输入，区分源码事实与工程推论；没有安装 SDK、运行官方 CLI、下载模型、读取本机 Token 或测试真实受限账户。公开下载与受控故障实验结果由主验收报告另行记录。

## 结论

建议本期优先验证并采用现有 Go 引擎的 HF 单文件来源适配，不直接包装未修改的 `hf download`。明确冲突是官方单文件元数据路径使用 HEAD，而项目限定 GET／POST；此外，当前固定版本的高层下载实现会在失败退出时清理其唯一临时文件，不能当作 OpenTDM 已有有效前缀的直接恢复后端。以下是源码层结论，不是两条路线的速度或内存实测排名。

官方 Xet 并发可以配置，不能笼统声称“不能限制并发”；但传输流额度不等于所有 HTTP 请求或 TCP 连接数量，CLI 参数也不等于单文件连接数。即使修补 HEAD，仍须验证暂停、缓存、凭据及进程组资源语义。

## 固定版本

| 项目 | 本次查到的稳定版本 | 固定源码 |
| --- | --- | --- |
| `huggingface_hub` | 2.5.0，要求 Python ≥3.10 | 提交 `58c96d05d1e7e5f2b0c9580954a73a896425d47d`；Git tag `v2.5.0` 的注解对象为 `5521e5151fe80bbef410db8fea0e821c7e201b83`，上述为解引用提交 |
| `hf-xet` / `xet-core` | 1.8.0 | `v1.8.0` 指向 `e551f0a75f989b8ee1a474c5f83c80ad4903f84d` |

版本依据：[Hub PyPI 元数据](https://pypi.org/pypi/huggingface_hub/json)、[Hub 发布页](https://github.com/huggingface/huggingface_hub/releases/tag/v2.5.0)、[Xet PyPI 元数据](https://pypi.org/pypi/hf-xet/json)、[Xet 发布页](https://github.com/huggingface/xet-core/releases/tag/v1.8.0)。提交通过公开仓库 `git ls-remote` 查询固定标签获得；GitHub REST 的一次查询遇到匿名限流，未为此寻找或使用访问令牌。

## 下载方法、取消与前缀

| 事实 | 对 OpenTDM 的含义 | 固定版本依据 |
| --- | --- | --- |
| CLI 只有一个明确文件参数时调用 `hf_hub_download`；`max_workers` 传给多文件 `snapshot_download` 路径 | `hf download --max-workers 8` 不能用来证明单文件有八路工作，也不能证明遵守应用总额度 | [CLI 源码](https://github.com/huggingface/huggingface_hub/blob/58c96d05d1e7e5f2b0c9580954a73a896425d47d/src/huggingface_hub/cli/download.py#L162-L198) |
| `get_hf_file_metadata` 发 HEAD | 未修改 SDK 的常规冷下载路径不符合本项目 GET／POST 约束；有缓存时跳过请求不消除这项冲突 | [元数据请求](https://github.com/huggingface/huggingface_hub/blob/58c96d05d1e7e5f2b0c9580954a73a896425d47d/src/huggingface_hub/file_download.py#L1684-L1687) |
| 下载使用带 UUID 的 `.incomplete`，以 `wb` 打开，`finally` 清理失败临时文件 | 不能假定终止 CLI 后其临时文件等价于本应用可复用的 `.part`；强制终止留下的文件也没有由此获得可重用契约 | [临时文件生命周期](https://github.com/huggingface/huggingface_hub/blob/58c96d05d1e7e5f2b0c9580954a73a896425d47d/src/huggingface_hub/file_download.py#L1986-L2063) |
| 底层 `http_get` 有当前调用内的 Range 重试；`xet_get` 捕获 KeyboardInterrupt 后中止 Xet session | “SDK 完全不支持恢复”同样不准确；这些机制不同于重启后的任务断点恢复，Windows 进程取消效果尚未实测 | [HTTP 读取与重试](https://github.com/huggingface/huggingface_hub/blob/58c96d05d1e7e5f2b0c9580954a73a896425d47d/src/huggingface_hub/file_download.py#L339-L496)、[Xet 中止](https://github.com/huggingface/huggingface_hub/blob/58c96d05d1e7e5f2b0c9580954a73a896425d47d/src/huggingface_hub/file_download.py#L589-L604) |

## 链接与资源身份

官方 `hf_hub_url` 以仓库、文件名和 revision 生成 `/resolve/<revision>/<filename>`，对 revision 单独编码；revision 可以是分支、标签或完整提交。分支会变化，因此应将用户来源与固定提交分别记录，后续刷新不能无条件追随新的 `main`。`/blob/` 是页面入口，应在应用中解析后转换为文件下载身份，不能将 HTML 当正文；包含斜杠的 revision 与文件子路径不能靠未经验证的简单分割猜测。[URL 构造源码](https://github.com/huggingface/huggingface_hub/blob/58c96d05d1e7e5f2b0c9580954a73a896425d47d/src/huggingface_hub/file_download.py#L212-L296)、[官方 revision 说明](https://huggingface.co/docs/huggingface_hub/en/guides/download#from-specific-version)

GET 元数据接口可采用 `/api/models/<repo>/revision/<revision>?blobs=true` 的模式；SDK 的 `model_info(files_metadata=True)` 也使用 GET。其文件信息区分 Git blob OID 与 LFS `sha256`，不能拿普通 Git blob SHA-1 或 Xet 文件哈希直接当原始文件 SHA-256。[GET 模型元数据源码](https://github.com/huggingface/huggingface_hub/blob/58c96d05d1e7e5f2b0c9580954a73a896425d47d/src/huggingface_hub/hf_api.py#L3217-L3233)、[LFS 类型定义](https://github.com/huggingface/huggingface_hub/blob/58c96d05d1e7e5f2b0c9580954a73a896425d47d/src/huggingface_hub/hf_api.py#L322-L325)、[文件信息定义](https://github.com/huggingface/huggingface_hub/blob/58c96d05d1e7e5f2b0c9580954a73a896425d47d/src/huggingface_hub/hf_api.py#L650-L678)

官方元数据读取优先 `X-Linked-Etag`，另取 `X-Repo-Commit`、`X-Linked-Size` 和 Location；这些是资源身份与临时传输地址的不同信息。Go 方案可以研究 GET / Range 探测保留跳转各阶段的信息，但 HEAD 路径源码不能证明 GET 的真实响应完全一致，必须由公开来源实验确认。[响应字段源码](https://github.com/huggingface/huggingface_hub/blob/58c96d05d1e7e5f2b0c9580954a73a896425d47d/src/huggingface_hub/file_download.py#L1690-L1704)

最终 CDN 的 ETag 应单独作为 HTTP 验证器保存，不应覆盖来源的内容身份字段；SDK 对 `X-Xet-Hash` 也另行建模。主验收实验报告的“某次 CDN ETag 与 Xet 哈希相等”只能作为样本事实，目前没有找到支持将它推广为所有来源契约的官方证据。[Xet 哈希解析](https://github.com/huggingface/huggingface_hub/blob/58c96d05d1e7e5f2b0c9580954a73a896425d47d/src/huggingface_hub/utils/_xet.py#L48-L79)

Xet 官方提供 Git LFS 兼容桥，允许传统客户端取得文件 URL，无须自行实现全部 Xet 重建协议。这支持采用普通 HTTP 文件路线的可行性，但不能代替对具体来源 Range、版本和签名行为的验证。[官方兼容说明](https://huggingface.co/docs/hub/en/xet/legacy-git-lfs)

## 签名刷新与认证边界

SDK 元数据解析只跟随同源或配置的可信 Hub 源跳转；跳到非 Hub CDN 时停止跟随并取元数据，普通 CDN 下载移除 Authorization。Go 实现应使用精确 origin 规则并限制重定向次数，不能用字符串包含 `huggingface.co` 判断可信，也不能把持久 HF Token 附到任意签名地址上。[跳转边界](https://github.com/huggingface/huggingface_hub/blob/58c96d05d1e7e5f2b0c9580954a73a896425d47d/src/huggingface_hub/utils/_http.py#L736-L811)、[移除认证头](https://github.com/huggingface/huggingface_hub/blob/58c96d05d1e7e5f2b0c9580954a73a896425d47d/src/huggingface_hub/file_download.py#L1827-L1837)

Xet 的 refresh route 返回短期 Xet token、过期时间和服务端地址，源码采用每键锁协调并发刷新，并通过 GET 获取。该机制可借鉴，但 Xet token 刷新不等同于普通 CDN 签名 URL 刷新；本轮未找到可以保证“任何 CDN 403 都是过期”的契约。[刷新、缓存与并发协调](https://github.com/huggingface/huggingface_hub/blob/58c96d05d1e7e5f2b0c9580954a73a896425d47d/src/huggingface_hub/utils/_xet.py#L109-L214)

权限失败应结合 Hub `X-Error-Code` 与来源阶段判断；SDK明确区分 GatedRepo、RevisionNotFound 等类别。普通 CDN 403 应由有界重新解析及固定资源版本比对判断能否恢复，不能无限刷新或隐式升级权限。[错误分类源码](https://github.com/huggingface/huggingface_hub/blob/58c96d05d1e7e5f2b0c9580954a73a896425d47d/src/huggingface_hub/utils/_http.py#L874-L901)

## Xet 并发、缓存与资源

当前官方文档明确存在 `HF_XET_FIXED_DOWNLOAD_CONCURRENCY`，固定自适应控制器的初始、最小和最大传输流额度；自适应默认下载上限为 64，另有文件并发额度。状态日志可辅助观察控制器，但不是本应用每任务全部 HTTP 请求或实时 TCP 数的证明。高性能开关同时改变并发与缓冲，不能仅用 `--max-workers` 或该开关实现 OpenTDM 的严格单任务／全局调度。[官方并发参数](https://huggingface.co/docs/hub/en/xet/using-xet-storage#adaptive-concurrency)

1.7.0 起下载缓冲按可用内存调整，官方说明还区分缓冲量及上限；这些配置值并非实测私有提交峰值。接入仍须固定参数并计入 Python、Rust 扩展、缓存及其他子进程，不能由“自适应”推断满足 250 MiB。[下载缓冲说明](https://huggingface.co/docs/hub/en/xet/using-xet-storage#download-buffers)

Hub 默认缓存与 Xet 缓存可分别配置；完成文件缓存、工作文件与 OpenTDM 最终文件不是同一所有权模型，直接包装可能产生附加磁盘副本或清理冲突。是否启用下载块缓存及实际占用需按固定工具版本测试，不能承诺被取消文件必定通过缓存零重传恢复。[Hub 环境变量](https://huggingface.co/docs/huggingface_hub/en/package_reference/environment_variables)、[单文件缓存语义](https://huggingface.co/docs/huggingface_hub/en/guides/download#download-a-single-file)

## Token 输入与存储

官方 `HF_TOKEN` 可覆盖本地 token 文件；源码会读取环境变量及默认凭据文件，保存函数将文本内容写入文件并设置权限，并非 Windows Credential Manager／DPAPI 的同等实现。OpenTDM 若复用 SDK，需显式隔离其配置和缓存、避免读取用户其他应用的凭据，且不能把 token 放在 CLI 参数中。[官方变量](https://huggingface.co/docs/huggingface_hub/en/package_reference/environment_variables#hf_token)、[读取源码](https://github.com/huggingface/huggingface_hub/blob/58c96d05d1e7e5f2b0c9580954a73a896425d47d/src/huggingface_hub/utils/_auth.py#L60-L75)、[文本写入源码](https://github.com/huggingface/huggingface_hub/blob/58c96d05d1e7e5f2b0c9580954a73a896425d47d/src/huggingface_hub/utils/_auth.py#L33-L47)

## 未验证与后续边界

- 没有官方 CLI／Xet 的 Windows 进程取消、真实峰值内存、缓存命中率或连接抓包实测，不给性能优劣结论。
- 没有真实受限账户验证，也没有查找本机既存 Token。
- GET 路线必须实测来源身份、完整内容、小范围 Range、重定向签名和恢复；已确认 HEAD 冲突足以拒绝“原样包装官方高层 CLI”，不必为这项否决安装整个工具链。
- 可借鉴 SDK 的资源身份、认证剥离、错误分类与刷新合并原则；保持本应用已有分块、任务及取消模型，是工程建议而不是已完成的 V1-03 功能。
