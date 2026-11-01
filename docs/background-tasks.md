# 后台 shell 命令：等待、输出与生命周期

## 启动与管理

在 Unix 使用 `bash`、Windows 使用 `pwsh`，指定 `background: true` 启动后台命令：

```json
{"command":"cargo test --locked","background":true,"timeout":600}
```

命令启动后，工具立即返回标准 UUID 格式的 `id`。状态中的 `backgroundTasks` 提供当前会话的命令快照。每会话最多同时运行 64 个后台命令；只有运行中的命令占执行容量，最多保留 256 个可查询记录，完成记录可能被淘汰。

- `wait_background`：接收单个 `id` 或最多 64 个 UUID 的 `ids`，两者不能同时指定。默认 `timeout_ms: 10000`（最长 24 小时），`mode: "any"`；支持 `mode: "all"`。`until_done: true` 无截止时间等待。响应包含 `backgrounds` 数组与 `timed_out`。
- `view_background`：即时读取，不接受 `wait_ms`、`until_done`、`mode` 等等待参数。默认 `view: "summary"`，传入 `{}` 或可选 `id` / `ids` 返回摘要列表，每页最多 64 项。顶层 `offset` 是从 0 开始的条目索引，`total_count` 是总数，`next_offset` 指向下一页（结束时为 null）。`limit` 不控制摘要条数。列表是实时快照，增删命令可能改变偏移。
- `stop_background`：接收 `{"id":"<command-id>"}`，终止命令进程组，等待清理，再从任务列表移除。并发停止同一命令时，每个调用都等待共享清理结果，不能因为其他调用已取走 JoinHandle 就提前报告完成。

## 等待语义

需要结果时优先单次调用 `wait_background`；仍有独立工作时先继续工作，再等待。

- `mode: "any"` 在任一命令进入非 running 状态时返回；`mode: "all"` 等所有选中命令结束。失败和取消也属于结束，返回不表示成功。
- 等待超时或取消等待不会取消底层命令。显式停止使用 `stop_background`。
- 等待期间每秒刷新 session revision，供客户端读取状态；模型的一次工具调用仍只有最终结果，不发送中间流式 tool result。

## 输出与分页

对单个命令使用 `view: "output"` 读取保留的 shell 输出：

```json
{"id":"<command-id>","view":"output","offset":0,"limit":4096}
```

`page.output` 是本页文本，`page.next_offset` 为下一页偏移，结束时为 null。偏移与限制以 Unicode 字符计数，偏移从 0 开始，limit 默认/最大 4096。正在运行的输出会变化，分页没有版本锁。

保留输出通常是尾部最多 500 行/16 KiB；短 `output` 字段只是预览。输出截断时 `full_output_path` 指向私有完整日志，可用 `read` 分页读取。TUI shell 查看器显示完整的保留输出，不受短预览限制。重要结果应保存为工作区文件，避免依赖可淘汰的命令记录。日志不恢复先前已被其他工具丢弃的内容；分享日志前应检查敏感信息。

## 生命周期与清理

前台轮次完成、steering、Esc 或 ACP `session/cancel` 不停止已启动的后台 shell 命令。取消不会回滚已经写入的文件，也不保证撤销远端副作用。

`stop_background` 停止选定命令并等待清理。会话替换、恢复、重载、回退、切换工作区、ACP `session/close` 和退出会停止运行中的后台命令并清空活跃注册表。ID 是当前活跃会话内的句柄，不能在重启后重新连接或自动恢复执行。

Unix 命令运行在独立进程组中；Windows 命令启动后先加入受管理的 Job Object 再执行。停止或退出清理包含后代进程。

## TUI 与 ACP

活动摘要位于输入框右上方，例如 `[+] 1 queued message | 2 background tasks`，后台数量只统计运行中的命令。

- Ctrl+O 或 `/tasks` 打开 **Queued messages / Shell** 窗口。
- Tab / Shift+Tab 或 Left / Right 切换标签；Up / Down 选择条目；Ctrl+A 切换显示非活动任务。
- Enter 打开只读 shell 输出；PageUp / PageDown 滚动，Esc 关闭并返回主会话，保留主会话的草稿与滚动位置。
- Del 停止选中的 shell 命令并从列表移除。
- Ctrl+D 仍是 1 秒内按两次退出 Sparrow。

ACP `_sparrow/session` 的 `stop_background` 操作携带单个 `id`，轮次进行中也可调用。`state` 响应的 `backgroundTasks` 提供命令状态快照。`session/cancel` 取消前台轮次，`stop_background` 停止指定命令，`session/close` 清理整个会话。详见 [ACP 接口](acp.md)。
