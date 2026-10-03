# Sparrow

一个最小可用、面向终端的 coding agent。TypeScript core 负责配置、模型、工具、目录和会话，Rust/Ratatui TUI 只负责输入交互和显示；两者通过本地 HTTP JSON-RPC 通信。

## 从源码启动

需要 Node.js ≥ 22.19、项目指定的 pnpm 12.8.1、Rust stable，以及 bash。目前支持 Linux/macOS；bash 工具使用 pi-agent 源码的本地移植，不依赖 pi-agent 包。

```bash
pnpm install
cargo build
# 初次启动会生成两个配置模板；默认模型需要这个环境变量。
export OPENAI_API_KEY='your-key'
./target/debug/sparrow
```

在需要工作的目录启动，而不是必须在 Sparrow 仓库内启动：

```bash
cd /path/to/your/project
/path/to/sparrow/target/debug/sparrow
```

源码构建默认使用编译时的 Sparrow 仓库；移动仓库后使用 `--core-dir /path/to/sparrow`。TUI 自动启动 Node core，使用随机空闲端口；不需要单独启动服务。

## 单文件打包

Node 项目和 TUI 的版本统一为 `0.1.0`。安装依赖后执行：

```bash
pnpm run package
./dist/sparrow --version
```

生成当前系统及架构的 `dist/sparrow`，包含 release TUI、Node.js 运行时、core 和 JavaScript 运行依赖。可以把这一个文件复制到兼容系统运行，不需要安装 Node、pnpm，不需要源码或 `node_modules/`；仍需要 bash 及系统动态库。当前打包支持 Linux 和 macOS，非跨平台交叉编译；macOS 需要系统的 `codesign`，使用本地临时签名，不包含发行签名或公证。

采用 [Node SEA](https://nodejs.org/docs/latest-v24.x/api/single-executable-applications.html) 打包 core，再嵌入 Rust 二进制。首次启动将 core 解到用户缓存目录（Linux 默认 `~/.cache/sparrow/core/`），按版本和内容摘要区分，并作为子进程运行；因此是单文件分发，而不是单进程运行。缓存目录必须可写且允许执行，后续启动会检查并复用缓存。`--core-dir` 仍可显式切换到源码模式，此时需要 Node 和源码依赖。

打包前检查两端版本一致；使用独立的 `target/package/` 构建目录，不改变普通 `cargo run/test` 的源码启动方式。`dist/` 不纳入 Git，临时构建文件移入回收站。

## 配置

- `~/.config/sparrow/config.json`：默认 provider、模型、thinking level、agent/UI 限制，以及 `permission` 权限策略（默认 ask）。
- `~/.config/sparrow/models.json`：OpenAI-compatible 接口和模型信息。
- `~/.config/sparrow/mcp.json`：可选的 MCP 服务器配置，缺失时不连接任何服务器；见 [MCP 示例](docs/mcp.example.json)。
- config/models 两个文件均有 `"version": 1`，缺失时自动创建；无版本文件按 v0 迁移，保留未知字段并备份。未来版本会被拒绝，不会覆盖原文件。
- 配置由 **core 读取、迁移和校验**，密钥也只在 core 中解析。TUI 不读取配置文件，仅通过 RPC 请求目录、界面限制、对话和状态。
- RPC 已升级为 v4，增加权限请求和确认；初始化仍只传协议版本和是否恢复会话，config/models 和会话格式仍是 v1。更新后请重新构建 TUI。

示例见 [程序配置](docs/config.example.json) 和 [模型配置](docs/models.example.json)。配置结构参考 Pi 的 provider/models 划分，但并非 Pi 配置的完整兼容实现。

`apiKey` 支持字面量、`$ENV_NAME`、`${ENV_NAME}`；环境变量在 core 中解析。优先使用环境变量，避免把密钥写入文件。首版不执行配置中的 `!command`，不支持 OAuth、内置模型目录或其他模型 API。

本地兼容接口也可以使用：

```json
{
  "version": 1,
  "providers": {
    "local": {
      "api": "openai-completions",
      "baseUrl": "http://localhost:11434/v1",
      "apiKey": "local",
      "models": [{
        "id": "qwen2.5-coder:7b",
        "name": "Qwen Coder",
        "reasoning": false,
        "contextWindow": 32768,
        "maxTokens": 4096
      }]
    }
  }
}
```

然后在 `config.json` 中设置 `defaultProvider: "local"`、对应的 `defaultModel` 和 `defaultThinkingLevel: "off"`。模型必须支持工具调用；context window、输出上限和 reasoning 能力应填写服务实际支持的值。`maxTokens` 是模型最大输出能力，不是每次请求必须预留的空间；它可以与 `contextWindow` 相同。每次请求交给 pi-ai 按剩余 context 缩小输出上限，并保留其安全余量。

### 自定义 thinking 名称与模型兼容参数

模型可以设置自定义名称到标准 level 的映射：

```json
"thinkingLevelMap": {
  "深入": "high",
  "极限": "max"
}
```

此时 `config.json` 的 `defaultThinkingLevel` 填 `"深入"`，TUI 显示“深入”，实际模型请求使用 `high`。设置映射后只能选择其中的名称；没有映射时直接填写 `off/minimal/low/medium/high/xhigh/max`。值只允许这七种，不接受 `null`。**这与 Pi 的“标准 level → provider 原生 effort”映射方向不同**，不能直接复制包含 `null` 的 Pi 映射。

`modelThinkingLevels` 可以为每个模型指定激活时的 thinking 名称，键为 `provider/model`：

```json
"modelThinkingLevels": {
  "custom/deepseek-flash": "max",
  "custom/mimo-v2.6-pro": "on"
}
```

启动使用默认模型、切换模型（TUI 的模型循环）以及恢复会话时，都优先采用对应模型的默认名称；`defaultThinkingLevel` 是没有 `modelThinkingLevels` 条目或条目不可用时的全局默认。会话快照中仍然有效的名称优先于配置默认值，手动切换 thinking 也照常覆盖默认值。名称不被该模型接受时静默回退：先保留当前名称（如仍可用），否则用该模型可用的第一个名称（非推理模型回退到 `off`）。回退不影响启动，也不改写配置文件。

`compat` 可放在 provider 或单个模型中，模型字段优先覆盖 provider 默认值。当前支持 `supportsStore`、`supportsDeveloperRole`、`supportsReasoningEffort`、`supportsUsageInStreaming`、`requiresReasoningContentOnAssistantMessages`、`maxTokensField`、`thinkingFormat`（`openai/deepseek/qwen/qwen-chat-template`）。未知兼容字段会明确报错，不静默忽略。不要仅因为接口声称 OpenAI-compatible 就开启兼容选项。

完整示例见 [DeepSeek-compatible 配置](docs/models.deepseek.example.json)。该示例使用英文自定义名称 `Deep` / `Extreme`；使用它时，程序配置应设置 `defaultProvider: "custom"`、`defaultModel: "deepseek-flash"`、`defaultThinkingLevel: "Deep"`，并调整端点和 API key 环境变量。`input: ["text", "image"]` 声明模型的图片能力；`read` 可将本地图片作为附件交给模型。新建的 GPT-4.1 模板已声明图片能力；已有配置不会自动改写，未声明 `input` 时仍按纯文本模型处理。TUI 仍只提交文本，不提供直接上传或图片预览。

## 操作

| 操作 | 按键/命令 |
| --- | --- |
| 发送 | Enter |
| 换行 | Ctrl+J、Alt+Enter；支持相关键协议的终端也可用 Shift+Enter |
| 粘贴系统剪贴板 | Ctrl+V；图片按原格式保存为 `/tmp/image-<64 位随机串>.<原格式扩展名>`，再插入路径；文字正常插入 |
| 复制并清空输入框 | Ctrl+C；复制失败时保留内容，空输入框不覆盖剪贴板 |
| 回填已发送的消息 | ↑ 逐条回填当前会话的用户消息；↓ 向前浏览并恢复草稿 |
| 取消生成/命令 | Esc |
| 上下翻阅对话 | 鼠标滚轮、PageUp / PageDown |
| 回到对话底部 | Ctrl+End |
| 选择并复制文字 | 鼠标拖选，松开自动通过 OSC 52 复制 |
| 切换思维强度 | Shift+Tab（终端通常无法区分左右 Shift） |
| 循环切换模型 | Ctrl+P，状态栏立即更新，下一条消息生效 |
| 全屏帮助 | Ctrl+H；Esc 或再次 Ctrl+H 返回 |
| MCP 列表 | Ctrl+\`（反引号，不需要 Shift）；上下选择，空格启用/禁用，Enter 展开工具名，Esc 返回 |
| 新会话 | Ctrl+N；每次启动默认新建，也保留 `/new` |
| 会话列表 | Ctrl+R；上下选择、Enter 恢复、Esc 返回 |
| 恢复最近会话 | 启动时 `--resume` |
| 退出 | Ctrl+D |

输入正文根据内容和终端高度在 1–12 行之间调整，支持多行粘贴、编辑和自动折行。历史回填参考 pi：↑ 在第一显示行、光标位于行首或正在浏览历史时切换到更早的消息，否则先向上移动或回到行首；↓ 在最后显示行向前浏览，越过最新消息后恢复原草稿及光标。编辑回填内容会退出历史浏览；恢复会话后可浏览该会话的用户消息。Ctrl+C 复制整个输入框（包括换行），成功写出 OSC 52 请求后清空，不取消生成；等待发送、新建/恢复或剪贴板操作完成期间不修改输入框。图片请用 Ctrl+V 粘贴；普通终端粘贴事件只携带文字，不能传递图片。Ctrl+V 读取运行 Sparrow 的机器上的系统剪贴板，Linux 支持 X11 和提供 data-control 协议的 Wayland；SSH 下需要远端桌面剪贴板可访问。支持 PNG、JPEG、GIF、WebP、BMP，原样复制剪贴板提供的图片编码数据，不解码、不重新编码，只生成新文件名；保留元数据、透明度和动画。图片文件名的长随机串以当前时间为种子生成，扩展名按实际图片格式确定，保存成功后才插入路径，文件保留在 `/tmp` 供后续读取；路径仍是文字，不会自动作为图片附件发送。剪贴板读取在独立子进程中执行，超过 5 秒会终止读取并提示错误，保留草稿、恢复编辑；退出时也会终止尚未完成的读取。若剪贴板只提供不支持的图片格式，右上角会显示一秒 `Unsupported image format`，复用 `Copied` 的样式，不写文件、不改输入草稿。布局为上方消息区、下方无边框输入面板，面板内左侧是 context 使用比例/大小、右侧是模型/thinking level，目录位于面板下方，左侧有一个字符的填充。主界面不显示快捷键提示或欢迎消息；`/help`、`/quit` 不再是命令。`~` 表示 token 数包含估算；它不是累计计费 token。发送第一条用户消息前，状态栏固定显示 `0.0%`，不显示估算标记；草稿不计入已发送消息。思考中显示旋转字符和 `Thinking`，完成后显示 `+ Thought · 1.0s`，不足 0.1 秒时至少显示 `0.1s`，满一分钟或一小时分别使用整数分钟或小时。鼠标左键点击标题可展开带左边框的完整内容，点击标题或已展开的正文均可收起；拖动选中文字不会触发折叠。展开后的思考正文上下各留一行空白，正文与左边框间隔两个字符，左边框贯穿正文及其填充，顶部空行使用半高竖线 `╷`，底部空行使用 `╵`，正文行仍使用 `│`；折叠标题不增加上下填充。展开状态在流式更新中保留，新会话默认收起。工具执行结束后默认收起，可点击单行命令标题展开结果，结果不再限高。终端真实光标跟随输入框的插入位置，包括空输入框、Unicode 折行和滚动，为输入法的拼音预编辑和候选窗口提供正确位置。

### 终端集成

启动 TUI 后自动将终端 tab 标题设为 `Sparrow`，退出时尝试恢复原标题。模型本轮回复结束、发生错误或等待权限确认时，仅在 TUI 所在 tab 未聚焦时通过终端发送桌面通知：标题分别为 `Complete`、`An error occurred`、`Permission required`，正文显示最终回复、错误详情或待确认命令，保留原文语言。正文过滤终端控制序列，限长为 1024 个 UTF-8 字节（Ghostty 为 255 字节），超长内容在完整字符边界截断并加省略号。支持的终端可在点击通知后切回对应的 TUI 窗口/tab；不主动抢焦点，重复状态不会反复提醒。聚焦时跳过通知，不在之后失焦时补发；启动默认视为聚焦，需要终端支持焦点报告。通知预览可能包含敏感内容。需要终端支持相应通知协议并获得系统通知权限；兼容性和 tmux 设置见[终端集成](docs/terminal-integration.md)。

## 会话与安全

会话保存在 `~/.local/share/sparrow/sessions/<工作目录哈希>/`。**每次启动默认创建新会话，不读取旧对话**，使用当前配置中的默认模型/thinking 名称；旧会话文件继续保留。新会话在发送第一条用户消息后才落盘；空启动、切换模型或退出不会创建空快照，`latest.json` 指向最近保存的会话。

执行 `sparrow --resume` 可以恢复最近会话；运行中使用 Ctrl+R 浏览当前目录的历史会话并恢复指定会话。列表名称来自第一条用户消息，旧版空快照显示 `New session`。右侧显示 `Just now`、分钟/小时前、`Yesterday` 或 `yyyy/mm/dd`；目录在 home 下时显示 `~` 前缀。恢复时使用该会话保存的模型/thinking 名称。如果旧会话损坏，或其中的模型/thinking 名称已从配置删除，不带 `--resume` 正常启动即可新建会话。`--new` 仍作为兼容选项保留，与 `--resume` 不能同时使用。请勿同时打开多个 Sparrow 实例修改同一个会话，首版没有跨进程锁。

core 默认提供 `bash`、`write`、`edit`、`read`：bash 在本地移植 pi-agent 的执行与输出处理源码，默认无超时，返回末尾最多 2000 行或 50KiB，截断时保存完整临时日志；write 创建或覆盖文件；edit 对原始文件进行批量、唯一且不重叠的替换；read 支持文本分页和图片附件，图片自动转换/缩放。旧版 `config.bash` 限制不再生效，工具超时仅使用秒单位的 `timeout`。参数及差异见 [core 工具说明](docs/tools.md)。

Ctrl+\` 打开类似 Help 的 MCP 列表，显示禁用、未连接、连接中、已连接及连接失败状态。启用/禁用仅影响当前会话，不改写配置；禁用会断开连接并取消未完成的 MCP 请求。Enter 展开未连接的服务器时会自动连接获取工具名，不执行任何工具；PageUp/PageDown 或鼠标滚轮翻阅长列表，输入草稿保留。同时按 Ctrl 和反引号键，不需要 Shift。程序启用增强键盘协议以识别组合键，需要终端能够报告该按键组合。

工具执行前检查权限，默认在底部弹窗等待确认，草稿保留；不同权限项逐项确认，全部批准后才执行，拒绝任意一项就停止；↑/↓ 选择、Enter 确认、Esc 拒绝。`y` 允许一次，`s` 在会话内允许匹配规则，`n` 拒绝，`r` 输入拒绝理由并告知模型；字母键按一次选择、再按一次确认。Ctrl+C 取消整轮。`mcp` 代理提供配置服务器的连接、搜索、描述和调用，支持 stdio、HTTP/SSE，按需连接。配置和范围分别见 [权限控制](docs/permissions.md) 和 [MCP](docs/mcp.md)。

**工具仍以当前用户身份运行，没有沙箱。** bash 可以读写文件、联网和执行任意程序，read/write/edit 也不限制文件必须位于项目内。只在可信项目中使用；建议在容器或受限用户下运行。命令输出上限和命令超时只限制资源，不构成安全边界。Agent 不设置轮数上限，由模型完成回复或用户取消结束；`agent.requestTimeoutMs` 只限制首次响应等待，不限制后续思考或流式总时长。

退出或取消通过移植的进程处理代码终止正在执行的 bash 进程树；正常完成后不会由 core 强制杀死后台后代。bash 临时日志遵循上游权限和进程 umask，可能包含敏感内容；它们不保证 `0600`，分享或使用共享系统前应检查权限。中断的工具调用不会在恢复时自动重跑，而是补充失败结果；已经发生的文件修改不会回滚。会话文件权限为 `0600`，仍可能包含代码、命令输出、项目指令和敏感信息。文字选择必须实际拖动才触发；单击不高亮、不冻结画面，也不复制。输入面板只允许选择编辑区和状态栏内容，上下及左右填充、底部半高条不高亮、不复制，也不能作为拖选起点；跨区域拖选时自动跳过这些填充。拖选冻结当前画面，松开时复制可见文本，并在右上角显示 `Copied`，1 秒后自动消失；终端必须允许 OSC 52 剪贴板写入，程序无法确认终端是否接受了复制请求。

模型和思维强度可在生成期间切换，但整个正在执行的请求及后续工具轮次仍使用原选择；下一次发送消息才采用新选择。Ctrl+N 使用当前选择建立新会话，不改写配置文件；新建或恢复前会先保存旧会话中的当前选择，保存失败不切换会话。恢复/新建会话需要先结束或取消当前生成。

仅模型回复正文渲染为 Markdown，展开后的思考按纯文本显示。正文支持流式 Markdown（标题、强调、列表、引用、代码块、表格等），未闭合的流式片段也可显示；只重新解析发生变化的消息。标题、列表标记和表头使用强调色，引用与行内代码使用青色，引用保留斜体；列表正文不额外着色。代码块使用已确认的基础色配方，支持语法高亮，代码块边界为反引号。工具名称首字母大写，左侧符号跟随名称使用 ANSI 7，命令使用 ANSI 8，结果使用 ANSI 7，背景均继承全局。名称与命令之间用一个空格分隔；标题单行显示，超长以省略号裁切；等待时左侧显示 `~`，运行时显示 spinner；完成并折叠时 bash / write / read / edit / MCP 分别使用 `$` / `!` / `%` / `&` / `#`，其他工具保留 `+`，展开统一使用 `-`。read/write/edit 仅显示路径，MCP 名称全大写，命令简写为 `<action>::<target>`，不展示详细 JSON 参数。展开结果与 Thinking 使用完全相同的布局：左边框和两个字符的边框间隔一致，正文上下各留一行填充，顶部填充行用 `╷`、底部填充行用 `╵`、正文行用 `│`；结果首尾的空行会被去掉，内部空行保留；栅格末尾只保留一行消息间距，不再显示运行时长或成功/失败符号。命令输出里的 ANSI 转义序列会被整段丢弃，彩色 diff 只显示文字；未闭合的序列在换行处结束，不会吞掉后续输出。所有可展开消息均可点击展开正文或边框收起，拖选文字不折叠。滚轮启用终端鼠标捕获，浏览历史时保持当前位置，回到底部后自动跟随新输出。

界面不设外边距，输入面板及消息左右各有两个字符的内填充。编辑区上下各有一整行面板背景填充，状态栏下方用 `▀` 模拟半高填充：上半格使用输入面板背景，下半格使用终端默认背景。编辑区底部填充与状态栏之间不再额外留空白行；半高填充仍占一个字符行。高度不足 6 行时省略这些填充行，优先保留输入、状态和目录。已应用确认的[配色配方](tui/ui/theme/colors.json)：启动时通过终端查询获取默认前景/背景与调色板，再按基础色和亮度生成 RGB；无真彩色时选择可用调色板中加权距离最近的颜色。可运行 `pnpm run preview:dev` 打开 [React 配色预览](tui-preview/README.md)，逐项选择消息、面板、状态栏和代码高亮的前景/背景。使用终端默认前景/背景和 ANSI 0–15 作为基础色，只调整亮度；导出基础色引用与微调参数，不固定生成后的 RGB。内置 Ghostty / Adwaita Dark 基础色快照及六种模拟主题，旧版草稿另行保留；预览不会自动改动 TUI 配色，也不会实时读取终端配置。格式和算法详见 [配色说明](docs/tui-colors.md)。新版使用 React + Tailwind CSS，直接以项目已确认配方为默认值，覆盖对话、权限弹窗、MCP 列表及 bash/read/write/edit/mcp 工具状态；说明及 JSON 默认收起。core 默认把全局及项目根目录的 `AGENTS.md` 加入首次模型请求，并自动摘要过长上下文；原始记录保留。配置、压缩失败与取消行为见[项目指令和上下文压缩](docs/context.md)。仍不支持配置热更新或增量 RPC 事件。

## 日志

core 和 TUI 使用统一的 `log(level, message, fields)` 入口，将 JSONL 日志保存到 `~/.local/state/sparrow/logs/`，不在全屏终端输出常规日志。设置了 `XDG_STATE_HOME` 时使用其下的 `sparrow/logs/`，也可用绝对路径的 `SPARROW_LOG_DIR` 覆盖；`SPARROW_LOG_LEVEL=debug` 可开启 RPC 调试记录。

每次启动都有一个共同 `runId`，两端分别写 `core-<runId>-<pid>.jsonl`、`tui-<runId>-<pid>.jsonl`，保留历史，文件权限为 `0600`。记录启动、模型/工具执行、超时/取消及错误，并过滤常见敏感字段和已知密钥。当前不自动清理历史日志；分享前仍需检查是否含敏感信息。详见 [日志说明](docs/logging.md)。

## 开发

```bash
pnpm exec tsc --noEmit
pnpm run test:core
pnpm run test:package
pnpm run biome:check
cargo check
cargo test
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```

`cargo test` 中的本地 core 集成测试需要 Node 和已安装的 pnpm 依赖。测试使用模拟 OpenAI SSE 服务，不需要真实 API key，也不会调用收费模型。测试临时数据移入回收站，不使用 `rm`。

详见 [架构](docs/architecture.md) 和 [RPC 协议](docs/rpc.md)。

许可证：ISC（与 `package.json` 一致）。
