# Subagents / background bash：语义与 review

## Subagent 协作

新增 `agent_collab`：持久化任务简报、版本化任务合同、依赖看板、发现/决策历史与定向消息。通过 `spawn_agent.task_id` 绑定任务；子代理提交不等于父模型验收，依赖只在验收后解锁。独立审查首轮隔离，消息驱动续聊有预算，旧 attempt 不可覆盖重派结果，停止后不会被消息复活。详见 [协作工具、示例与恢复语义](subagent-collaboration.md)。

主要用途是独立审查、上下文隔离的研究与真正独立的并行执行；研究/审查不要求必须有并行收益。委派前比较这些收益与交接、验证、整合和返工成本，不假定子模型与主模型能力相同。下文原有生命周期语义适用于普通未绑定任务的子代理；绑定任务的中断会撤销 attempt，必须显式关闭、重开任务、启动新执行者。

## Review 结论及修复

本次检查覆盖了任务注册表、子会话持久化、工具协调器、父子权限队列、进程组清理、TUI 状态/查看器和 ACP 权限路由。保留现有权限门、父会话隔离、禁止嵌套 agent、会话替换/退出清理等设计。

| 问题 | 影响 | 改进 |
| --- | --- | --- |
| 高：agent 回复直接截断，归档没有工具读取入口 | 无法找回不可重现的长报告 | 每轮结束自动导出完整回复和保留的 transcript；`view_agent` 分页读取，关闭后仍可读取归档 |
| 高：等待返回多份大报告；JSON 转义后还可能触发协调器 50 KiB 截断 | 上下文膨胀，甚至产生不可解析 JSON | 默认只返回 JSON 编码后不超过 512 字节的正文预览；完整内容走文件/分页；异常大元数据降级为有效 JSON，而不是切断 JSON |
| 中：运行中的新 turn 可能显示上一轮答案 | 将旧结果误认为当前进度 | 只显示最新用户输入之后的 assistant 内容，并提供 turn、阶段、待处理工具、完成数与时间戳 |
| 中：两类工具概念与职责不同 | 统一任务工具导致参数语义与返回值模糊 | 拆分为子代理（`spawn_agent`/`prompt_agent`/`wait_agent`/`view_agent`/`close_agent`）与后台命令（`bash`/`wait_background`/`view_background`/`stop_background`）两组独立工具，无别名；ID 绝不互通，底层共享注册表仅为内部实现 |
| 中：完成、续聊、中断、关闭混淆 | 不敢依赖续聊；前台取消曾把 agent 永久设为 closing | 明确同一会话的新 turn；中断可续聊，关闭不可重启；关闭返回 `closed` 与 `last_turn_status`，不把已完成报告改标为 cancelled；已关闭 agent 保留为注册表快照，任务列表与状态继续可见 |
| 中：只有 agent 自述，没有调用审计 | 难以核对证据来源 | 从实际持久化的 calls/results 生成统计，MCP 调用细分到服务/工具；完整参数和结果在 transcript 中 |
| 中：只有任一完成、300 秒上限 | 多任务/长调研需要不断重复 wait | `mode: "all"`、`until_done: true`，可取消等待，向 session observer 每秒发布心跳 |
| 中：两个调用并发关闭同一 shell，后者可能因 JoinHandle 已被取走而提前返回 | 返回“清理完成”时进程可能仍在退出 | 每个关闭调用先等待共享结果，再处理唯一 JoinHandle |
| 文档：声称取消仅影响“本轮创建”的子代理，但实现没有 turn ownership | 用户可能误判取消范围 | 明确实际范围为当前会话所有运行中的子代理；保持空闲 agent 不变 |

## 工具分组与推荐调用方式

Sparrow 将长时间运行的工作划分为两个独立的公开工具组，外部不存在通用的任务管理工具，也没有工具别名：

1. **子代理（Subagents）**：`spawn_agent`、`prompt_agent`、`wait_agent`、`view_agent`、`close_agent`。
2. **后台命令（Background commands）**：`bash`（带 `background: true`）、`wait_background`、`view_background`、`stop_background`。

两类任务的 ID **绝不互通**：向后台命令工具传入子代理 ID 或向子代理工具传入后台命令 ID 均会报错。两组工具在参数中统一使用 `id` / `ids` 字段名，ID 为标准 UUID 字符串（无前缀）。内部共享的任务注册表与状态中的 `backgroundTasks` 是保留 TUI 与状态快照的底层实现细节，不是外部统一的概念或接口。

### 1. 子代理工具组

默认由主代理直接完成任务。按影响、风险和不确定性判断，而不是机械地按文件数或代码行数判断：

| 分类 | 判断依据 |
| --- | --- |
| 小改动 | 只影响局部行为，不改变共享契约或安全边界，验证路径明确 |
| 大改动 | 改变共享契约/数据流、跨子系统行为，或关键安全/并发边界；即使行数少也可能属于大改动 |
| 简单问题 | 原因已知，有常规解法，例如明确的局部修复或配置调整 |
| 复杂问题 | 根因不明确，或多个约束相互影响，需要较深入的调查与推理 |

有明确并行收益的独立实质工作可以委派；大改动可以使用只读 reviewer，小改动不例行启动 review（用户明确要求除外）。主代理保留主要工作、整合与最终验证责任，遵守用户禁止使用子代理的要求。复杂不等于必须委派，也不要为了并行拆分紧密耦合的工作。

下面只是一个较大跨模块改动中独立调研任务的参数示例，不表示每次查看调用链都应启动子代理：

```json
{"message":"只读调研现有任务等待调用链，为后续接口修改确认影响范围；从 src/core/service/background.rs 开始，交付简短结论及文件引用，不改文件也不执行测试。","tools":["read"],"writable_paths":[],"mcp_servers":[]}
```

上例为 `spawn_agent` 参数。委派前应确认前置文件、接口和环境已就绪；任务消息要自包含，明确做什么、为什么、当前状态、输入、负责文件、交付标准和验证责任。显式使用 `tools`、`writable_paths`、`mcp_servers` 分配最小权限；只写文件的任务不要开放 Bash/MCP，路径限制不是其副作用的沙箱。不要让子代理回滚其他工作者的修改。

- **`spawn_agent`**：非阻塞启动子代理，返回子代理的 `id`（UUID 格式）。
- **`prompt_agent`**：在同一子代理会话历史中追加消息开始下一轮。子代理处于运行状态时默认拒绝，传入 `interrupt: true` 可先取消并等待当前轮清理后追加消息。无法重启已关闭的子代理。
- **`wait_agent`**：被动等待子代理。接收 `ids`（最多 6 个子代理 UUID 数组，必填且非空）。
  - 默认 `until_done: true`，无截止时间等待本轮完整结束（包括工具执行、最终回复与收尾）。中途的文本、思考、工具结果和进度通知不会结束等待。
  - 默认 `mode: "any"`（`"any"` 或 `"all"`）。只有显式设置 `until_done: false` 才启用有限等待，使用 `timeout_ms`（默认 10000，即 10 秒，最长 24 小时）；否则忽略 `timeout_ms`。
  - 返回 `agents` 数组和 `timed_out` 布尔值（仅 wait 工具返回 `timed_out`）。`timed_out: true` 时运行中代理的 `output` 仍是草稿，不是已完成回复。
  - 等待超时**不会**取消子代理。
  - 等待已关闭的子代理会立即返回终态 `closed`。
- **`view_agent`**：**仅限即时读取**（不接受 `wait_ms`、`until_done`、`mode` 等等待参数）。
  - 摘要列表：默认 `view: "summary"`，传入 `{}`（或可选 `id` / `ids`）返回当前会话中的子代理列表（`agents` 数组，包含运行中、已完成、失败、被中断及已关闭的子代理）。单次最多返回 64 项，顶层返回 `offset`（基于 0 的条目索引）、`total_count`（选中条目总数）与 `next_offset`（下一页条目偏移，末尾为 null）；带相同选择传入 `offset=next_offset` 翻页。`limit` 仅控制内容页，不控制摘要返回数量。列表为实时状态，增删条目时条目偏移不稳定；已关闭 agent 仍作为快照保留，不占活跃 slot。
  - 单项内容分页：传入单个 `id`，指定 `view: "reply"`（完整 Markdown 回复）或 `view: "transcript"`（完整会话 JSON transcript），配合 `offset` 和 `limit`（默认/最大 4096 Unicode 字符，遵循 `page.next_offset`）分页读取。
  - 已关闭的子代理在活跃注册表中保留为轻量 `ClosedAgent` 快照，状态为 `closed`（UI/列表中显示为 `Closed`），不占 slot，为只读状态，可通过 `view_agent` 分页查阅。父会话恢复后也可通过 `view_agent` 读取归档。
- **`close_agent`**：传入 `{"id": "<agent-id>"}` 或 `{"ids": ["<agent-id-1>", "<agent-id-2>"]}`（1–64 个不重复 UUID，`id` / `ids` 二选一），永久停止所选子代理，等待清理完成并释放 slot。在活跃注册表中保留为 `ClosedAgent` 快照。全部 ID 验证通过后才开始停止；单个 `id` 返回原有快照，`ids` 按输入顺序返回 `agents` 数组，单项清理报错不会跳过其余 agent。TUI 中多个 ID 显示为 `close::[id1, id2]`。

### 2. 后台命令工具组

后台命令通过在 `bash` 工具中指定 `background: true` 启动：

```json
{"command":"cargo test --locked","background":true,"timeout":600}
```

- **`bash(background: true)`**：启动后台 shell 进程组，返回后台命令的 `id`（UUID 格式）。
- **`wait_background`**：被动等待后台命令。接收 `id`（单个 UUID 字符串）或 `ids`（最多 64 个 UUID 的数组，不得同时传入两者）。
  - 默认 `timeout_ms: 10000`（10 秒，最长 24 小时），默认 `mode: "any"`（`"any"` 或 `"all"`）。
  - `until_done: true` 表示无截止时间等待。
  - 返回 `backgrounds` 数组和 `timed_out` 布尔值。
  - 等待超时**不会**取消后台命令。
- **`view_background`**：**仅限即时读取**（不接受 `wait_ms`、`until_done`、`mode` 等等待参数）。
  - 摘要列表：默认 `view: "summary"`，传入 `{}`（或可选 `id` / `ids`）返回当前会话中的后台命令列表（`backgrounds` 数组）。最多返回 64 项，提供顶层条目 `offset`、`total_count` 与 `next_offset`，同样通过 `offset=next_offset` 继续；`limit` 不控制摘要条数；列表为实时状态，增删命令时偏移不稳定。
  - 单项内容分页：传入单个 `id`，指定 `view: "output"`，配合 `offset` 和 `limit`（基于 Unicode 字符，遵循 `page.next_offset`）分页读取保留的 bash 输出（通常最多 2000 行/50 KiB）。
  - 若 bash 输出发生截断，`full_output_path` 指向私有完整日志文件，可用内置 `read` 读取。
- **`stop_background`**：`{"id": "<command-id>"}` 终止后台 shell 进程组，等待清理，并从任务列表中彻底移除。

### 等待策略

需要结果时优先使用 `wait_agent` 或 `wait_background` 单次等待，避免反复短轮询：
- 默认 `mode: "any"`：任一任务进入非 running 状态即返回；`mode: "all"` 要求全部所选任务进入非 running 状态。失败/取消也属于结束，不代表全部成功。
- `wait_agent` 默认等完整一轮结束，而不是等第一段文本或一次工具调用完成；`wait_background` 保留默认 10 秒的有限等待。显式传入 `collaboration_since` 仍表示选择提前接收协作通知，`reason: "collaboration_event"` 不代表所选代理结束。
- 取消等待不会取消底层任务。等待期间每秒刷新状态 revision（不是向模型流式发送中间 tool result）。

## 输出预览与导出文件

结果中 `output` 是**前缀预览，不是模型另外生成的语义摘要**。子代理收到“结论先行”的报告约定。`output_truncated`、`output_chars` 表示是否需要读取正文。agent 每轮结束（包括失败/中断）都会导出：

- `reply_path`：UTF-8 Markdown 完整回复；未产生回复时为空文件。
- `transcript_path`：JSON session，包括历史、指令、工具调用参数和保留的工具结果。
- 路径包含 agent ID 与 turn 编号；后续 turn 不覆盖旧 turn 的导出。
- 文件使用私有临时文件和原子替换，正常 Unix 权限为 0600，位于父会话的私有归档目录中；导出失败会显式记录为 agent error。

### 导出文件位置

默认路径为（`~` 是 Sparrow 使用的 home 目录）：

```text
~/.local/share/sparrow/sessions/<cwd-hash>/agents/<parent-session-id>/exports/
├── <agent-id>-1.md
├── <agent-id>-1.json
├── <agent-id>-2.md
└── <agent-id>-2.json
```

`<cwd-hash>` 是父会话 store 创建时使用的工作目录字符串的 SHA-256 前 24 个十六进制字符，不是当前 git commit 的 hash。`<agent-id>` 是标准 UUID 字符串；turn 从 1 开始。它们不写入项目工作区，也不是 bash 的临时日志。查询结果中的 `reply_path` / `transcript_path` 给出准确路径，无需自行计算 hash。父会话切换 worktree 时 store 保留原始归属，因此不应按切换后的 cwd 猜测归档位置。

用内置 `read` 读取路径，或通过 `view_agent` 分页读取：

```json
{"id":"<agent-id>","view":"reply","offset":0,"limit":4096}
```

```json
{"id":"<agent-id>","view":"transcript","offset":0,"limit":4096}
```

`page.output` 是本页文本，`page.next_offset` 指向下一页，为 null 时结束。offset 从 0 开始，单位为 Unicode 字符而不是字节；limit 默认/最大 4096。transcript 每页只是 JSON 文本的一个片段，需拼接后解析。分页只针对单个 `id`，不能同时等待，也不能选择多个 handle。

正在运行的会话内容会变化；分页是调用时的快照，并非带版本锁的游标。需要可复现的内容时，等待完成后使用本轮导出文件，在开始下一轮前保存返回路径。关闭后的子代理在注册表中保留 `ClosedAgent` 快照，其 transcript 依然可分页读取（`view: "reply"` 或 `"transcript"`）或在 TUI 查看器中查阅；恢复相同父会话后也可以通过 `view_agent` 读取归档。`prompt_agent` 无法重启已关闭的子代理。另一个父会话不能通过这个入口读取其归档。

后台 shell 的输出通过 `view_background` 查看：

```json
{"id":"<background-id>","view":"output","offset":0,"limit":4096}
```

`view: "output"` 返回 bash 保留的输出（通常为尾部最多 2000 行/50 KiB），不是完整日志。若 bash 截断，`full_output_path` 指向完整私有日志，可用 `read` 分页读取。TUI shell 查看器仍显示完整的保留输出，不受短预览限制。

## 生命周期、中断与清理

- `completed` 表示当前 turn 完成，不表示会话关闭。`prompt_agent` 在同一历史下开始下一轮，返回 `conversation: "continued"` 和新的 turn。
- 运行中的 agent 默认拒绝 `prompt_agent`。`interrupt: true` 先取消并等待当前 turn 的前台工具清理，再追加消息。
- 中断不回滚已经写入的文件，不保证撤销远端副作用；`prompt_agent` 的中断也不会关闭它已分离的后台 shell。需要停止这些 shell 时，另行调用 `stop_background`。
- 对于已经过时的任务，优先打断；需要当前结果作为后续依据时，先等待完成。两者都保留既有会话历史。
- `close_agent`：对子代理为永久关闭，等待包括 agent 自身后台任务在内的清理，释放任务槽。父会话在活跃注册表中将其保留为轻量 `ClosedAgent` 快照（无后台 `Service` 运行），返回 `status: "closed"`，`last_turn_status` 表示关闭前已完成的状态或被取消的运行状态。已关闭子代理保留在任务列表与 `backgroundTasks` 中，状态显示为 `Closed`，transcript 依然可查阅，但 `prompt_agent` 无法重启已关闭的 agent；等待已关闭的 agent 直接返回终态 `closed`。
- `stop_background`：终止后台 shell 进程组，等待清理，并从任务列表中彻底移除。
- 前台取消（Esc 或 `session/cancel`）：中断当前会话所有正在运行的**子代理**（不限定为该轮创建），并清理这些子代理的后台子任务；空闲子代理与父会话后台 bash 保持不变。没有“只取消本轮创建”的 ownership 保证。
- 父会话替换/重载/回退/切换工作区/退出会清空活跃注册表（包括保留的 `ClosedAgent` 快照）并终止全部运行中的后台任务；已持久化的归档与导出文件保持可读。系统限制最多 6 个活跃子代理（closed agent 释放槽位，不占用该名额）、64 个活跃后台命令。

## TUI 与 ACP 扩展

### TUI 界面与交互

TUI 保持原有标签、快捷键和行为不变：
- 活动摘要显示在输入框右上方，例如 `[+] 1 queued message | 2 background tasks`。
- **Ctrl+O** 或 `/tasks` 打开统一的 **Queued messages / Subagents / Shell** 弹出窗口。
- 在 Subagents 列表中，即使开启仅看活跃任务的过滤（Ctrl+A），已关闭的子代理依然保持可见，状态显示为 `Closed`。
- 按键操作：Tab/Shift+Tab 或 Left/Right 切换标签，Up/Down 移动光标，Enter 查看子代理会话（只读，主会话保持不动）或 shell 输出。
- Del：关闭选中的活跃/完成子代理（释放 slot 并标记为 Closed）或终止选中的 shell 任务（从列表中移除）。对已处于 `Closed` 状态的子代理不会重复关闭。
- Ctrl+D：与其他界面一致，1 秒内按两次退出 Sparrow，不再用于停止任务。

### ACP 扩展操作

ACP v1 的 `_sparrow/session` 扩展使用类型安全的操作替代了通用的任务取消接口：
- `close_agent`（附带 `id`）：关闭子代理，释放 slot，在注册表中保留为 closed 快照；轮次进行中也可使用。
- `stop_background`（附带 `id`）：终止后台 shell 进程组并从任务列表中完全移除；轮次进行中也可使用。
- `state` 扩展响应中的 `backgroundTasks` 保留内部共享的任务列表快照，供客户端展示进度与状态。

## 进度、审计与心跳的边界

`progress` 提供 `phase`、`pending_tools`、本轮消息数/已完成工具数、开始时间和最近持久化活动时间。权限等待会标为 `awaiting_permission`。`state.backgroundTasks[].progress` 向客户端暴露同样的阶段/计数。没有伪造完成百分比或剩余时间：未知调研工作量无法可靠估算，时间戳也不代表每个流式 token 的到达时间。

`tool_calls` 统计 session 中实际记录的模型调用意图，覆盖全部 turn；例如 `bash`、`mcp:web:search`、`mcp:discovery`。直接加载的 MCP 工具保留其声明名称。`tool_results.completed` / `errors` 表示已经记录结果的总数/错误数。调用计数可能包含被权限拒绝、参数错误或中断的调用，**不等于成功的外部请求次数**。需要核对时读取 transcript；计数本身不能证明网站内容真实或结论正确。

每秒心跳刷新 session revision，客户端可以重新读取 state 展示进度。模型的一次 tool call 仍只有最终返回结果，**不是**中间流式 tool result。若模型自身还有独立工作，应启动后继续工作，等确实需要结果时再调用 `wait_agent` 或 `wait_background`，而不是反复短轮询或过早无限等待。

保留的 transcript 遵循现有单个工具结果的输出限制；它不会恢复之前已被其他工具丢弃的内容。bash 完整日志另有路径。当前没有归档/日志的自动过期策略，长报告与多 turn 会增加磁盘使用；归档包含指令和工具参数，分享前应检查敏感信息。
