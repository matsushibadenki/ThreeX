const copy = {
  en: {
    title: 'Edit proposal', selection: 'Selected object IDs', edits: 'Proposed edits (JSON)',
    help: 'Enter object IDs separated by commas. Supported fields include position, rotation, scale, color and visible.',
    review: 'Preview changes', approve: 'Apply reviewed changes', applied: 'Changes applied',
    invalid: 'Enter valid object IDs and a JSON array of edits.', failure: 'The proposal could not be processed.',
    stale: 'Preview the proposal again before applying it.',
    pick: 'Select an object in the viewport', selected: 'Viewport selection',
    position: 'Position', rotation: 'Rotation', scale: 'Scale', color: 'Color', visible: 'Visible', yes: 'Yes', no: 'No',
  },
  ja: {
    title: '編集提案', selection: '対象オブジェクトID', edits: '提案内容（JSON）',
    help: '対象IDをカンマで区切ります。位置・回転・スケール・色・可視性を指定できます。',
    review: '変更を確認', approve: '確認した変更を適用', applied: '変更を適用しました',
    invalid: '有効なオブジェクトIDと編集内容のJSON配列を入力してください。', failure: '編集提案を処理できませんでした。',
    stale: '適用する前に、もう一度変更内容を確認してください。',
    pick: 'ビューポートで対象を選択', selected: 'ビューポートの選択',
    position: '位置', rotation: '回転', scale: 'スケール', color: '色', visible: '表示', yes: 'はい', no: 'いいえ',
  },
  'zh-CN': {
    title: '编辑提案', selection: '选定对象 ID', edits: '提案内容（JSON）',
    help: '用逗号分隔对象 ID。可以设置位置、旋转、缩放、颜色和可见性。',
    review: '预览更改', approve: '应用已确认的更改', applied: '已应用更改',
    invalid: '请输入有效的对象 ID 和编辑内容的 JSON 数组。', failure: '无法处理编辑提案。',
    stale: '请重新预览提案后再应用。',
    pick: '在视口中选择对象', selected: '视口选择',
    position: '位置', rotation: '旋转', scale: '缩放', color: '颜色', visible: '可见', yes: '是', no: '否',
  },
};

export async function mountEditProposal({documentIpc, documentId, locale, inspect, showState}) {
  const labels = copy[locale] ?? copy.en;
  const panel = document.getElementById('proposal');
  const form = document.getElementById('proposal-form');
  const selection = document.getElementById('proposal-selection');
  const selectionLabel = document.querySelector('label[for="proposal-selection"]');
  const pickedObject = document.getElementById('proposal-picked');
  const draft = document.getElementById('proposal-edits');
  const review = document.getElementById('proposal-review');
  const approve = document.getElementById('proposal-approve');
  const preview = document.getElementById('proposal-preview');
  const status = document.getElementById('proposal-status');
  document.getElementById('proposal-title').textContent = labels.title;
  selectionLabel.textContent = labels.selection;
  document.querySelector('label[for="proposal-edits"]').textContent = labels.edits;
  const help = document.getElementById('proposal-help');
  for (const [element, label] of [[help, labels.help], [review, labels.review], [approve, labels.approve]]) {
    element.title = label;
    element.setAttribute('aria-label', label);
  }

  let token = null;
  let linked = false;
  let picked = null;
  let busy = false;
  let reading = false;
  let timer;

  function updateButtons() {
    review.disabled = busy || (linked && picked === null);
    approve.disabled = busy || token === null;
  }

  async function refreshSelection() {
    if (reading) return;
    reading = true;
    try {
      const result = await documentIpc({type: 'proposal_selection', document_id: documentId});
      if (linked !== result.linked || picked?.token !== result.selection?.token) clearPreview();
      linked = result.linked;
      picked = result.selection;
      selection.hidden = selectionLabel.hidden = linked;
      selection.required = !linked;
      pickedObject.hidden = !linked;
      pickedObject.textContent = picked ? `${labels.selected} #${picked.entity}` : labels.pick;
      help.title = linked ? labels.pick : labels.help;
      help.setAttribute('aria-label', help.title);
      updateButtons();
    } finally {
      reading = false;
    }
  }

  function clearPreview() {
    token = null;
    approve.disabled = true;
    preview.replaceChildren();
  }
  form.addEventListener('input', () => {
    clearPreview();
    status.textContent = '';
  });

  function format(value) {
    if (typeof value === 'boolean') return value ? labels.yes : labels.no;
    return Array.isArray(value) ? value.join(', ') : String(value);
  }

  function showChanges(changes) {
    for (const {id, attributes} of changes) {
      const heading = document.createElement('strong');
      heading.textContent = `#${id}`;
      const fields = document.createElement('dl');
      for (const [attribute, {before, after}] of Object.entries(attributes)) {
        const term = document.createElement('dt');
        term.textContent = labels[attribute];
        const value = document.createElement('dd');
        value.textContent = `${format(before)} → ${format(after)}`;
        fields.append(term, value);
      }
      preview.append(heading, fields);
    }
  }

  async function run(action) {
    if (busy) return;
    busy = selection.disabled = draft.disabled = true;
    updateButtons();
    status.textContent = '';
    try {
      await action();
    } catch (failure) {
      if (failure?.retry !== 'same_request') clearPreview();
      status.textContent = ['revision_conflict', 'proposal_unavailable'].includes(failure?.code)
        ? labels.stale : failure?.message ?? labels.failure;
    } finally {
      busy = selection.disabled = draft.disabled = false;
      updateButtons();
    }
  }

  form.addEventListener('submit', event => {
    event.preventDefault();
    void run(async () => {
      clearPreview();
      const scope = picked;
      const viewportMode = linked;
      const ids = viewportMode ? [] : selection.value.split(/[,，]/).map(id => id.trim());
      if ((viewportMode && !scope) || !ids.every(id => /^\d+$/.test(id) && +id > 0 && +id <= 0xffffffff)) {
        throw new Error(viewportMode ? labels.pick : labels.invalid);
      }
      let edits;
      try { edits = JSON.parse(draft.value); } catch { throw new Error(labels.invalid); }
      if (!Array.isArray(edits)) throw new Error(labels.invalid);
      const state = await inspect();
      const result = await documentIpc({
        type: 'review_proposal', document_id: documentId, base_revision: state.revision,
        ...(viewportMode ? {pick_token: scope.token} : {selection: ids.map(Number)}), edits,
      });
      if (viewportMode !== linked || scope?.token !== picked?.token) return;
      showChanges(result.changes);
      token = result.token;
    });
  });

  approve.addEventListener('click', () => {
    if (token === null) return;
    void run(async () => {
      const result = await documentIpc({type: 'approve_proposal', document_id: documentId, token});
      clearPreview();
      draft.value = '';
      status.textContent = labels.applied;
      showState(result.state);
    });
  });
  const refresh = () => refreshSelection().catch(error => {
    clearPreview();
    status.textContent = error?.message ?? labels.failure;
  });
  panel.addEventListener('toggle', () => {
    clearInterval(timer);
    if (!panel.open) return;
    void refresh();
    timer = setInterval(() => {
      if (!document.hidden && !panel.closest('[hidden]')) void refresh();
    }, 250);
  });
  await refresh();
  panel.hidden = false;
  return refresh;
}
