(() => {
  const { spinnerFrame, thoughtLabel } = globalThis.SparrowColorRecipes;
  const byId = (id) => document.getElementById(id);
  const live = byId('thinking-live');
  const completed = byId('thinking-completed');
  let startedAt = performance.now();
  let elapsed = null;
  let timer = null;

  function render() {
    byId('thinking-live-label').textContent =
      elapsed === null
        ? `${spinnerFrame(performance.now() - startedAt)} Thinking`
        : thoughtLabel(live.open, elapsed);
    byId('thinking-completed-label').textContent = thoughtLabel(
      completed.open,
      Number(byId('thought-duration').value),
    );
    byId('finish-thinking').disabled = elapsed !== null;
  }

  function stopAnimation() {
    if (timer !== null) {
      clearInterval(timer);
      timer = null;
    }
  }

  function startAnimation() {
    stopAnimation();
    render();
    if (elapsed === null && !document.hidden && byId('terminal').dataset.scene === 'overview') {
      timer = setInterval(render, 80);
    }
  }

  function finish() {
    elapsed = performance.now() - startedAt;
    stopAnimation();
    render();
  }

  function restart() {
    startedAt = performance.now();
    elapsed = null;
    startAnimation();
  }

  live.addEventListener('toggle', render);
  completed.addEventListener('toggle', render);
  byId('thought-duration').addEventListener('change', render);
  byId('finish-thinking').addEventListener('click', finish);
  byId('restart-thinking').addEventListener('click', restart);
  document.addEventListener('sparrow:scenechange', startAnimation);
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) stopAnimation();
    else startAnimation();
  });
  window.addEventListener('pagehide', stopAnimation);
  window.addEventListener('pageshow', startAnimation);
  startAnimation();
})();
