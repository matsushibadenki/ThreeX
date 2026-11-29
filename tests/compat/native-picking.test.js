import assert from 'node:assert/strict';
import test from 'node:test';
import {bindNativePicking} from '../../packages/threex/index.js';

test('native click exposes pending and incomplete selection in the UI', async () => {
  const viewport = new EventTarget();
  const statusElement = {textContent: ''};
  const requests = [];
  let complete;
  const final = new Promise(resolve => { complete = resolve; });
  const binding = bindNativePicking(viewport, {
    documentId: 'doc',
    locale: 'zh-CN',
    statusElement,
    rayForPointer: () => ({origin: [0, 0, 1], direction: [0, 0, -1]}),
    invoke: async (_command, {payload}) => {
      requests.push(payload);
      return payload.type === 'pick'
        ? {status: 'pending', token: '1'}
        : {status: 'incomplete', hit: null, unresolved_distance: 1};
    },
    onState: (state) => { if (state.status === 'incomplete') complete(state); },
  });
  viewport.dispatchEvent(new Event('click'));
  assert.equal(statusElement.textContent, '正在选择…');
  assert.equal((await final).unresolved_distance, 1);
  assert.equal(statusElement.textContent, '选择尚未确定');
  assert.deepEqual(requests.map(({type}) => type), ['pick', 'poll_pick']);
  binding.dispose();
});

test('invalidated UI selection ignores an in-flight IPC response', async () => {
  const viewport = new EventTarget();
  let complete;
  const response = new Promise(resolve => { complete = resolve; });
  const states = [];
  const binding = bindNativePicking(viewport, {
    documentId: 'doc',
    rayForPointer: () => ({origin: [0, 0, 1], direction: [0, 0, -1]}),
    invoke: () => response,
    onState: (state) => states.push(state.status),
  });
  viewport.dispatchEvent(new Event('click'));
  binding.invalidate();
  complete({status: 'exact', hit: {entity: 5}});
  await response;
  assert.deepEqual(states, ['pending']);
  binding.dispose();
});

test('Escape clears the Rust selection before a subsequent click starts', async () => {
  const viewport = new EventTarget();
  const types = [];
  let finishClear;
  const clear = new Promise(resolve => { finishClear = resolve; });
  const binding = bindNativePicking(viewport, {
    documentId: 'doc',
    rayForPointer: () => ({origin: [0, 0, 1], direction: [0, 0, -1]}),
    invoke: async (_command, {payload}) => {
      types.push(payload.type);
      if (payload.type === 'clear_pick') return clear;
      return {status: 'exact', hit: null};
    },
  });
  viewport.dispatchEvent(Object.assign(new Event('keydown'), {key: 'Escape'}));
  viewport.dispatchEvent(new Event('click'));
  assert.deepEqual(types, ['clear_pick']);
  finishClear();
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(types, ['clear_pick', 'pick']);
  binding.dispose();
});
