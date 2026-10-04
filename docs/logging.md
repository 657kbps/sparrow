# 文件日志

core/TUI 共用 `src/logging/mod.rs` 的 `log(Level, message, fields)`，同一进程写入一个纯文本 `.log` 文件。每条记录包含 UTC 毫秒时间、日志级别、组件/进程号、消息和可选的诊断键值：

```text
2026-10-04T08:32:01.123Z INFO  sparrow[12345] Generation finished durationMs=100 cancelled=false manualCompaction=false
```

默认路径 `~/.local/state/sparrow/logs/sparrow-<随机ID>-<pid>.log`。设置绝对路径 `XDG_STATE_HOME` 时改用该 state home；`SPARROW_LOG_DIR` 可指定绝对日志目录，`SPARROW_LOG_LEVEL` 可设 debug/info/warn/error（默认 info）。历史 JSONL 日志不迁移或改写；会话快照仍保持当前 JSON 格式，与运行日志分开。

每次启动创建独立文件，Unix 下新目录为 0700、文件为 0600，不修改已有日志目录权限。常规日志不写 stdout/stderr；`--rpc` stdout 首行只用于 JSON 握手，提供 logFile 路径。TUI 错误诊断在终端恢复后输出。

记录启动、初始化、生成结束、操作拒绝、权限等待超时、标题生成失败、终端初始化/恢复及 panic。不记录完整配置、prompt、工具参数、对话或命令输出。日志入口过滤常见敏感字段，替换已注册的 API key、RPC token 和 MCP header。嵌套诊断展开为点分隔键值，字符串加引号；换行、回车和终端控制字符被转义，不能伪造额外记录或注入终端命令。

复用 Rust `log` 的级别、过滤和普通记录接口，不再将消息先编码为 JSON 再解析。外部库日志仍不自动转存。日志是同步无缓冲写入，失败不直接破坏工具逻辑，退出时报告日志故障；不构成断电安全保证。脱敏不是对未知秘密的完整保证，分享日志前仍应检查路径和错误文字。

没有自动清理或压缩历史日志，需要用户管理磁盘空间，删除时建议移入回收站。
