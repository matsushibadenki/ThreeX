const labels = {
  en: {float: 'Float panel', dock: 'Dock panel', error: 'Panel is unavailable'},
  ja: {float: 'パネルを切り離す', dock: 'パネルを戻す', error: 'パネルを利用できません'},
  'zh-CN': {float: '浮动面板', dock: '停靠面板', error: '面板不可用'},
};

/** Mount controls for a panel registered in Rust's WorkspacePanels. */
export async function mountWorkspacePanel({
  invoke, panel, button, content, error, floating = false, locale = 'en', onDock, onFloat,
}) {
  const copy = labels[locale] ?? labels.en;
  const call = action => invoke('workspace_panel', {panel, action, locale});
  let detached = floating;
  let busy = false;
  let transition = 0;
  let timer;

  const update = () => {
    const title = floating || detached ? copy.dock : copy.float;
    button.title = title;
    button.setAttribute('aria-label', title);
    button.textContent = floating || detached ? '↙' : '↗';
    if (!floating) content.hidden = detached;
    button.dataset.placement = detached ? 'floating' : 'docked';
  };

  const watch = () => {
    clearTimeout(timer);
    if (!floating && detached) timer = setTimeout(refresh, 500);
  };

  const apply = async placement => {
    const wasDetached = detached;
    detached = placement === 'floating';
    update();
    if (!floating && wasDetached !== detached) {
      await (detached ? onFloat : onDock)?.();
    }
  };

  async function refresh() {
    if (busy) {
      watch();
      return;
    }
    const started = transition;
    try {
      const placement = await call('inspect');
      if (started === transition) await apply(placement);
    } catch (failure) {
      if (started === transition) error.textContent = failure?.message ?? copy.error;
    } finally {
      watch();
    }
  }

  button.addEventListener('click', async () => {
    if (busy) return;
    busy = button.disabled = true;
    transition++;
    error.textContent = '';
    try {
      await apply(await call(detached ? 'dock' : 'float'));
    } catch (failure) {
      error.textContent = failure?.message ?? copy.error;
    } finally {
      busy = button.disabled = false;
      watch();
    }
  });

  update();
  if (!floating) await refresh();
}
