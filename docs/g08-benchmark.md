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
