// Run from the repository root with node docs/benchmarks/bridge-structure.mjs.
import { performance } from 'node:perf_hooks';
import { Scene, Group, Mesh, BoxGeometry, MeshBasicMaterial, CommandBridge } from '../../packages/threex/index.js';

const scene = new Scene();
const bridge = new CommandBridge();
const parents = [new Group(), new Group()];
scene.add(...parents);
const geometry = new BoxGeometry();
const material = new MeshBasicMaterial();
for (let i = 0; i < 20_000; i++) scene.add(new Mesh(geometry, material));
const leaf = new Mesh(geometry, material);
bridge.encode(scene).commit();
const samples = new Map();
function measure(name, edit) {
  const start = performance.now();
  edit();
  const batch = bridge.encode(scene);
  batch.commit();
  const ms = performance.now() - start;
  if (!samples.has(name)) samples.set(name, []);
  samples.get(name).push({ms, bytes: batch.bytes.byteLength});
}
for (let i = 0; i < 13; i++) {
  measure('attach', () => parents[0].add(leaf));
  measure('reparent', () => parents[1].add(leaf));
  measure('detach', () => parents[1].remove(leaf));
}
for (const [name, all] of samples) {
  const measured = all.slice(2).sort((a, b) => a.ms - b.ms);
  const {ms, bytes} = measured[Math.floor(measured.length / 2)];
  console.log(name, bytes, 'bytes, median', ms.toFixed(3), 'ms');
}
