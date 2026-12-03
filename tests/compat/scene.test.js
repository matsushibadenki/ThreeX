import {test} from 'node:test';import assert from 'node:assert/strict';import {Scene,Group,Mesh,BoxGeometry,MeshBasicMaterial,CommandBridge} from '../../packages/threex/index.js';
test('dirty batch has one record and idle has none',()=>{const s=new Scene(),m=new Mesh(new BoxGeometry(),new MeshBasicMaterial());s.add(m);const b=new CommandBridge();let c=b.encode(s);assert.equal(c.bytes.length,256);c.commit();assert.equal(b.encode(s).bytes.length,0);m.position.x=2;c=b.encode(s);assert.equal(c.bytes.length,64);assert.equal(new DataView(c.bytes.buffer).getFloat32(8,true),2);c.commit();assert.equal(b.encode(s).bytes.length,0);});
test('cycle rejection and reparent',()=>{const s=new Scene(),a=new Group(),b=new Group();s.add(a);a.add(b);assert.throws(()=>b.add(s),/cycle/);s.add(b);assert.equal(a.children.length,0);assert.equal(b.parent,s);});
test('failed batch can retry and disposal removes entity',()=>{const s=new Scene(),m=new Mesh(new BoxGeometry(),new MeshBasicMaterial());s.add(m);const bridge=new CommandBridge();const a=bridge.encode(s);assert.deepEqual(bridge.encode(s).bytes,a.bytes);a.commit();m.dispose();const c=bridge.encode(s);assert.equal(new DataView(c.bytes.buffer).getUint32(0,true),3);});
test('shared material color changes dirty its meshes and replacement unsubscribes',()=>{const s=new Scene(),material=new MeshBasicMaterial(),a=new Mesh(new BoxGeometry(),material),b=new Mesh(new BoxGeometry(),material);s.add(a,b);const bridge=new CommandBridge();bridge.encode(s).commit();material.color=0xff0000;let batch=bridge.encode(s);assert.equal(batch.bytes.length,128);assert.equal(new DataView(batch.bytes.buffer).getFloat32(44,true),1);assert.equal(new DataView(batch.bytes.buffer).getFloat32(48,true),0);batch.commit();material.color=0xff0000;assert.equal(bridge.encode(s).bytes.length,0);a.material=new MeshBasicMaterial({color:0x00ff00});bridge.encode(s).commit();material.color=0x0000ff;assert.equal(bridge.encode(s).bytes.length,64);bridge.encode(s).commit();b.dispose();bridge.encode(s).commit();material.color=0;assert.equal(bridge.encode(s).bytes.length,0);assert.throws(()=>a.material.color=NaN,/RGB/);});

test('independent renderers acknowledge only the edits they encoded', () => {
  const scene = new Scene();
  const mesh = new Mesh(new BoxGeometry(), new MeshBasicMaterial());
  scene.add(mesh);
  const a = new CommandBridge();
  const b = new CommandBridge();
  a.encode(scene).commit();
  b.encode(scene).commit();
  mesh.position.x = 1;
  const first = a.encode(scene);
  mesh.position.x = 2;
  first.commit();
  for (const bridge of [a, b]) {
    const batch = bridge.encode(scene);
    assert.equal(batch.bytes.length, 64);
    assert.equal(new DataView(batch.bytes.buffer).getFloat32(8, true), 2);
    batch.commit();
    assert.equal(bridge.encode(scene).bytes.length, 0);
  }
  const pending = a.encode(scene);
  mesh.dispose();
  pending.commit();
  assert.equal(new DataView(a.encode(scene).bytes.buffer).getUint32(0, true), 3);
});

function records(batch) {
  const view = new DataView(batch.bytes.buffer, batch.bytes.byteOffset, batch.bytes.byteLength);
  const commands = [];
  for (let offset = 0; offset < view.byteLength; offset += 64) {
    commands.push([0, 4, 60].map(field => view.getUint32(offset + field, true)));
  }
  return commands;
}

test('subtree attachment, reparenting and cross-scene transfers use only affected records', () => {
  const left = new Scene(), right = new Scene(), group = new Group(), leaf = new Group();
  const parent = new Group(), a = new CommandBridge(), b = new CommandBridge();
  left.add(parent);
  group.add(leaf);
  a.encode(left).commit();
  b.encode(right).commit();

  left.add(group);
  const attach = a.encode(left);
  assert.deepEqual(records(attach), [
    [1, group.id, 0], [1, leaf.id, 0], [2, group.id, left.id], [2, leaf.id, group.id],
  ]);
  parent.add(group); // Reparent before the attachment is acknowledged.
  attach.commit();
  const moved = a.encode(left);
  assert.deepEqual(records(moved), [[2, group.id, parent.id]]);
  moved.commit();

  right.add(group);
  const removed = a.encode(left);
  assert.deepEqual(records(removed), [[3, group.id, 0], [3, leaf.id, 0]]);
  assert.deepEqual(a.encode(left).bytes, removed.bytes);
  removed.commit();
  const added = b.encode(right);
  assert.deepEqual(records(added), [
    [1, group.id, 0], [1, leaf.id, 0], [2, group.id, right.id], [2, leaf.id, group.id],
  ]);
  added.commit();
  right.remove(group);
  group.remove(leaf);
  right.add(leaf);
  assert.deepEqual(records(b.encode(right)), [[3, group.id, 0], [2, leaf.id, right.id]]);
});

test('a lagging bridge reconciles final membership after overflow and retains newer edits', () => {
  const scene = new Scene(), keep = new Group(), bridge = new CommandBridge();
  scene.add(keep);
  bridge.encode(scene).commit();
  for (let i = 0; i < 65_537; i++) {
    const temporary = new Group();
    scene.add(temporary);
    scene.remove(temporary);
  }
  const repaired = bridge.encode(scene);
  assert.deepEqual(records(repaired), [[2, scene.id, 0], [2, keep.id, scene.id]]);
  scene.remove(keep);
  repaired.commit();
  const removed = bridge.encode(scene);
  assert.deepEqual(records(removed), [[3, keep.id, 0]]);
  removed.commit();
  assert.equal(bridge.encode(scene).bytes.length, 0);
});
