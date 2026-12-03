export async function run({invoke, documentIpc, hello, inspect}) {
  const report = (action, value) => invoke('panel_smoke', {action, value});
  const assert = (ok, message) => { if (!ok) throw new Error(message); };
  const until = async condition => {
    const deadline = performance.now() + 10000;
    while (!(await condition())) {
      assert(performance.now() < deadline, 'selection flow timed out');
      await new Promise(resolve => setTimeout(resolve, 30));
    }
  };
  const document_id = hello.state.document_id;
  const selected = () => documentIpc({type: 'proposal_selection', document_id});
  const panel = document.getElementById('proposal');
  const review = document.getElementById('proposal-review');
  const approve = document.getElementById('proposal-approve');
  const picked = document.getElementById('proposal-picked');
  const draft = document.getElementById('proposal-edits');
  const click = action => report(action);
  const directReview = (pick, target) => documentIpc({
    type: 'review_proposal', document_id, base_revision: pick.revision,
    pick_token: pick.token, edits: [{target, visible: false}],
  });
  const directApprove = reviewResult => documentIpc({
    type: 'approve_proposal', document_id, token: reviewResult.token,
  });
  try {
    panel.open = true;
    assert((await selected()).linked, 'viewport route missing');
    assert(document.getElementById('proposal-selection').hidden, 'manual input still shown');
    await until(async () => (await report('reports')).includes('viewport'));
    await click('pick-first');
    await until(() => picked.textContent.endsWith('#1'));
    const first = (await selected()).selection;
    const initialReview = await directReview(first, 1);
    await click('pick-second');
    await until(() => picked.textContent.endsWith('#2'));
    const wrong = await directApprove(initialReview).then(() => null, error => error.code);
    assert(wrong === 'proposal_selection_changed', 'old token was accepted after selection change');
    const second = (await selected()).selection;
    const outside = await directReview(second, 1).then(() => null, error => error.code);
    assert(outside === 'proposal_outside_selection', 'proposal escaped viewport selection');
    draft.value = '[{"target":2,"visible":false}]';
    review.click();
    await until(() => !approve.disabled);
    const secondReview = await directReview(second, 2);
    await click('clear-selection');
    await until(() => review.disabled && approve.disabled && !picked.textContent.endsWith('#2'));
    const cleared = await directApprove(secondReview).then(() => null, error => error.code);
    assert(cleared === 'proposal_selection_changed', 'old token was accepted after clear');
    assert((await inspect()).revision === '1', 'rejected approvals modified the document');

    await click('pick-second');
    await until(() => picked.textContent.endsWith('#2'));
    const reselected = (await selected()).selection;
    assert(reselected.token !== second.token, 'same entity reused the old selection');
    review.click();
    await until(() => !approve.disabled);
    approve.click();
    await until(() => document.getElementById('revision').textContent === '2');
    await click('pick-miss');
    await until(async () => !(await selected()).selection);
    await report('selection-done');
  } catch (error) {
    await report('fail', String(error));
  }
}
