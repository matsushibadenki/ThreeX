const messages = {
  en: { pending: 'Selecting…', incomplete: 'Selection incomplete', exact: 'Selection confirmed', miss: 'No hit', stale: '', error: 'Selection unavailable' },
  ja: { pending: '選択を確認中…', incomplete: '選択は未確定です', exact: '選択を確定しました', miss: '選択対象なし', stale: '', error: '選択できませんでした' },
  'zh-CN': { pending: '正在选择…', incomplete: '选择尚未确定', exact: '已确认选择', miss: '未命中', stale: '', error: '无法选择' },
};

/** Wire a native viewport's click selection to the Tauri document IPC. */
export function bindNativePicking(element, {
  invoke, documentId, rayForPointer, onState, statusElement, locale = 'en',
}) {
  let generation = 0;
  let timer;
  let clearing;
  const labels = messages[locale] ?? messages.en;
  const report = (result) => {
    if (statusElement) {
      const status = result.status === 'exact' && !result.hit ? 'miss' : result.status;
      statusElement.textContent = labels[status];
    }
    onState?.(result);
  };
  const reset = () => {
    generation++;
    clearTimeout(timer);
    if (statusElement) statusElement.textContent = "";
  };
  const invalidate = () => {
    reset();
    const expected = generation;
    const clear = invoke('document_ipc', {payload: {type: 'clear_pick', document_id: documentId, locale}})
      .catch(error => { if (expected === generation) report({status: 'error', error}); })
      .finally(() => { if (clearing === clear) clearing = undefined; });
    clearing = clear;
  };
  const receive = async (payload, expected) => {
    try {
      const result = await invoke('document_ipc', { payload: { ...payload, document_id: documentId, locale } });
      if (expected !== generation) return;
      report(result);
      if (result.status === 'pending' && expected === generation) {
        timer = setTimeout(() => receive({ type: 'poll_pick', token: result.token }, expected), 32);
      }
    } catch (error) {
      if (expected === generation) report({ status: 'error', error });
    }
  };
  const select = (event) => {
    const ray = rayForPointer(event);
    if (!ray) return;
    reset();
    const expected = generation;
    report({ status: 'pending' });
    const begin = () => {
      if (expected === generation) receive({ type: 'pick', origin: ray.origin, direction: ray.direction }, expected);
    };
    if (clearing) clearing.then(begin);
    else begin();
  };
  const keydown = event => { if (event.key === 'Escape') invalidate(); };
  element.addEventListener('keydown', keydown);
  element.addEventListener('click', select);
  return {
    invalidate,
    dispose() {
      invalidate();
      element.removeEventListener('keydown', keydown);
      element.removeEventListener('click', select);
    },
  };
}
