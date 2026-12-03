# ThreeX

ThreeX is a Rust and wgpu 3D engine for editing and rendering scenes incrementally.
It provides a Three.js-style JavaScript API for the WebGPU preview and a Tauri
editor with a Rust-owned Document, an autosave journal, and paged assets.
The [roadmap](docs/roadmap.md#ai-assisted-scene-editing) prioritizes making generated
scene changes inspectable, editable, and undoable through the same Document workflow.

## Run

Install Python 3.9+, Rust's `wasm32-unknown-unknown` target and `wasm-pack` (or the `wasm-bindgen` CLI version in Cargo.lock). Start the local preview with:

```sh
npm run dev
```

Open `http://127.0.0.1:8080/apps/examples/` in a browser with WebGPU enabled. The preview rebuilds WASM on startup and when Rust or WGSL changes. Each successful build reloads the page. Browser source edits also reload the example. A failed build logs diagnostics in the terminal and keeps the last successful bundle available. Use `npm run build:wasm` with wasm-pack to generate the standalone package.

日本語：`npm run dev` でサンプルを開発できます。JS・HTMLの保存でページを再読み込みし、Rust・WGSLはWASMのビルド成功後に反映します。

简体中文：运行 `npm run dev` 即可开发示例。保存 JS 或 HTML 后页面会自动刷新，Rust 或 WGSL 的更改在 WASM 构建成功后生效。

The browser demo renders on resize or interaction. Play starts continuous rotation and Pause returns to on-demand rendering. The native glTF/GLB preview
can play animation continuously through the native redraw scheduler.

```sh
cargo test --offline
npm ci
npm run check:types
npm test
```

## GPU particles

A renderer supports one additive emitter with up to 65,536 particles. Set the origin in world coordinates, the lifetime in seconds, the radius in output pixels, and the color in linear RGB. The Rust renderer exposes the same controls through `ParticleEmitter`, `set_particle_emitter`, and `set_particle_time`.

```js
renderer.setParticleEmitter({ count: 512, origin: [0, 0, 0], lifetime: 1.6, radius: 2.5 });
let start;
renderer.setAnimationLoop(time => {
  start ??= time;
  renderer.setParticleTime((time - start) / 1000);
  renderer.render(scene, camera);
});
```

Use `setAnimationLoop(null)` to pause and `setParticleEmitter(null)` to release the emitter. The shader evaluates absolute playback time, so a paused frame can be redrawn or a previous time revisited.

日本語：位置はワールド座標、寿命と再生時刻は秒、半径は出力ピクセルで指定します。サンプルの再生ボタンで立方体と粒子が動き、一時停止後は表示を保持します。

简体中文：位置使用世界坐标，寿命和播放时间以秒为单位，半径以输出像素为单位。示例中的播放按钮驱动立方体和粒子，暂停后保持当前画面。

## Implemented contract

Scene, Group, Object3D, Mesh, BoxGeometry, PlaneGeometry, SphereGeometry, MeshBasicMaterial,
PerspectiveCamera (rotation, parent TRS, zoom and world-space lookAt), WebGPURenderer.
Transforms use XYZ Euler radians. Box dimensions are combined with object scale.
Call `render()` after editing the scene. Attaching or detaching a subtree sends only its
members. Reparenting within a scene sends the moved root. Each renderer acknowledges
its own updates and reconciles the whole scene on first use, scene switch or pending-ID overflow.
Runtime state and GPU buffers
live in Rust. Geometry is shared; cubes render in one instanced indexed draw.

Binary records are 64 bytes, little endian: opcode u32, entity u32, twelve f32
(position, rotation, scale, RGB), flags u32 (visible=1, mesh=2, geometry=bits 2–3), parent u32.
Opcodes: create=1, update=2, delete=3. Entity zero is reserved. JS IDs never reuse.
Batches are validated atomically; hierarchy cycles and missing parents are rejected.

## Current limits

Material RGB color changes and material replacement are tracked, including shared
materials. Geometry is immutable; replacing mesh.geometry marks only that mesh dirty.
The browser facade exposes basic materials and primitive geometry. The native renderer
also supports streamed geometry, GPU culling and animated glTF materials, as described
in the [renderer roadmap](docs/roadmap.md).
The Tauri workspace example includes a Document inspector with docked and
standalone WebviewWindow modes. [Run the example](docs/four/tauri-ipc.md#ワークスペースパネルworkspace-panels工作区面板).
The Rust scene stores transforms and render attributes in SoA arrays, with a
transactional changed-entity overlay and cached world matrices. Changes evaluate
only the affected subtree. Color changes do not evaluate matrices. Cached packed
instances are updated in place; visibility/mesh-membership changes append or swap-remove
only affected entries. Dense render indices are transient: use `instance_index(id)`
to resolve an entity, and never persist a packed index or assume ID-sorted draws.
Structural batches validate changed ancestor paths and deleted-parent references.
Adjacency attaches/detaches only changed edges using child-position reverse indices.
The renderer requests revision-aware dirty ranges and borrows only their Instance
slices for queue writes; it does not compare or retain a full Instance snapshot.
A bounded journal supports skipped updates and independent renderers, including
shrinking membership. Expired history, scene switching, buffer reallocation, and
excessively fragmented changes require a full upload.
Internal slots are reused. JS entity IDs are stable, and native resource pools
use [generation-tagged handles](docs/resource-handles.md).
Surface Lost/Outdated is retried once. After `renderer.deviceLost` becomes true,
call `await renderer.recover()` to request a fresh WebGPU device and redraw the
last live scene and camera. Concurrent recovery calls share the same attempt.
Large scene capacity checks remain future work.

## Verification in this development environment

The opt-in Metal renderer suite passed all 20 tests, including the native
pipeline and gather readback. Run it with
`cargo test -p threex-renderer --lib -- --ignored --test-threads=1`.

The browser demo was built for `wasm32-unknown-unknown` with the Rustup
toolchain and wasm-bindgen 0.2.129. Chrome 158 (headless with `--enable-unsafe-webgpu`) on Apple Metal WebGPU displayed
the Box, subdivided Plane, and subdivided Sphere. Rotate, canvas resize, and
English, Japanese, and Simplified Chinese controls were verified.

The same `WebGPURenderer({ canvas })` accepts an `OffscreenCanvas` in a
dedicated worker. Transfer the canvas with `transferControlToOffscreen()` and
include it in the worker message transfer list. Chrome Metal validation covered
worker rotation and restoring a canvas after `GPUCanvasContext.unconfigure()`.

Static glTF / GLB triangle geometry can be passed through the native hierarchy
builder. In Rust, use `threex_storage::gltf_geometry::import_glb_geometry` for
embedded GLB or `import_gltf_geometry` for JSON with caller-supplied buffers.
The importer bakes node transforms and validates source and output limits.
For animated playback, textures and PBR materials, see the [native glTF import and playback API](docs/gltf-geometry.md).

## Rust data access and performance

`Scene::instances()` now returns a borrowed `&[Instance]` from the retained cache,
not a newly allocated `Vec`. Copy with `.to_vec()` only when independent ownership
is necessary. `object()` and `world_transform()` return read-only value snapshots.
`update_stats()` exposes work counts for the last successful batch. No-op batches
do not increment scene revision. Invalid batches leave state and stats unchanged.

CPU before/after comparisons, startup/all-dynamic costs, memory measurements,
and reproduction steps are documented in `docs/soa-performance.md`.

```sh
cargo run --offline --release -p threex-core --example transform_bench
cargo run --offline --release -p threex-core --example transform_cost_bench
```

GPU-upload CPU preparation results are documented in `docs/upload-performance.md`.
Incremental membership packing results and order contract: `docs/packing-performance.md`.
`Scene::instance_updates_since(previous_stamp, force_full)` returns a new stamp
and coalesced ranges. Enqueue all ranges from `Scene::instances()` before retaining
the new stamp; failed attempts can retry from the same old stamp. Each renderer
keeps its own stamp. A fresh/recreated GPU buffer must pass `force_full = true`.
The former renderer `upload_ranges` byte-comparison helper was removed.

```sh
cargo run --offline --release -p threex-core --example upload_bench
```

## Four design integration

The existing JS facade remains compatible. Optional Rust `Document` owns editing
history above Scene, checks expected revisions, and supports bounded Undo/Redo
with stable entity IDs. Renderers borrow `document.scene()`; windows do not own
the document. Versioned persistence and recovery are available in `threex-storage`.
See [storage guarantees and tests](docs/four/persistence.md) and [Tauri host integration](docs/four/tauri-ipc.md).

Adopted scope, three-language specifications and verification:
[Four integration](docs/four/README.md). No external Four or Universal-3D path
dependency is required. This is an independent implementation from supplied design
documents; Four source code was unavailable.

Rust `threex_storage::AutosaveDocument` journals accepted commits, Undo and Redo
automatically and recovers the last complete transaction from an interrupted or
corrupt suffix. Use this owner for durable edits; standalone Document remains
in-memory. See [autosave guarantees and API](docs/four/autosave-journal.md).
The Tauri host submits edits to this owner through its Rust worker.

Journal preparation now retains only changed objects and validates before IO.
[Before/after CPU and sync measurements](docs/four/journal-staging-performance.md).

Group commit API・復旧境界・性能比較：[docs/four/group-commit-performance.md](docs/four/group-commit-performance.md)。

Groupの変更ID overlayと性能比較：[docs/four/group-prefix-performance.md](docs/four/group-prefix-performance.md)。

[Incremental structural validation and adjacency performance](docs/four/structure-performance.md).

Rust `threex_storage::JournalWorker` owns the document/journal on a dedicated
thread. Window-independent clients submit bounded requests; compatible edits
are grouped, and duplicate IDs return cached results within the live session.
See [worker API and limits](docs/four/worker.md).

Durable `ProtocolRequest` uses persistent document/session identity and sequence
receipts. Restart retries return the original revision without reapplying; expired
receipts are rejected using persistent watermarks. Legacy bare worker actions keep
their live-session contract. [Protocol and migration guarantees](docs/four/request-protocol.md).

Protocol Commit envelopes support `AutosaveDocument::request_group` and automatic
worker batching: one journal sync, separate receipts/Undo boundaries, valid-prefix
recovery and durable restart deduplication. [Benchmarks and limits](docs/four/protocol-group-performance.md).

- 🟢 [Done] worker ProtocolRequest候補prefixの差分準備・復旧維持・前後CPU／実worker比較：[docs/four/worker-prefix-performance.md](docs/four/worker-prefix-performance.md)。

- 🟢 [Done] 裸Commit worker候補prefixの差分準備・既存再送cache／復旧維持・前後比較：[docs/four/bare-prefix-performance.md](docs/four/bare-prefix-performance.md)。

- 🟢 [Done] 意味内容hash v1・保存receipt／worker query・復旧検証：[docs/four/content-hash.md](docs/four/content-hash.md)。

- 🟢 [Done] session終了・Active枠再利用・v3永続化と移行・終了後／restart後の再送抑止：[docs/four/session-lifecycle.md](docs/four/session-lifecycle.md)。

- 🟢 [Done] 受理済み編集エラーの永続化・元結果の再送・v4移行／重複排除検証：[docs/four/durable-errors.md](docs/four/durable-errors.md)。

🟢 [Done] Tauri asyncホスト・IPC認可・3言語エラーDTOと再起動再送検証：[Tauri IPC](docs/four/tauri-ipc.md)。実Wry／OS別表示検証は⭕️ [Pending]。

🟢 [Done] Rust Renderer／native surface接続・世代付きlifecycleとworker Scene借用：[仕様・検証](docs/four/native-renderer.md)。実OS／GPU表示は⭕️ [Pending]。

🟢 [Done] native Windowイベント自動配線とon-demand redraw scheduler：[仕様・検証](docs/four/native-redraw.md)。実OS／GPUイベント・表示は⭕️ [Pending]。

Camera contracts, Rust computation and pending WASM verification: [docs/camera.md](docs/camera.md).

[Primitive geometry, incremental mixed draws and subdivisions](docs/geometry.md).
[Persistent asset references and worker guards](docs/assets.md): checkpoint/journal v7 (reads v1–6), content hash schema v3.

[Minimal asset pages, coarse LOD and bounded residency](docs/asset-pages.md): verified Rust seek/read and Renderer APIs; [native loader dispatch and target-specific redraw](docs/native-asset-loader.md) are implemented, GPU display verification is Pending.

[CPU bounds/frustum and screen-space LOD selection](docs/cpu-lod.md): per-instance hysteresis, root/proxy fallback, sparse bounds updates and resident gather index reuse are implemented. Hierarchical traversal follows in G03-B; actual GPU verification remains Pending.

[Independent asset and instance hierarchies](docs/hierarchies.md): exact cluster partitioning, atomic coverage cuts and sparse instance bounds refits; [boundary-preserving parent generation](docs/parent-simplification.md) is implemented. Multilevel persistence APIs are implemented; [worker/GPU delivery](docs/native-hierarchy-delivery.md) is connected, with actual GPU verification Pending. [Bounded background generation and session cache](docs/background-hierarchy-builder.md) are implemented.

[Multilevel asset persistence](docs/hierarchy-asset-format.md): bounded THREEXA2 metadata/page reads and immutable publication are implemented. [Native worker/GPU delivery](docs/native-hierarchy-delivery.md) is connected; existing THREEXA1 rendering is preserved, and actual GPU verification is Pending.

[Background hierarchy builder](docs/background-hierarchy-builder.md): one bounded Rust CPU lane, verified disk LRU and durable output publication; stale guards prevent automatic Document edits.
