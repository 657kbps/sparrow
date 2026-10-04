# MCP

使用官方 Rust SDK `rmcp`，实现位于 `src/core/mcp.rs`。按需连接，单个模型代理工具，会话内启停；配置只读取 `~/.config/sparrow/mcp.json`，缺失表示无服务器。

[完整配置示例](mcp.example.json) 保留 command/args/env/inheritEnv/cwd、url/headers/type、disabled 和 settings。未知字段和不完整配置会拒绝初始化。

## 传输与生命周期

- `command` + `args`：stdio，直接启动、不经 shell；相对 cwd 以项目目录为基准。默认继承环境再用 env 覆盖，`inheritEnv: false` 清空环境后仅使用配置 env。
- stdio 服务器的 stdin/stdout 专用于 MCP 协议；stderr 直接丢弃，不写到 TUI 或 RPC 进程的终端，也不混入工具结果。服务器须将启动信息和诊断写到 stderr，stdout 不应输出协议外文本。
- `url` + `headers`：Streamable HTTP，支持 http/https；省略 type 时按 command/url 推断传输类型。headers/env 都为字面量，不展开变量或执行命令。
- command/url 二选一，显式 type 必须匹配。
- **不再支持旧 SSE 传输。** 已禁用的 `type: sse` 配置可保留以便手动迁移，但启用后不能连接；启用的旧 SSE 配置拒绝初始化。应更新服务器和 url，改为 `type: http`。
- `disabled` 默认为 false。TUI/RPC 的启用覆盖只作用于当前会话，不写配置。
- `settings.timeoutMs` 默认 60000，范围 1–600000；连接发现和每次调用均受限制。`idleTimeoutMs` 默认 600000，0 表示不因空闲断开。
- 空闲断开保留已知工具目录，下次调用重新连接。新建/恢复会话或空闲时 `/reload` 重新读取 MCP 配置并关闭旧连接。重载后启停状态采用文件中的 `disabled`，已发现工具缓存清空，下次发现/调用时按需连接；无效重载保留旧连接。
- 禁用和退出会取消未完成请求，关闭传输及 stdio 子进程。模型发起的 connect/search/describe/tool 在等待连接锁、初始化握手和工具发现阶段也响应 Esc / `agent.cancel`，不等待连接超时；已初始化的临时连接会先完成关闭。已经发生的远端副作用不回滚。

stdio 示例使用独立的 MCP 服务器可执行文件，不自动安装服务器或其依赖。服务器配置和实现必须可信，含凭据的配置建议设为 0600。

## 列表管理

Ctrl+反引号打开 MCP 页面；上下选择，空格启停，Enter 发现/展开，Esc 返回，草稿保留。页面列出 disabled/not-connected/connecting/connected/failed 状态和工具名；打开页面或查询 state 不会连接服务器。

发现属于用户明确操作，不执行工具，也不触发模型权限确认；模型代理仍应用[权限规则](permissions.md)。失败只报告状态，不将可能含密钥的 SDK 传输诊断发给客户端。

## 模型代理

```text
mcp({})
mcp({connect: "filesystem"})
mcp({server: "filesystem"})
mcp({search: "read", server: "filesystem", limit: 20})
mcp({describe: "filesystem:read_file"})
mcp({tool: "filesystem:read_file", args: {path: "/project/README.md"}})
```

只有一个代理声明，不把全部服务器 schema 注入每次请求。connect/search/describe/tool 最多指定一项；limit 默认 20、范围 1–100。搜索为大小写不敏感的名称/描述子串匹配。

describe/tool 要求 `server:tool` 或显式 `{server,tool}`。不支持旧的 server_tool 调用别名，也不对模糊工具名连接全部服务器；权限规则仍可匹配这个别名。

文本输出最多 2000 行/50 KiB；`isError` 保留，structured content 作为文本合并，不保留第二份重复输出。模型声明 image 能力时，图片以原编码附件传递；不进行图片解码或缩放。资源块作为文本描述，不自动访问资源链接。

超时、取消或传输失败不自动重放调用，HTTP 传输关闭了 session-expired 自动重试，因为工具可能已执行。MCP HTTP 单个 SSE 事件上限 2 MiB；这不等同于对任意 stdio 服务器实现的总内存保证。

没有 OAuth、动态 URL 安装、配置导入、mcpScript、prompts/resources 管理、sampling、elicitation、Tasks、MCP UI 或 direct tools 提升。
