export async function run({invoke, documentIpc, floating, hello, inspect, button, content}) {
  const report = (action, value) => invoke('panel_smoke', {action, value});
  const assert = (ok, message) => { if (!ok) throw new Error(message); };
  const until = async condition => {
    const deadline = performance.now() + 15000;
    while (!(await condition())) {
      assert(performance.now() < deadline, 'panel did not reach expected state');
      await new Promise(resolve => setTimeout(resolve, 50));
    }
  };
  const initial = hello.state;
  const request = (sequence, revision, id) => {
    const bytes = new Uint8Array(64);
    const view = new DataView(bytes.buffer);
    view.setUint32(0, 1, true);
    view.setUint32(4, id, true);
    return {
      type: 'edit', document_id: initial.document_id, session_id: hello.session_id, sequence,
      action: {type: 'commit', expected_revision: revision, commands: Array.from(bytes)},
    };
  };

  try {
    if (floating) {
      assert(hello.session_id == null, 'floating inspector gained editor access');
      assert(document.querySelector('#save').hidden, 'read-only inspector offers save');
      assert(document.querySelector('#proposal').hidden, 'read-only inspector offers proposal approval');
      if (initial.revision === '3') {
        document.querySelector('#compare').click();
        await until(() => document.querySelector('#changes summary')?.textContent.includes('#3'));
        const {changes} = await documentIpc({type: 'saved_changes', document_id: initial.document_id});
        assert(changes.objects.added === 1 && changes.to_revision === '3', 'incorrect floating comparison');
      }
      const forbidden = await invoke('workspace_panel', {panel: 'document-panel', action: 'float'})
        .then(() => false, failure => failure.code === 'forbidden');
      assert(forbidden, 'floating inspector could open a panel');
      await report('report', initial);
      if (initial.revision === '1') {
        await until(async () => (await inspect()).revision === '2');
        await report('report', await inspect());
        button.click();
      }
      return;
    }

    const first = request('1', '0', 1);
    const second = request('2', '1', 2);
    assert((await documentIpc(first)).revision === '1', 'initial edit failed');
    await inspect();
    button.click();
    await until(() => content.hidden);
    let reports;
    await until(async () => (reports = await report('reports')).length === 1);
    assert(reports[0].document_id === initial.document_id && reports[0].objects === 1, 'floating panel did not see the existing edit');
    assert((await documentIpc(second)).revision === '2', 'edit while floating failed');
    await until(() => !content.hidden && !button.disabled);
    reports = await report('reports');
    assert(reports[1].document_id === initial.document_id && reports[1].objects === 2, 'floating panel missed the second edit');
    await until(() => content.querySelector('#revision').textContent === '2');
    const docked = await inspect();
    assert(docked.document_id === initial.document_id && docked.revision === '2' && docked.dirty && docked.objects === 2, 'docking lost unsaved state');
    const replay = await documentIpc(second);
    assert(replay.replayed && replay.state.objects === 2, 'docking reset request deduplication');

    button.click();
    await until(async () => (reports = await report('reports')).length === 3);
    assert(reports[2].document_id === initial.document_id && reports[2].revision === '2', 'reopened panel lost state');
    await report('close');
    await until(() => !content.hidden && !button.disabled);
    assert((await inspect()).objects === 2, 'native close lost the Document');

    button.click();
    await until(async () => (await report('reports')).length === 4 && !button.disabled);
    assert(content.hidden, 'workspace still showed the floating content');
    button.click();
    await until(() => !content.hidden && !button.disabled);
    assert((await inspect()).revision === '2', 'workspace dock button lost the Document');
    const save = document.querySelector('#save');
    save.click();
    await until(() => !save.disabled);
    assert((await documentIpc(request('3', '2', 3))).revision === '3', 'third edit failed');
    save.click();
    await until(() => !save.disabled);
    document.querySelector('#compare').click();
    await until(() => document.querySelector('#changes summary')?.textContent.includes('#3'));
    button.click();
    await until(async () => (await report('reports')).length === 5 && !button.disabled);
    button.click();
    await until(() => !content.hidden && !button.disabled);
    const proposal = document.getElementById('proposal');
    const review = document.getElementById('proposal-review');
    const approve = document.getElementById('proposal-approve');
    const preview = document.getElementById('proposal-preview');
    const draft = document.getElementById('proposal-edits');
    assert(!proposal.hidden, 'editor proposal controls missing');
    proposal.open = true;
    document.getElementById('proposal-selection').value = '3';
    draft.value = '[{"target":3,"position":[2,3,4],"visible":false}]';
    review.click();
    await until(() => !approve.disabled && preview.querySelector('strong')?.textContent === '#3');
    assert((await inspect()).revision === '3', 'review modified the document');
    assert(preview.textContent.includes('0, 0, 0 → 2, 3, 4'), 'preview lacks before/after values');
    assert((await documentIpc(request('4', '3', 4))).revision === '4', 'intervening edit failed');
    approve.click();
    await until(() => !review.disabled);
    assert(approve.disabled && !preview.textContent, 'stale proposal stayed actionable');
    assert((await inspect()).revision === '4', 'stale proposal modified the document');

    review.click();
    await until(() => !approve.disabled);
    approve.click();
    await until(() => !review.disabled && content.querySelector('#revision').textContent === '5');
    assert(!draft.value && !preview.textContent, 'applied proposal remained active');
    const undo = {
      type: 'edit', document_id: initial.document_id, session_id: hello.session_id, sequence: '6',
      action: {type: 'undo', expected_revision: '5'},
    };
    assert((await documentIpc(undo)).revision === '6', 'approved proposal was not undoable');
    await report('done');
  } catch (error) {
    await report('fail', String(error));
  }
}
