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
renderer or native surface. The first frame of a given scene stamp, camera
bit pattern and viewport renders normally and seeds a maximum-depth pyramid.
A later frame can reuse it only with the same inputs. Custom mesh budget
changes invalidate it as well. With assets present, the renderer compares
the ordered asset draw list after LOD selection and shared draw admission.
The key contains each asset reference, instance range and selected page
handle or proxy marker. A page arrival or eviction that changes the cut
forces a fresh seed frame. Asset layout and page pool replacement also
invalidate the pyramid. Hi-Z tests primitive instances against depth that
includes asset occluders. Asset draw admission continues to use the existing
LOD and coverage rules. A frame with more than 4096 asset draw keys uses the
existing frustum or direct path. The padded base is limited to 8 Mi texels.
Unsupported configurations retain the existing frustum or direct draw path.

The shader expands projected bounds conservatively and compares the nearest
possible object depth with the maximum covered pyramid depth. Near-plane
crossings and uncertain bounds retain their instances. Padded depth texels
use far depth. The pyramid is generated and consumed on GPU.

日本語：scene・カメラ・viewport・アセットの最終描画リストが一致するときに深度を再利用する。
全対象領域が手前の深度で覆われる場合にのみ省略する。
简体中文：仅在场景、相机、视口及资源绘制列表一致时复用深度。只剔除完全被遮挡的基础几何实例。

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

```sh
cargo test --release -p threex-renderer hardware_hiz_100k_comparison -- --ignored --nocapture
```
