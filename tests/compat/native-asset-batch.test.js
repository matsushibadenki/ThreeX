import assert from 'node:assert/strict';
import test from 'node:test';
import {bindNativeAssetBatch} from '../../packages/threex/index.js';

test('native batch controls show progress and pause, then resume to completion', async () => {
  let status = 'paused';
  let completed = 0;
  const progression = [];
  const progressElement = {};
  const statusElement = {};
  const pauseButton = new EventTarget();
  const resumeButton = new EventTarget();
  const payloads = [];
  const binding = bindNativeAssetBatch({
    documentId: 'document', job: '2', locale: 'ja', progressElement, statusElement,
    pauseButton, resumeButton,
    onState: (state) => progression.push(state.status),
    invoke: async (_command, {payload}) => {
      payloads.push(payload);
      if (payload.action === 'resume') status = completed ? 'complete' : 'running';
      if (payload.action === 'pause') status = 'pausing';
      if (payload.action === 'inspect' && status === 'pausing') {
        status = 'paused';
        completed = 1;
      }
      if (status === 'complete') completed = 2;
      return {job: {status, completed_pages: completed, total_pages: 2}};
    },
  });
  await Promise.resolve();
  assert.equal(statusElement.textContent, '中断中');
  resumeButton.dispatchEvent(new Event('click'));
  await Promise.resolve();
  assert.equal(statusElement.textContent, '処理中…');
  assert.equal(pauseButton.disabled, false);
  pauseButton.dispatchEvent(new Event('click'));
  await Promise.resolve();
  assert.equal(statusElement.textContent, '中断しています…');
  const deadline = Date.now() + 1000;
  while (progressElement.value !== 1 && Date.now() < deadline) await new Promise(resolve => setTimeout(resolve, 10));
  assert.equal(progressElement.value, 1);
  resumeButton.dispatchEvent(new Event('click'));
  await Promise.resolve();
  assert.equal(statusElement.textContent, '完了');
  assert.equal(progressElement.value, 2);
  assert.equal(progressElement.max, 2);
  assert.equal(resumeButton.disabled, true);
  assert.deepEqual(progression, ['paused', 'running', 'pausing', 'paused', 'complete']);
  assert.ok(payloads.every(({type, job}) => type === 'asset_batch' && job === '2'));
  binding.dispose();
});
