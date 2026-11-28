# Texture mip streaming

## 日本語

RGBA8 mipを個別ページとして読み込み、最も粗いmipを先にGPUへ格納する。呼び出し側はページごとのオフセットとSHA-256を持つ `MipLayout` を構築し、共有の読み込み残予算を渡して `read_mip` を呼び、検証済みのページを `TextureMips::upload` に渡す。`TextureMips::select` は要求レベルと同じか、それより粗い常駐mipのうち最も細かいビューを返す。最も粗いmipの格納後は、詳細ページの予算超過・チェックサム不一致・退避時も、利用可能な粗いmipを描画できる。

## English

The caller supplies an RGBA8 mip layout with page offsets and SHA-256 hashes, then loads and uploads the coarsest page first. Reads charge the caller's remaining byte allowance. GPU residency is capped per texture. The coarsest level stays pinned, and selection returns the finest resident level at or coarser than the requested level. The scene layer described below shares the read and residency budgets across materials.

## 简体中文

调用方提供包含页面偏移和 SHA-256 校验值的 RGBA8 mip 布局，并优先读取和上传最粗层。读取扣减调用方的剩余字节预算，GPU 驻留预算按纹理限制。最粗层常驻；详细页超出预算、校验失败或被逐出时，可继续选用已驻留的较粗层。下文的场景层在多种材质之间共享读取和驻留预算。

## Metal 計測 / Measurements / 测量结果

2048×2048 RGBA8, 7 mip levels, coarsest 32×32. Release build, 4 warmups and 30 samples per mode, alternating order. Time includes file reads, checksum validation, wgpu uploads and GPU completion.

| Initial load / 初回読み込み / 首次加载 | Logical GPU texel bytes | Median | p95 |
| --- | ---: | ---: | ---: |
| Eager, all 7 levels | 22,368,256 | 86.686 ms | 135.876 ms |
| Streaming, coarsest level | 4,096 | 1.373 ms | 1.599 ms |

The eager baseline uses the same reader and uploader with all seven levels. Byte counts are logical texel sizes. Driver padding and allocations awaiting GPU retirement are outside these counters. The timings measure initial residency with different initial detail levels.

```sh
cargo test --offline -p threex-storage hardware_mips_keep_coarse_pixels_after_budget_and_corruption -- --ignored --nocapture
cargo test --offline --release -p threex-storage hardware_mip_eager_vs_coarse_read_comparison -- --ignored --nocapture
```

## シーン描画 / Scene rendering / 场景渲染

`Renderer::textured_scene` に検証済みの粗いmipとカタログを登録し、`add_mesh` にワールド座標・頂点UV・三角形インデックスを渡す。複数メッシュが同じマテリアルを共有できる。通常の `Renderer::render` が同じ色・深度パスで両方のメッシュを描画する。投影した境界の画面サイズとUV範囲から要求レベルを決め、粗いmipの容量を確保した上で、高い画面需要から詳細容量を割り当てる。

描画後に `take_requests` を呼び、マテリアルIDから解決したファイルとレイアウトで `read_mip` を実行する。レンダースレッドに戻して `complete` を呼び、成功後に再描画する。ファイルI/Oと再描画通知は呼び出し側が担当する。チェックサム不一致のページは再登録まで要求しない。共有常駐予算は論理テクセル容量で計算する。既存Hi-Zの履歴キーにUV付きメッシュを含めるまでは、UV付きメッシュを描くフレームでHi-Zを無効にする。

The renderer-owned layer draws opaque, world-space UV meshes. It derives texture demand from projected bounds and UV span, reserves the coarsest pages first, and spends the remaining shared residency and per-frame request bytes in screen-demand order. The host drains requests after each render, reads pages off the render thread, completes requests on the renderer thread and schedules redraw. Document serialization and native loader wiring remain roadmap work.

渲染器拥有不透明的世界坐标 UV 网格。系统根据投影范围和 UV 跨度确定纹理需求，先保留最粗层，再按屏幕需求分配共享驻留容量及每帧请求字节。调用方在渲染后提取请求，在后台读取页面，再把结果交回渲染线程并触发重绘。Document 持久化和原生加载器接线仍在路线图中。

```sh
cargo test --offline -p threex-storage hardware_scene_streams_textured_uv_meshes_under_shared_budget -- --ignored --nocapture
```
