# 文件日志

## 统一入口和格式

业务代码不直接用 `console.*`、`println!` 输出日志。core 和 TUI 均通过 `log(level, message, fields)` 记录事件：

```typescript
// core/logging/logger.ts，使用 Pino
log('info', 'Model request started', { sessionId, model });
```

```rust
// tui/logging/mod.rs，使用 log facade
log(Level::Info, "Terminal initialized", json!({}));
```

两个实现都输出 JSONL，一行一个 JSON 对象，记录格式版本当前为 1：

```json
{"version":1,"timestampMs":1780000000000,"level":"info","component":"core","pid":12345,"runId":"<uuid>","message":"Model request started","fields":{"sessionId":"<uuid>","model":"example"}}
```

- `timestampMs`：Unix 毫秒时间戳。
- `level`：debug / info / warn / error，默认 info。
- `component`：core 或 tui；`pid` 为对应进程 ID。
- `runId`：一次启动的关联 ID。TUI 生成并传给受管 core，两端一致。
- `message`：事件描述；`fields`：结构化元数据，不覆盖顶层字段。

Node stdout 只输出一次连接握手，不输出常规日志。两端 stderr 只保留 CLI 帮助、错误提示及日志无法初始化/写入时的用户诊断；TUI 在恢复终端后才显示正常错误提示。它们不是额外的日志后端。

## 文件位置

默认目录：

```text
~/.local/state/sparrow/logs/
  tui-<runId>-<pid>.jsonl
  core-<runId>-<pid>.jsonl
```

如果设置了绝对路径的 `XDG_STATE_HOME`，默认改为 `$XDG_STATE_HOME/sparrow/logs/`。可以使用 `SPARROW_LOG_DIR` 指定绝对路径，或使用 `SPARROW_LOG_LEVEL=debug` 查看 RPC 时长等调试事件；两端使用相同设置。

每次启动创建独立文件，不覆盖历史日志。两端分文件，避免跨进程同时写同一文件的交错问题；通过文件名和记录中的 `runId` 查找同一次运行。core 握手也提供其日志文件路径，TUI 会将此路径记入自己的日志。

新建日志目录权限为 `0700`、文件为 `0600`（Unix），不修改用户指定的已有目录权限。日志不放在工作项目中，不应提交到版本控制。当前不自动清理或压缩历史日志，需要用户自行管理磁盘空间。

## 记录范围和隐私

- core：启动/关闭、配置模板和迁移、会话初始化、RPC 拒绝、模型请求、工具执行、运行错误。bash 使用 pi 源码的本地移植，通过通用工具记录标记成功或失败，不额外记录独立的进程退出/超时/取消事件。
- TUI：启动/关闭、core 连接、RPC 错误/恢复、终端初始化/恢复、panic。
- 默认不记录每次状态轮询；debug 级别可以记录方法名、耗时和成功状态。
- 不传入完整配置、对话、prompt、工具参数或命令输出。工具记录调用 ID、名称、时长及成功/失败状态，不记录正文、命令退出原因或输出字节数。
- 日志入口过滤常见敏感字段及整个业务 payload，并替换已注册的 API key / RPC token。畸形配置 JSON 的错误不回显原文。
- core 的错误日志包含异常名称、消息、堆栈和可用的错误代码；日志仍可能包含目录、模型名和第三方错误文本。分享前检查内容，脱敏并不是处理所有未知秘密的保证。

core 使用同步文件写入，TUI 使用无缓冲、互斥保护的文件写入，因此强制退出前已记录的事件不会滞留在应用缓冲中。这不构成断电安全保证，也无法记录 SIGKILL 之后的事件。无法创建日志文件时启动失败；运行中的写入失败不会让模型/工具逻辑抛出新异常，退出时会报告日志故障。
