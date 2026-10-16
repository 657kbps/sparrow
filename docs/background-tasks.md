# Subagents / background bash：语义与 review

## Review 结论及修复

本次检查覆盖了任务注册表、子会话持久化、工具协调器、父子权限队列、进程组清理、TUI 状态/查看器和 ACP 权限路由。保留现有权限门、父会话隔离、禁止嵌套 agent、会话替换/退出清理等设计。

| 问题 | 影响 | 改进 |
| --- | --- | --- |
| 高：agent 回复直接截断，归档没有工具读取入口 | 无法找回不可重现的长报告 | 每轮结束自动导出完整回复和保留的 transcript；`task_output` 分页读取，关闭后仍可读取归档 |
| 高：等待返回多份大报告；JSON 转义后还可能触发协调器 50 KiB 截断 | 上下文膨胀，甚至产生不可解析 JSON | 默认只返回 JSON 编码后不超过 512 字节的正文预览；完整内容走文件/分页；异常大元数据降级为有效 JSON，而不是切断 JSON |
| 中：运行中的新 turn 可能显示上一轮答案 | 将旧结果误认为当前进度 | 只显示最新用户输入之后的 assistant 内容，并提供 turn、阶段、待处理工具、完成数与时间戳 |
| 中：ID 和管理工具重叠 | 调用方必须辨认 ID 类型 | 统一 `id`，`task_wait` / `task_output` / `cancel_task` 适用于两类任务；移除旧 ID 字段，仅保留 `wait_agent` / `close_agent` 作为 agent-only 入口 |
| 中：完成、续聊、中断、关闭混淆 | 不敢依赖续聊；前台取消曾把 agent 永久设为 closing | 明确同一会话的新 turn；中断可续聊，关闭不可重启；关闭返回 `closed` 与 `last_turn_status`，不把已完成报告改标为 cancelled |
| 中：只有 agent 自述，没有调用审计 | 难以核对证据来源 | 从实际持久化的 calls/results 生成统计，MCP 调用细分到服务/工具；完整参数和结果在 transcript 中 |
| 中：只有任一完成、300 秒上限 | 多任务/长调研需要不断重复 wait | `mode: "all"`、`until_done: true`，可取消等待，向 session observer 每秒发布心跳 |
| 中：两个调用并发关闭同一 shell，后者可能因 JoinHandle 已被取走而提前返回 | 返回“清理完成”时进程可能仍在退出 | 每个关闭调用先等待共享结果，再处理唯一 JoinHandle |
| 文档：声称取消仅影响“本轮创建”的子代理，但实现没有 turn ownership | 用户可能误判取消范围 | 明确实际范围为当前会话所有运行中的子代理；保持空闲 agent 不变 |

## 推荐调用方式

两种启动方式都只返回 `id`。任务选择使用 `id` / `ids`，旧 `agent_id` / `task_id` 字段不再接受或返回。`wait_agent` / `close_agent` 保留为 agent-only 入口。

```json
{"message":"只读调研现有任务等待调用链，为后续接口修改确认影响范围；从 src/core/service/background.rs 开始，交付简短结论及文件引用，不改文件也不执行测试。","tools":["read"],"writable_paths":[],"mcp_servers":[]}
```

上例为 `spawn_agent` 参数。委派前应确认前置文件、接口和环境已就绪；任务消息要自包含，明确做什么、为什么、当前状态、输入、负责文件、交付标准和验证责任。显式使用 `tools`、`writable_paths`、`mcp_servers` 分配最小权限；只写文件的任务不要开放 Bash/MCP，路径限制不是其副作用的沙箱。不要让子代理回滚其他工作者的修改。

后台 bash 使用 `bash` 的 `background: true`。即时查询与分页读取使用 `task_output`，需要结果时使用 `task_wait` 一次等待，避免反复短轮询：

```json
{"ids":["<agent-or-shell-id>","<another-id>"],"mode":"all","until_done":true}
```

- 默认 `mode: "any"`，任一任务已结束就返回；`all` 要求全部任务进入非 running 状态。失败/取消也属于结束，不意味着全部成功。
- `task_wait` 必须显式选择单个 `id` 或非空 `ids`（最多 64 个，不得同时传两者），默认 `timeout_ms: 10000`；`wait_agent` 同样默认 10 秒，但只接受最多 6 个 agent ID。有限等待最大为 86,400,000 ms（24 小时）。
- `task_output` 默认 `wait_ms: 0`，仍兼容既有 `wait_ms` / `until_done` 等等待参数。`task_wait` 不接受分页参数，读取正文请另用 `task_output`。
- `until_done: true` 忽略有限等待时长。取消等待不取消任务。
- `wait_agent` 接受相同的 `mode` / `until_done`，但只允许 agent handle。
- `task_output({})` 列出注册表中的任务；关闭后不再占用任务槽，仍可按单个 `id` 查询 agent 归档。`task_wait` 只等待 live handle，不读取已关闭的归档。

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

`<cwd-hash>` 是父会话 store 创建时使用的工作目录字符串的 SHA-256 前 24 个十六进制字符，不是当前 git commit 的 hash。`<agent-id>` 就是统一 `id`；turn 从 1 开始。它们不写入项目工作区，也不是 bash 的临时日志。查询结果中的 `reply_path` / `transcript_path` 给出准确路径，无需自行计算 hash。父会话切换 worktree 时 store 保留原始归属，因此不应按切换后的 cwd 猜测归档位置。

用 `read` 读取路径，或直接分页（不需要 agent 重发）：

```json
{"id":"<id>","view":"reply","offset":0,"limit":4096}
```

```json
{"id":"<id>","view":"transcript","offset":0,"limit":4096}
```

`page.output` 是本页文本，`page.next_offset` 指向下一页，为 null 时结束。offset 从 0 开始，单位为 Unicode 字符而不是字节；limit 默认/最大 4096。transcript 每页只是 JSON 文本的一个片段，需拼接后解析。分页不能同时等待，也不能选择多个 handle。

正在运行的会话内容会变化；分页是调用时的快照，并非带版本锁的游标。需要可复现的内容时，等待完成后使用本轮导出文件，在开始下一轮前保存返回路径。关闭后的单个 agent 可分页读取最新归档；恢复相同父会话后也可以读取。它不能用 `send_input` 复活。另一个父会话不能通过这个入口读取其归档。

shell 的 `view: "reply"` 返回 bash 保留的输出（通常为尾部最多 2000 行/50 KiB），不是完整日志。若 bash 截断，`full_output_path` 指向完整私有日志，可用 `read` 分页读取。TUI shell 查看器仍显示完整的保留输出，不受短预览限制。

## 生命周期与中断

- `completed` 表示当前 turn 完成，不表示会话关闭。`send_input` 在同一历史下开始下一轮，返回 `conversation: "continued"` 和新的 turn。
- 运行中的 agent 默认拒绝 `send_input`。`interrupt: true` 先取消并等待当前 turn 的前台工具清理，再追加消息。
- 中断不回滚已经写入的文件，不保证撤销远端副作用；`send_input` 的中断也不会关闭它已分离的后台 shell。需要停止这些 shell 时，另行取消对应 handle。
- 对于已经过时的任务，优先打断；需要当前结果作为后续依据时，先等待完成。两者都保留既有会话历史。
- `cancel_task` / `close_agent` 是永久关闭 live handle，等待包括 agent 自己的后台任务在内的清理，释放槽位。返回 `status: "closed"`，`last_turn_status` 表示关闭前已完成的状态或被取消的运行状态。
- 前台取消中断当前会话所有正在运行的 agent，并清理这些 agent 的后台子任务；空闲 agent 与父会话后台 bash 保持不变。没有“只取消本轮创建”的 ownership 保证。
- 替换/重载/回退/切换工作区/退出会清理全部 live 任务；归档保留。最多 6 个未关闭 agent、64 个注册任务。

## 进度、审计与心跳的边界

`progress` 提供 `phase`、`pending_tools`、本轮消息数/已完成工具数、开始时间和最近持久化活动时间。权限等待会标为 `awaiting_permission`。`state.backgroundTasks[].progress` 向客户端暴露同样的阶段/计数。没有伪造完成百分比或剩余时间：未知调研工作量无法可靠估算，时间戳也不代表每个流式 token 的到达时间。

`tool_calls` 统计 session 中实际记录的模型调用意图，覆盖全部 turn；例如 `bash`、`mcp:web:search`、`mcp:discovery`。直接加载的 MCP 工具保留其声明名称。`tool_results.completed` / `errors` 表示已经记录结果的总数/错误数。调用计数可能包含被权限拒绝、参数错误或中断的调用，**不等于成功的外部请求次数**。需要核对时读取 transcript；计数本身不能证明网站内容真实或结论正确。

每秒心跳刷新 session revision，客户端可以重新读取 state 展示进度。模型的一次 tool call 仍只有最终返回结果，**不是**中间流式 tool result。若模型自身还有独立工作，应启动后继续工作，等确实需要结果时再调用 `task_wait`，而不是反复短轮询或过早无限等待。

保留的 transcript 遵循现有单个工具结果的输出限制；它不会恢复之前已被其他工具丢弃的内容。bash 完整日志另有路径。当前没有归档/日志的自动过期策略，长报告与多 turn 会增加磁盘使用；归档包含指令和工具参数，分享前应检查敏感信息。
