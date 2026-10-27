# Rig 迁移说明

后续外部协议迁移见 [ACP v1 接入](acp.md)。下文涉及的旧 RPC 已由 ACP 适配层替代，Rig 的模型与执行职责保持不变。

## 架构与职责

依赖固定为 Rig Core、Agent、HTTP/Reqwest 0.44.0，最低 Rust 版本为 1.99。
模型 HTTP 客户端使用现有 reqwest 0.13 的连接池和 Rustls。MCP 仍使用 rmcp。

```text
TUI / ACP 适配层 → Service → Rig AgentRun
                 ├─ CallModel → 统一模型服务 → Rig Provider
                 ├─ CallTools → Sparrow 工具协调器 → 权限 / 文件 / 命令 / MCP
                 └─ Done → 结束运行（消息和工具结果已保存）
```

- `core/model.rs`：对话、工作目录、当前指令和工具目录的应用层投影；上下文估算；标题、压缩和其他辅助请求。
- `core/model/rig_backend.rs`：选择 Rig Provider，检查调用前凭证，把临时增量和 Rig 的最终内容映射成 Sparrow 更新。没有 HTTP 协议编码、SSE 解码或 OAuth 请求算法。
- `core/model/rig_http.rs`：包装现有 Rig Reqwest 客户端，分别限制响应头等待和原始字节读取；SSE 注释和生命周期帧也算网络活动，不另写解析器。
- `core/service/generation.rs`：执行 `AgentRunStep` 的 IO 薄驱动。调用模型、执行工具、结束运行均由 Rig 的状态机决定，驱动不通过工具数量自行决定是否继续生成。
- `core/service/tool_coordinator.rs`：保留整批审批、文件冲突顺序、独立工具并发、取消和持久化失败后的安全收尾。
- `core/auth.rs`：Rig ChatGPT Authenticator 的产品生命周期包装，包括私有缓存、跨进程锁、原子提交和错误脱敏。
- `core/session.rs`：长期会话的唯一权威来源；`core/session/storage.rs` 实现单份消息及引用化存储。

### 为什么使用 AgentRun 薄驱动

已检查 0.44.0 发布版的高层 Runner、异步 Hook、动态目录、history patch 和流接口。
高层 Hook 支持审批和请求扩展，但工具执行接口按单个调用派发。现有 Sparrow 的工具合同是：

1. 整轮调用意图先持久化。
2. 整批权限检查完成后才启动工具。
3. 独立调用可以并发，冲突调用保持顺序。
4. 结果保存失败后，不再启动新调用，并继续等待已启动的文件操作安全结束。

直接采用高层工具派发会绕过现有批次协调边界。把一个批次隐藏在第一个工具的回调里、再缓存其余回调的结果，也会产生第二套工具生命周期。
因此使用 Rig 公开的 `AgentRun` / `AgentRunStep` / `ModelTurn` 接口与原协调器连接。未修改私有 API，也没有 Rig fork。
官网的 Hooks 页面标明它描述主分支 API；实现以 0.44.0 发布版源码为准。

## 模型和认证

`models.json` 中 `rigProvider` 可取：

| Rig Provider | `api` | 认证 |
| --- | --- | --- |
| `openai` | `openai-completions`、`openai-responses` | OpenAI API key / 环境变量；也允许明确无凭证的本地兼容服务 |
| `deepseek` | `openai-completions` | API key / 环境变量；使用 Rig 的 DeepSeek 适配 |
| `xiaomimimo` | `openai-completions` | API key / 环境变量；使用 Rig 的 Xiaomi MiMo 适配 |
| `chatgpt` | `openai-codex-responses` | 设备码 OAuth，或明确配置的 ChatGPT access token |

目录名称不必等于 Provider 名称。省略 `rigProvider` 时，`deepseek`、`xiaomi` / `xiaomimimo` 目录名称会选择对应适配，其他名称默认 OpenAI；订阅路由始终使用 ChatGPT。
目前没有对外开放 Rig 的 Anthropic、Gemini 等其他协议。

端点配置是完整 API 前缀：普通 OpenAI 通常为 `https://api.openai.com/v1`，订阅接入为 `https://chatgpt.com/backend-api/codex`。
所有模型实例按请求创建；一次任务固定其 Provider、模型和推理选择，不受 UI 临时切换影响。
推理设置转换为 Rig 的 portable generation options，由 Rig 做供应商映射。兼容服务的未知模型采用 `OnUnsupported::Ignore`，不保证供应商实际支持每个推理档位。

### OAuth 安全边界

- 默认路径是 `~/.config/sparrow/chatgpt-auth.json`，可通过 Provider 的绝对 `oauthCachePath` 指定。
- `/login` 使用配置中 `openai-codex` 的缓存路径。自定义名称的订阅 Provider 可指向同一个缓存；当前登录界面不提供多账户选择。
- 普通请求禁用设备码流程；缓存缺失、刷新失效都返回错误，不突然弹出登录。
- `apiKey: "$CHATGPT_ACCESS_TOKEN"` 是明确的静态订阅 token 接入，不使用 OAuth 缓存，也不自动刷新。它不是普通 OpenAI API key。
- Rig 自身的缓存写入是直接覆盖，刷新锁只在 Authenticator 实例内共享。Sparrow 在外层用稳定的跨进程文件锁、0600 暂存文件、fsync 和原子替换保证写入安全。
- 生成时刷新不能静默切换账户。失败、取消或错误响应不会覆盖原缓存。
- 每次请求从实际解析出的凭证固定来源指纹，用于历史回放和响应保存。生成期间另一个进程更换 OAuth 缓存，不会把响应标为新账户。
- 生成前认证（包括等待缓存锁和刷新）受 `requestTimeoutMs` 限制，取消仍立即生效。
- 拒绝缓存软链接和公开可读的 Unix 缓存。锁文件保留；文件存在不表示锁仍被占用。
- Rig 的原始认证错误和模型错误可能携带响应正文。Sparrow 不向日志/UI 传播这些正文，模型错误只暴露分类和 HTTP 状态；内容 telemetry 关闭。

## 执行行为

- 不接受截断、过滤、未知结束原因或没有完成的响应。Rig 默认可在 token 上限结束时执行完整调用，Sparrow 在 `ModelTurn` 接受前明确禁止此行为。
- 不完整 JSON、非对象工具参数、缺失/重复 Provider 调用 ID 不进入工具执行。完整但不符合工具 schema 的调用得到失败结果，不产生副作用。
- Rig 使用本轮实际声明的工具名称集合校验调用；未知或未声明的调用使整批工具跳过执行，并把错误反馈给模型继续处理。不自动修复工具名称。
- 模型响应和完整调用意图先保存，会话及检查点保存失败则停止，之后才进入审批和执行。
- 审批、模型请求、可取消工具都使用同一个任务取消令牌。协调器保留文件操作的安全收尾。
- 可恢复的连接失败、超时和截断最多重试三次；无 HTTP 状态码的上游错误也走此重试流程。有状态码的错误维持原重试分类，HTTP 429 仍直接报错、不自动重试。每次重放相同请求，撤销被放弃的临时文本、推理、调用和 usage；已执行工具不处于模型重试范围。
- 上游错误正文原样展示给用户，不脱敏、不截断；错误和重试详情只保留在运行时展示状态，不进入会话消息、工具反馈、压缩输入或模型可见的任务摘要。通用文件日志仍遵循既有脱敏策略。
- 每次 `CallModel` 都同步最新 MCP 目录、工具 schema 和工作目录，并执行 Sparrow 的压缩策略。当前完整指令取代请求头；不会重新猜测历史目录。
- MCP 小型结构化结果保持 JSON 类型，同时进入 TUI/RPC 展示及压缩文本；文本加序列化 JSON 共用 50 KiB 预算，超限 JSON 被省略并显示提示，保留文本、图片及原错误状态。图片仍使用独立大小策略及 Rig 媒体内容回传。
- 正常完成后用 Rig 的最终文本和推理校正临时增量，包括结束项重述和输出顺序变化；会话、UI/RPC、压缩及辅助生成使用一致内容。
- `requestTimeoutMs` 限制模型响应头等待；`streamIdleTimeoutMs` 按原始字节间隔计时，设为 0 时关闭响应体空闲超时，不影响取消。
- 所有运行更新先进入共享 Service 状态，TUI 和 RPC 不另建执行状态机。

## 会话和检查点

会话文件采用版本 3：第一行为目录元数据，第二行为 `payloads` 加 `record` 的单份快照。每条消息只有 `metadata` 和按角色区分的 `body`，不再同时保存扁平 assistant 正文及完整 `provider_state`。

完成的 assistant 消息保存可逆编码的 Rig head（canonical blocks、origin、stop、native fingerprint 和原生字段）。canonical 与 native 中重复的文本、推理、图片及紧凑 JSON 工具参数引用同一会话内负载；加载时还原完整 Rig 对象及 Sparrow 的运行时显示视图。中断增量或显示内容确实不同时，仅保存差异。无原生状态的消息保存规范消息体。

压缩只通过当前模型的普通推理请求生成明文摘要，不使用原生远程压缩端点。摘要采用独立的短 system prompt 和纯文本历史投影，不回放历史推理或私有状态；工具结果限长并标记，过大的输入按顺序分批汇总，不再通过跳过最旧消息来换取摘要空间。仅最终完整摘要可以提交，详情及与 pi / Codex 的对照见 [上下文压缩](compaction.md)。检查点通过消息 ID 引用已保留的用户文本；截断文本、图片省略等作为视图差异，明文摘要作为新内容。历史本地检查点仍支持回退。保存时只收集当前消息及所有剩余检查点使用的负载。旧原生远程检查点拒绝加载，不转换、不展开历史、不覆盖原文件。

回放仍要求目录名称、Rig Provider 配置、协议、端点/账户来源和模型相同。切换来源或模型不会发送原供应商的私有状态。Sparrow 不实现供应商编解码器，引用编码只属于存储层。

不再生成 `runs/<session-id>.json`：`AgentRun` 是运行时状态，其完整历史既不用于恢复，也不应作为第二份会话保存。重新打开会话仍由 Sparrow 修复未完成调用，避免重复副作用。
版本 1、2 会话明确拒绝加载并从列表排除，不迁移、不覆盖、不自动删除。格式细节见 [会话存储](session-storage.md)。未来升级 Rig 时仍需显式处理格式版本；不能假设其 serde 格式天然稳定。

## 当前格式与接口

项目尚未发布，不提供旧开发版本的兼容或迁移保证；以下以当前实现为准。

- 最低 Rust 版本为 1.99。
- Provider / Model 的 `compat` 字段及 `config.json` 的 `toolGrammars` 不再生效。`config.json`、`models.json`、`mcp.json` 和 `theme.json` 的未知字段（包括嵌套字段）会被忽略，已知字段仍进行类型和值验证，加载不改写现有文件。子代理 profile 等明确使用严格 schema 的输入仍拒绝未知字段。
- 旧 `auth.json` 不自动迁移、不删除。请通过设备码重新登录 Rig。浏览器 PKCE 和手工粘贴授权码已删除。
- Codex 配置必须使用新的完整端点前缀 `/backend-api/codex`。
- 会话格式统一升级至版本 3；所有版本 1、2 会话均拒绝加载，不需要兼容旧会话。
- 删除自研 Chat / Responses / Codex 编解码器、SSE/专用 WebSocket/zstd 传输、JWT/设备码/PKCE/刷新算法和模型—工具决策循环。
- 删除直接依赖 `async-openai`、`eventsource-stream`、`tokio-tungstenite`、`zstd`。依赖树中的 WebSocket crate 可能仍由 rmcp 引入，不代表保留旧模型传输。
- 旧 wire 实现细节测试移除；保留工具、权限、MCP、工作目录、取消、压缩、持久化、TUI/RPC 测试，并迁移对新格式的断言。

保留文件/命令工具、权限分析、MCP 管理器、会话、压缩、模型目录、工作目录/分支、标题、TUI 和 RPC。
模型目录继续使用现有公共元数据源，但登录不再触发特殊目录同步。

## 限制

- 所有生成（包括辅助生成）目前使用 HTTP/SSE；不接受服务忽略 streaming 请求后返回普通 JSON，不再提供旧 JSON fallback。
- 无原生 grammar/custom tools、供应商 tool-search/additional-tools 注入、旧 Codex WebSocket 增量上下文或 zstd。
- 结束事件及供应商字段接受范围由 Rig 发布版决定，不保留旧解析器的全部非标准别名或 finish-reason opt-out。
- OAuth 本次只验证模拟服务，不依赖真实账号。其他供应商和自定义代理仍需验证其实际支持的 Rig 方言。
- 不保存独立的 AgentRun 运行检查点；未完成工具必须保持“结果不确定”，不能自动再执行。

## 验证

模拟模型测试覆盖正常/异常结束、参数不完整、未知目录调用、保存后审批、批次取消、重试撤销、不重复工具、动态 MCP、图片、压缩、工作目录和固定模型选择。
新增模拟认证测试覆盖设备码流程、非交互失败、跨请求并发刷新、缓存权限、软链接拒绝、失败不覆盖原缓存和错误脱敏。
新增 Provider 测试通过本地 Responses 服务验证加密推理的保存/恢复与跨模型、跨目录隔离，以及生成期间账户缓存切换隔离、最终内容重述/排序、SSE 保活、响应头/原始字节超时和关闭空闲超时后的取消。MCP 测试覆盖结构化结果的大小边界和超限提示；本地监听端口自动分配，测试结束停止服务。

检查命令见 README 的 Development 部分。最终执行结果由交付消息报告，不以文档内容代替实际运行结果。

## Sources

- [Rig Core 0.44.0](https://docs.rs/rig-core/0.44.0/)
- [Rig Agent 0.44.0](https://docs.rs/rig-agent/0.44.0/)
- [Rig Hooks：页面标注为主分支 API](https://www.rig.rs/docs/concepts/hooks)
