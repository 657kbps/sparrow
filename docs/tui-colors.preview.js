(() => {
  const {
    definitions,
    bases,
    baseNames,
    terminalTheme,
    algorithm,
    recipe,
    defaults,
    baseColor,
    effectiveColor,
    validate,
  } = globalThis.SparrowColorRecipes;
  const byId = (id) => document.getElementById(id);
  const storageKey = 'sparrow-tui-color-recipes-v2';
  let colors = defaults();
  let theme = terminalTheme;
  let active = { id: 'input', channel: 'background' };
  let legacy = null;

  function exportData() {
    return { version: 2, algorithm, terminalPreviewTheme: theme, colors };
  }

  function loadDraft() {
    try {
      legacy = localStorage.getItem('sparrow-tui-custom-colors-v1');
      const saved = JSON.parse(localStorage.getItem(storageKey));
      if (saved) {
        colors = validate(saved);
        theme = saved.terminalPreviewTheme;
      }
    } catch {
      byId('draft-note').textContent = '浏览器存储不可用或草稿无效；仍可复制和导入配方。';
    }
    if (legacy !== null) {
      byId('legacy').hidden = false;
      byId('draft-note').textContent =
        '旧版 256 色 / RGB 草稿未删除。新配方使用独立存储，可下载旧版草稿备份。';
    }
  }

  function save() {
    try {
      localStorage.setItem(storageKey, JSON.stringify(exportData()));
    } catch {
      byId('draft-note').textContent = '无法保存到浏览器，请复制或下载配方备份。';
    }
  }

  function percentLabel(amount) {
    return `${amount > 0 ? '+' : ''}${Number((amount * 100).toFixed(4))}%`;
  }

  function shortLabel(item) {
    if (item.base === 'inherit') return '继承';
    const base =
      item.base === 'terminal.foreground'
        ? '前景'
        : item.base === 'terminal.background'
          ? '背景'
          : item.base.slice(5);
    return `${base}${item.lightness ? percentLabel(Math.round(item.lightness * 1000) / 1000) : ''}`;
  }

  function update(item) {
    colors[active.id][active.channel] = item;
    save();
    render();
    byId('message').textContent = '';
  }

  function changeLightness(percent) {
    if (!Number.isFinite(percent) || percent < -100 || percent > 100) {
      byId('message').textContent = '亮度必须在 -100% 到 +100% 之间。';
      return;
    }
    const item = colors[active.id][active.channel];
    if (item.base !== 'inherit') update(recipe(item.base, Math.round(percent * 10000) / 1000000));
  }

  function createTarget(id, name) {
    const row = document.createElement('div');
    row.className = 'target';
    row.dataset.part = id;
    const title = document.createElement('span');
    title.className = 'target-label';
    title.textContent = name;
    row.append(title);
    for (const channel of ['foreground', 'background']) {
      const button = document.createElement('button');
      button.type = 'button';
      button.className = 'color-button';
      button.dataset.part = id;
      button.dataset.channel = channel;
      const chip = document.createElement('span');
      chip.className = 'chip';
      button.append(chip, document.createElement('span'));
      button.addEventListener('click', () => {
        active = { id, channel };
        render();
      });
      row.append(button);
    }
    byId('targets').append(row);
  }

  function createBase(base, name) {
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'base-button';
    button.dataset.base = base;
    const sample = document.createElement('span');
    sample.className = 'base-sample';
    const info = document.createElement('span');
    info.className = 'base-info';
    info.append(document.createTextNode(name));
    const hex = document.createElement('span');
    hex.className = 'hex';
    info.append(hex);
    button.append(sample, info);
    button.addEventListener('click', () =>
      update(recipe(base, colors[active.id][active.channel].lightness)),
    );
    byId('bases').append(button);
  }

  function createQuickAdjustment(percent) {
    const button = document.createElement('button');
    button.type = 'button';
    button.dataset.percent = String(percent);
    button.textContent = percentLabel(percent / 100);
    button.addEventListener('click', () => changeLightness(percent));
    byId('quick').append(button);
  }

  function renderTargets() {
    for (const [id, name] of definitions) {
      const row = byId('targets').querySelector(`.target[data-part="${id}"]`);
      row.classList.toggle('active', id === active.id);
      for (const channel of ['foreground', 'background']) {
        const hex = effectiveColor(id, channel, colors, theme);
        byId('terminal').style.setProperty(
          `--${id}-${channel === 'foreground' ? 'fg' : 'bg'}`,
          hex,
        );
        const button = row.querySelector(`[data-channel="${channel}"]`);
        const item = colors[id][channel];
        button.title = `${name} ${channel === 'foreground' ? '前景' : '背景'}：${baseNames[item.base]} ${percentLabel(item.lightness)} → ${hex}`;
        button.setAttribute('aria-label', button.title);
        button.setAttribute('aria-pressed', String(id === active.id && channel === active.channel));
        button.querySelector('.chip').style.setProperty('--sample', hex);
        button.lastElementChild.textContent = shortLabel(item);
      }
    }
  }

  function renderBases(item) {
    for (const button of byId('bases').children) {
      const hex = baseColor(button.dataset.base, theme);
      button.querySelector('.base-sample').style.setProperty('--sample', hex);
      button.querySelector('.hex').textContent = hex;
      button.setAttribute('aria-pressed', String(button.dataset.base === item.base));
    }
  }

  function renderAdjustment(item) {
    const inherited = item.base === 'inherit';
    byId('inherit').setAttribute('aria-pressed', String(inherited));
    for (const id of ['lightness', 'percent', 'reset-adjustment']) byId(id).disabled = inherited;
    const percent = Number((item.lightness * 100).toFixed(4));
    byId('lightness').value = String(percent);
    byId('percent').value = String(percent);
    for (const button of byId('quick').children) {
      button.disabled = inherited;
      button.setAttribute('aria-pressed', String(Number(button.dataset.percent) === percent));
    }
  }

  function renderSelection(item) {
    const name = definitions.find(([id]) => id === active.id)[1];
    byId('editing').textContent = `${name} · ${active.channel === 'foreground' ? '前景' : '背景'}`;
    const hex = effectiveColor(active.id, active.channel, colors, theme);
    byId('selected').textContent =
      item.base === 'inherit'
        ? `继承所在区域 → 当前 ${hex}`
        : `${baseNames[item.base]} ${baseColor(item.base, theme)} → ${percentLabel(item.lightness)} → ${hex}`;
    const result = byId('result');
    result.style.setProperty('--result-bg', effectiveColor(active.id, 'background', colors, theme));
    result.style.setProperty('--result-fg', effectiveColor(active.id, 'foreground', colors, theme));
    result.textContent = `生成色 ${hex} · 中文 Aa 123`;
  }

  function render() {
    const item = colors[active.id][active.channel];
    renderTargets();
    renderBases(item);
    renderAdjustment(item);
    renderSelection(item);
    byId('terminal').style.setProperty('--terminal-blue', baseColor('ansi.4', theme));
    byId('terminal').style.setProperty('--terminal-cyan', baseColor('ansi.6', theme));
    byId('theme').value = theme;
    byId('output').value = JSON.stringify(exportData(), null, 2);
    byId('theme-source').textContent =
      theme === terminalTheme
        ? 'Ghostty / Adwaita Dark · 默认背景 #1d1d20；前景 #ffffff（省略的默认项已核对）。18 个基础色来自终端配置，不与生成色混为一谈。'
        : '模拟主题仅供检查配方效果；切换主题不会修改基础色引用和亮度参数。';
  }

  function setTheme(next) {
    theme = next;
    save();
    render();
  }

  async function copyRecipe() {
    try {
      const data = JSON.parse(byId('output').value);
      validate(data);
      await navigator.clipboard.writeText(JSON.stringify(data, null, 2));
      byId('message').textContent = '配方已复制，可直接发给我。';
    } catch {
      byId('output').focus();
      byId('output').select();
      byId('message').textContent = '未能复制：请检查配方，或手动复制已选中的内容。';
    }
  }

  function download(text, filename) {
    const url = URL.createObjectURL(new Blob([text], { type: 'application/json' }));
    const link = document.createElement('a');
    link.href = url;
    link.download = filename;
    link.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  function importRecipe() {
    try {
      const data = JSON.parse(byId('output').value);
      colors = validate(data);
      theme = data.terminalPreviewTheme;
      save();
      render();
      byId('message').textContent = '配方已导入。';
    } catch (error) {
      byId('message').textContent = `导入失败：${error.message}`;
    }
  }

  function bindControls() {
    byId('lightness').addEventListener('input', (event) =>
      changeLightness(Number(event.target.value)),
    );
    byId('percent').addEventListener('change', (event) =>
      changeLightness(event.target.value.trim() === '' ? Number.NaN : Number(event.target.value)),
    );
    byId('inherit').addEventListener('click', () => update(recipe('inherit')));
    byId('reset-adjustment').addEventListener('click', () => changeLightness(0));
    byId('theme').addEventListener('change', (event) => setTheme(event.target.value));
    byId('use-terminal').addEventListener('click', () => setTheme(terminalTheme));
    byId('reset').addEventListener('click', () => {
      colors = defaults();
      save();
      render();
      byId('message').textContent = '已恢复已确认配方。';
    });
    byId('copy').addEventListener('click', copyRecipe);
    byId('download').addEventListener('click', () =>
      download(JSON.stringify(exportData(), null, 2), 'sparrow-tui-color-recipe.json'),
    );
    byId('legacy').addEventListener('click', () => {
      if (legacy !== null) download(legacy, 'sparrow-tui-colors-v1-backup.json');
    });
    byId('import').addEventListener('click', importRecipe);
  }

  loadDraft();
  for (const [id, name] of definitions) createTarget(id, name);
  for (const [base, name] of bases) createBase(base, name);
  for (const percent of [-20, -10, -5, 0, 5, 10, 20, 40]) createQuickAdjustment(percent);
  bindControls();
  render();
})();
