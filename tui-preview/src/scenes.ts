export interface Scene {
  id: string;
  name: string;
  draft?: string;
  context?: string;
  path?: string;
  screen?: 'sessions' | 'help' | 'mcp';
  permission?: boolean;
  notice?: string;
}

export const scenes: Scene[] = [
  { id: 'overview', name: '综合配色', draft: '继续修复失败的测试', context: '10.0%/272K' },
  { id: 'empty', name: '新会话', draft: '', context: '0.0%/272K' },
  { id: 'streaming', name: '流式输出', draft: '', context: '18.6%/272K' },
  { id: 'tools', name: '工具运行', draft: '测试通过后再检查类型', context: '24.8%/272K' },
  { id: 'compact', name: '压缩中', draft: '', context: '94.2%/272K' },
  {
    id: 'compact-done',
    name: '压缩完成',
    draft: '继续补充恢复流程测试',
    context: '21.3%/272K',
  },
  { id: 'errors', name: '错误', draft: '重试，并修复失败的测试', context: '31.7%/272K' },
  { id: 'cancelled', name: '取消请求', draft: '只检查 RPC 层即可', context: '16.2%/272K' },
  { id: 'markdown', name: 'Markdown', draft: '补充损坏文件的测试', context: '12.4%/272K' },
  {
    id: 'multiline',
    name: '多行输入',
    draft:
      '请补充以下测试：\n1. 缺失配置时使用默认值\n2. 损坏文件时不覆盖原文件\n3. 保留用户手动修改\n\n测试完成后给出结果。',
    context: '8.9%/272K',
    path: '~/Projects/sparrow/worktrees/config-recovery/tests/fixtures/nested-project',
  },
  { id: 'sessions', name: '会话列表', screen: 'sessions' },
  { id: 'sessions-loading', name: '会话加载中', screen: 'sessions' },
  { id: 'sessions-empty', name: '无保存会话', screen: 'sessions' },
  { id: 'help', name: '帮助', screen: 'help' },
  {
    id: 'tool-read',
    name: 'read · 文本 / 图片 / 失败',
    draft: '继续读取下一页',
    context: '14.5%/272K',
  },
  {
    id: 'tool-write',
    name: 'write · 新建 / 等待 / 失败',
    draft: '继续写入配置',
    context: '15.0%/272K',
  },
  { id: 'tool-edit', name: 'edit · 替换 / 匹配失败', draft: '检查替换结果', context: '15.4%/272K' },
  {
    id: 'tool-mcp',
    name: 'mcp · 搜索 / 描述 / 调用',
    draft: '读取完成后给出结果',
    context: '17.8%/272K',
  },
  {
    id: 'tool-states',
    name: 'bash · 各状态 / 完整输出',
    draft: '修复失败项',
    context: '24.8%/272K',
  },
  { id: 'permission-bash', name: 'bash 权限', permission: true },
  { id: 'permission-read', name: '读取外部目录', permission: true },
  { id: 'permission-write', name: '写入路径权限', permission: true },
  { id: 'permission-edit', name: 'edit · 相同请求', permission: true },
  { id: 'permission-mcp', name: 'MCP · 多条规则', permission: true },
  { id: 'permission-reason', name: '填写拒绝理由', permission: true },
  { id: 'permission-reason-error', name: '理由校验错误', permission: true },
  { id: 'permission-pending', name: '提交权限决定', permission: true },
  { id: 'permission-long', name: '长命令 / 滚动详情', permission: true },
  { id: 'mcp', name: '服务器 / 所有状态', screen: 'mcp' },
  { id: 'mcp-tools', name: '展开工具 / 长名称', screen: 'mcp' },
  { id: 'mcp-empty', name: '未配置服务器', screen: 'mcp' },
  { id: 'selection', name: '文本选择 / 反色', draft: '继续检查', context: '10.0%/272K' },
  {
    id: 'clipboard',
    name: '复制提示 / 图片路径',
    draft: '/tmp/sparrow-paste-image.png',
    context: '10.0%/272K',
    notice: 'Copied',
  },
];

export const sceneGroups = [
  {
    name: '对话',
    scenes: scenes.filter(
      (scene) =>
        !scene.screen &&
        !scene.permission &&
        !scene.id.startsWith('tool-') &&
        !['selection', 'clipboard'].includes(scene.id),
    ),
  },
  { name: '工具', scenes: scenes.filter((scene) => scene.id.startsWith('tool-')) },
  { name: '权限', scenes: scenes.filter((scene) => scene.permission) },
  { name: 'MCP', scenes: scenes.filter((scene) => scene.screen === 'mcp') },
  {
    name: '其他',
    scenes: scenes.filter(
      (scene) =>
        (scene.screen && scene.screen !== 'mcp') || ['selection', 'clipboard'].includes(scene.id),
    ),
  },
];

export const sessions = [
  ['检查配置读取逻辑，并补充测试', 'Just now'],
  ['修复 TUI 滚动时的渲染问题', '3 hours ago'],
  ['梳理 JSON-RPC 错误处理与会话恢复流程', 'Yesterday'],
  ['补充 Markdown 代码高亮、长行换行和选择复制的边界测试', '2026/03/16'],
  ['New session', '2025/12/18'],
];

export const helpText = `Sparrow Help

Enter sends a message.
Shift+Enter / Ctrl+J inserts a newline.
Ctrl+V pastes clipboard text or saves an image to /tmp and inserts its path.
Shift+Tab changes thinking for the next message.
Ctrl+P changes the model for the next message.
Ctrl+N / /new creates a fresh session.
Ctrl+R lists sessions in the current directory.
Ctrl+\` opens MCP servers; Space toggles, Enter lists tools.
Ctrl+C copies and clears the entire editor.
Up / Down browses sent messages at the editor boundaries; Down restores the draft.
Esc cancels the current request.
Ctrl+D exits.
Ctrl+H opens this help. Esc returns to the conversation.

Permission Required appears over the input area.
Different permission categories are confirmed separately.
Up/Down selects; Enter confirms; Esc denies.
y: allow once; s: allow matching rules this session.
n: deny; r: deny with a reason sent to the model.
Press a letter once to select, then again to confirm.
In reason entry, Enter submits and Esc returns to the options.
Ctrl+C cancels the current request while the permission dialog is open.

Use the mouse wheel or PageUp / PageDown to scroll. Home / End jumps.
Click Thinking / Thought to expand or collapse.
Click expanded thought content to collapse it.
Drag to select any visible text; release to copy to the clipboard.
The terminal must allow OSC 52 clipboard writes.
The editor draft is preserved while overlays are open.`;
