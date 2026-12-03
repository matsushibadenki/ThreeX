import test from 'node:test';
import assert from 'node:assert/strict';
import { WebGPURenderer } from '../../packages/threex/index.js';

test('a loop can replace or stop itself and disposal cancels the next frame', t => {
  let serial = 0;
  const frames = new Map();
  const original = Object.getOwnPropertyDescriptors(globalThis);
  t.after(() => {
    for (const key of ['requestAnimationFrame', 'cancelAnimationFrame']) {
      if (original[key]) Object.defineProperty(globalThis, key, original[key]);
      else delete globalThis[key];
    }
  });
  globalThis.requestAnimationFrame = cb => {
    frames.set(++serial, cb);
    return serial;
  };
  globalThis.cancelAnimationFrame = id => frames.delete(id);
  const advance = () => {
    assert.equal(frames.size, 1);
    const [[id, callback]] = frames;
    frames.delete(id);
    callback(42);
  };
  const renderer = new WebGPURenderer({canvas: {}});
  let calls = 0;
  renderer.setAnimationLoop(time => {
    assert.equal(time, 42);
    calls++;
    renderer.setAnimationLoop(() => {
      calls++;
      renderer.setAnimationLoop(null);
    });
  });
  advance();
  advance();
  assert.equal(frames.size, 0);
  assert.equal(calls, 2);
  renderer.setAnimationLoop(() => {});
  advance();
  renderer.dispose();
  assert.equal(frames.size, 0);
});
