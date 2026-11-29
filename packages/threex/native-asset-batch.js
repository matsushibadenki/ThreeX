const labels = {
  en: { paused: 'Paused', running: 'Processing…', pausing: 'Pausing…', complete: 'Complete', failed: 'Processing failed' },
  ja: { paused: '中断中', running: '処理中…', pausing: '中断しています…', complete: '完了', failed: '処理に失敗しました' },
  'zh-CN': { paused: '已暂停', running: '正在处理…', pausing: '正在暂停…', complete: '已完成', failed: '处理失败' },
};

/** Bind registered native asset job controls without exposing paths to the WebView. */
export function bindNativeAssetBatch({
  invoke, documentId, job, progressElement, statusElement, pauseButton, resumeButton,
  releaseButton, onRelease, onState, onError, locale = 'en',
}) {
  let timer;
  let generation = 0;
  let disposed = false;

  async function command(action, expected = ++generation) {
    clearTimeout(timer);
    try {
      const reply = await invoke('document_ipc', {
        payload: {type: 'asset_batch', document_id: documentId, job, action, locale},
      });
      if (disposed || expected !== generation) return;
      if (action === 'release') {
        dispose();
        onRelease?.();
        return;
      }
      const state = reply.job;
      if (progressElement) {
        progressElement.max = Math.max(1, state.total_pages);
        progressElement.value = state.completed_pages;
      }
      if (statusElement) statusElement.textContent = (labels[locale] ?? labels.en)[state.status];
      if (pauseButton) pauseButton.disabled = state.status !== 'running';
      if (resumeButton) resumeButton.disabled = ['running', 'pausing', 'complete'].includes(state.status);
      if (releaseButton) releaseButton.disabled = ['running', 'pausing'].includes(state.status);
      onState?.(state);
      if (!disposed && expected === generation && ['running', 'pausing'].includes(state.status)) {
        timer = setTimeout(() => command('inspect', expected), 100);
      }
    } catch (error) {
      if (!disposed && expected === generation) onError?.(error);
    }
  }

  const release = async () => {
    releaseButton.disabled = true;
    await command('release');
    if (!disposed) await command('inspect');
  };
  const pause = () => command('pause');
  const resume = () => command('resume');
  pauseButton?.addEventListener('click', pause);
  resumeButton?.addEventListener('click', resume);
  function dispose() {
    disposed = true;
    clearTimeout(timer);
    releaseButton?.removeEventListener('click', release);
    pauseButton?.removeEventListener('click', pause);
    resumeButton?.removeEventListener('click', resume);
  }
  releaseButton?.addEventListener('click', release);
  command('inspect');
  return { pause, resume, dispose };
}
