import { bindNativeAssetBatch } from './native-asset-batch.js';

const labels = {
  en: { title: 'Asset jobs', noSelection: 'No asset selected', analyze: 'Analysis', addAnalyze: 'Add analysis', addObj: 'Add OBJ export…', export_obj: 'OBJ export', pause: 'Pause', resume: 'Resume', release: 'Unregister', empty: 'No jobs', error: 'Could not update jobs' },
  ja: { title: 'アセットジョブ', noSelection: 'アセット未選択', analyze: '解析', addAnalyze: '解析を登録', addObj: 'OBJ出力を登録…', export_obj: 'OBJ出力', pause: '中断', resume: '再開', release: '登録解除', empty: 'ジョブはありません', error: 'ジョブを更新できませんでした' },
  'zh-CN': { title: '资产任务', noSelection: '未选择资产', analyze: '分析', addAnalyze: '注册分析', addObj: '注册 OBJ 导出…', export_obj: 'OBJ 导出', pause: '暂停', resume: '继续', release: '取消注册', empty: '暂无任务', error: '无法更新任务' },
};

/** Mount the jobs assigned to this WebviewWindow. Returns a polling cleanup function. */
export async function mountNativeAssetJobs({
  root, invoke, locale = 'en', registration = false, onRegistrationBusy,
}) {
  const text = labels[locale] ?? labels.en;
  const create = (tag, value = '') => {
    const element = root.ownerDocument.createElement(tag);
    element.textContent = value;
    return element;
  };
  const title = create('h1', text.title);
  const list = create('ul');
  const empty = create('p', text.empty);
  const error = create('p');
  error.setAttribute('role', 'alert');
  empty.hidden = true;
  const toolbar = create('nav');
  root.replaceChildren(title, toolbar, list, empty, error);
  const jobs = new Map();
  let selectionTimer;
  let disposed = false;
  const showError = failure => { error.textContent = failure?.message ?? text.error; };
  try {
    const hello = await invoke('document_ipc', { payload: { type: 'hello', locale } });
    const documentId = hello.state.document_id;
    async function refresh() {
      const { jobs: snapshots } = await invoke('document_ipc', {
        payload: { type: 'list_asset_batches', document_id: documentId, locale },
      });
      for (const snapshot of snapshots) {
        if (!jobs.has(snapshot.job)) addRow(snapshot);
      }
      empty.hidden = jobs.size > 0;
    }
    function addRow(snapshot) {
      const job = snapshot.job;
      const row = create('li');
      row.dataset.job = job;
      const name = `${text[snapshot.mode]} #${job}`;
      const progressElement = create('progress');
      progressElement.setAttribute('aria-label', name);
      const count = create('span');
      const statusElement = create('span');
      statusElement.setAttribute('role', 'status');
      const controls = create('div');
      for (const action of ['pause', 'resume', 'release']) {
        const button = create('button', text[action]);
        button.type = 'button';
        button.dataset.action = action;
        button.title = `${text[action]} · ${name}`;
        button.disabled = true;
        controls.append(button);
      }
      const [pauseButton, resumeButton, releaseButton] = controls.children;
      row.append(create('strong', name), progressElement, count, statusElement, controls);
      list.append(row);
      const binding = bindNativeAssetBatch({
        invoke, documentId, job, locale, progressElement, statusElement,
        pauseButton, resumeButton, releaseButton, onError: showError,
        onState(state) {
          row.dataset.status = state.status;
          row.dataset.error = state.error ?? '';
          count.textContent = `${state.completed_pages} / ${state.total_pages || '–'}`;
        },
        onRelease() {
          jobs.delete(job);
          row.remove();
          empty.hidden = jobs.size > 0;
          error.textContent = '';
        },
      });
      jobs.set(job, binding);
    }
    await refresh();
    if (registration) {
      const buttons = [
        [create('button', text.addAnalyze), 'analyze'],
        [create('button', text.addObj), 'export_obj'],
      ];
      const selected = create('p', text.noSelection);
      selected.setAttribute('role', 'status');
      toolbar.append(selected);
      let selection;
      let busy = false;
      const updateButtons = () => {
        for (const [item] of buttons) item.disabled = busy || !selection;
      };
      const updateSelection = async () => {
        try {
          const reply = await invoke('document_ipc', {
            payload: {type: 'list_asset_batches', document_id: documentId, locale},
          });
          selection = reply.selection;
          selected.textContent = selection ?? text.noSelection;
        } catch {
          selection = null;
          selected.textContent = text.noSelection;
        }
        updateButtons();
        if (!disposed) selectionTimer = setTimeout(updateSelection, 250);
      };
      for (const [button, mode] of buttons) {
        button.type = 'button';
        button.dataset.register = mode;
        toolbar.append(button);
        button.addEventListener('click', async () => {
          busy = true;
          onRegistrationBusy?.(true);
          updateButtons();
          error.textContent = '';
          try {
            const { job } = await invoke('register_selected_asset_batch', {
              payload: { document_id: documentId, mode, locale },
            });
            if (job) await refresh();
          } catch (failure) {
            showError(failure);
          } finally {
            busy = false;
            onRegistrationBusy?.(false);
            updateButtons();
          }
        });
      }
      await updateSelection();
    }
  } catch (failure) {
    showError(failure);
    throw failure;
  }
  return () => {
    disposed = true;
    clearTimeout(selectionTimer);
    for (const binding of jobs.values()) binding.dispose();
    jobs.clear();
  };
}

/** Presents the same Rust-owned jobs from the workspace or its floating window. */
export async function mountDockableNativeAssetJobs({
  root, invoke, panel, button, error, floating = false, locale = 'en', registration = false,
}) {
  const {mountWorkspacePanel} = await import('./native-workspace-panel.js');
  let dispose;
  const mount = async () => {
    button.disabled = true;
    try {
      dispose = await mountNativeAssetJobs({
        root, invoke, locale, registration,
        onRegistrationBusy: busy => { button.disabled = busy; },
      });
    } finally {
      button.disabled = false;
    }
  };
  const unmount = () => {
    dispose?.();
    dispose = undefined;
    root.replaceChildren();
  };
  await mountWorkspacePanel({
    invoke, panel, button, content: root, error, floating, locale,
    onDock: mount, onFloat: unmount,
  });
  if (!root.hidden) await mount();
}
