# Core 内置工具

默认工具组包含 `bash`、`write`、`edit`、`read`；生产工厂还接入 `mcp` 代理，通过 `ToolRegistry` 向模型声明和执行。工具执行受 permission 策略检查；配置及 MCP 能力分别见 [权限控制](permissions.md) 和 [MCP](mcp.md)。bash 所需的源码从 `@earendil-works/pi-coding-agent` 0.99.2 移植到 `core/tools/bash/`，包括执行、输出累积、截断、shell 选择和进程等待。`core/tools/bash.ts` 适配 pi-ai 参数校验、Sparrow 的 `ToolResultMessage` 和取消信号。项目不依赖 pi-coding-agent 包，也不创建 pi 的 agent 或会话。write/edit/read 及 read 的图片缩放策略参考 0.87.1 源码，本地移植；图片解码使用独立的 Photon WASM 库，头部尺寸解析使用 image-size。移植部分的 MIT 许可见 `core/tools/PI-LICENSE`；Photon 的 Apache-2.0 和 image-size 的 MIT 许可随打包产物保留。

## bash

```json
{ "command": "pnpm run test:core", "timeout": 120 }
```

- 声明、参数 schema 和 constrained sampling 配置直接采用上游。参数校验使用同一个 pi-ai 校验器，包括它的类型转换行为。
- 执行前通过 tree-sitter Bash 语法树检查命令、嵌套调用和路径权限，不通过运行 shell 来分析输入；详细范围见 [权限控制](permissions.md#bash-语法树分析)。
- 在调用的项目工作目录执行，合并 stdout/stderr；shell 选择及进程处理沿用移植的 pi 源码。
- 模型可见输出保留末尾最多 **2000 行或 50KiB**，先触及哪个限制就按哪个截断。通常只保留完整行；最后一行本身过长时保留其末尾，不截断 UTF-8 字符。
- 输出超限时，完整原始输出保存到系统临时目录的 `pi-bash-<随机标识>.log`。结果文字包含完整路径；成功或非零退出的返回值也保留上游 `details`，包括截断信息与 `fullOutputPath`。超时和取消由移植的执行器抛出异常，core 转为失败结果，日志路径仍保留在异常文字中。
- 临时日志不自动清理，磁盘日志不受显示字节限制。日志权限由上游及进程 umask 决定，**不再保证 `0600`**；在共享系统使用前应检查权限或设置适当的 umask，无需保留的日志应移入回收站。
- **默认没有超时**。可选 `timeout` 是正数，单位秒，允许小数；上游计时器的最大值为 2147483.647 秒。取消仍然有效。
- 成功时返回输出，无输出时返回 `(no output)`；非零退出及信号终止遵循上游错误结果，超时和取消转为失败结果，保留上游已收集的输出及错误文字。
- `structuredContent` 原样保留在会话结果中，包含 `output`、`truncated`、`exit_code`、`wall_time_seconds`，必要时包含 `full_output_path`。它与模型可见内容使用不同上限：最多保留 1MiB 的原始输出，超出时保留首尾各 512KiB 并加入省略标记。后续模型请求使用标准 `content`，不会额外发送这份结构化内容。
- 按 pi 的默认方式执行非交互 shell，**不再禁用 `BASH_ENV`**。继承当前进程的 PATH，不追加 pi 的工具目录，不读取 pi 配置，并移除父进程的 pi 会话元数据，避免将它们误认为 Sparrow 的会话环境。
- 超时或取消由移植的执行器清理正在执行的进程树。正常退出后不再由 core 强制杀死后台后代；管道输出收尾采用上游的空闲等待策略。

Sparrow 不移植 pi 的实时工具更新、终端渲染、会话/配置和全局进程注册接口，也不增加 shell hook、远程执行配置。运行中的工具由 Sparrow 的 agent 取消信号管理。其余执行和输出算法保留 0.99.2 的行为；上游更新不会自动改变本地源码，需要显式同步并验证。

### 破坏性变更

移除了 `config.bash`（`timeoutMs`、`maxOutputBytes`），新配置模板不再生成此项。旧配置文件中的该字段会被忽略，不会自动改写原文件。工具参数 `timeoutMs` 也不再兼容，调用者应改用 `timeout`。旧式未知参数按 pi 的 schema 校验规则处理，不能依赖它们控制超时。没有传 `timeout` 的命令会持续运行，直到正常结束或被取消。

## read

```json
{ "path": "src/example.ts", "offset": 1, "limit": 100 }
```

- 文本以 UTF-8 读取，保留 BOM 和换行。`offset` 从 1 开始，`limit` 为正整数；省略时从第一行读取。兼容严格模型 schema 为可选参数发送的 `null`，将其视为未提供。
- 保留开头最多 **2000 行或 50KiB** 的完整行，并给出继续读取的 `offset`。单行本身超限时不返回残缺内容，而是提示使用 bash；示例路径经过 shell 引号处理。超限结果的 `details.truncation` 保留截断信息。
- 目前先读入整个文件再分页；`offset`/`limit` 限制返回内容，不限制底层读盘量。末尾换行后的空行与 pi 一样可通过 offset 读取。
- 根据文件内容识别 JPEG、PNG、GIF、WebP、BMP，不依赖扩展名。图片返回说明文字和标准 `image` 附件，忽略文本分页参数；BMP 转为 PNG，JPEG/WebP 的 EXIF 方向在重新编码前校正。
- 默认尺寸不超过 **2000×2000**，base64 附件小于 **4.5MiB**。优先 PNG，超限时尝试 JPEG 和继续缩小尺寸；转换后可能丢失透明度或动画。解码前限制编码文件不超过 **20MiB**、头部像素数不超过 **2500 万**，过大的图片需先自行缩小。
- 模型配置必须声明 `input: ["text", "image"]` 且接口真正支持图片，才会向模型发送附件。新建的 GPT-4.1 模板已声明该能力，旧配置需自行补充。纯文本模型会收到提示；附件仍保留在会话中。TUI 显示读取/转换说明，不显示图片或传输 base64。
- 支持取消；读盘使用 AbortSignal，图片处理在各阶段检查取消，但不能中断正在执行的单次 WASM 解码/编码。打包时内嵌 WASM 和图片库许可，不需要额外资源文件或 pi SDK。

## write

```json
{ "path": "src/example.ts", "content": "export const example = 1;\n" }
```

以 UTF-8 创建或覆盖文件，自动创建父目录。`content` 可以为空字符串。适合新文件或完整重写；局部修改优先使用 `edit`。

## edit

```json
{
  "path": "src/example.ts",
  "edits": [
    { "oldText": "const first = 1;", "newText": "const first = 2;" },
    { "oldText": "const last = 3;", "newText": "const last = 4;" }
  ]
}
```

- `edits` 至少包含一个替换，`oldText` 非空，`newText` 可以为空以删除匹配内容。
- 所有替换匹配同一份原始文件，不依次匹配前一个替换的结果。每个匹配必须唯一，区域不能重叠或嵌套；任一替换校验失败，整个调用不写入。
- 优先精确匹配。保留 pi 的兼容匹配：忽略行末空白差异，规范化 Unicode 字符、引号、横线和特殊空格。兼容匹配只重写涉及的行，其他行保留原始内容；存在多个规范化等价匹配时仍拒绝修改。
- 匹配时统一 CRLF/CR 为 LF，写回时恢复原文件的 LF/CRLF 风格并保留 UTF-8 BOM。不主动增加末尾换行。
- 无实际内容变化时返回失败结果。成功结果的 `details` 保存行号 diff、unified patch 和 `firstChangedLine`，供会话记录或后续展示使用。
- 兼容旧式 `{ path, oldText, newText }`，以及单个替换对象或 JSON 字符串形式的 `edits`；模型声明仍使用标准数组。

## 路径、并发与安全

read/write/edit 支持相对路径、绝对路径、`~`/`~/`、`file://`，以及 pi 的 `@` 前缀和 Unicode 空格处理；相对路径以调用的项目目录为基准，不限制文件必须位于该目录内。

read 额外兼容 macOS 截图文件名的 Unicode 空格、组合字符和弯引号差异。read 不参与写入队列，与外部写入并发时不保证读取到稳定快照。

同进程内 write/edit 对同一文件排队，已有符号链接别名按真实路径识别。等待队列及文件操作之间检查取消信号；正在执行的文件操作完成前不会释放队列。队列不覆盖 bash、其他进程、硬链接或尚不存在文件的所有别名，也不是跨进程锁。

工具默认需要权限确认，但没有沙箱。取消不能回滚已写入的内容，普通文件写入也不是原子事务。仅在可信项目中使用；文件内容、图片附件和 bash 临时日志可能含敏感信息；图片会保存到会话，并可能发给所选模型服务。
