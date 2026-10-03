# TUI 配色预览

React + Tailwind CSS 网页，使用 Vite 开发和构建。

在项目根目录执行：

```bash
pnpm install
pnpm run preview:dev
```

打开命令输出的本地地址。默认端口被占用时，Vite 自动选择空闲端口；也可用 `pnpm run preview:dev --port 5174` 指定端口。

```bash
pnpm --filter @sparrow/tui-preview test  # 运行预览测试
pnpm run preview:build    # 类型检查并构建到 tui-preview/dist/
pnpm run preview:serve    # 预览构建结果
```

- 左侧按消息、面板、Markdown、代码分组，点击前景 / 背景色块选择编辑项。
- 右侧选择终端基础色、继承或调整亮度，终端实时更新。
- 顶部切换场景与主题；预览设置中调整行列尺寸。
- 「配方 JSON」提供导入、复制、下载和旧版草稿备份。导入失败不会修改当前配方。
- 配方自动存入 `sparrow-tui-color-recipes-v2`，兼容原页面的格式。同一浏览器来源下可共享草稿；从本地文件切换到开发服务器时，请手动导出 / 导入。

默认配方直接读取项目的 `tui/ui/theme/colors.json`，每次初始化 / 恢复默认时生成独立副本，不在网页中维护另一套默认值。已有有效浏览器草稿仍优先；可用「恢复已确认配方」替换草稿。颜色计算和调色板分别位于 `src/color-model.js`、`src/themes.js`，使用 ES 模块加载。说明见 [配色文档](../docs/tui-colors.md)。

## 场景覆盖

场景菜单按对话、工具、权限、MCP、其他分组，共 33 个示例：

- 原有对话、Markdown、思考、压缩、错误、多行输入、会话列表和帮助。
- `bash` 的等待 / 运行 / 成功 / 失败 / 长输出；`read` 的分页、图片读取文字提示和失败；`write` 的新建、等待和失败；`edit` 的替换和匹配失败；`mcp` 的搜索、描述、调用及连接错误。
- 权限弹窗的 bash 命令与完整命令、外部读取、写入路径、相同 edit 请求、MCP 多规则、拒绝理由、校验错误、提交中和长详情滚动。
- MCP 列表的禁用、未连接、连接中、已连接、失败、工具展开、空工具、长名称和空配置。
- 文本反色选择、复制提示和粘贴图片路径。帮助文字与当前 Rust TUI 一致。

权限示例只展示样式，选项和拒绝理由均为静态文本，不接受点击、输入或键盘操作；通过场景菜单查看不同状态。复制场景右上角显示与实际 TUI 一致的 `Copied`。MCP 支持 ↑ / ↓、Home / End、Space 启用 / 禁用、Enter 展开、PageUp / PageDown 滚动和 Esc 返回。演示操作仅改变内存状态，重新选择场景会重置示例，不写入颜色配方。

样式依据 `tui/ui/permission.rs`、`mcp.rs`、`message.rs` 和 `theme/mod.rs`：权限面板与 MCP 选中行共用输入面板配方，弱化文字共用上下文前景，标题和权限箭头使用 ANSI 4。工具不按名称或状态新增配色，只有三个配方：`toolName` 供名称和左侧符号（含 spinner）使用、为 ANSI 7，`toolCommand` 供命令摘要使用、为 ANSI 8，`tool` 供执行结果使用、为 ANSI 7，背景均继承全局。名称与命令用空格分隔，标题单行显示并省略超长部分，等待时显示 `~`，运行时播放 spinner；成功或失败后默认收起，bash / write / read / edit / MCP 分别使用 `$` / `!` / `%` / `&` / `#`，其他工具保留 `+`，展开统一用 `-`。read/write/edit 仅显示路径，MCP 名称全大写、命令简写为 `<action>::<target>`；命令摘要复用 `core/agent/tool-command.ts`，与实际 core 一致。展开结果复用 Thinking 的完整布局：左边框与正文间隔两个字符，正文上下各留一行填充，栅格末尾只保留一行消息间距，不再设置展示行数上限。工具与思考均可点击展开正文或边框收起；拖选文字不会折叠，键盘可通过标题或展开正文的 Enter / Space 收起。工具结果和 thinking 展开内容均为纯文本，仅模型回复使用 Markdown 样式。`edit` 结果没有实际 TUI 未渲染的彩色 diff，图片也不渲染网页缩略图。

压缩场景与实际 TUI 一致：居中显示 `⠹ Compacting context`，左侧 spinner 每 80ms 更新，两侧横线填满正文宽度；结束后原地切换为 `⌘ Context compacted`，保留分隔行并展示后续回复，不显示时长。分隔行使用普通消息间距与独立的 `compaction` 前景 / 背景配方，默认前景为 ANSI 7，与工具名称相同。可重新演示或结束压缩，切走场景、隐藏页面或离开页面时停止动画。

本页不调用模型或 MCP、不修改实际 TUI，也不实时读取终端配色。构建结果使用相对资源路径，可部署到静态服务器；不支持直接双击新版 HTML。
