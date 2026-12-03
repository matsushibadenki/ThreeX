import {projectionMatrices,cameraState, lookAt as cameraLookAt} from './camera.js';
let nextId = 1;
export class Vector3 {
 constructor(x=0,y=0,z=0,changed=()=>{}) {this._v=[x,y,z];this.changed=changed;}
 get x(){return this._v[0]} set x(v){this._set(0,v)}
 get y(){return this._v[1]} set y(v){this._set(1,v)}
 get z(){return this._v[2]} set z(v){this._set(2,v)}
 _set(i,v){if(!Number.isFinite(v))throw Error('Expected finite number');if(this._v[i]!==v){this._v[i]=v;this.changed();}}
 set(x,y,z){this.x=x;this.y=y;this.z=z;return this;}
}
export class Object3D {
 constructor(){if(nextId>0xffffffff)throw Error('Entity IDs exhausted');this.id=nextId++;this.children=[];this.parent=null;this._visible=true;this._disposed=false;const dirty=()=>this._mark();this.position=new Vector3(0,0,0,dirty);this.rotation=new Vector3(0,0,0,dirty);this.scale=new Vector3(1,1,1,dirty);}
 _root(){let n=this;while(n.parent)n=n.parent;return n;}
 _mark(){const r=this._root();if(r instanceof Scene)r._markObject(this);}
 get visible(){return this._visible}set visible(v){this._visible=!!v;this._mark();}
 add(...objects) {
  for (const object of objects) {
   if (!(object instanceof Object3D) || object._disposed || this._disposed) throw Error('Invalid object');
   for (let p = this; p; p = p.parent) if (p === object) throw Error('Hierarchy cycle');
   const previous = object.parent;
   const source = previous?._root();
   const destination = this._root();
   if (previous) previous.children.splice(previous.children.indexOf(object), 1);
   this.children.push(object);
   object.parent = this;
   if (source !== destination) {
    if (source instanceof Scene) source._markSubtree(object, false);
    if (destination instanceof Scene) destination._markSubtree(object, true);
   } else if (destination instanceof Scene && previous !== this) {
    destination._markObject(object);
   }
  }
  return this;
 }
 remove(...objects) {
  for (const object of objects) {
   const index = this.children.indexOf(object);
   if (index < 0) continue;
   const source = this._root();
   this.children.splice(index, 1);
   object.parent = null;
   if (source instanceof Scene) source._markSubtree(object, false);
  }
  return this;
 }
 dispose(){if(this.parent)this.parent.remove(this);this._disposed=true;}
}
export class Group extends Object3D {}
function visitSubtree(root, visit) {
 const pending = [root];
 while (pending.length) {
  const object = pending.pop();
  visit(object);
  for (let i = object.children.length - 1; i >= 0; i--) pending.push(object.children[i]);
 }
}
// Cap unacknowledged IDs even when a renderer stops drawing a frequently edited scene.
const MAX_PENDING_OBJECTS = 65_536;
export class Scene extends Object3D {
 constructor() {
  super();
  this._revision = 0;
  this._subscribers = new Set();
 }

 _subscribe() {
  for (const ref of this._subscribers) {
   if (!ref.deref()) this._subscribers.delete(ref);
  }
  const subscription = {updates: new Map(), fullRevision: 0};
  const ref = new WeakRef(subscription);
  this._subscribers.add(ref);
  return {subscription, ref};
 }

 _markSubtree(root, present) {
  if (this._subscribers.size) visitSubtree(root, object => this._markObject(object, present));
 }

 _markObject(object, present = true) {
  this._revision++;
  for (const ref of this._subscribers) {
   const subscriber = ref.deref();
   if (!subscriber) {
    this._subscribers.delete(ref);
    continue;
   }
   const {updates} = subscriber;
   if (updates.size >= MAX_PENDING_OBJECTS && !updates.has(object.id)) {
    updates.clear();
    subscriber.fullRevision = this._revision;
   }
   updates.set(object.id, {object: present ? object : null, revision: this._revision});
  }
 }
}
function dimensions(values){if(values.some(x=>!Number.isFinite(x)||x<=0||!Number.isFinite(Math.fround(x))||Math.fround(x)===0))throw Error('Invalid geometry dimensions');return Object.freeze(values);}
export class BoxGeometry {constructor(width=1,height=1,depth=1){this.dimensions=dimensions([width,height,depth]);Object.freeze(this);}get kind(){return 0;}}
function segments(width,height,minWidth,minHeight){if(!Number.isInteger(width)||!Number.isInteger(height)||width<minWidth||height<minHeight||width>256||height>256)throw Error('Invalid geometry segments');return Object.freeze([width,height]);}
export class PlaneGeometry {constructor(width=1,height=1,widthSegments=1,heightSegments=1){this.segments=segments(widthSegments,heightSegments,1,1);this.dimensions=dimensions([width,height,1]);Object.freeze(this);}get kind(){return 1;}}
export class SphereGeometry {constructor(radius=1,widthSegments=32,heightSegments=16){this.segments=segments(widthSegments,heightSegments,3,2);this.dimensions=dimensions([radius,radius,radius]);Object.freeze(this);}get kind(){return 2;}}
function geometryFlags(g){if(g instanceof BoxGeometry)return 0;const [w,h]=g.segments;const defaults=g.kind===1?[1,1]:[32,16];return (g.kind<<2)|((w===defaults[0]&&h===defaults[1])?0:(w<<4)|(h<<13));}
function validGeometry(g){return g instanceof BoxGeometry||g instanceof PlaneGeometry||g instanceof SphereGeometry;}
export class MeshBasicMaterial {
 constructor({color=0xffffff}={}){this._listeners=new Set();this.color=color;}
 get color(){return this._color;}
 set color(value){if(!Number.isInteger(value)||value<0||value>0xffffff)throw Error('Invalid RGB color');if(value!==this._color){this._color=value;for(const listener of this._listeners)listener();}}
}
export class Mesh extends Object3D {
 constructor(geometry,material){super();this.geometry=geometry;this._materialChanged=()=>this._mark();this.material=material;}
 get geometry(){return this._geometry;}
 set geometry(value){if(this._disposed)throw Error('Disposed mesh');if(!validGeometry(value))throw Error('Expected Box, Plane or Sphere geometry');if(this._geometry!==value){this._geometry=value;this._mark();}}
 get material(){return this._material;}
 set material(value){if(this._disposed)throw Error('Disposed mesh');if(!(value instanceof MeshBasicMaterial))throw Error('Expected MeshBasicMaterial');if(this._material===value)return;this._material?._listeners.delete(this._materialChanged);this._material=value;value._listeners.add(this._materialChanged);this._mark();}
 dispose(){this._material?._listeners.delete(this._materialChanged);super.dispose();}
}
export class PerspectiveCamera extends Object3D {
 constructor(fov=75,aspect=1,near=.1,far=1000){
  super();
  Object.assign(this,{fov,aspect,near,far,zoom:1,filmGauge:35,filmOffset:0,view:null});
  this.up=new Vector3(0,1,0);
  this.projectionMatrix={elements:[]};
  this.projectionMatrixInverse={elements:[]};
  this.updateProjectionMatrix();
 }
 getFilmWidth(){return this.filmGauge*Math.min(this.aspect,1);}
 getFilmHeight(){return this.filmGauge/Math.max(this.aspect,1);}
 getFocalLength(){return this.getFilmHeight()/(2*Math.tan(this.fov*Math.PI/360));}
 getEffectiveFOV(){return 360/Math.PI*Math.atan(Math.tan(this.fov*Math.PI/360)/this.zoom);}
 setFocalLength(focalLength){
  if(!Number.isFinite(focalLength)||focalLength<=0)throw Error('Invalid focal length');
  const fov=360/Math.PI*Math.atan(this.getFilmHeight()/2/focalLength);
  const matrices=projectionMatrices({...this,fov});
  this.fov=fov;
  this._storeProjection(matrices);
 }
 setViewOffset(fullWidth,fullHeight,offsetX,offsetY,width,height){
  const view={enabled:true,fullWidth,fullHeight,offsetX,offsetY,width,height};
  const aspect=fullWidth/fullHeight;
  const matrices=projectionMatrices({...this,aspect,view});
  this.aspect=aspect;this.view=view;
  this._storeProjection(matrices);
 }
 clearViewOffset(){
  const view=this.view?{...this.view,enabled:false}:null;
  const matrices=projectionMatrices({...this,view});
  if(this.view)this.view.enabled=false;
  this._storeProjection(matrices);
 }
 _storeProjection({matrix,inverse}){
  for(let i=0;i<16;i++){
   this.projectionMatrix.elements[i]=matrix[i];
   this.projectionMatrixInverse.elements[i]=inverse[i];
  }
 }
 updateProjectionMatrix(){
  this._storeProjection(projectionMatrices(this));
  return this;
 }
 lookAt(x,y,z){return cameraLookAt(this,x,y,z);}
}
// The Rust command ABI is a 64-byte little-endian record. Write into one final buffer.
function encodeRecords(deleted, created, updated) {
 const bytes = new Uint8Array(64 * (deleted.length + created.length + updated.length));
 const view = new DataView(bytes.buffer);
 let offset = 0;
 function header(opcode, id) {
  view.setUint32(offset, opcode, true);
  view.setUint32(offset + 4, id, true);
 }
 for (const id of deleted) {
  header(3, id);
  offset += 64;
 }
 for (const object of created) {
  header(1, object.id);
  offset += 64;
 }
 for (const object of updated) {
  const mesh = object instanceof Mesh;
  const color = mesh ? object.material.color : 0xffffff;
  if (!Number.isInteger(color) || color < 0 || color > 0xffffff) throw Error('Invalid RGB color');
  header(2, object.id);
  for (let i = 0; i < 3; i++) {
   view.setFloat32(offset + 8 + 4*i, object.position._v[i], true);
   view.setFloat32(offset + 20 + 4*i, object.rotation._v[i], true);
   view.setFloat32(offset + 32 + 4*i, object.scale._v[i] * (mesh ? object.geometry.dimensions[i] : 1), true);
  }
  view.setFloat32(offset + 44, ((color >> 16) & 255) / 255, true);
  view.setFloat32(offset + 48, ((color >> 8) & 255) / 255, true);
  view.setFloat32(offset + 52, (color & 255) / 255, true);
  view.setUint32(offset + 56, (object.visible ? 1 : 0) | (mesh ? 2 | geometryFlags(object.geometry) : 0), true);
  view.setUint32(offset + 60, object.parent?.id ?? 0, true);
  offset += 64;
 }
 return bytes;
}

export class CommandBridge {
 #subscriptions = new WeakMap();
 constructor() {
  this.known = new Map();
  this.scene = null;
 }
 encode(scene) {
  if (!(scene instanceof Scene) || scene._disposed) throw Error('Expected live Scene');
  let observer = this.#subscriptions.get(scene);
  if (!observer) {
   observer = scene._subscribe();
   this.#subscriptions.set(scene, observer);
  }
  const {subscription} = observer;
  const revision = scene._revision;
  const deleted = [], created = [], updated = [];
  if (scene !== this.scene || subscription.fullRevision) {
   const active = new Set();
   visitSubtree(scene, object => {
    active.add(object.id);
    if (!this.known.has(object.id)) created.push(object);
    updated.push(object);
   });
   for (const id of this.known.keys()) if (!active.has(id)) deleted.push(id);
  } else {
   for (const [id, {object}] of subscription.updates) {
    if (object) {
     if (!this.known.has(id)) created.push(object);
     updated.push(object);
    } else if (this.known.has(id)) {
     deleted.push(id);
    }
   }
  }
  const bytes = encodeRecords(deleted, created, updated);
  return {bytes, commit: () => {
   if (this.scene && this.scene !== scene) {
    this.scene._subscribers.delete(this.#subscriptions.get(this.scene).ref);
    this.#subscriptions.delete(this.scene);
   }
   this.scene = scene;
   for (const id of deleted) this.known.delete(id);
   for (const object of created) this.known.set(object.id, object);
   if (subscription.fullRevision <= revision) subscription.fullRevision = 0;
   for (const [id, change] of subscription.updates) {
    if (change.revision <= revision) subscription.updates.delete(id);
   }
  }};
 }
}
export class WebGPURenderer {
 #initializing = null;
 #lastCamera = null;
 #frame = null;
 #animation = null;
 #emitter = null;
 #particleTime = 0;

 constructor({canvas} = {}) {
  this.domElement = canvas ?? document.createElement('canvas');
  this.bridge = new CommandBridge();
  this.runtime = null;
 }

 get deviceLost() { return this.runtime?.device_lost ?? false; }

 async init() {
  if (this.#initializing) {
   if (!this.#initializing.cancelled) return this.#initializing.promise;
   await this.#initializing.promise.catch(() => {});
   return this.init();
  }
  if (this.runtime && !this.deviceLost) return this;
  this.runtime?.free();
  this.runtime = null;

  const attempt = {};
  this.#initializing = attempt;
  attempt.promise = this.#initialize(attempt);
  return attempt.promise;
 }

 async #initialize(attempt) {
  try {
   const {width, height} = this.domElement;
   const candidate = await this.#createRuntime();
   if (attempt.cancelled) {
    candidate.free();
    throw Error('Renderer disposed while initializing');
   }

   const bridge = new CommandBridge();
   try {
    if (this.#emitter) {
     this.#configureParticles(candidate, this.#emitter);
     candidate.set_particle_time(this.#particleTime);
    }
    const scene = this.bridge.scene;
    if (scene && !scene._disposed) {
     this.domElement.width = width;
     this.domElement.height = height;
     this.#draw(candidate, bridge, scene, this.#lastCamera);
    }
   } catch (error) {
    candidate.free();
    throw error;
   }
   this.runtime = candidate;
   this.bridge = bridge;
   return this;
  } finally {
   if (this.#initializing === attempt) this.#initializing = null;
  }
 }

 async #createRuntime() {
  const wasm = await import('./wasm/threex_wasm.js');
  await wasm.default();
  const offscreen = typeof OffscreenCanvas !== 'undefined' && this.domElement instanceof OffscreenCanvas;
  return offscreen
   ? wasm.Runtime.create_offscreen(this.domElement)
   : wasm.Runtime.create(this.domElement);
 }

 async recover() { return this.init(); }

 setSize(width, height) {
  if (!Number.isFinite(width) || !Number.isFinite(height) || width < 1 || height < 1) {
   throw Error('Invalid viewport');
  }
  width = Math.floor(width);
  height = Math.floor(height);
  if (this.domElement.width !== width) this.domElement.width = width;
  if (this.domElement.height !== height) this.domElement.height = height;
 }

 #configureParticles(runtime, emitter) {
  if (emitter === null) runtime.set_particle_emitter(0, [], 0, 0, []);
  else runtime.set_particle_emitter(emitter.count, emitter.origin, emitter.lifetime, emitter.radius, emitter.color);
 }

 setParticleEmitter(options) {
  if (options === null) {
   if (this.runtime && this.#emitter) this.#configureParticles(this.runtime, null);
   this.#emitter = null;
   this.#particleTime = 0;
   return;
  }
  const { count, origin = [0, 0, 0], lifetime = 2, radius = 3, color = [1, 0.5, 0.1] } = options;
  if (!Number.isInteger(count) || count < 1 || count > 65536 ||
      !Number.isFinite(lifetime) || lifetime < 0.001 || lifetime > 3600 ||
      !Number.isFinite(radius) || radius < 0.25 || radius > 128 ||
      !Array.isArray(origin) || origin.length !== 3 || !Array.from(origin).every(v => Number.isFinite(v) && Number.isFinite(Math.fround(v))) ||
      !Array.isArray(color) || color.length !== 3 || !Array.from(color).every(v => Number.isFinite(v) && v >= 0 && v <= 1)) {
   throw new RangeError('Invalid particle emitter');
  }
  const emitter = { count, origin: [...origin], lifetime, radius, color: [...color] };
  if (this.runtime) this.#configureParticles(this.runtime, emitter);
  this.#emitter = emitter;
  this.#particleTime = 0;
 }

 setParticleTime(seconds) {
  if (!this.#emitter) throw Error('No particle emitter');
  if (!Number.isFinite(seconds) || seconds < 0) throw new RangeError('Invalid particle time');
  this.runtime?.set_particle_time(seconds);
  this.#particleTime = seconds;
 }

 #draw(runtime, bridge, scene, camera) {
  if (!(camera instanceof PerspectiveCamera)) throw Error('Expected PerspectiveCamera');
  const state = cameraState(camera);
  const batch = bridge.encode(scene);
  runtime.render_camera(batch.bytes, state.nodes, state.projection, this.domElement.width, this.domElement.height);
  batch.commit();
 }

 render(scene, camera) {
  if (!this.runtime) throw Error('Call await renderer.init() first');
  if (this.deviceLost) throw Error('WebGPU device lost. Call await renderer.recover()');
  this.#draw(this.runtime, this.bridge, scene, camera);
  this.#lastCamera = camera;
 }

 setAnimationLoop(callback) {
  if (callback !== null && typeof callback !== 'function') {
   throw new TypeError('Expected an animation callback or null');
  }
  if (this.#frame !== null) cancelAnimationFrame(this.#frame);
  this.#frame = null;
  this.#animation = null;
  if (callback === null) return;

  const tick = time => {
   if (this.#animation !== tick) return;
   this.#frame = null;
   callback(time);
   if (this.#animation === tick) this.#frame = requestAnimationFrame(tick);
  };
  this.#animation = tick;
  this.#frame = requestAnimationFrame(tick);
 }

 dispose() {
  this.setAnimationLoop(null);
  this.#emitter = null;
  this.#particleTime = 0;
  if (this.#initializing) this.#initializing.cancelled = true;
  this.#lastCamera = null;
  this.runtime?.free();
  this.runtime = null;
  this.bridge = new CommandBridge();
 }
}

export { bindNativePicking } from "./native-picking.js";
export { bindNativeAssetBatch } from "./native-asset-batch.js";

export { mountDockableNativeAssetJobs, mountNativeAssetJobs } from "./native-asset-jobs.js";

export { mountWorkspacePanel } from "./native-workspace-panel.js";
