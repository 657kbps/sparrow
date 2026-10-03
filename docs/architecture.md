# 架构

## 责任边界

```text
core/
  main.ts              入口：组装依赖、握手、父进程 EOF
  runtime/             CLI 参数、生产 agent 工厂、进程关闭策略
  agent/               模型/工具循环、指令加载、上下文投影/压缩、单会话服务
  config/              应用配置 schema、模板、文件读取和迁移
  models/              模型配置 schema、连接/凭据解析、pi-ai 适配
  tools/               通用注册表、bash/write/edit/read 执行器、默认工具组装
  permissions/         权限策略、路径与 Bash 语法树检查、会话批准及确认等待
  mcp/                 独立配置、单一代理工具、延迟连接及资源关闭
  sessions/            会话 schema/存储接口、按提交顺序保存快照、中断修复
  storage/             私有文件原子发布、失败临时文件移入回收站
  rpc/                 Hono/JSON-RPC 传输、参数校验和错误映射
  protocol/            不含 provider 类型或凭据的展示 DTO
  logging/             Pino 适配、脱敏、结构化文件日志
  testing/             共享测试数据与辅助实现
       │ 本地 HTTP JSON-RPC + bearer token
tui/
  main.rs              日志初始化、运行入口和用户错误提示
  runtime/             客户端 CLI 参数、RPC 连接与终端的组装
  rpc/                 HTTP 客户端、本地 core 启停、后台轮询
  ui/                  输入/编辑状态、渲染、终端事件循环
  protocol/            仅含 core 返回的展示 DTO
  logging/             log facade 适配、脱敏、同格式文件日志
  testing/             测试目录管理
```

### 模块依赖约定

- 入口和 `runtime/` 负责组装具体实现；业务代码不反向引用入口、HTTP 或终端。
- `AgentService` 管理初始化、新会话、取消与关闭，通过 `InitializationLoader` 加载 core 自己的设置，再通过 `AgentFactory` 创建 agent；RPC 只接受协议版本和恢复选项。配置加载也受初始化/关闭并发保护。
- core 的 `config/` 负责应用设置及配置文件读写、模板和迁移；模型元数据、thinking 映射、凭据解析和 provider 差异归 `models/`。`catalog.ts` 与 `thinking.ts` 提供无凭据的查询和选择策略，`credentials.ts` 只解析密钥，`resolver.ts` 负责组装 provider 连接；配置校验不依赖连接组装。`provider.apiKey` 可省略（表示该 provider 无需密钥），缺失或无效的引用只在请求时通过 `AgentState.error` 报出，不阻塞启动、恢复或切换。
- TUI 不读取配置、不解析模型或凭据、不决定工作目录/会话存储路径。目录、UI 限制、对话、会话列表和模型选择状态全部由 core 通过 RPC 返回；本地只保存输入草稿、滚动位置等交互状态。
- `tools/registry.ts` 不依赖具体工具。`tools/defaults.ts` 负责组装 bash、write、edit、read；扩展工具不必修改注册表或 agent 循环。bash 在 `tools/bash/` 中本地移植 pi-coding-agent 0.99.2 的执行、输出累积、截断、shell 选择及进程等待源码，`tools/bash.ts` 适配参数校验、调用身份和结果格式；不依赖 pi-coding-agent 包及其 SDK，也不创建 pi 会话。write/edit/read 参考 0.87.1 源码进行本地移植。read 的图片解码/缩放使用独立的 Photon WASM 库，尺寸解析使用 image-size；`tools/truncate.ts` 共享文本头部与 bash 尾部截断。工具上下文接收本次 prompt 固定的模型信息。移植代码的许可保留在 `core/tools/PI-LICENSE`，打包后的 core 也保留许可声明。工具行为与参数见 [core 工具说明](tools.md)。
- `permissions/` 不依赖终端或 RPC；Agent 提供权限请求状态，注册表在非 MCP 执行前检查，MCP 代理在解析真实服务器/工具后检查。MCP 使用官方 SDK，工厂加载独立配置，不实现 Pi 扩展宿主。资源随 agent 关闭，会话批准不持久化。详见 [权限控制](permissions.md) 和 [MCP](mcp.md)。
- `sessions/schema.ts` 定义快照和存储接口，`store.ts` 负责落盘、当前目录快照列表和按 ID 读取，`recovery.ts` 修复中断消息并同步调整压缩/省略索引。通用的文件发布和回收站处理归 `storage/files.ts`，供配置、会话和打包共用。
- `protocol/` 不依赖 pi-ai、配置读取、工具执行或 UI。provider 消息到展示内容的转换位于 `agent/presentation.ts`。
- Rust 各目录通过 `mod.rs` 暴露必要入口，内部实现保持私有；UI/worker 的内部消息位于 `ui/commands.rs`，不混入 JSON-RPC DTO。
- TypeScript 测试与实现同目录，`test:core` 递归收集 `core/**/*.test.ts`；共享测试辅助代码不能被生产模块引用。无需为每个文件建立仅做转发的接口层。

TUI 只负责输入交互和渲染，另保留必需的 RPC 通信、本地 core 启停及文件日志基础设施。core 负责配置、模型、工具、工作目录、会话及其余业务逻辑，不依赖终端。模型调用使用现有 `pi-ai`；HTTP 路由和 JSON-RPC 使用 Hono 与 `json-rpc-2.0`；配置参数使用 Zod 校验。TUI 编辑器使用 `ratatui-textarea`，Markdown 使用 vendored 的 `tui-markdown`（新增 `Options::syntax_set`，并参考 pi-agent 为表格表体行间补上分隔线）与 Syntect，语法集来自 `two-face`，语法 token 在绘制前映射到已确认的基础色/亮度配方，文字折行及行数统计以 Ratatui Paragraph 的空白处理为基准，并在其上为中日韩文本增加字间断行机会与基本禁则，不自建编辑器。

## Agent 状态

每个 core 进程只有一个当前 agent。TUI 每次启动默认传 `resume: false` 创建新会话；只有显式指定 `--resume` 才加载最近会话。提交 prompt 立即返回 busy 状态，模型和工具在异步任务中执行。busy 期间拒绝另一个 prompt、新会话和恢复会话；允许读取状态、列表、取消，以及为下一条消息切换模型/thinking。每条 prompt 固定自己的连接，工具续轮不受中途切换影响。

- `ToolRegistry` 提供工具声明和执行入口。新增工具只需实现 `AgentTool`，不必改循环。
- `ModelStream` 隔离 provider 调用，方便替换模型适配器和注入模拟 stream。
- `SessionRepository` 隔离存储，测试可使用内存实现。
- 工具按顺序执行；参数错误、未知工具、执行异常成为 tool result，模型可以据此修正。
- Agent 不设轮数上限，由模型无工具调用的最终回复结束，用户仍可取消；即时完成的适配器也会在续轮前让出事件循环，保证 RPC 和取消响应。
- 请求失败、取消、context 超限作为可见错误返回；provider 上下文溢出可压缩后重试一次，不自动重试有副作用的动作。
- 指令加载、生成事件计时、模型循环和上下文投影/压缩分别封装在独立模块；`run.ts` 将请求保存、停止原因校验、溢出恢复与工具执行分开组合，`summary.ts` 只生成完整摘要，`compaction.ts` 决定边界并提交投影。全局及项目根目录 AGENTS 仅用于首次请求。压缩保留原始记录，详见 [上下文说明](context.md)。
- 输出 token 上限导致的未完成工具调用不会执行。
- `models.json.maxTokens` 是能力上限，不按这个值拒绝正常输入。agent 只在输入估算已达到 context window 时拒绝请求；实际输出额度由 pi-ai 的 `streamSimple` 按剩余 context 和其安全余量缩小，避免重复实现 provider 预算逻辑。
- 模型连接将配置中的 thinking 名称解析为标准 level，传给 provider；展示和会话选择保留名称，assistant 消息中的 thinking 元数据保留标准 level。

## 流式显示与 RPC

首版采用 120ms 状态轮询：core 消费 provider 的流式事件并更新 revision；TUI 后台任务获取状态，只有 `(sessionId, revision)` 改变或连接恢复时才通知界面；操作响应独立确认，避免轮询误清空草稿或漏掉相同 revision 的恢复。显示及输入不等待 HTTP，editor draft 在 prompt 确认后清空，提交失败时保留。

TUI 的 `transcript.rs` 管理消息缓存、展开状态及滚动锚点，`message_view.rs` 专门裁剪和绘制可见消息，`input.rs` 管理输入面板布局、状态栏和光标；`render.rs` 只组装整帧。TUI 缓存模型回复的 Markdown 及所有消息的实际折行数，只重新解析发生变化的内容；未闭合的流式 Markdown 也可显示。模型请求只对连接/首次响应设置超时；响应头或首个流事件到达后关闭截止计时器，后续长时间思考、流式停顿及摘要生成不受总时长限制，用户取消始终有效。共用逻辑位于 `agent/request.ts`。

core 在 thinking block 开始/结束时记录时间，TUI 独立播放旋转字符，完成后显示带时长的 Thought 标题。展开状态和可点击区域仅保存在 UI 中；展开后以纯文本显示带左边框的完整思考，思考正文上下各填充一行，正文与左边框相隔两个字符，折行宽度和渲染位置共用 thinking 的缩进常量。边框贯穿正文和填充，顶部填充行用 `╷`、底部填充行用 `╵`，正文行保持 `│`；只在真实上下边缘使用半高竖线，不把视口截断处当作边缘。正文填充独立于消息填充，不改变折叠标题的位置。工具调用同样使用无上下填充的单行标题，名称首字母大写，左侧符号跟随名称使用 ANSI 7，命令使用 ANSI 8，结果使用 ANSI 7，背景均继承全局，名称与命令之间用一个空格分隔，长标题显示省略号。省略号继续被截断片段的颜色。等待时左侧显示 `~`，运行时只更新 spinner；完成并折叠时 bash / write / read / edit / MCP 分别使用 `$` / `!` / `%` / `&` / `#`，其他工具保留 `+`，展开统一用 `-`。命令摘要由 `agent/tool-command.ts` 生成，read/write/edit 仅显示路径，MCP 使用 `<action>::<target>`；完整参数仍保存在 provider 消息中，MCP 名称仅在 UI 中大写。点击命令标题可展开、收起结果；工具结果与思考共用左边框和缩进常量，正文与边框相隔两个字符。边框与思考完全一致：顶部填充行使用 `╷`，正文行使用 `│`，底部填充行使用 `╵`，正文上下各留一行填充。结果自身的首尾空行会被去掉，内部空行保留；底部填充之后再保留一行消息间距，不限制展示行数。命令输出中的 ANSI 转义序列按整段丢弃（CSI、OSC、字符集选择等），彩色 diff 只保留文字、不残留参数文本；未闭合的序列在换行处结束，不吞掉后续输出。所有可展开消息均可通过点击正文或边框收起，标题滚出视口后也可收起；拖选结果不会触发折叠，展开状态仅保存在 TUI 中，新会话重置。代码普通内容使用 code 配方，内部语法标记色不会直接输出到终端。鼠标捕获随终端初始化开启并在退出时关闭；浏览历史时按虚拟行保留位置，底部才自动跟随。帮助/会话列表是独立全屏 UI 状态，不在主界面叠加快捷键提示。颜色来自终端查询得到的默认色/调色板，按确认配方调整亮度；无真彩色时取最近可用索引。消息、上下文缓存、覆盖页、鼠标选择、剪贴板及取色分别放在独立 UI 模块中。仅实际拖动才高亮并冻结当前 buffer；单击保持正常渲染。选择快照同时保存可选区域，输入面板仅开放编辑区和状态栏，排除上下/左右填充及半高条；高亮与复制共同遵守区域限制，跨区域复制跳过填充行。消息、目录和覆盖页保持可选。反色标记仅用于显示，复制通过 OSC 52 完成；请求写入成功后，右上角显示一秒 Copied 提示，不覆盖输入草稿或状态栏。

这是有意保留的简化方案：状态包含完整展示快照，大会话会有重复传输和渲染开销。后续可添加按 revision 读取增量事件或 SSE；保留 `agent.state` 作为首次连接/重连的同步入口。需要不兼容协议变更时提升 `protocolVersion`。展示类型在 Rust 中有通用 Notice 回退，但协议仍需双方共同维护。

## 配置版本与迁移

core 是配置文件的唯一所有者。两个文件各自带版本，当前为 v1；RPC 协议为 v5。配置在 `agent.initialize` 时加载，不在 TUI 中读取。

1. 缺失文件：以 `0600` 创建模板，不读取项目级配置。
2. 无版本文件：视为 v0，运行纯 JSON 的 v0→v1 转换，保留未知字段。
3. 两份配置及默认模型关系校验成功后，按 `modelThinkingLevels["provider/model"]`（无条目时为 `defaultThinkingLevel`）解析默认模型的 thinking（名称不可用时先保留仍可用的当前名称，否则用该模型可用的第一个名称；仅内存，不改写文件），再生成唯一名称的备份并原子替换迁移结果。
4. 类型错误、无效版本、未来版本拒绝加载；不进行降级，不回显畸形 JSON 原文。
5. core 规范化进程工作目录，解析凭据，并在用户 home 下选择会话存储目录；这些设置不接受 RPC 客户端覆盖。

迁移入口位于 `core/config/storage.ts::migrate`。应用设置校验位于 `core/config/schema.ts`，模型配置校验位于 `core/models/schema.ts`。以后新增 v2 时在此添加一步 v1→v2，再逐步执行；不要把迁移混在渲染或模型请求中。配置里的未知设置不被执行。首版只支持完整环境变量引用，不执行配置命令。

模型的 `thinkingLevelMap` 是 `自定义名称 → 标准 level`，值不能为 null；它不是 pi-ai 的 `Model.thinkingLevelMap`（标准 level 到 provider 原生 effort），因此不会直接转发到模型适配器。对已声明的 xhigh/max 标准值单独建立同名能力标记，避免 pi-ai 默认把它们降为 high；普通 level 和 off 的 provider 参数仍由适配器处理。模型级 `compat` 逐字段覆盖 provider 默认值，经过 core 校验后交给 pi-ai 使用。模型的 input 能力可包含 text/image。用户在 TUI 中仍只提交文本，但 read 可把本地图片作为工具附件交给支持 image 的模型。

## 持久化和故障恢复

每个规范化工作目录有独立的会话目录。会话文件使用 UUID，JSON 版本为 1，记录模型/thinking level 和 pi-ai 消息，保留推理签名与工具参数；API key、RPC token 不写入会话。

- 临时文件 + rename 保存快照，避免正常进程中断造成半个 JSON；此机制不是断电安全事务。失败的临时文件移入唯一回收站目录，跨文件系统时使用 `mv`；不在 live 目录遗留临时文件，不覆盖已有回收站内容。
- 同一个 `SessionStore` 在提交时复制快照，并串行保存快照及 latest 指针；并发调用不会读取之后才修改的 live 消息，也不会让旧提交覆盖新提交。一次保存失败不阻断后续保存。
- 读取时核对快照 UUID 与指针/文件名、工作目录；保存时拒绝写入其他目录的会话。
- 持久化校验使用 Zod 4 的 `z.looseObject()`，保留 provider 元数据和推理签名，不使用已弃用的 `.passthrough()`。工具结果支持 text/image；图片附件保存在原始会话中，摘要只保留 `[Image]` 提示，RPC 展示只包含文字说明，不传输 base64。
- 先保存模型的工具意图，再执行命令；每个工具结果也立即保存。
- 恢复时按每条 assistant 消息及紧随其后的结果匹配调用，允许不同轮次复用调用 ID。为缺失结果补失败结果，并提示可能已有副作用；绝不自动重新执行。插入结果后同步维护压缩与省略响应的原始消息索引。
- 新会话不删除旧文件。`latest.json` 原子指向最近保存的会话。
- 默认启动不读取旧会话，创建新 UUID，并使用当前配置的默认模型/thinking 名称；旧会话文件保留。新会话在第一条用户消息后才保存；空会话取消/退出不落盘。
- `--resume` 显式恢复最近会话，无法读取或校验的会话拒绝加载；不带该参数启动即可绕过旧会话。会话引用的 provider/model/thinking 已从配置中删除时不算坏会话，静默回退到可用选择并写回快照。兼容选项 `--new` 同样新建，与 `--resume` 互斥。
- 历史列表按修改时间排序，按 ID 恢复；首版不支持跨进程并发写同一会话或跨模型迁移。

## 输入法与终端光标

输入面板和消息左右统一使用两个字符的内填充，折行宽度、正文、思考边框和光标位置使用同一常量。底部目录仅左侧填充一个字符，路径可选区域从正文起点开始，复制不包含左侧填充。新会话首次发送用户消息前，状态栏显示 `0.0%` 且不带 `~`；仅调整展示，不修改 core 的上下文估算和压缩预算。

编辑区上下各留一整行输入面板背景填充，状态栏下边缘用 `▀` 模拟半高填充。半块字符前景使用输入背景配方，字符背景使用终端默认背景，不把默认前景误当作背景。三条填充行与编辑器内容、状态行分别布局，编辑区底部填充与状态栏之间没有额外空白行。它们均占整行，不改变文字基线或输入法坐标；终端不足 6 行时省略填充，以保证输入可用。多行编辑区仍限制为最多 12 个内容行。

`ratatui-textarea` 用反色单元格绘制软件光标，但不公开其滚动窗口偏移。TUI 在 widget 渲染后，从输入框内部找到这个唯一的光标单元格。输出 buffer diff 前隐藏硬件光标，绘制结束后先定位到输入框，再显示，避免光标随终端绘制命令闪到正文字符上；同时用 Crossterm synchronized update 在支持的终端中一次呈现整个画面。即使终端不支持同步绘制，隐藏、定位、显示的顺序也保持正确。这样输入法不会依赖最后绘制的状态栏或占位文字位置；折行、宽字符和滚动仍使用编辑器自身的结果，不另外复制编辑器的排版逻辑。保持 editor cursor 的反色标记不用于其他输入文字样式。

终端接收输入法提交后的 Unicode 文本；拼音预编辑与候选窗口由终端/输入法管理。自动测试覆盖真实光标坐标，图形输入法效果仍需要在实际终端手动验证。

## 日志

两端统一通过 `log(level, message, fields)` 写入同格式 JSONL 文件，默认保存在 `~/.local/state/sparrow/logs/`。每次启动生成关联 `runId`，core/TUI 分文件记录，权限为 `0600`；stdout 保留给握手，日志不会破坏全屏终端。记录启动、初始化、模型/工具执行及故障，不记录完整配置、对话或命令输出。路径、环境变量、脱敏策略和限制见 [日志说明](logging.md)。

## 生命周期与限制

TUI 启动 core 时传入随机 bearer token，core 监听 loopback/随机端口，并通过一行 JSON 握手告知端口。所有 `/rpc` 请求验证 token，有 4MiB 请求体上限。TUI 的本地 HTTP 客户端不走系统代理。

TUI 持有 core stdin 管道，关闭管道或 TUI 崩溃产生 EOF 后，core 取消 agent（包括权限等待）、通过移植的执行器终止正在执行的 bash 进程树、关闭 MCP 连接和 stdio 子进程，再关闭 HTTP 服务。正常退出先恢复终端，再等 core 关闭；异常情况下有关闭期限和子进程兜底。SIGINT/SIGTERM 走同一个关闭入口。

bash 的声明、执行、shell 选择、超时、取消和输出处理沿用移植的 pi 源码。`timeout` 使用秒，省略时无默认超时；不再支持 Sparrow 的 `config.bash` 和 `timeoutMs` 参数。模型可见输出保留末尾最多 2000 行或 50KiB，截断时返回完整临时日志路径；结构化输出采用 pi 的独立 1MiB 限制并保留在会话记录中。core 不提供 pi 的实时工具更新和终端渲染，也不伪造 pi 会话环境。

shell 继承当前进程环境，移除继承的 pi 会话元数据，但不追加 pi 的工具目录，也不读取 pi 配置；`BASH_ENV` 按 pi 的行为生效。取消或超时由移植的执行器清理执行中的进程树；正常退出不再由 core 强制杀死后台后代，输出收尾使用 pi 的管道空闲等待策略。完整日志的命名和权限同样遵循上游实现及进程 umask，不再承诺 `0600`。

write 和 edit 使用共享的按文件写入队列，避免同进程内对同一文件的读写竞争；已有符号链接按实际路径归入同一队列。edit 的批量替换全部针对原始内容匹配，校验完成后才写入，并保留 BOM 和换行风格。取消不能撤销已发生的副作用，工具没有沙箱；队列不保护其他进程或 bash 的文件修改。

跨进程锁、增量协议和更多 provider 属于后续扩展，不在首版隐藏实现。单文件发布打包使用 Node SEA，将 core 和 Node 运行时嵌入 release TUI，无需 pi SDK 的模块路径兼容处理。Photon、tree-sitter 运行时和 Bash 语法的 WASM 在构建时内嵌到 core；相关库的许可也随 bundle 保留，无需部署额外的 WASM 文件或原生 Bash 解析插件。运行时解到用户缓存目录，保留现有双进程 RPC 架构。命令和平台限制见 README。
