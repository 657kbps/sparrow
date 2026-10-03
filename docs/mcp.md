# MCP

Sparrow 通过官方 `@modelcontextprotocol/sdk` 连接 MCP 服务器，采用单个模型代理工具、延迟连接和会话内的服务器管理。配置由 core 读取，TUI 列表只管理当前会话的启停，不提供配置编辑面板。

权限配置、确认交互及 MCP 调用规则见 [权限控制](permissions.md)。

## 配置

只读取 `~/.config/sparrow/mcp.json`，格式见 [完整示例](mcp.example.json)。缺失文件表示没有服务器，不自动扫描其他程序或项目配置，也不自动创建该文件。文件无版本字段，严格 JSON；未知选项、错误类型或不完整服务器配置会拒绝初始化。

下面覆盖全部支持的字段和三种传输类型。服务器名称只能包含字母、数字、`_`、`-`；路径、地址、凭据都需自行替换，示例不会自动安装服务器。

```json
{
  "mcpServers": {
    "filesystem": {
      "type": "stdio",
      "command": "node",
      "args": ["/path/to/mcp-server.mjs", "/path/to/project"],
      "env": { "EXAMPLE": "value" },
      "inheritEnv": true,
      "cwd": "/path/to/project",
      "disabled": false
    },
    "remote": {
      "type": "http",
      "url": "https://example.com/mcp",
      "headers": { "Authorization": "Bearer replace-with-your-token" },
      "disabled": true
    },
    "legacy": {
      "type": "sse",
      "url": "https://example.com/sse",
      "headers": { "Authorization": "Bearer replace-with-your-token" },
      "disabled": true
    }
  },
  "settings": {
    "timeoutMs": 60000,
    "idleTimeoutMs": 600000
  }
}
```

每个服务器必须指定 `command` 或 `url`，不能同时指定。支持：

- `command`、`args`、`env`、`inheritEnv`、`cwd`：stdio，不经 shell。按配置启动 command，args 原样传递，不自动追加参数。args 默认 `[]`，env 默认 `{}`。默认继承完整 core 环境，再由配置 env 覆盖；`inheritEnv: false` 不继承完整环境，但 SDK 仍保留 HOME、PATH 等基础变量，再合并配置 env。相对 cwd 以项目目录为基准，省略时使用项目目录。
- `url`、`headers`：HTTP/SSE 使用 http 或 https 地址，headers 默认 `{}`。有 url 且省略 type 时采用 Streamable HTTP；旧式 SSE 需要显式 `type: "sse"`。有 command 且省略 type 时采用 stdio；显式 `type` 必须与 command/url 一致。
- `disabled` 默认 false。设为 true 时初始禁止连接和调用；用户可在 MCP 列表中临时启用，下一会话恢复配置值。
- `settings.timeoutMs`：连接及每次 MCP 协议请求超时，默认 60000，最大 600000。
- `settings.idleTimeoutMs`：空闲断开，默认 600000；0 表示保持连接至会话关闭。

env/headers 使用字面量，不执行密钥命令或展开 `$VAR`。含凭据时请设置文件权限 `0600`。stdio 服务器可独立执行程序，务必信任其配置和实现；stderr 不进入握手或 TUI。

## MCP 列表页

Ctrl+\` 打开与 Help 类似的列表页，再按同键或 Esc 返回，输入草稿保留。同时按 Ctrl 和反引号键，不需要 Shift。程序启用增强键盘协议以识别组合键，需要终端能够报告该按键组合。回车仍用于发送消息或展开列表中的工具，不作为面板快捷键。

- 上下键选择服务器，显示禁用、未连接、连接中、已连接或连接失败状态。
- 空格键启用/禁用，仅当前会话生效，不改写 `mcp.json`；新建、切换、恢复会话或重启后重新使用配置值。
- 禁用会关闭连接，取消连接中的发现操作和未完成的 MCP 调用；已经发生的副作用无法撤销。
- Enter 展开/收起工具名称。展开未连接的已启用服务器会直接连接并获取工具列表，可能启动进程或建立网络连接，但不派发任何工具调用。这个操作由用户明确触发，不再要求模型权限确认；模型调用仍应用 permission 策略。
- 失败可收起后再展开重试；禁用的服务器只展示已有缓存，需先启用再获取工具列表。
- PageUp/PageDown 或滚轮翻阅长工具列表，长工具名自动折行。状态随连接、失败和空闲断开自动刷新；打开列表页本身不会连接服务器。

管理接口见 [RPC](rpc.md) 的 `mcp.setEnabled`、`mcp.discover` 和 `mcpServers` 状态字段。

## 模型工具

始终只暴露一个 `mcp` 工具，不把全部 MCP schema 注入模型上下文：

```typescript
mcp({}); // 状态，不建立连接
mcp({ connect: "filesystem" });
mcp({ server: "filesystem" }); // 工具列表
mcp({ search: "read", server: "filesystem", limit: 20 });
mcp({ describe: "filesystem:read_file" });
mcp({ tool: "filesystem:read_file", args: { path: "/path/to/project/README.md" } });
```

工具名推荐 `server:tool`；也支持最长服务器前缀的 `server_tool`，或显式 `{server, tool}`。无前缀的名字必须在已发现目录中唯一，否则要求明确服务器。

连接、搜索和描述在首次需要时启动服务器并获取工具列表；默认没有启动扫描，也没有磁盘 schema 缓存。元数据只保存在会话内存中，空闲断开后仍可解析已知工具名，再调用会重新连接并刷新目录。搜索为大小写不敏感的名称/描述子串匹配；可以限定 server，默认至多返回 20 条。一个服务器失败时返回其名称，不暴露可能含密钥的原始传输错误。

模型发起的连接、发现和调用都会检查 permission，默认需要确认。目标匹配及规则优先级见 [MCP 权限](permissions.md#mcp-权限)。

MCP 文本输出限制为前 2000 行/50KiB，不保存完整溢出文件；服务端 `isError` 保留为失败工具结果。图片在模型支持 image 且单张 base64 不超过 14000000 字符时作为附件传递，否则返回省略说明；本版不解码或缩放 MCP 图片。资源块作为文本信息返回，不自动追踪资源链接。超时、取消或传输失败不自动重试，因为调用可能已执行。

新建/切换会话时关闭旧连接，core 退出时关闭所有连接和 stdio 子进程。MCP 配置在创建会话时重新读取；permission 继承已加载的应用配置，修改后需重启。正在执行的会话没有热更新。

## 未提供的配置能力

配置只接受上述服务器字段及 `settings.timeoutMs`、`settings.idleTimeoutMs`。没有配置导入、启动扫描、磁盘工具缓存、直接工具提升（directTools）、工具过滤或脚本设置；额外配置键会报错，不会自动迁移或解释。

不支持 OAuth、动态 URL 安装、mcpScript、语义搜索、prompts/resources 操作、sampling、elicitation、Tasks 或 MCP UI。标准 stdio、Streamable HTTP、SSE 服务器按 MCP 协议连接。上述限制属于 Sparrow 客户端的功能范围，配置格式以本文和示例为准。
