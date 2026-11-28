# GPU frustum culling and indirect draw

🟢 [Done] Rust hosts can enable primitive frustum culling with
`Renderer::set_gpu_culling(true)` or `WgpuSurface::set_gpu_culling(true)`.
The native surface requests `INDIRECT_FIRST_INSTANCE` when the adapter
advertises it. Culling is opt-in.

Each compute invocation tests up to 64 contiguous primitive instances against
the six WebGPU clip planes. A rounding margin keeps uncertain bounds visible.
The shader copies visible Instance records in source order into the prefix
of each job's output segment and writes its visible count to the indexed
indirect command. The segment reserves space for its entire input range.

The dispatcher splits input into aligned storage-binding windows and splits
jobs at window boundaries. Each dispatch binds its own compacted vertex
buffer and indirect arguments. Existing asset-exclusion ranges and source
Instance banks feed the compute pass. The compacted output does not feed
back into the Instance banks or gather cache. Each bank is capped at 4096
jobs after splitting. A bank that cannot be partitioned uses direct draws.
Frame rendering uses GPU-generated arguments without CPU readback.
Asset cluster selection uses the GPU path below for eligible hierarchies. Primitive triangle budget accounting uses the full range as a
conservative allowance because GPU visibility is evaluated asynchronously.

日本語：可視InstanceをGPUで各jobの先頭に詰め、binding上限に合わせて分割する。
分割できない場合は直接描画に戻る。
简体中文：GPU将可见实例压缩到各任务的前缀，按绑定上限分区。无法分区时使用直接绘制。

Apple M4 Metal tests force 2,560-byte storage bindings and compare compacted
Instance payloads and indirect arguments against the CPU bounds oracle. A
mixed-shape render checks one-instance edits and gather index reuse. An
80-byte limit exercises direct drawing when an aligned window cannot fit.

```sh
cargo test -p threex-renderer hardware_cull_arguments_match_conservative_cpu_reference -- --ignored
cargo test -p threex-renderer native_gpu_pipeline_and_draw -- --ignored
```

🟢 [Done] Per-job visible-list compaction and storage-binding partitioning.

🟢 [Done] Stable-view Hi-Z occlusion for primitive and mixed asset frames.
🟢 [Done] Apple M4 100k-instance comparison below.

### Multilevel cluster LOD

🟢 [Done] The GPU walks the tree in depth-first order and replaces a parent
only when every child is resident and the replacement fits both cut budgets.
Missing root pages select the bounds proxy. The indirect commands preserve
CPU traversal order when submitted, including equal-depth ties.

The CPU cut cache still evaluates screen error and hysteresis, records visits,
and supplies the reference cut for shared draw admission and direct fallback.
The compute pass replays the traversal using those refinement decisions,
including on cache hits. This stage duplicates traversal so CPU budget and
history semantics remain available. A draw cap of at most 64 and at most 4096
candidate records per frame bound GPU work. Binding and dispatch limits can
route the frame to the CPU cut. A rejected shared draw allowance emits the
coarse root or proxy. Frame rendering requires no readback.

日本語：多段のクラスタ階層をGPUで深さ優先走査し、子が一式揃い予算内の場合に親を置換する。
LOD履歴、共有予算管理、直接描画fallbackは既存CPU経路を利用する。
简体中文：GPU按深度优先遍历多层集群。子页齐全且满足预算时才替换父节点，保留CPU历史与回退路径。

Metal readback matches the CPU selector across 768 cases covering every
residency mask of a seven-node three-level tree, refinement settings and
different visit and draw limits. The renderer Metal regression covers page
arrival, eviction, sparse edits, gather reuse and direct draw fallback.

```sh
cargo test -p threex-renderer hardware_cluster_cut_matches_cpu -- --ignored
```

### Hi-Z occlusion

Enable both `set_gpu_culling(true)` and `set_hiz_occlusion(true)` on the
renderer or native surface. The first frame of a new scene stamp, camera
bit pattern, viewport or asset draw list records the inputs. The second
consecutive matching frame builds a maximum-depth pyramid. The third
matching frame can reuse it. Frames that do not build discard the depth
attachment at the end of the render pass. Custom mesh budget
changes invalidate it as well. With assets present, the renderer compares
the ordered asset draw list after LOD selection and shared draw admission.
The key contains each asset reference, instance range and selected page
handle or proxy marker. A page arrival or eviction that changes the cut
resets the build eligibility. Asset layout and page pool replacement also
invalidate the pyramid. Hi-Z tests primitive instances and admitted resident asset draws against
depth that includes asset occluders. Asset draw admission continues to use
the existing LOD and coverage rules. A frame with more than 4096 asset draw keys uses the
existing frustum or direct path. The padded base is limited to 8 Mi texels.
Unsupported configurations retain the existing frustum or direct draw path.

The shader expands projected bounds conservatively and compares the nearest
possible object depth with the maximum covered pyramid depth. Near-plane
crossings and uncertain bounds retain their instances. Padded depth texels
use far depth. The pyramid is generated and consumed on GPU.

日本語：scene・カメラ・viewport・アセットの最終描画リストが一致するときに深度を再利用する。
全対象領域が手前の深度で覆われる場合にのみ省略する。
简体中文：仅在场景、相机、视口及资源绘制列表一致时复用深度。只剔除完全被遮挡的基础几何实例或常驻资源绘制。

On Apple M4 Metal, a readback confirms zero indirect instances for an occluded
box. Pixel readbacks confirm that an abrupt camera change and moving the
occluder each reveal the box on the first changed frame. Existing Metal LOD,
fallback, sparse edit and gather reuse regressions also run with Hi-Z enabled.

```sh
cargo test -p threex-renderer hardware_hiz_keeps_revealed_geometry_after_camera_and_occluder_changes -- --ignored
```

The mixed-scene pixel regression checks abrupt camera movement, occluder
movement, proxy-to-root on arrival, detail arrival, and detail-to-root on
eviction. Each exposure is visible on the first changed frame.

### 100,000-instance comparison

Apple M4 Metal, release build, 512 × 512 offscreen target, 100,000 boxes
plus one resident asset occluder. About 25% of the boxes lie outside the
frustum and the asset hides the remaining boxes. Each mode warms up four
frames, then measures 15 frames and waits for GPU completion after each.
These timings include CPU encoding and waiting. They represent a stable
view with substantial occlusion.

| Mode | Median (ms) | Min–max (ms) |
| --- | ---: | ---: |
| Direct draw | 7.654 | 7.615–7.708 |
| GPU frustum | 10.281 | 8.484–10.825 |
| GPU frustum + Hi-Z | 3.574 | 2.165–4.180 |

These are the historical fixed-view results. The dynamic-view command is below.

### Asset-cluster occlusion and moving-view comparison

🟢 [Done] The asset Hi-Z pass consumes the CPU reference cut after draw-budget
admission, preserving its order. It emits indexed indirect counts from
conservative world bounds. A range of multiple instances uses their union,
and only a fully occluded range is skipped. Proxies and uncertain bounds keep
their draw counts. The original draw path remains available if the pyramid
key changes or if binding, dispatch or the 16,384 transformed bounds limit
prevents the asset pass. The GPU LOD path remains active on seed and fallback
frames. The asset occlusion pass uses the CPU reference selection when active.

Metal readback verifies a zero indirect instance count for a resident cluster
behind a primitive. Pixel tests verify that camera movement exposes it in the
first changed frame and that detail eviction and arrival update the exposure.
The existing mixed-scene tests also check proxy fallback and resident page
transitions.

日本語：常駐アセットの選択済みcutを遮蔽判定する。カメラや選択ページの変化時は旧深度を無効にする。
简体中文：对选中的常驻资源集群进行遮挡判定。相机或选中页面改变时使旧深度失效。

Apple M4 Metal, release, the same 100,000 boxes and asset occluder at 512 × 512.
A deterministic camera shear and translation change each frame. After four
warmups, 15 samples per mode measure CPU encoding through GPU completion.

| Mode | Median (ms) | Min–max (ms) |
| --- | ---: | ---: |
| Direct draw | 8.911 | 6.353–13.983 |
| GPU frustum | 13.067 | 8.013–18.318 |
| GPU frustum + Hi-Z | 10.668 | 6.788–13.210 |

These historical measurements used eager construction. The camera changed
on every measured frame, so the eager path rebuilt the pyramid each time. The ranges overlap and direct draw has the lowest median in this run.

```sh
cargo test --release -p threex-renderer hardware_hiz_100k_dynamic_comparison -- --ignored --nocapture
```

### Deferred depth construction

🟢 [Done] Continuous camera or page changes skip pyramid construction and
depth stores. The first changed frame uses the existing draw path. Metal
readback tests verify the first frame has no usable pyramid, the second
stable frame seeds it, and page arrival, eviction and camera movement
keep newly exposed pixels visible.

日本語：入力が2フレーム連続で一致した時点で深度ピラミッドを構築する。
简体中文：连续两帧输入一致时才构建深度金字塔。

The 100k moving-view benchmark compares the previous eager policy with
the deferred policy in the same binary. Both policies use identical
camera matrices, warmup and 15 measured frames per run. The benchmark
asserts construction on all measured eager frames and zero deferred
builds. Apple M4 Metal results include CPU encoding and GPU completion.

| Run | Eager median (ms) | Deferred median (ms) |
| --- | ---: | ---: |
| 1 | 12.807 | 13.488 |
| 2 | 11.126 | 9.961 |
| 3 | 11.805 | 11.479 |
| 4 | 15.482 | 10.473 |
| Median across runs | 12.306 | 10.976 |

Three runs improved and one regressed. The measurements show frame-time
variability despite elimination of the pyramid work in every moving frame.

### GPU timestamp measurements

🟢 [Done] Enable profiling with `set_gpu_timing(true)` and poll
`take_gpu_timing()` from Rust. Devices need `GPU_TIMING_FEATURES`.
Native surfaces request the feature when available. The sampler records
pass start and end timestamps and sums elapsed intervals by stage.
Culling includes primitive, cluster LOD and asset Hi-Z compute passes.
Draw time covers the opaque render pass. Hi-Z construction sums seed and
mip reduction passes. Instance uploads, gather and readback are outside
these measurements.

One sample can be pending at a time. After the frame completion callback,
polling submits the query resolve and begins asynchronous readback. Frames
can continue without waiting. Frames with more than 256 measured passes or
invalid timestamps produce no sample.

日本語：GPUパスの開始と終了を記録し、カリング・描画・深度構築別に合算する。
简体中文：记录GPU通道的起止时间，分别汇总剔除、绘制和深度金字塔构建时间。

Apple M4 Metal, release, 512 × 512, 100,000 boxes and one asset occluder.
Values are per-stage medians over 15 frames after four warmups, in ms.
The fixed deferred run seeded on its second warmup frame (0.246 ms).
Stage sums are pass durations. GPU passes can overlap or have gaps.

| View and mode | Culling | Drawing | Hi-Z build |
| --- | ---: | ---: | ---: |
| Fixed, direct | 0 | 6.530 | 0 |
| Fixed, frustum | 0.405 | 8.090 | 0 |
| Fixed, frustum + Hi-Z | 0.866 | 0.204 | 0 |
| Dynamic, direct | 0 | 9.476 | 0 |
| Dynamic, frustum | 0.274 | 11.763 | 0 |
| Dynamic, eager Hi-Z baseline | 0.423 | 12.676 | 0.275 |
| Dynamic, deferred Hi-Z | 0.368 | 11.351 | 0 |

```sh
cargo test --release -p threex-renderer hardware_timestamp_100k_fixed_and_dynamic -- --ignored --nocapture
```
