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
    await report('done');
  } catch (error) {
    await report('fail', String(error));
  }
}
