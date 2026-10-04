# 权限控制

实现位于 `src/core/permissions.rs` 和 `service.rs`。默认 `{ "*": "ask" }`，工具执行前检查；没有沙箱。完整写法见 [config.example.json](config.example.json)。

## 规则

`permission` 的每项可为 `allow`、`ask`、`deny`，或按顺序排列的模式对象：

```json
{"permission":{"*":"ask","read":{"*":"allow","*.env":"deny","*.env.example":"allow"},"bash":{"git status":"allow","rm *":"deny","cargo publish *":{"action":"deny","reason":"发布操作需由用户手动执行"}},"external_directory_write":"ask"}}
```

- 最后匹配的模式生效；`*` 跨目录，`?` 匹配任意一个字符，大小写敏感。`git *` 也匹配裸 `git`。开头 `~`/`~/` 展开为 home，不展开环境变量。
- 对象形式的规则仅支持 `{ "action": "deny", "reason"?: string }`。
- 未匹配时使用全局 `*`，缺省 ask。全局 `*` 只能为动作字符串。
- `read/write/edit` 匹配原始及规范化文件路径；`bash` 匹配各命令；`mcp` 匹配操作和明确目标。
- `path` 限制通用路径；`path_read/path_write` 在对应方向替代 `path`。未配置 path 时不额外限制。
- `external_directory` 限制项目外路径；其 read/write 方向字段也为替代关系，未配置时回退全局 `*`。
- 文件路径同时检查原写法、绝对路径和符号链接目标；新文件检查真实父目录。解析时保留 `..`，先跟随符号链接再处理父目录，与文件系统实际访问一致。工具 allow 不覆盖 path/external_directory 的 deny。
- read 为读，write/edit 为写。bash 中可识别的参数路径保守地检查读写两个方向，输入/输出重定向按方向检查；MCP 的 `args.path` 检查两个方向，不推断其他参数或服务器内部行为。
- 汇总时任何 deny 都会阻止整次调用，优先于 ask 和已保存的会话批准。不会通过确认绕过 deny。工具声明目前仍保留，即使某项策略完全拒绝它。

## 确认

ask 时 `busy` 保持 true，工具尚未执行。TUI 保留原草稿，底部弹窗显示当前工具、权限项和规则。不同项依次确认，全部批准后才执行。

| 按键 | 决定 |
| --- | --- |
| ↑/↓ + Enter | 选择并确认 |
| `y` | 允许一次 |
| `s` | 当前会话允许匹配规则 |
| `n` / Esc | 拒绝 |
| `r` | 输入拒绝理由 |

字母键按一次选择，再按同字母或 Enter 确认。理由 trim 后须为 1–4000 个 UTF-16 单元，仅用于 deny，作为失败工具结果返回模型。Esc 在主界面取消整轮；Ctrl+C 保留主界面的复制语义，不作为取消快捷键。

会话批准按工具、权限项、规则隔离，不写配置，换会话/重启后失效。批准 `*` 会允许该工具和权限项下其他同规则请求，不仅是本次参数。不能覆盖明确 deny。分析不确定时仅批准完全相同的请求（`sessionScope: request`）。

确认后重新检查路径规则，符号链接或目标变化可能再次确认或拒绝；最多检查 16 轮。依然不是文件系统锁，不能消除其他进程在执行瞬间修改目标的风险。

每次权限请求从 core 发布时独立计时，使用应用配置顶层的 `permissionTimeoutMs`（正整数毫秒，默认 `180000`，即 3 分钟；旧配置省略时使用默认值，不自动改写文件）：

```json
{"permissionTimeoutMs":180000,"permission":{"*":"ask"}}
```

截止时间前未提交有效答复时，core 关闭当前请求并自动拒绝工具调用，理由作为失败工具结果交给模型，让本轮继续处理；不执行该工具、不增加会话批准，也不取消整个 prompt。浏览选项或输入理由不重置截止时间。已超时的请求 ID 再提交答复会被拒绝；答复与超时竞争时，先取得请求的操作生效，不丢弃已经提交的有效答复。

`agent.cancel` 和关闭会立即解除等待，不必等权限超时。超时策略同样适用于 TUI 和无界面 RPC。RPC 客户端通过 `permission.respond` 作答，见 [RPC](rpc.md)。

## Bash 分析

使用原生 tree-sitter-bash，不执行输入命令进行分析。

- 遍历命令链、管道、分支、子 shell 和替换内的命令，任意 deny 都拒绝整条工具调用。
- 明确路径和重定向同时检查 path/external_directory；不能用已有符号链接绕过文件工具的规则。touch/mkdir/cp/mv/tee 等已知文件操作的参数，即使只是尚不存在的普通文件名，也检查路径权限；识别 `--` 后的文件名及选项 `=路径` 写法，不把普通 echo 参数一律当作文件。
- 解释器（包括 dash/ksh）、eval/source、sudo/env、xargs/find/fd、trap，以及 nohup/nice/setsid/stdbuf/timeout/flock 等包装命令采用保守处理。它们的委托程序和选项没有统一语法，不假定外层命令获准就代表内部程序获准；环境/别名修改、带路径或复杂拼写的命令名同样处理。
- 变量、glob、brace、反斜杠、命令/进程替换、函数定义、cd、`..` 路径及解析错误不假设安全；重定向目标与普通参数使用相同的动态路径检查。存在 deny 策略时拒绝，否则至少 ask，且会话批准只覆盖相同请求。
- 命令上限 256 KiB、语法树遍历上限 20000 个节点。超过上限失败，不提供绕过分析的批准方式。

这是比旧实现更保守的分析，不做完整的 Bash 静态解释。允许的程序可能通过 PATH、BASH_ENV、自己的配置或内部逻辑执行其他操作。命令模式**不能**替代容器、受限用户或操作系统沙箱。

## MCP 权限

模型发现和调用也受策略约束：

- `mcp_status/mcp_list/mcp_connect/mcp_search/mcp_describe/mcp_call` 匹配动作。
- 明确目标还匹配服务器名、工具名、`server:tool` 和 `server_tool`。
- 无 server 的搜索分别检查所有启用服务器，任意 deny 阻止整个请求；建议明确 server。
- describe/tool 要求 `server:tool` 或显式 server，不为模糊调用先连接所有服务器。
- `args.path` 额外进行读写路径检查；其他参数和 URI 不自动推断。

用户在 TUI 列表明确发现服务器，或调用 `mcp.discover`，不应用模型权限，但只连接和列举工具，不执行工具。

只有全局权限配置，没有项目策略、独立 yolo 开关或外部授权服务。新会话继承启动时的应用配置，修改后需重启。
