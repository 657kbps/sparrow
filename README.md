# Sparrow

一个面向终端的 AI coding agent，核心服务和 Ratatui 界面均使用 Rust，统一位于 `src/`，编译为单个原生程序。正常启动时 core 和 TUI 在同一进程中运行；`--rpc` 只启动核心 HTTP 服务，不启动 TUI。

**开发、构建、测试和运行均使用 Rust 工具链，不需要 Node.js 或前端工具链。**

## 构建与启动

需要 Rust stable（当前依赖至少需要 Rust 1.90）和 bash。主要支持 Linux/macOS。

```bash
cargo build --release --locked
./target/release/sparrow
# 恢复当前目录最近的会话
./target/release/sparrow --resume
# 独立核心服务；端口 0 由系统分配
./target/release/sparrow --rpc
# 指定端口；若被占用则退回系统分配的空闲端口
./target/release/sparrow --rpc --port 3000
```

在需要工作的项目目录中启动 Sparrow，不必在本仓库中运行。默认新建会话，`--new` 是显式的新会话选项，不能与 `--resume` 同时使用。RPC 的恢复选择由 `agent.initialize` 的 `resume` 参数决定，不能与 TUI 的启动参数混用。

分发时复制 `target/release/sparrow` 即可。仍依赖系统动态库和 bash，不保证不同系统/架构之间的二进制兼容性。没有额外的运行时打包、解包或安装步骤。

## 配置与模型

core 读取：

- `~/.config/sparrow/config.json`：[应用配置示例](docs/config.example.json)。默认模型、思考强度、可选辅助模型、请求超时、上下文压缩和权限策略。
- `~/.config/sparrow/models.json`：[模型配置示例](docs/models.example.json)。当前支持 OpenAI-compatible Chat Completions，流式 SSE 和非流式 JSON 响应。
- `~/.config/sparrow/mcp.json`：可选 [MCP 配置](docs/mcp.md)，支持 stdio 和 Streamable HTTP。
- `~/.config/sparrow/AGENTS.md` 和当前项目根目录 `AGENTS.md`：项目指令，见 [上下文管理](docs/context.md)。

config/models 缺失时生成模板，直接按当前结构读取并校验字段，不设置版本号、不做迁移，**不自动改写用户配置**。配置不自动热更新；可在空闲时发送 [`/reload`](docs/reload.md)，重新读取应用、模型、MCP 和全局/项目 AGENTS.md，不重启或切换会话。MCP 配置也会在新建/恢复会话时重新读取。

默认模型模板与示例一致，指向 `http://localhost:33000/v1`，使用 `$SPARROW_API_KEY`；请按实际服务修改端点、模型 ID、上下文窗口和输出上限，不要直接假定示例模型在服务端存在。

密钥支持字面量、`$ENV_NAME`、`${ENV_NAME}`；省略 `apiKey` 表示无需密钥。凭据只在发起模型请求时解析，缺失密钥不阻塞启动、恢复或切换模型。不执行 `!command`，不支持 OAuth 或其他模型 API。

`thinkingLevelMap` 将自定义展示名称映射到 `off/minimal/low/medium/high/xhigh/max`。`modelThinkingLevels` 可为 `provider/model` 指定默认展示名称。模型的 `compat` 覆盖 provider 的同名字段，支持示例中的 store、developer role、reasoning effort、usage、reasoning content、token 参数和 thinking 格式选项。

普通对话模型必须支持工具调用，辅助模型只需支持文本生成。`maxTokens` 可等于 `contextWindow`，普通对话请求会根据内部上下文估算缩小输出上限。`input: ["text", "image"]` 声明图片能力；read 可原样发送 PNG/JPEG/GIF/WebP 图片，不进行高内存占用的解码和缩放。

可选顶层配置 `"auxiliaryModel": "deepseek/deepseek-flash/medium"` 用于[自动生成会话标题](docs/session-titles.md)，格式为 `provider/modelName/thinkingLevel`（modelName 对应模型 `id`）。思考强度省略时为 `off`，不继承主模型设置；字段省略、`null` 或空字符串时关闭功能。首轮回复完成后，只用首条用户正文和首轮最终回复生成标题，不发送工具、思考或项目指令。任务在后台运行，`/new` 不打断；退出时取消，未完成的标题在 resume 时重试。

## 操作

| 操作 | 按键/命令 |
| --- | --- |
| 发送 | Enter |
| 换行 | Ctrl+J、Alt+Enter；部分终端支持 Shift+Enter |
| 粘贴系统剪贴板 | Ctrl+V；图片先保存为临时文件，再插入路径 |
| 复制并清空输入 | Ctrl+C；失败时保留草稿 |
| 回填消息/恢复草稿 | ↑ / ↓ |
| 取消生成或工具 | Esc |
| 翻阅对话 | 滚轮每个终端事件 1 行，不额外加速；PageUp / PageDown 每次 6 行；Ctrl+End 回到底部 |
| 复制可见文字 | 鼠标拖选 |
| 切换思考强度 / 模型 | Shift+Tab / Ctrl+P |
| 帮助 | Ctrl+H |
| MCP 列表 | Ctrl+反引号；空格启停，Enter 发现/展开 |
| 新会话 | Ctrl+N 或 `/new` |
| 手动压缩上下文 | 空闲时发送 `/compact`；Esc 可取消；成功后 context 显示 `?%`，下次普通 API 返回 usage 后更新 |
| 重载配置 | 空闲时发送 `/reload`；保留当前会话与历史 |
| 会话列表 | Ctrl+R |
| 退出 | Ctrl+D |

保留 Markdown、高亮、中文折行、思考/工具展开、权限弹窗、输入历史、OSC 52 剪贴板和[终端通知](docs/terminal-integration.md)。思考时长不足一分钟显示秒数；满一分钟显示分+秒（如 `1m50s`），满一小时显示小时+分钟（如 `2h42m`）。模型/思考选择可以在生成时切换，但整个正在执行的工具续轮和压缩仍使用原选择；下条消息才采用新选择。

## 会话、工具与安全

会话按工作目录保存在 `~/.local/share/sparrow/sessions/<目录哈希>/`。空会话不落盘，优先显示生成的标题，否则使用第一条用户消息作为列表标题；`latest.json` 指向最近保存的会话。快照直接保存当前 Rust 会话结构，不包含版本号或格式迁移。旧 TypeScript 消息格式不再转换；结构不兼容的文件会报错，列表中跳过这些文件。启动、恢复及重载遇到失效模型/provider 时使用可用默认项或目录中的可用模型；失效思考名称按模型默认、全局默认、关闭思考和可用名称回退，详见[重载规则](docs/reload.md)。会话列表按最后消息或压缩记录的时间排序，不使用文件修改时间；仅打开或切换选择不会更新该时间。跨日显示 `Yesterday 16:32` 或 `2026/10/01 02:08`。

内置 `read`、`write`、`edit`、`bash`、`mcp`，见[工具说明](docs/tools.md)。默认所有工具需要确认，支持允许一次、会话内允许匹配规则、拒绝及拒绝理由；详见[权限控制](docs/permissions.md)。无界面的 RPC 客户端也必须处理权限请求，服务不会自动批准。配置顶层的 `permissionTimeoutMs` 为正整数毫秒，默认 `180000`（3 分钟）；请求超时自动拒绝当前工具调用，并将原因交给模型继续处理，不自动批准或停止整轮任务。

**没有沙箱。** 工具以当前用户身份运行，允许的程序可读写文件、联网和启动其他程序。权限分析采用保守策略，但不能替代操作系统隔离。取消会终止正在执行的 bash 进程组、普通回复/压缩模型请求和权限等待，不回滚已发生的文件修改；标题任务只在退出程序时取消。不要同时恢复并修改同一会话，当前没有跨进程会话锁。

文件日志与快照采用私有权限，仍可能包含敏感信息。`agent.requestTimeoutMs` 只限制每次模型请求等待 HTTP 响应头的时间，收到响应头后不限制正文读取或流式生成总时长，仍可取消，每条 prompt 不限制工具续轮数，直到模型完成、发生错误或用户取消。bash 默认 60 秒超时，可通过工具的 `timeout` 参数覆盖；MCP 超时不自动重放工具。

## RPC

保留协议 v5：`POST http://127.0.0.1:<port>/rpc`，JSON-RPC 2.0，Bearer token 认证。`sparrow --rpc` 的 stdout 首行是 ready 握手（含端口、token 和日志路径），其后不输出常规日志。默认只监听 loopback，不应公开 token 或转发端口。

独立服务等待 SIGINT/SIGTERM；设置 `SPARROW_MANAGED=1` 时，也会在父进程关闭 stdin 管道后取消操作、保存会话并退出。完整方法和错误契约见 [RPC 文档](docs/rpc.md)。

## 内存与验证

TUI 直接使用 core 的类型化结果，不经过 HTTP/JSON 往返；使用变更通知代替定时轮询。单线程异步运行时最多 4 个阻塞工作线程，UI 更新通道只保留一个待消费快照。文件读取和命令输出按块处理，命令完整输出存放到磁盘，快照直接序列化到临时文件，不额外构造完整 JSON 缓冲。

本次迁移的本机空闲 RSS 测量：旧 Node/tsx core 约 **141 MiB**，Rust release 的 RPC core 约 **12 MiB**（下降约 **92%**）；Rust TUI + core 单进程空闲约 **12 MiB**。这是初始化后的短会话测量，不代表长会话、模型流或图片处理的峰值。方法与限制见[架构及内存说明](docs/architecture.md)。

```bash
cargo check --all-targets --locked
cargo test --locked
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo build --release --locked
```
