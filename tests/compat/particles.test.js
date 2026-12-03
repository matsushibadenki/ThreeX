import test from 'node:test';
import assert from 'node:assert/strict';
import { WebGPURenderer } from '../../packages/threex/index.js';

test('particle controls validate before changing the runtime and clear releases the emitter', () => {
  const renderer = new WebGPURenderer({canvas: {}});
  const calls = [];
  renderer.runtime = {
    set_particle_emitter(...args) { calls.push(args); },
    set_particle_time(t) { calls.push(t); },
  };
  renderer.setParticleEmitter({count: 12});
  renderer.setParticleTime(3);
  assert.throws(() => renderer.setParticleEmitter({count: 65537}), RangeError);
  assert.throws(() => renderer.setParticleTime(NaN), RangeError);
  renderer.setParticleEmitter(null);
  assert.throws(() => renderer.setParticleTime(0), /No particle emitter/);
  assert.deepEqual(calls, [[12, [0,0,0], 2, 3, [1,0.5,0.1]], 3, [0, [], 0, 0, []]]);
});

test('same-sized viewports preserve the drawing buffer', () => {
  const writes = [];
  const canvas = {
    get width() { return 320; }, set width(value) { writes.push(['width', value]); },
    get height() { return 240; }, set height(value) { writes.push(['height', value]); },
  };
  const renderer = new WebGPURenderer({canvas});
  renderer.setSize(320.5, 240.5);
  renderer.setSize(321, 240);
  assert.deepEqual(writes, [['width', 321]]);
});
