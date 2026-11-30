import {mountDockableNativeAssetJobs} from './native-asset-jobs.js';

export async function runDocking({root, invoke, floating}) {
  const report = data => invoke('batch_smoke_report', {report: data});
  const smoke = (action, snapshot) => invoke('dock_job_smoke', {action, snapshot});
  const placement = document.getElementById('job-placement');
  const error = document.getElementById('job-error');
  const check = (value, message) => { if (!value) throw new Error(message); };
  const until = async (predicate, expected = 'jobs panel', timeout = 20000) => {
    const deadline = performance.now() + timeout;
    while (!(await predicate())) {
      const message = error.textContent || root.querySelector('[role="alert"]')?.textContent;
      check(!message, message);
      check(performance.now() < deadline,
        `timed out waiting for ${expected} (floating=${floating}, hidden=${root.hidden}, status=${status()})`);
      await new Promise(resolve => setTimeout(resolve, 50));
    }
  };
  const row = () => root.querySelector('[data-job="1"]');
  const selection = () => root.querySelector('nav [role="status"]')?.textContent;
  const progress = () => row()?.querySelector('progress').value;
  const running = () => row()?.dataset.status === 'running' && progress() > 0;
  const snapshot = () => ({job: row().dataset.job, selection: selection(), pages: progress()});
  const match = (expected, actual) => {
    check(expected.job === actual.job && expected.selection === actual.selection
      && actual.pages >= expected.pages, 'job progress or selection changed on placement switch');
  };

  const click = action => row().querySelector(`[data-action="${action}"]`).click();
  const status = () => row()?.dataset.status;

  try {
    const phase = await smoke('phase');
    await mountDockableNativeAssetJobs({
      invoke, panel: 'asset-jobs', button: placement, root, error,
      floating, locale: 'ja', registration: true,
    });
    if (['dock-layout-save', 'dock-layout-crash', 'dock-layout-before-replace', 'dock-layout-after-replace'].includes(phase)) {
      if (!floating) {
        await until(() => selection()?.startsWith('2a2a2a2a'));
        root.querySelector('[data-register="analyze"]').click();
        await until(() => row() && !row().querySelector('[data-action="resume"]').disabled);
        click('resume');
        await until(running);
        placement.click();
      } else {
        await until(running);
        const original = await smoke('bounds');
        await smoke('move');
        let bounds;
        await until(async () => {
          bounds = await smoke('bounds');
          return bounds.slice(0, 2).some((value, index) => value !== original[index])
            && bounds.slice(2).every((value, index) => value !== original[index + 2]);
        });
        if (phase === 'dock-layout-before-replace' || phase === 'dock-layout-after-replace') {
          const previous = bounds;
          const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
          await until(async () => same(await smoke('saved_bounds'), previous), 'committed baseline layout');
          await smoke('move_again');
          await until(async () => {
            bounds = await smoke('bounds');
            return bounds.every((value, index) => value !== previous[index]);
          }, 'second window geometry');
          check(running(), 'job stopped before forced termination');
          await report({previous, bounds, running: progress()});
          return;
        }
        if (phase === 'dock-layout-crash') {
          check(running(), 'job stopped before forced termination');
          await report({bounds, running: progress()});
          return;
        }
        click('pause');
        await until(() => status() === 'pausing');
        await smoke('unblock');
        await until(() => status() === 'paused');
        await report({bounds, paused: progress()});
      }
      return;
    }
    if (phase === 'dock-layout-restore') {
      if (!floating) {
        check(root.hidden, 'restored floating panel also appeared docked');
        await until(() => !root.hidden && status() === 'complete', 'docked completed job', 60000);
        const completed = await smoke('snapshot');
        await report({...completed, total: progress()});
      } else {
        const bounds = await smoke('bounds');
        await until(() => status() === 'paused' && progress() > 0);
        const resumed_from = progress();
        click('resume');
        await until(() => status() === 'complete', 'completed resumed job', 50000);
        await smoke('floating', {bounds, resumed_from});
        placement.click();
      }
      return;
    }
    if (phase === 'dock-layout-restore-docked') {
      check(!floating && !root.hidden, 'staged layout prevented default docking');
      await smoke('verify_docked');
      await until(() => status() === 'paused' && progress() > 0, 'restored paused job');
      const resumed_from = progress();
      click('resume');
      await until(() => status() === 'complete', 'completed resumed job', 50000);
      await smoke('verify_docked');
      await report({docked: true, resumed_from, total: progress()});
      return;
    }
    if (phase === 'dock-layout-final') {
      check(!floating && !root.hidden, 'docked placement did not survive restart');
      await until(() => status() === 'complete');
      await report({docked: true, total: progress()});
      return;
    }
    await until(() => selection()?.startsWith('2a2a2a2a'));
    if (floating) {
      await until(running);
      await smoke('floating', snapshot());
      placement.click();
      return;
    }

    root.querySelector('[data-register="analyze"]').click();
    await until(() => row() && !row().querySelector('[data-action="resume"]').disabled);
    row().querySelector('[data-action="resume"]').click();
    await until(running);
    const before = snapshot();
    placement.click();
    await until(() => root.hidden && !root.firstChild);
    let detached;
    await until(async () => (detached = await smoke('snapshot')));
    match(before, detached);
    await until(() => !root.hidden && running());
    match(detached, snapshot());
    await smoke('release');
    await until(() => row()?.dataset.status === 'complete');
    await report({selection_preserved: selection() === before.selection, running_pages: before.pages, total: progress()});
  } catch (failure) {
    await smoke('fail', String(failure)).catch(() => {});
    await report({error: String(failure?.message ?? failure)});
  }
}
