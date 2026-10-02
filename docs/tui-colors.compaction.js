(() => {
  const { spinnerFrame, compactedLabel } = globalThis.SparrowColorRecipes;
  const byId = (id) => document.getElementById(id);
  let startedAt = null;
  let elapsed = null;
  let timer = null;

  function render() {
    byId('compaction-live-label').textContent =
      elapsed === null
        ? `${spinnerFrame(startedAt === null ? 0 : performance.now() - startedAt)} Compacting`
        : compactedLabel(elapsed);
    byId('compaction-completed-label').textContent = compactedLabel(
      Number(byId('compacted-duration').value),
    );
    byId('finish-compaction').disabled =
      elapsed !== null || byId('terminal').dataset.scene !== 'compact';
    if (byId('terminal').dataset.scene === 'compact') {
      byId('preview-context').textContent = elapsed === null ? '94.2%/272K' : '21.3%/272K';
    }
  }

  function stopAnimation() {
    if (timer !== null) {
      clearInterval(timer);
      timer = null;
    }
  }

  function startAnimation() {
    stopAnimation();
    if (startedAt === null && byId('terminal').dataset.scene === 'compact') {
      startedAt = performance.now();
    }
    render();
    if (elapsed === null && !document.hidden && byId('terminal').dataset.scene === 'compact') {
      timer = setInterval(render, 80);
    }
  }

  function finish() {
    if (startedAt === null || elapsed !== null) return;
    elapsed = performance.now() - startedAt;
    stopAnimation();
    render();
  }

  function restart() {
    startedAt = performance.now();
    elapsed = null;
    if (byId('terminal').dataset.scene !== 'compact') {
      byId('scene').value = 'compact';
      byId('scene').dispatchEvent(new Event('change'));
    }
    startAnimation();
  }

  byId('compacted-duration').addEventListener('change', render);
  byId('finish-compaction').addEventListener('click', finish);
  byId('restart-compaction').addEventListener('click', restart);
  document.addEventListener('sparrow:scenechange', startAnimation);
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) stopAnimation();
    else startAnimation();
  });
  window.addEventListener('pagehide', stopAnimation);
  window.addEventListener('pageshow', startAnimation);
  startAnimation();
})();
