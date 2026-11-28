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

The renderer-owned layer draws opaque, world-space UV meshes. It derives texture demand from projected bounds and UV span, reserves the coarsest pages first, and spends the remaining shared residency and per-frame request bytes in screen-demand order. The host drains requests after each render, reads pages off the render thread, completes requests on the renderer thread and schedules redraw. The native worker implements that host contract for persisted materials.

渲染器拥有不透明的世界坐标 UV 网格。系统根据投影范围和 UV 跨度确定纹理需求，先保留最粗层，再按屏幕需求分配共享驻留容量及每帧请求字节。调用方在渲染后提取请求，在后台读取页面，再把结果交回渲染线程并触发重绘。持久化材质由原生 worker 实现上述加载及重绘流程。

```sh
cargo test --offline -p threex-storage hardware_scene_streams_textured_uv_meshes_under_shared_budget -- --ignored --nocapture
```

## Document保存とネイティブ読み込み / Persistence / 持久化

UV付きメッシュを持つDocumentはcheckpoint v8で保存する。v8はv7のasset参照表の後に、テクスチャの識別子・寸法・ページオフセット・SHA-256・粗いmip、およびメッシュのマテリアル番号・頂点座標・UV・三角形インデックスを持つ。既存のv1〜v7は読み込み可能で、マテリアルを持たないDocumentはv7で保存する。journalは既存のフレーム構造を使い、checkpointと後続取引から復旧する。

Rustのインポート側は `DocumentStore::texture_path(source)` に、不変の詳細ページファイルを配置してから、`Document::set_textures` で設定したDocumentを保存する。同じ識別子のファイルを使う保存世代がある間は詳細ファイルを保持する。粗いmipはcheckpointに含まれ、詳細ファイルが破損または欠落しても初回描画に使える。ネイティブworkerは描画後の要求を別スレッドで処理し、1バッチ4 MiB、同時に最大3バッチの読み込み結果を扱う。結果はDocument・surface世代・要求トークンで照合し、既存の対象ウインドウ向け無効化通知で再描画を要求する。

Checkpoint v8 stores the texture catalog, coarse RGBA8 data, material assignments, positions, UVs, and triangle indices. Detail pages are immutable document-local sidecars resolved through `DocumentStore::texture_path`. The Rust importer installs the scene before starting the worker. A bounded native loading thread delivers results back to the worker, and its completion invalidates the corresponding surface. Runtime edits and undo/redo use the journal workflow below.

Checkpoint v8 保存纹理目录、粗层 RGBA8 数据、材质索引、顶点坐标、UV 和三角形索引。详细页保存在文档目录中的不可变文件，由 `DocumentStore::texture_path` 定位。Rust 导入器在启动工作线程前保存场景。工作线程异步读取详细页，返回后通知对应窗口重绘。在线材质编辑及撤销和重做使用下文的日志流程。

Metalのオフスクリーンテストでは、保存、workerの起動・終了・再起動、結果通知による再描画を通してピクセルを比較する。

```sh
cargo test --offline -p threex-storage hardware_native_worker_restores_textures_and_wakes_redraw -- --ignored --nocapture
```

## 編集トランザクション / Edit transactions / 编辑事务

全体インポートでは、Rust側は詳細ページを従来の不変sidecarとして配置し、`texture_scene_command` でUV付きシーンの置換コマンドを作り、既存の `ProtocolAction::Commit` に渡す。空の `TextureScene` は削除に使える。コマンドは専用のタグを持ち、1回のCommitでマテリアル・メッシュをまとめて置換する。既定のコマンド上限は256 KiB。詳細mip本体はコマンドに含めない。元の設定はundo履歴に保持されるため、undo/redoで参照し得るsidecarも保持する。

journalの識別子は `THREEXJ9`。旧journalは読めるが、書き込みを始める前に新形式へ原子的に移行する。checkpointはマテリアルを現在含まなくても、テクスチャ取引の履歴・再送記録を持つ場合はv8を使用する。

The importer publishes immutable detail sidecars and submits the validated material/UV replacement through the existing request/session protocol. Undo and redo restore the corresponding complete material/UV state. Journal v9 keeps the existing transaction framing and protects older readers from treating a new edit as a damaged tail. The standard 256 KiB command limit applies.

导入时先准备不可变的详细页文件，再通过现有请求和会话协议提交材质及 UV 替换。撤销和重做恢复对应的材质和 UV 状态。日志 v9 保留现有事务帧结构，避免旧读者把新编辑误判为尾部损坏。仍适用默认 256 KiB 命令上限。

```sh
cargo test --offline -p threex-storage texture_import_survives_process_exit_before_save_and_replay
```

## 部分編集 / Partial edits / 局部编辑

通常の編集には `TextureEdit::command()` を使い、`ProtocolAction::Commit` に渡す。マテリアルとメッシュはそれぞれ追加・置換・削除できる。対象は要求の期待リビジョンにおけるインデックスで指定する。参照中のマテリアルを削除する場合は、先にメッシュの参照を外す。マテリアルの追加・削除によって番号がずれる場合はメッシュ参照を更新する。Undo／Redoは対象データだけを履歴に保存・復元する。

上限256 KiBは各コマンドに適用する。大きなシーンでも小さな対象を編集でき、変更していない頂点、インデックス、テクスチャデータはCPU側で共有する。従来の全体置換も読み込み・再生できる。部分編集の履歴・再送記録があるcheckpointはv9を使用する。ネイティブ描画でのGPUリソース再利用は下記を参照。

Use `TextureEdit::command()` to insert, replace, or remove one material or mesh by its index at the expected revision. A referenced material can be removed after its mesh references are cleared. History and the journal carry the individual edit, and unchanged CPU payloads remain shared. Version 9 checkpoints can carry partial-edit history and receipts. The command cap still applies to each individual edit.

通过 `TextureEdit::command()` 按预期修订版本中的索引插入、替换或删除单个材质或网格。删除材质前须移除网格引用。日志和历史记录保存单项编辑，未变更的 CPU 数据继续共享。Checkpoint v9 支持局部编辑历史和请求回执，每条命令仍受大小限制。

```sh
cargo test --offline -p threex-storage partial_texture_edits_recover_large_scene_and_replay_once
```

## 部分編集後のGPU再利用 / GPU reuse / GPU 资源复用

同一の不変マテリアルを保持する部分編集では、常駐mip・バインド・進行中の要求を再利用する。マテリアルの番号が変わっても、同じ頂点・インデックスデータを共有するメッシュはGPUバッファを再利用し、マテリアルへの参照だけ更新する。削除・差し替え済みのテクスチャに届いた結果は破棄する。共有予算や視点が変われば通常のmip退避・選択が適用される。

Partial edits preserve resident mip pages and pending requests for unchanged material allocations, even if their Document indices move. Meshes with shared vertex and index data retain their GPU buffers when rebound to another material. Replaced sources reject stale completions. Normal mip selection and budget eviction still apply.

局部编辑后，未更改的材质即使索引变化，也会保留已驻留的 mip 和进行中的请求。顶点和索引数据相同的网格可复用 GPU 缓冲区，只更新材质绑定。已替换的纹理拒绝过时结果，仍按视图和预算选择或逐出 mip。

```sh
cargo test --offline -p threex-renderer hardware_partial_texture_edit_preserves_gpu_resources_and_fallback -- --ignored --nocapture
```

## GPU時間による品質制御 / Adaptive quality / 自适应质量

ネイティブではtimestamp対応デバイスで、カリング・描画・Hi-Z構築のGPU時間合計に16.67 msの目標を設定する。直近5サンプルの中央値が目標の110%を5回連続で超えると1段下げ、80%を8回連続で下回ると1段戻す。切り替え後は4サンプルの猶予を設け、ネイティブウインドウではさらに400 msの最短変更間隔を適用する。LODの許容画面誤差は元の設定の1〜3.375倍、mip読み込み上限は元の設定の1〜1/8。粗いmipとgeometryの親LOD／proxyは既存の描画経路で維持する。コントローラは描画時に結果を非同期に取り込み、アイドル時の追加描画を要求しない。

On supported devices the native renderer uses a 16.67 ms GPU-work target and four quality steps. It takes the median of the last five samples, requires sustained overload or headroom, and applies a cooldown after each change. Native windows also enforce a 400 ms minimum interval. Each step adjusts the screen-space LOD error and per-frame mip read allowance. Timestamp-unavailable devices retain their base policies. Presentation latency and CPU/I/O time are outside this measurement.

支持 GPU 时间戳的原生渲染器以 16.67 ms 为目标，采用四档质量。控制器使用最近五个样本的中位数，在持续超负荷或有余量时才切换，并在切换后等待四个样本，原生窗口的两次变更间至少间隔 400 ms。各档调整屏幕空间 LOD 误差与每帧 mip 读取预算，继续保留粗层回退。不支持时间戳时沿用基础设置。

```sh
cargo test --offline -p threex-renderer hardware_adaptive_quality_responds_to_sustained_gpu_load -- --ignored --nocapture
```

### 描画解像度とgeometry先読み / Render scale and prefetch / 渲染分辨率与预取

同じ4段階で内部解像度をウインドウの100%、87.5%、75%、50%に切り替える。カリング・LOD・mip選択・深度ピラミッドは内部寸法を使用し、縮小時は最終色をウインドウ寸法へバイリニア補間する。補間パスの時間は描画時間に含む。対応フォーマットではGPUの線形サンプラーを使い、非対応フォーマットではシェーダー内で補間する。

geometryの詳細先読みは段階に合わせて要求数・訪問数・バイト枠を1、1/2、1/4、1/8倍にする。共有バッチではルート要求を元の予算で受け付け、詳細計画の時点で現在の段階を反映する。親LODを置き換えるための子ページは引き続きグループ単位で要求する。すでに計画した要求と常駐ページは通常の配送・退避規則に従う。

The same quality steps choose internal resolutions of 100%, 87.5%, 75%, or 50%, with bilinear presentation at the original output size. The upscale pass is included in GPU drawing time. Optional geometry prefetch scales requests, traversal visits, and bytes while retaining the original shared allowance for root bootstrap. Detail planning keeps sibling groups intact.

同一质量档位将内部渲染分辨率设为 100%、87.5%、75% 或 50%，再使用双线性插值输出至原尺寸。GPU 绘制时间包含放大阶段。几何预取限制请求数、访问数及字节数，根页面继续使用原始预算，子节点仍按组请求。

```sh
cargo test --offline -p threex-renderer hardware_adaptive_quality_responds_to_sustained_gpu_load -- --ignored --nocapture
cargo test --offline -p threex-storage adaptive_prefetch_preserves_roots_and_resumes_detail
```

### 独立ウインドウ計測 / Native window comparison / 原生窗口对比

計測用アプリは独立したTauri `WebviewWindow`を2つ使う。両方で同じMetal描画負荷を用い、LOD・mip・先読みを同じ最低段階に揃えて内部解像度だけを比較する。各試行は2秒のウォームアップ後に4秒間計測し、無効→有効→有効→無効の順で片方ずつ描画する。GPU timestampは補間パスを含むGPU作業時間を計測する。GPU利用率や表示待ち時間は計測範囲外。

続いて有効側で60秒間、5秒ごとの高負荷と軽負荷を交互に試し、8フレームごとに短い逆方向の負荷を加える。目標時間は軽負荷・高負荷の実測中央値から設定する。両ウインドウの描画中に、詳細geometryの失敗後もルートが常駐して三角形が提出され、粗いmipがバインドされることを確認する。

The native comparison uses two independent Tauri windows and changes only render scale in the fixed-tier trials. The 60-second stress run uses a calibrated target and alternating sustained load with short pulses. GPU time includes the upscale pass. Fallback validation checks the root mesh submission and the mip bound for the frame.

测试使用两个独立的 Tauri 窗口，在固定质量档仅切换渲染分辨率。60 秒负载测试使用实测目标时间，交替施加持续负载与短脉冲。GPU 时间包含放大阶段，并检查根几何体提交及粗层 mip 的绑定。

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke --example window_adaptive_quality
```

Apple M4 / Metal、各ウインドウの出力880×620。各条件2試行の範囲。

| 動的解像度 / Dynamic resolution | 内部解像度 / Internal size | GPU時間の中央値 / Median | p95 |
| --- | ---: | ---: | ---: |
| 無効 / Off | 880×620 | 0.254–0.255 ms | 0.261–0.263 ms |
| 有効 / On | 440×310 | 0.200–0.205 ms | 0.225 ms |

この固定負荷ではGPU時間の中央値が約19〜22%短縮された。設定した最低画質段階における2試行の比較であり、解像度調整による効果はシーンの負荷内訳に依存する。

60.0秒の負荷変動試験では6,541フレーム、12区間、品質変更46回。最短変更間隔は467.2 ms、計測用のGPU時間目標は0.189 msだった。高負荷で段階を下げ、軽負荷で回復した。いくつかの区間では追加の段階変更が残った。ルートLODの描画提出と粗いmipのバインドを確認した。試験時間は `THREEX_STRESS_SECONDS` で延長できる。
