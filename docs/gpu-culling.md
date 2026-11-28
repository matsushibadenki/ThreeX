# GPU frustum culling and indirect draw

🟢 [Done] Rust hosts can enable primitive frustum culling with
`Renderer::set_gpu_culling(true)` or `WgpuSurface::set_gpu_culling(true)`.
The native surface requests `INDIRECT_FIRST_INSTANCE` when the adapter
advertises it. Culling is opt-in while GPU timing comparisons are pending.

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

🟠 [Next] Conservative Hi-Z occlusion.
⭕️ [Pending] GPU timing and 100k-instance comparison.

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
