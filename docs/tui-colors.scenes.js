// Scene state is separate from color recipes; file:// needs no module loader.
(() => {
  const scenes = [
    {
      id: 'overview',
      name: '综合配色 / 思考',
      note: '集中比较用户、思考、工具、代码和错误样式。思考可展开、结束或重新演示。',
      draft: '继续修复失败的测试',
      context: '10.0%/272K',
    },
    {
      id: 'empty',
      name: '新会话 / 空闲',
      note: '新会话没有欢迎面板或消息，上下文为 0；输入区固定在底部。',
      draft: '',
      context: '0.0%/272K',
    },
    {
      id: 'streaming',
      name: '思考展开 / 流式正文',
      note: '展开的思考左边框与尚未完成的正文；内容为静态样本，不连接模型。',
      draft: '',
      context: '18.6%/272K',
    },
    {
      id: 'tools',
      name: '工具运行 / 成功 / 截断',
      note: '运行中的工具使用基础背景，成功工具使用成功背景，长输出显示隐藏行数。',
      draft: '测试通过后再检查类型',
      context: '24.8%/272K',
    },
    {
      id: 'compact',
      name: '压缩上下文中',
      note: 'Compacting 使用与 Thinking 相同的 spinner，可独立调整压缩状态配色；结束示例后显示 Compacted · 时长。',
      draft: '',
      context: '94.2%/272K',
    },
    {
      id: 'compact-done',
      name: '压缩后继续对话',
      note: '压缩完成后保留 Compacted · 时长，上下文占比下降，最近消息仍保留。可调整已完成示例时长。',
      draft: '继续补充恢复流程测试',
      context: '21.3%/272K',
    },
    {
      id: 'errors',
      name: '工具失败 / 请求错误',
      note: '比较工具失败背景、失败标题和请求 / 连接错误；错误信息采用示例文本。',
      draft: '重试，并修复失败的测试',
      context: '31.7%/272K',
    },
    {
      id: 'cancelled',
      name: '取消请求 / 保留内容',
      note: '取消后保留已生成的思考和正文，错误区域展示示例取消信息，可以继续输入。',
      draft: '只检查 RPC 层即可',
      context: '16.2%/272K',
    },
    {
      id: 'markdown',
      name: 'Markdown / 代码 / 长行',
      note: '标题、粗体、斜体、列表、引用、表格、行内代码、链接、分隔线及代码围栏可独立调整配色；代码正文沿用已有高亮配方。',
      draft: '补充损坏文件的测试',
      context: '12.4%/272K',
    },
    {
      id: 'multiline',
      name: '多行输入 / 长目录',
      note: '多行草稿向上扩展输入区，状态栏保持在下面；长目录在右侧裁切。',
      draft:
        '请补充以下测试：\n1. 缺失配置时使用默认值\n2. 损坏文件时不覆盖原文件\n3. 保留用户手动修改\n\n测试完成后给出结果。',
      context: '8.9%/272K',
      path: '~/Projects/sparrow/worktrees/config-recovery/tests/fixtures/nested-project',
    },
    {
      id: 'sessions',
      name: '会话列表 / 选中项',
      note: '会话列表占满终端，选中行使用输入面板配色；标题裁切，日期右对齐。点击或 ↑ / ↓ 切换选择，Enter 演示恢复会话。',
      screen: 'sessions',
    },
    {
      id: 'sessions-loading',
      name: '会话列表 / 加载中',
      note: '会话加载中只显示标题、加载提示和底部快捷键，不显示输入区或目录。',
      screen: 'sessions',
    },
    {
      id: 'sessions-empty',
      name: '会话列表 / 无记录',
      note: '当前目录没有已保存会话时的空列表。',
      screen: 'sessions',
    },
    {
      id: 'help',
      name: '帮助 / 快捷键',
      note: '帮助文字与当前 tui/ui/overlays.rs 一致，占满终端。窄屏裁切长行；可滚动阅读，底部保留返回提示。',
      screen: 'help',
    },
  ];
  globalThis.SparrowPreviewScenes = scenes;
  if (typeof document === 'undefined') return;

  const byId = (id) => document.getElementById(id);
  const terminal = byId('terminal');
  const sections = [...terminal.querySelectorAll('[data-scene]')];
  const rows = [...byId('session-list').querySelectorAll('.session-row')];
  let activeIndex = 0;
  let conversationId = 'overview';
  let selectedSession = 0;

  function selectSession(index) {
    selectedSession = Math.max(0, Math.min(rows.length - 1, index));
    for (const [rowIndex, row] of rows.entries()) {
      row.setAttribute('aria-selected', String(rowIndex === selectedSession));
    }
    rows[selectedSession].scrollIntoView({ block: 'nearest' });
  }

  function showScene(id) {
    const index = scenes.findIndex((scene) => scene.id === id);
    if (index === -1) return;
    activeIndex = index;
    const scene = scenes[index];
    const overlay = Boolean(scene.screen);
    if (!overlay) conversationId = id;
    for (const section of sections) section.hidden = section.dataset.scene !== id;
    for (const elementId of ['conversation', 'input-panel', 'input-edge', 'preview-path']) {
      byId(elementId).hidden = overlay;
    }
    byId('overlay').hidden = !overlay;
    byId('thinking-controls').hidden = id !== 'overview';
    byId('compaction-controls').hidden = id !== 'compact' && id !== 'compact-done';
    terminal.dataset.scene = id;
    byId('scene').value = id;
    byId('scene-note').textContent = scene.note;
    byId('preview-draft').textContent = scene.draft ?? '';
    byId('preview-context').textContent = scene.context ?? '';
    byId('preview-path').textContent = scene.path ?? '~/Projects/sparrow';
    byId('overlay-footer').textContent =
      scene.screen === 'help'
        ? 'Esc / Ctrl+H: return'
        : 'Up/Down: select  Enter: resume  Esc: return';
    byId('conversation').scrollTop = 0;
    terminal.querySelector('.overlay-content').scrollTop = 0;
    document.dispatchEvent(new Event('sparrow:scenechange'));
  }

  for (const scene of scenes) {
    const option = document.createElement('option');
    option.value = scene.id;
    option.textContent = scene.name;
    byId('scene').append(option);
  }
  byId('scene').addEventListener('change', (event) => showScene(event.target.value));
  for (const [id, offset] of [
    ['previous-scene', -1],
    ['next-scene', 1],
  ]) {
    byId(id).addEventListener('click', () =>
      showScene(scenes[(activeIndex + offset + scenes.length) % scenes.length].id),
    );
  }
  byId('preview-width').addEventListener('change', (event) => {
    terminal.style.width = event.target.value === 'full' ? '100%' : `${event.target.value}ch`;
  });
  byId('preview-rows').addEventListener('change', (event) => {
    terminal.style.setProperty('--preview-rows', event.target.value);
  });
  for (const [index, row] of rows.entries()) {
    row.addEventListener('click', () => selectSession(index));
  }
  const cancelledThought = byId('cancelled-thought-label').closest('details');
  cancelledThought.addEventListener('toggle', () => {
    byId('cancelled-thought-label').textContent = globalThis.SparrowColorRecipes.thoughtLabel(
      cancelledThought.open,
      120000,
    );
  });
  terminal.addEventListener('keydown', (event) => {
    const scene = scenes[activeIndex];
    if (!scene.screen) return;
    if (event.key === 'Escape') {
      event.preventDefault();
      showScene(conversationId);
      terminal.focus();
    } else if (scene.id === 'sessions') {
      const indices = {
        ArrowUp: selectedSession - 1,
        ArrowDown: selectedSession + 1,
        Home: 0,
        End: rows.length - 1,
      };
      if (Object.hasOwn(indices, event.key)) {
        event.preventDefault();
        selectSession(indices[event.key]);
      } else if (event.key === 'Enter') {
        event.preventDefault();
        showScene(conversationId);
        terminal.focus();
      }
    }
  });
  showScene('overview');
})();
