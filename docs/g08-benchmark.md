# G08 shared geometry benchmark

G08-Bの最初の計測では、単一のBox geometryを共有する100／1,000／10,000／100,000インスタンスを使う。640×480のオフスクリーンターゲットに、固定視点・周期的に水平移動する視点・固定視点で1インスタンスを毎フレーム編集する場合を描画する。

```sh
cargo build --offline --release -p threex-renderer --example g08_shared_geometry
for trial in 1 2 3; do
  target/release/examples/g08_shared_geometry 128 > "g08-${trial}.csv" 2> "g08-${trial}.log" || break
done
```

CSVは生成したシーンコマンドのSHA-256、初回とウォームアップ後の各フレーム、CPU編集・描画コマンド発行時間、GPUカリング・Hi-Z構築・描画時間を保存する。ログはアダプター、解像度、ビルド種別と、最初の17フレームを除いた中央値、p95、p99、最大値を出力する。初回フレームはシーン構築後の最初の描画であり、OSやSSDのキャッシュは制御しない。サンプルをフレームに対応づけるため、発行後にGPUの完了とタイムスタンプの読み戻しを待つ。CPU発行時間からはこの待機を除く。GPUの段階別時間はフレーム全体の時間や画面表示のフレームレートとは別の指標になる。

実機の比較では、マシンのモデル・メモリ容量・OS、電源・低電力設定、コミットと作業ツリーの状態も記録する。ディスクI/O、長時間負荷とG08-D以降は今後の計測対象。

## 初回ベースライン

Apple M4／Metal、Mac16,13、統合メモリ32 GiB、macOS 27.2.1 (26B131)、AC電源、640×480、release。低電力モードは記録できなかった。作業ツリーの合成インメモリfixtureで3回実行し、各条件のウォームアップ後384フレームを集計した。

| 10万インスタンス | CPU発行 中央値 (ms) | GPU描画 中央値 (ms) | p95 | p99 | 最大 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 固定 | 0.414 | 3.937 | 4.544 | 5.295 | 5.349 |
| 移動 | 0.411 | 3.912 | 4.578 | 5.837 | 6.172 |
| 固定・局所編集 | 0.434 | 3.946 | 4.604 | 6.035 | 6.305 |

10万インスタンスのウォームアップ後にHi-Z構築時間は記録されなかった。描画パイプラインとgather readbackの既存テストは同じMetal環境で通過した。

## 実行時カウンター

共有Boxの3条件に、BoxとPlaneを交互に配置し、全インスタンスの位置を毎フレーム更新する条件を追加した。CSVには主描画パスの直接・間接描画コマンド、インスタンス転送の件数とバイト数、bankへのコピー命令、gather dispatch、GPU索引のアップロードと再利用の回数を記録する。間接描画コマンドにはカリング結果が0件のものも含まれる。

Apple M4／Metal、release、10万インスタンスの実測では、ウォームアップ後の固定・移動視点でインスタンス転送0バイト、局所編集で80バイト、混在全更新で8,000,000バイトだった。混在全更新では初回にGPU索引を2件アップロードし、以降はフレームごとに2件再利用した。ウォームアップ後の間接描画コマンドは共有Boxで1,563件、混在配置で1,564件だった。

## English

Run the release benchmark three times with the same hardware and power settings. Each run measures a fixed view, a moving view, and a fixed view with one instance edited per frame at four scene sizes. An additional alternating Box/Plane case changes all transforms every frame and records GPU gather index reuse. Keep the per-frame CSV and percentile log. GPU timestamp readback serializes frames, so stage timings do not establish presentation FPS.

## 简体中文

在相同硬件与电源设置下运行三次 release 基准。四种实例规模分别测试固定视角、移动视角和每帧编辑一个实例的固定视角。另设 Box 与 Plane 交替排列的场景，每帧修改所有实例并记录 GPU gather 索引复用。保留逐帧 CSV 与分位数日志。GPU 时间戳读取使帧串行执行，因此阶段耗时不能直接换算为实际显示帧率。


## G08-C 固有geometryのページ予算 / Unique geometry page budget / 独有几何页预算

```sh
cargo test --offline -p threex-renderer --lib hardware_unique_geometry_stays_within_streaming_budget -- --ignored --nocapture
```

親の三角形を隙間なく分割する階層を生成する。各ページは256三角形を持ち、全31ページのハッシュが異なることを確認する。テストはストリーミング計画器とRendererのページプールを通す。常駐予算が埋まって拒否されたページは、転送用のペイロード生成・デコードに進まない。

| 指標 | Apple M4 / Metalでの結果 | 上限 |
| --- | ---: | ---: |
| 全ページのgeometry | 380,928 B | 常駐予算の15.5倍 |
| 計画した詳細要求 | 6件、73,728 B | 6件、73,728 B |
| 同時保留 | 1ページ | 親が常駐中は1ページ |
| GPU geometry常駐のピーク | 24,576 B | 2ページ、24,576 B |
| geometry転送 | 合計24,576 B | 1回12,288 B、試験全体24,576 B |

転送量はアップロードした頂点・インデックスデータと実GPUバッファのサイズを照合した。保留として数えるのはRendererが受理した未完了ページ。詳細の兄弟ページが入らない状態で、受理済みの子が保留中でも常駐後でも、64×64の出力を読み戻すと親LOD単独の描画と全ピクセルが一致した。この試験はRendererのページプールを対象とする。ネイティブのディスクI/Oキューは次節で計測する。

The Metal test uses 31 unique geometry pages and a two-page renderer pool. It verifies request planning, renderer pending depth, vertex/index upload bytes, and exact pixel equality with the parent LOD when one child cannot be admitted.

Metal 测试使用 31 个独有几何页和仅容纳两页的渲染器页池，验证请求规划、渲染器待处理页数、顶点与索引上传字节，并通过像素回读确认缺少一个子页时仍显示父级 LOD。


## G08-C ネイティブI/Oキュー / Native disk queue / 原生磁盘队列

```sh
cargo test --offline -p threex-storage --lib hardware_disk_queue_preserves_parent_lod -- --ignored --nocapture
```

31ページの固有geometryを一時ファイルに保存し、製品と同じネイティブローダー、2本のI/Oスレッド、ディスクソースを使って読み込む。試験側はworkerと同じ8件の受付枠で要求を投入し、両スレッドをI/O開始前に一時停止して待機深度を観測する。ファイルのメタデータ読込はルートで1回だけ行い、詳細要求に検証済みメタデータを渡す。

| 指標 | Apple M4 / Metalでの結果 | 試験上限 |
| --- | ---: | ---: |
| 待機＋実行中 | 6＋2件 | 計8件 |
| geometryのファイル読み込み | 110,592 B | 9ページ、110,592 B |
| メタデータのファイル読み込み | 2,800 B | 1回、2,800 B |
| GPUへの頂点・インデックス転送 | 24,576 B | 2ページ、24,576 B |
| GPU geometry常駐ピーク | 24,576 B | 2ページ、24,576 B |

詳細8件のうち1件をGPUにアップロードし、残る7件はRendererの容量超過で拒否された。64×64のGPU読み戻しが、親LODのみの描画と全ピクセルで一致した。ファイル読み込みはアプリの読み込みバイト数で、OSキャッシュや物理SSD転送は計測対象外。GPU転送は頂点・インデックスのアップロード量で、ドライバー内部の転送や割り当てを含まない。この試験ではテスト側がネイティブI/Oキューへの投入とRendererへの受け渡しを行う。

The native loader read 9 geometry pages and one manifest. The test measured six waiting tasks plus two active readers, and compared the Metal output pixel for pixel after the renderer denied seven detail pages.

原生加载器读取了 9 个几何页及一份清单。测试观测到 6 个排队任务和 2 个运行中的读取任务，并确认渲染器拒绝 7 个细节页后，Metal 输出仍与父级 LOD 的图像逐像素一致。

## G08-D カメラ経路とキャッシュ / Camera path and cache / 相机路径与缓存

```sh
cargo test --offline --release -p threex-storage --lib hardware_ssd_camera_cold_warm -- --ignored --nocapture
```

既存の階層生成器で、127／1,023／4,095ページの再現可能なrawアセットをローカルの一時領域に生成する。全ページのpayloadハッシュが互いに異なることを検証し、ファイル長とmanifestハッシュを出力する。64×64のMetalオフスクリーンターゲットで、中央から左右をパン・ズームして中央に戻る9姿勢を固定順で実行する。各姿勢は最大32要求・64訪問・384 KiB、GPUページプールは12ページ・144 KiB。容量を超えるページはI/O完了後にGPU転送から除外し、各姿勢で描画が残ることをピクセル読み戻しで確認する。

各規模を3試行する。毎試行のコールド走行は新規Rendererと空のgeometryページプールから開始する。ウォーム走行は直後に同じRendererと検証済みmanifestで、同一の要求列を再生する。走行内の再利用もヒット率に含める。キャッシュヒットは要求時にGPU常駐済みのページの割合。I/Oレイテンシはミス1件をネイティブローダーへ投入してから検証・デコード済みの応答を受け取るまでの時間で、直列投入時のp50・p95・p99・最大を出力する。

初回表示は最初のルート要求またはヒット確認から、最初の非背景フレームのGPU読み戻しまで。ファイル生成・GPU初期化は計測外。コールド／ウォームはアプリのキャッシュ条件を表す。生成直後のOSファイルキャッシュは制御していないため、物理SSDのコールド読み込みや画面への表示遅延は未計測。キューへの投入は試験側が行い、退避・再入場を繰り返す場合のthrashingは別途測定する。

Apple M4／Metal、32 GiB、macOS 27.2.1、releaseの結果。初回表示は3試行の中央値、I/Oは各試行で求めたp50／p95の中央値。コールド→ウォームの順で示す。

| ページ数 | ファイルサイズ | 初回表示 (ms) | I/O p50 (ms) | I/O p95 (ms) | GPUページヒット率 |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 127 | 1.50 MiB | 1.917 → 1.503 | 0.115 → 0.120 | 0.190 → 0.222 | 27.34% → 31.49% |
| 1,023 | 12.07 MiB | 2.117 → 1.554 | 0.120 → 0.115 | 0.185 → 0.185 | 27.34% → 31.49% |
| 4,095 | 48.33 MiB | 2.867 → 1.364 | 0.082 → 0.080 | 0.113 → 0.134 | 27.34% → 31.49% |

全規模で289要求のうちヒットが79件から91件に増え、ネイティブI/Oは210件から198件に減った。4,095ページのコールド初回表示は1試行で45.268 msに達した。試行ごとのI/Oのp99・最大値とアセットの識別ハッシュをCSVに記録した。[試行別CSV](benchmarks/g08-d-camera-cache.csv)

The benchmark replays nine fixed poses on three on-disk datasets, with three paired runs per size. Cold starts with an empty renderer page pool. Warm retains the pages and manifest from the cold pass. Reported I/O includes the native queue and page validation. OS file caching is uncontrolled.

该基准对三种磁盘数据集重放九个固定相机姿态，每种规模执行三次冷暖配对测试。冷启动清空渲染器页池，暖启动保留前一轮的页与清单。I/O 延迟包含原生队列和页面校验，操作系统文件缓存未受控制。

### 詳細ページ退避 / Detail-page eviction / 细节页淘汰

同じコマンドで、通常のウォーム走行に続けて `warm_evict` を実行する。3・6・9番目の姿勢の要求前にRendererの詳細ページを退避し、GPUにルート1ページだけが残ることを確認する。各退避直後に開始姿勢を別途描画し、コールド走行で取得した親LOD画像と全ピクセルを比較してからカメラ経路に戻る。この確認用の描画はI/Oレイテンシと初回表示時間に含めない。

CSVの `evicted_pages` は退避したページ数の累計、`evicted_page_reloads` は退避後の最初のI/Oの件数、`repeat_detail_reads` は同一走行で同じ詳細ページを2回目以降に読んだ件数。容量超過でアップロードできなかったページの繰り返し読み込みも最後の指標に含む。退避の時点は試験側が固定し、OSのファイルキャッシュは制御しない。

Apple M4／Metalのrelease計測では、3規模・各3試行で次の件数を観測した。

| 指標 | 通常のウォーム | 詳細退避あり |
| --- | ---: | ---: |
| GPUページヒット率 | 31.49% | 21.11% |
| ネイティブI/O | 198件 | 228件 |
| geometry読み込み | 2,433,024 B | 2,801,664 B |
| 退避後の最初の再読み込み | 0件 | 33件 |
| 走行内の繰り返し読み込み | 147件 | 166件 |

全27回の退避で親LOD画像が一致した。[退避試験のCSV](benchmarks/g08-d-camera-eviction.csv)

The pressure pass explicitly evicts detail pages before poses 3, 6, and 9. It checks exact parent-LOD pixels and records eviction, reload, and repeated-read counts separately.

压力测试在第 3、6、9 个姿态前主动淘汰细节页，逐像素验证父级 LOD，并分别记录淘汰、重新读取及重复读取次数。

### macOSのファイルキャッシュ設定 / macOS file cache policy / macOS 文件缓存策略

```sh
cargo test --offline --release -p threex-storage --lib hardware_ssd_camera_os_cache_policy -- --ignored --nocapture
```

通常のファイル読み込みと、試験用ファイルの各読み取りハンドルに `F_NOCACHE` を設定する場合を比較する。試験専用のローダースレッドから、製品と同じキュー・ディスクソース・デコーダー・Rendererを通す。ルートと詳細の両方に設定を適用し、設定に失敗した場合は読み込みエラーとして試験を失敗させる。[Appleのfcntlマニュアル](https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man2/fcntl.2.html)

各条件で同じデータを一時ファイルに生成し、通常設定、`F_NOCACHE` の順で実行する。両条件でGPU側はコールド・ウォーム・詳細退避の3走行。OSの全体キャッシュは消去せず、SSDコントローラのキャッシュや物理I/O回数は計測しない。`F_NOCACHE` の結果は、このファイルアクセス設定でのアプリ側I/O時間として扱う。

Apple M4／Metalのrelease計測は各組み合わせ3試行。下表はGPUウォーム走行のI/O分位数について、3試行の中央値を通常 → `F_NOCACHE` の順で示す。

| ページ数 | I/O p50 (ms) | I/O p95 (ms) |
| ---: | ---: | ---: |
| 127 | 0.0906 → 0.0944 | 0.1007 → 0.1038 |
| 1,023 | 0.0909 → 0.0895 | 0.1103 → 0.0926 |
| 4,095 | 0.0923 → 0.0942 | 0.1002 → 0.1109 |

ファイルキャッシュ設定の違いでI/Oレイテンシが一貫して増減する傾向は得られなかった。同じ規模・GPUキャッシュ条件の組では、アセットのハッシュ、読み込み件数とバイト数、GPUヒット数、退避後の再読み込み件数が一致した。全54走行の分位数と初回表示時間を保存した。[試行別CSV](benchmarks/g08-d-os-cache.csv)

The comparison sets `F_NOCACHE` on every geometry read descriptor in the second run. It measures native loader response time under two macOS cache policies, keeping the same renderer workloads.

第二轮对每个几何文件读取描述符设置 `F_NOCACHE`。两种 macOS 缓存策略使用相同的渲染负载，并比较原生加载器响应延迟。

## G08-E 論理シーンのメタデータ / Logical scene metadata / 逻辑场景元数据

```sh
cargo test --offline --release -p threex-storage --lib hardware_logical_scene_metadata_window -- --ignored --nocapture
```

どちらも論理上3,200億三角形とし、64タイルを用意する。共有ケースは1アセットを各タイルに20,000回反復し、1インスタンスあたり25万三角形と宣言する。固有ケースは各タイルに異なるアセットを1つ割り当て、各50億三角形と宣言する。宣言値は規模のモデルであり、実ファイルは1アセットにつき31ページの合成LOD。固有ケースではルートのgeometryハッシュが64種類あることを確認する。

9姿勢の経路で、現在のタイルのアセット参照だけを固定長ディスクカタログから取得する。共有ケースはルートを使い続け、固有ケースはタイルが変わるたびに前の登録を解放する。各姿勢で1つのルートmeshを代表描画し、64×64のMetal出力を読み戻して背景以外のピクセルを確認する。論理上のインスタンスは展開しない。

計測するメタデータは `AssetManifest::decoded_bytes()` のアセット単位の集計とアプリがファイルから読み込んだバイト数。GPUはページプールの論理常駐量を記録する。このカタログはベンチマーク専用で、製品のインスタンス空間階層、プロセス全体のメモリ、3,200億三角形の実データは評価範囲外。

Apple M4／Metal、release、各1走行。

| 指標 | 共有アセット反復 | 固有アセット |
| --- | ---: | ---: |
| アセットファイル数 | 1 | 64 |
| デコード済みメタデータの全件相当 | 3,984 B | 254,976 B |
| デコード済みメタデータのピーク | 3,984 B | 3,984 B |
| ディスクから読み込んだ階層メタデータ | 2,800 B | 25,200 B |
| ルートgeometry読み込み | 12,288 B | 110,592 B |
| GPUページプール常駐 | 12,288 B | 12,288 B |

両ケースの全姿勢で背景以外のピクセルを確認した。カタログ検索は固定経路のタイル番号を直接参照し、読み込みは試験スレッドで同期実行する。

Both variants declare 320 billion logical triangles. The benchmark loads one selected asset manifest and renders one representative root mesh at a time. The unique variant uses 64 distinct on-disk assets. It measures the benchmark catalog and renderer page pool, with physical geometry tested separately.

两个场景均声明 3,200 亿个逻辑三角形。每次只读取选中的资产清单并绘制一个代表性的根网格。独有场景使用 64 个不同的磁盘资产。本测试衡量基准目录和渲染器页池，实际规模的几何数据另行验证。

### 複数タイルの可視判定とネイティブI/O / Multi-tile visibility and native I/O / 多瓦片可见性与原生 I/O

```sh
cargo test --offline --release -p threex-storage --lib hardware_logical_scene_visible_tiles -- --ignored --nocapture
```

同じ論理シーンの64タイルを製品の `SpatialIndex` に登録する。9姿勢で視錐台に入る最大5タイルを選別し、タイル配置から独立に計算した可視集合と照合する。新たに可視になったアセットはネイティブローダーで並行して読み、範囲外のアセットをRendererから解放する。ロード済みのルートを可視タイルのDocumentインスタンスに割り当て、描画した三角形数とMetalのピクセル読み戻しを確認する。

| 9姿勢の実測 | 共有アセット反復 | 固有アセット |
| --- | ---: | ---: |
| 可視タイルのピーク | 5 | 5 |
| 空間階層の訪問ピーク（上限32） | 25 | 25 |
| 同時I/O投入ピーク（上限8） | 1 | 5 |
| デコード済み階層メタデータのピーク | 3,984 B | 19,920 B |
| 階層メタデータ読み込み | 2,800 B | 98,000 B |
| ルートgeometry読み込み | 12,288 B | 430,080 B |
| GPUページ常駐ピーク | 12,288 B | 61,440 B |

固有64件の全メタデータは254,976 B相当。経路で同時に保持したのは最大5件分だった。試験側がタイルカタログとDocumentを組み立てる。空間階層、キュー、ディスクソースとRendererは製品実装を使う。論理三角形数、ページプールの計上量、物理データ量はそれぞれ異なる指標として扱う。

The benchmark queries the production spatial index and uses the native disk loader and Metal renderer. It verifies up to five visible tiles and records active metadata, reads, and GPU page residency.

基准使用产品的实例空间索引、原生磁盘加载器和 Metal 渲染器，验证最多五个同时可见的瓦片，并记录活跃元数据、读取量和 GPU 页驻留量。

### 30 fpsの処理時間基準 / 30 fps frame budget / 30 fps 帧预算

```sh
cargo test --offline --release -p threex-storage --lib hardware_logical_scene_frame_budget -- --ignored --nocapture
```

同じ9姿勢を各シーンで60周する。1周目はウォームアップとして分位数から除外し、最初の姿勢を別途記録する。2周目以降の531姿勢のp50・p95・p99・最大値と、30 fpsの時間予算（1,000 / 30 ms）を超えた件数を出力する。

64×64、ルートLOD、GPUページプール上限60 KiB。各姿勢の計測は空間階層の問い合わせから、必要に応じたネイティブI/OとGPUページ登録、Metal描画、ピクセル読み戻し、検証までを含む。アセット生成は計測外。各姿勢を直列で完了まで待つため、この値は画面提示のFPSや製品ウインドウの長時間試験と区別する。閾値超過は件数として記録し、テストの合否は描画・リソース・I/Oの検証で判定する。

Apple M4／Metal、releaseでの初回計測。分位数と超過数は各531姿勢から算出した。

| シーン | 最初の姿勢 | p50 | p95 | p99 | 最大 | 33.33 ms超過 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 共有反復 | 7.925 ms | 1.359 ms | 2.615 ms | 3.847 ms | 4.159 ms | 0 / 531 |
| 固有アセット | 1.933 ms | 1.709 ms | 2.287 ms | 15.111 ms | 27.895 ms | 0 / 531 |

固有アセットは60周で1,923件のルート読み込みを処理し、同時I/O投入は最大5件、GPU常駐ピークは60 KiBだった。OSファイルキャッシュは制御していない。

The benchmark reports deadline misses and frame-time percentiles for 531 measured poses per scene. Each sample includes visibility, required I/O, rendering, and blocking GPU readback on an offscreen target.

每个场景记录 531 个姿态的时间分位数及超时次数。每个样本包含可见性判断、必要的 I/O、渲染与离屏 GPU 同步回读。

### 独立ウインドウの画面提示 / On-screen window presentation / 独立窗口画面呈现

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke --example window_g08_presentation -- --unique
cargo run --offline -p threex-tauri-host --features native-gpu-smoke --example window_g08_presentation -- --shared
```

独立したTauri `WebviewWindow` のコンテンツに専用のMetalレイヤーを接続し、製品の `WgpuSurface` からFIFOで直接提示する。計測用レイヤーはdrawable取得時にMetalの提示通知だけを追加する。G08-Eと同じ31ページのジオメトリ、9姿勢、最大5ページ・60 KiBのGPU予算を使う。I/Oスレッドは次の姿勢に必要なルートだけを先読みし、最大5ページを一時保持する。フレーム処理時間は先読み結果の待ち合わせから提示依頼までを計測する。

各シーンは独立に起動し、18フレームのウォームアップ後に180フレームを測定した。正の `presentedTime` を実提示として集計し、全測定フレームの実提示、平均提示間隔とp95が33.33 ms＋0.10 ms以下であることを合格条件とした。[AppleのpresentedTimeリファレンス](https://developer.apple.com/documentation/metal/mtldrawable/presentedtime)

Apple M4、内蔵Liquid Retina、640×480 drawable、debugでの結果。

| シーン | 実提示 | 実提示FPS | 提示間隔 p95 | フレーム処理 p95 |
| --- | ---: | ---: | ---: | ---: |
| 共有アセット | 180 / 180 | 30.00 | 33.339 ms | 0.766 ms |
| 固有アセット | 180 / 180 | 30.00 | 33.338 ms | 1.500 ms |

両ケースの提示間隔は最大33.339 msで、許容差込みの時間予算超過は0件だった。先行試行では提示時刻が0のdrawableが生じ、連続起動の固有シーンでは117 / 180に留まった。結果は独立起動の短時間試験を対象とし、長時間・連続切り替えの安定性は引き続き評価対象とする。

Both independent launches displayed all 180 measured drawables at 30.00 FPS. The monitor measured Metal's actual presentation timestamps. Earlier combined runs intermittently returned zero timestamps.

两种场景分别启动后，测量的180帧均成功呈现，实际帧率为30.00 FPS。测量使用Metal呈现时间戳。此前的连续运行中出现过呈现时间为零的情况。

### 移動・停止の連続試験 / Sustained motion and pauses / 持续移动与暂停

```sh
THREEX_G08_STRESS_SECONDS=1200 cargo run --offline -p threex-tauri-host --features native-gpu-smoke --example window_g08_presentation -- --unique
```

連続試験は9姿勢の経路を90フレーム進め、開始姿勢で60フレーム停止する。経路全体で単一のDocumentを使用し、可視タイルの出入りだけを差分コマンドで適用する。Document履歴は8 KiBに制限する。カメラ停止中はRendererのインスタンス転送量が0であることを検証する。停止中も提示を続けて表示の安定性を観測する。オンデマンド描画のアイドル停止は別の試験で扱う。

180サンプルごとに時間の分位数と提示欠落を出力する。前区間の最後の提示時刻を引き継ぎ、集計境界をまたぐ提示間隔も計測する。提示時刻が0の場合は欠落として数え、表示同期が働かない間も最大30回／秒を目安に試行する。終了時には姿勢変化の有無別の欠落数、ルート読込総数、先読みページとGPU常駐のピークを出力する。

Apple M4のMetal、640×480、固有アセットの18.03秒試験では、ウォームアップ後の移動304フレームと静止219フレームをすべて提示した。3区間の実提示FPSは30.00、最大提示間隔は33.339 ms。停止時のインスタンス転送は0 B、先読みは最大5ページ、GPUページ常駐は最大60 KiBだった。20分の熱・メモリ圧力・品質制御の評価は保留。

連続試験では30 fpsを目標とする適応品質と動的解像度を有効にする。180サンプルごとにmacOSの熱状態、プロセスの物理メモリフットプリント、OSのメモリ圧力の生値、品質プロファイル、実レンダー解像度、geometry先読み要求上限、品質変更の累計を記録する。フットプリントと圧力はOSが値を返した場合に出力する。フットプリントのピークは区間ごとの採取値の最大で、瞬時の最大値は含まれない。

適応品質を有効にした別の18.03秒試験は、熱状態が全採取点で `fair`、物理フットプリントは138.1〜138.2 MiB、メモリ圧力の生値は1だった。品質変更は0回で640×480を維持した。ウォームアップ後の478フレームのうち324フレーム（移動181、静止143）はMetal提示時刻が0で、この試行は30 fpsの合格条件を満たさなかった。欠落中もGPU描画サンプルと固定姿勢の転送0 Bを確認した。

提示の成否が切り替わった時と、状態が継続している間は約1秒ごとに、ウインドウの可視状態、AppKitの遮蔽フラグ、割り当て先ディスプレイのオンライン・スリープ状態を採取する。採取はAppKitスレッドに非同期で依頼し、同時に保留する採取は1件まで。最後に連続提示欠落の最大フレーム数を記録する。

診断追加後の24.03秒試験は、移動384フレーム・静止319フレームをすべて提示した。全区間30.00 fps、最大提示間隔33.339 ms。23回の状態採取ではウインドウは可視、対象ディスプレイはオンラインでスリープしていなかった。過去の提示欠落は再現せず、遮蔽やスリープとの因果関係は未確認。

単一Documentへの変更後、固有アセットの18.02秒試験ではインスタンス転送が89,680 Bだった。同じ測定フレームで可視集合の変化ごとに全可視スロットを送る場合の98,320 Bに対し8.8%減。Document履歴は最大7,680 B、静止時のインスタンス転送は0 B。比較対象の98,320 Bは可視スロット数から計算した値。

この走行では161フレーム連続の提示欠落が再現した。欠落中に採取したウインドウは可視で、対象ディスプレイはオンラインかつスリープしていなかった。提示の安定性は保留。

連続試験では、Metalの提示時刻が15フレーム連続で0になったとき、同じサイズでwgpuサーフェスを再構成する。欠落が続く場合は75フレーム目に1回だけ再試行する。再構成前後でGPUのページ常駐・予約状態が一致することを確認する。再構成後に正の提示時刻が戻っても、欠落は30 fpsの合否と区間集計に残す。

`THREEX_G08_CHECK_RECONFIGURE=1` を連続試験に追加すると、ウォームアップ後の31フレーム目に同じ再構成を1回実行する。実際の提示結果を変更せず、再構成そのものの動作を検証するための設定。

Apple M4の制御試験では、再構成前後で常駐5ページ（60 KiB）を保持し、10.03秒の走行で測定対象283フレームをすべて表示した。最大提示間隔は33.339 ms。別の30.03秒の自然走行では879フレームに提示時刻があり、再構成は発動しなかった。最も遅い区間は29.51 fpsで、長時間の合格条件は未達。自然発生した連続欠落からの復帰効果は未確認。

20分の再試行では、連続モードの通知待ちを500 msで打ち切り、タイムアウトを欠落として集計した。Apple M4、640×480、固有アセットで1,200.04秒を完走。試験前半はWASMビルドなどを並行して実行した。

| 指標 | 結果 |
| --- | ---: |
| 実提示 / 測定フレーム | 28,646 / 31,258 |
| 提示欠落 | 2,612 |
| 最長連続欠落 | 1,488フレーム |
| 通知タイムアウト | 3 |
| 自動再構成 / 提示が戻った欠落区間 | 4 / 2 |
| 区間FPSの中央値 | 29.51 fps（算出できた161 / 174区間） |
| 先読み / GPUページ常駐ピーク | 5ページ / 60 KiB |
| 物理メモリの採取ピーク | 140.11 MiB |

全採取点の熱状態は `fair`。メモリ圧力の生値は1と2、品質変更は0回だった。30 fpsの安定条件は未達。欠落後に提示が戻った区間についても、サーフェス再構成が復帰を引き起こしたかは確認できていない。 [区間別CSV](benchmarks/g08-presentation-20min.csv)

The sustained run alternates between camera motion and a fixed pose. It reuses the Document while stationary, reports presentation misses, and keeps one window of timing samples in memory.

持续测试交替执行相机移动和固定视角。静止时复用 Document，统计呈现缺失，并仅在内存中保留一个窗口的计时样本。
