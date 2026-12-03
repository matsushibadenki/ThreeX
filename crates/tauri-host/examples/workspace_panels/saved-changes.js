const terms = {
  en: {
    compare: 'Compare the last two saves', save: 'Save document', empty: 'Two saved generations are needed.',
    generation: 'Save', objects: 'Objects', materials: 'UV materials', meshes: 'UV meshes',
    added: 'Added', modified: 'Modified', removed: 'Removed', more: 'Additional objects',
    position: 'Position', rotation: 'Rotation', scale: 'Scale', color: 'Color', visible: 'Visible', parent: 'Parent',
    mesh: 'Mesh', geometry: 'Geometry', segments: 'Segments', asset: 'Asset', yes: 'Yes', no: 'No',
    box: 'Box', plane: 'Plane', sphere: 'Sphere',
  },
  ja: {
    compare: '直近の保存2回を比較', save: 'ドキュメントを保存', empty: '比較には2回分の保存が必要です。',
    generation: '保存世代', objects: 'オブジェクト', materials: 'UVマテリアル', meshes: 'UVメッシュ',
    added: '追加', modified: '変更', removed: '削除', more: 'ほかの変更オブジェクト',
    position: '位置', rotation: '回転', scale: 'スケール', color: '色', visible: '表示', parent: '親',
    mesh: 'メッシュ', geometry: '形状', segments: '分割数', asset: 'アセット', yes: 'はい', no: 'いいえ',
    box: 'ボックス', plane: '平面', sphere: '球',
  },
  'zh-CN': {
    compare: '比较最近两次保存', save: '保存文档', empty: '需要两个已保存版本才能比较。',
    generation: '保存版本', objects: '对象', materials: 'UV 材质', meshes: 'UV 网格',
    added: '新增', modified: '修改', removed: '删除', more: '其他变更对象',
    position: '位置', rotation: '旋转', scale: '缩放', color: '颜色', visible: '可见', parent: '父对象',
    mesh: '网格', geometry: '几何体', segments: '分段数', asset: '资产', yes: '是', no: '否',
    box: '长方体', plane: '平面', sphere: '球体',
  },
};

export function mountSavedChanges({documentIpc, document_id, locale, editable, inspect, error}) {
  const t = terms[locale];
  const compare = document.querySelector('#compare');
  const save = document.querySelector('#save');
  const result = document.querySelector('#changes');
  for (const [button, title] of [[compare, t.compare], [save, t.save]]) {
    button.title = title;
    button.setAttribute('aria-label', title);
  }
  save.hidden = !editable;

  function append(parent, tag, value) {
    const element = document.createElement(tag);
    element.textContent = value;
    parent.append(element);
    return element;
  }
  function format(value) {
    if (value === null) return '—';
    if (typeof value === 'boolean') return value ? t.yes : t.no;
    if (Array.isArray(value)) return value.join(', ');
    if (typeof value === 'object') return `${value.id} · r${value.revision} · ${value.hash}`;
    if (typeof value === 'string') return t[value] ?? value;
    return String(value);
  }
  async function refresh() {
    const {changes} = await documentIpc({type: 'saved_changes', document_id});
    result.replaceChildren();
    result.hidden = false;
    if (!changes) {
      result.textContent = t.empty;
      return;
    }
    append(result, 'strong', `${t.generation} ${changes.from_generation} → ${changes.to_generation} · r${changes.from_revision} → r${changes.to_revision}`);
    for (const category of ['objects', 'materials', 'meshes']) {
      const counts = changes[category];
      if (category === 'objects' || counts.added || counts.modified || counts.removed) {
        const summary = ['added', 'modified', 'removed'].map(key => `${t[key]} ${counts[key]}`);
        append(result, 'p', `${t[category]} · ${summary.join(' · ')}`);
      }
    }
    for (const {id, kind, attributes} of changes.details) {
      const detail = append(result, 'details', '');
      append(detail, 'summary', `#${id} · ${t[kind]}`);
      const list = append(detail, 'dl', '');
      for (const [field, {before, after}] of Object.entries(attributes)) {
        append(list, 'dt', t[field]);
        append(list, 'dd', `${format(before)} → ${format(after)}`);
      }
    }
    if (changes.omitted_objects) append(result, 'p', `${t.more} · ${changes.omitted_objects}`);
  }
  async function run(action) {
    compare.disabled = save.disabled = true;
    error.textContent = '';
    try {
      await action();
    } catch (failure) {
      result.replaceChildren();
      result.hidden = true;
      error.textContent = failure.message;
    } finally {
      compare.disabled = save.disabled = false;
    }
  }
  compare.onclick = () => run(refresh);
  save.onclick = () => run(async () => {
    await documentIpc({type: 'save', document_id});
    await inspect();
    if (!result.hidden) await refresh();
  });
}
