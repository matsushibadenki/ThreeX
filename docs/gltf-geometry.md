# 静的glTF／GLBの階層アセット取り込み

`threex_storage::gltf_geometry` は既定のシーン、または先頭のシーンから静的三角形を取り込み、`HierarchyBuilder::try_submit` に渡せる `BuildInput` を返す。GLBは単一の内蔵BINチャンクを使用する。JSON glTFは、呼び出し元が取得・デコードしたバッファを宣言順で入力する。取り込み側がURIを解決する処理はない。

親子変換を適用し、反転を含む変換のときは面の向きを反転する。ファイルとバッファの合計、ノード訪問数、頂点数、三角形数に上限がある。三角形リスト、float32の位置と8／16／32ビットの符号なしインデックスを受け付ける。インデックスを省略した三角形リストも扱う。入力の内容ハッシュは後段の生成キャッシュで使われる。

描画用のマテリアル、テクスチャ、アニメーションは取り込み範囲外。必須拡張、sparseアクセサー、スキン、モーフ、三角形リスト以外のトポロジーはエラーを返す。テストでは負のスケール、不正インデックス、上限超過、バッファ差し替え時のハッシュ変更、および階層アセットの生成・再読込を検証する。 [Khronos glTF 2.0](https://registry.khronos.org/glTF/specs/2.0/glTF-2.0.html)

## English

Import a static triangle scene from embedded GLB or JSON glTF with explicitly supplied buffers. The importer bakes world transforms, handles reflected winding, and returns bounded geometry for the native hierarchy builder. Materials, textures, animation, and compressed mesh extensions remain separate.

## 简体中文

支持从内嵌 GLB 或显式提供缓冲区的 JSON glTF 导入静态三角网格。导入过程应用世界变换并处理镜像绕序，在数据量限制内生成原生层次构建器的输入。材质、纹理、动画与压缩网格扩展另行处理。
# 静的GLBのベースカラーとUV

`import_glb_base_color_command` は埋め込みバッファを持つ不透明GLBから、ベースカラーとUV付き三角形を含むDocumentのテクスチャシーン全体置換コマンドを生成する。既存の編集プロトコルで送信できる。ノード変換を頂点に適用し、鏡映時は三角形の頂点順序を補正する。

色だけのマテリアルは1×1 RGBA8として格納する。テクスチャ付きの場合、呼び出し元のresolverがテクスチャ番号とベースカラー係数から、係数を適用済みのRGBA8 mipマテリアルを返す。詳細mipのサイドカーも呼び出し元が準備する。描画では既存のクランプ・線形サンプラーを使う。

## 埋め込み画像からのmip生成

`import_glb_textures` は埋め込みPNG／JPEGを読み込み、sRGBの色を線形RGBに変換してベースカラー係数を適用する。1×1までの不透明RGBA8 mipを生成し、最粗レベルをDocument編集コマンドに埋め込む。詳細mipは内容ハッシュで命名し、同期済みの一時ファイルからDocumentのディレクトリに公開する。呼び出し元は戻り値を既存のDocument編集プロトコルに渡す。画像の一辺は最大2,048ピクセルで、1回のインポートで生成するmipは最大64 MiB。

English: `import_glb_textures` decodes embedded PNG/JPEG base colors, builds bounded RGBA8 mip chains, and publishes the detail sidecars before returning the Document edit.

简体中文：`import_glb_textures` 解码内嵌的 PNG／JPEG 基础色纹理，在内存预算内生成 RGBA8 mip 链，并在返回文档编辑命令前发布细节 mip 文件。

## JSON glTFの外部画像

`import_gltf_textures` はJSON本文、glTFのバッファ順に並べたデータ、画像のURIをキーとするバイト列を受け取る。URIの解決と読み込みは呼び出し元が担当する。画像のMIME型が省略されている場合はデータの先頭からPNG／JPEGを判別する。バッファビュー内の画像も利用できる。JSON・バッファ・画像は共通の入力サイズ上限で管理し、GLBと同じmip生成とサイドカー公開を経てDocument編集コマンドを返す。

English: Supply buffer bytes in glTF order and image bytes keyed by the original URI. The importer builds the same Document edit and mip sidecars as the GLB path.

简体中文：按 glTF 中的顺序提供缓冲区，并按原始 URI 提供图像字节。导入器使用与 GLB 相同的流程生成文档编辑命令和 mip 文件。

## GLBのアニメーション姿勢の取り込み

`import_glb_animated_geometry` は、埋め込みバッファ付きGLB、クリップ番号、サンプル時刻（秒）を受け取り、その姿勢の三角形を既存の階層ビルダー向けに返す。移動・回転・スケールのSTEP／LINEAR／CUBICSPLINEに対応する。LINEARの回転には最短経路の球面線形補間を使う。CUBICSPLINEではキーフレーム間隔を接線に反映し、回転は成分ごとに補間してから四元数を正規化する。各チャンネルの範囲外では最寄りの端点を使い、サンプルの識別にはクリップ番号と時刻も含める。ノードのTRSとモーフの重みを評価する。サンプル時刻の関節姿勢も頂点に適用できる。

English: `import_glb_animated_geometry` samples STEP, LINEAR, and CUBICSPLINE GLB node transforms at a specified time and emits geometry for the hierarchy builder.

简体中文：`import_glb_animated_geometry` 在指定时刻采样 GLB 节点的 STEP、LINEAR 和 CUBICSPLINE 变换，并生成层级构建器可用的几何数据。

### モーフターゲット

メッシュごとに最大64ターゲットの位置差分を、ノード変換の前に頂点へ適用する。重みはアニメーションのサンプル、ノード、メッシュの順に採用し、指定がなければゼロを使う。埋め込みGLBの重みアニメーションはSTEP／LINEAR／CUBICSPLINEを評価する。FLOATの位置差分と重みアニメーションのアクセサーはsparse形式にも対応する。ベースのバッファビューがない場合はゼロで初期化し、範囲内で厳密に昇順のインデックスに差分値を上書きする。法線・接線のモーフは階層ビルダーの出力対象外。

English: Dense and sparse position morph deltas are baked before node transforms using sampled or default weights.

简体中文：在应用节点变换前，使用采样权重或默认权重计算稠密或稀疏的位置形变。

### スキン

静的glTF／GLBは既定のノード姿勢、GLBの姿勢取り込みは指定時刻の関節姿勢を使う。モーフ適用後の頂点を、関節のワールド行列と逆バインド行列で変換し、重み付きで合成する。逆バインド行列の省略時は単位行列を使う。スキンごとに最大256関節、頂点ごとに `JOINTS_n` と `WEIGHTS_n` を0から連番で最大8組読み込み、最大32関節の影響を合成する。全セットの重みをまとめて正規化し、同一頂点で非ゼロの重みを持つ関節の重複を拒否する。

English: CPU import bakes joint transforms into vertex positions with up to 32 influences per vertex across eight paired sets.

简体中文：CPU 导入将关节变换烘焙到顶点位置，每个顶点最多通过八组配对属性支持三十二个关节影响。

### 外部バッファを使うアニメーション

`import_gltf_animated_geometry` はJSON本文とglTFのバッファ順に並べたバイト列、クリップ番号、時刻を受け取る。GLBと同じ処理でノード姿勢、モーフ、スキンを評価し、階層ビルダー用の三角形を返す。URIの解決は呼び出し元が担当する。入力サイズ上限はJSONと全入力バッファの合計に適用し、サンプルの識別ハッシュにはJSONと各バッファの宣言範囲、クリップ番号、時刻を含める。

English: `import_gltf_animated_geometry` accepts caller-supplied buffers and uses the same pose evaluator as GLB.

简体中文：`import_gltf_animated_geometry` 接收调用方提供的缓冲区，并使用与 GLB 相同的姿势评估流程。

### Tauriでの連続再生

`GltfAnimationPlayback::from_glb` または `from_gltf` で再生するクリップを指定し、`IpcHost::attach_animated_native_window` に渡す。カメラは既存の描画面APIで設定する。JSON glTFにはバッファを文書順に渡す。Rustで経過時間に応じてノード、モーフ、スキンを評価する。クリップはループし、ウインドウの停止中は描画要求を送らない。復帰時は経過時間に対応する姿勢から再開する。

描画スケジューラーは約30回/秒を目安にフレームを要求し、遅れたフレームは積み残さない。頂点バッファを再利用し、頂点順序が反転した場合はインデックスバッファも更新する。表示はベースカラーとUVに対応し、GPU資源と再生状態は描画面に属する。

English: Tauri loops a selected glTF or GLB animation as an opaque base-color preview. The native scheduler drives redraws and reuses GPU mesh buffers.

简体中文：Tauri 从原生渲染面循环播放所选 glTF 或 GLB 动画，并在不透明基础色预览中复用 GPU 网格缓冲区。

不透明ベースカラーのPNG／JPEGは開始時に一度デコードする。埋め込み画像は `from_glb` または `from_gltf` で読み込み、外部画像は `from_gltf_with_images` に元のURIをキーとして渡す。外部画像を渡さない従来のコンストラクターでは単色のベースカラーを使う。デコードしたmipはCPUメモリで保持し、最粗mipをGPUに常駐させる。変形後のメッシュの画面上の大きさとUV範囲から既存のレンダラーが詳細度を選び、Documentテクスチャと同じフレーム単位の読み込み・GPU常駐予算内でアップロードする。詳細mipが予算に収まらない場合は、利用可能な粗いmipで描画する。アニメーションのmipはメモリから供給し、Documentのサイドカー読み込み要求と混在しない。サンプラーには既存のクランプ・線形設定を使う。再生中はプリミティブごとのマテリアルとUVを保持する。

### メタリック・ラフネス材質での再生

アニメーション表示では `metallicFactor` と `roughnessFactor` を使う。テクスチャがある場合は線形データとしてデコードし、GチャンネルのラフネスとBチャンネルのメタリックにそれぞれ係数を掛ける。ベースカラーとメタリック・ラフネスはそれぞれglTFで指定されたUVセットでサンプリングし、変形後の画面占有サイズでmipを選ぶ。両テクスチャは同じ読み込み・GPU常駐予算を使い、詳細mipを用意できない場合は粗いmipを使う。照明は面法線、固定方向光、簡易な環境項を使う。

English: Animated opaque materials use metallic-roughness factors and linear G/B texture channels. Base-color and metallic-roughness textures share the view-dependent mip budgets.

简体中文：不透明动画材质支持金属度和粗糙度系数及线性 G/B 纹理通道，并与基础色纹理共享视点相关的 mip 预算。

法線マップは `normalTexture.texCoord` と `normalTexture.scale` を使い、RGBを線形データとして読み込む。変形後の面とUVの画面微分から接空間を求める。UVが退化している箇所では面法線を使う。法線マップもベースカラー、メタリック・ラフネスと同じ視点依存mip選択・予算・粗いmipへのフォールバックを使う。

English: Animated normal maps use their own UV set, normal scale, and the shared view-dependent mip budgets.

简体中文：动画法线贴图使用独立的 UV 集合和法线缩放，并共享视点相关的 mip 预算。

### 環境光（IBL）

呼び出し元はレンダラーの `PbrEnvironment` に拡散環境キューブ、GGXで事前フィルタリングした鏡面反射キューブ、BRDF積分LUTを渡し、`GltfAnimationPlayback::with_environment` で再生に適用する。入力は線形RGBA16Floatのリトルエンディアン形式。キューブの各レベルは +X、−X、+Y、−Y、+Z、−Z の順に格納し、最大辺は256画素。設定した環境光は、法線マップ適用後の法線、視線、メタリック、ラフネスを使って評価する。鏡面反射の環境mipはラフネスで選び、マテリアルテクスチャのmipは従来どおり画面上のサイズと予算で選ぶ。環境を指定しない場合は、従来の固定方向光と簡易環境項で描画する。

English: Supply prefiltered diffuse and specular environment cubes and a BRDF LUT through `with_environment`. Material maps continue to use view-dependent mip selection.

简体中文：通过 `with_environment` 提供预滤波漫反射与镜面环境立方体贴图和 BRDF 查找表。材质贴图继续使用随视点变化的 mip 选择。

### HDR画像からのIBL生成

`generate_hdr_environment` は正距円筒図法のRadiance HDR（RGBE）を読み込み、コサイン加重の拡散環境キューブ、GGXの鏡面環境キューブとラフネス別mip、BRDF積分LUTを線形RGBA16Floatで生成する。`GltfAnimationPlayback::with_hdr_environment` をアタッチ前に呼ぶと、そのままglTF／GLBの連続再生に適用できる。生成はCPUで行うため、Tauriから呼ぶ場合はブロッキング処理用スレッドで実行する。

パノラマの中央は +X、中央から右に画像幅の4分の1進んだ位置は +Z、上端は +Y に対応する。既定値は拡散32²、鏡面128²、LUT 128²、128サンプル。入力は32 MiB・約840万画素までで、出力辺長とサンプリング総量にも上限がある。PBR材質マップの読み込み・GPU常駐予算は既存の設定を使う。

English: Generate bounded diffuse and specular cubes and a BRDF LUT from a Radiance RGBE panorama with `with_hdr_environment`.

简体中文：使用 `with_hdr_environment` 从 Radiance RGBE 全景图生成有预算限制的漫反射、镜面环境贴图和 BRDF 查找表。

### アルファマスクと半透明

連続再生は `alphaMode` の `OPAQUE`、`MASK`、`BLEND` に対応する。テクスチャのアルファに `baseColorFactor.a` を掛け、`MASK` は `alphaCutoff` 未満のフラグメントを破棄する。カットオフの既定値は0.5。ベースカラーのmip生成ではアルファを保持し、RGBをアルファで重み付けして平均する。

不透明面と `MASK` の深度を使って `BLEND` を深度テストする。通過したフラグメントの色と透過率をピクセル単位で蓄積し、動的解像度の拡大前に背景へ合成する。Weighted Blended OIT により、交差面や同一プリミティブ内の半透明面も描画順に依存せず合成できる。多数の層が重なる場合の色は深度で重み付けした近似となる。

English: Playback supports alpha masking and weighted blended order-independent transparency. Translucent fragments use the same PBR shading and view-dependent mip selection as opaque fragments.

简体中文：动画播放支持透明度遮罩与加权混合顺序无关透明。半透明片元沿用相同的 PBR 着色与视点相关 mip 选择。

### Meshopt圧縮と連続再生

連続再生は `EXT_meshopt_compression` と `KHR_meshopt_compression` に対応する。頂点属性、インデックス、アニメーションのキーを読み込み時に展開し、再生中は展開済みのデータを再利用する。展開したバッファビューの合計はアラインメントを含めて `GltfGeometryBudget::file_bytes` 以下に制限する。外部バッファは元の順序で指定し、省略するMeshoptフォールバックの位置には空のバッファを渡す。GLBでは埋め込みBINとフォールバック用プレースホルダーを扱う。

English: Continuous playback decodes EXT and KHR Meshopt buffer views once within the file budget. Supply external buffers in document order, using empty buffers for omitted Meshopt fallbacks.

简体中文：连续播放支持 EXT 和 KHR Meshopt，在文件预算内一次性解压缓冲区视图。外部缓冲区按文档顺序提供，省略的 Meshopt 回退缓冲区用空缓冲区占位。

### KTX2テクスチャと連続再生

連続再生は `KHR_texture_basisu` の2D KTX2テクスチャに対応する。ETC1S（BasisLZ）とUASTC（非圧縮またはZstandard）を読み込み時にRGBA8へ変換し、収録されたmipを使用する。足りない粗いmipは生成し、既存の視点依存ストリーミングで切り替える。埋め込み画像を読み込めるほか、外部画像は `from_gltf_with_images` または `from_glb_with_images` に元のURIをキーとして渡す。

English: Playback transcodes embedded or caller-supplied ETC1S and UASTC KTX2 textures to RGBA8. Authored mip levels feed the existing view-dependent mip streaming.

简体中文：连续播放支持内嵌或由调用方提供的 ETC1S 和 UASTC KTX2 纹理。加载时转换为 RGBA8，并将已有的 mip 层交给现有的视点相关流送机制。

### ノードアニメーションのGPU変換

スキン・モーフのないシーンでは、ローカル座標の頂点と索引をGPUに常駐させる。CPUは既存の補間と階層評価を行い、変化したメッシュごとに64バイトのワールド行列を送る。頂点シェーダーでワールド座標を計算し、mip選択にはローカル境界の8隅を変換した保守的な範囲を使う。スキンまたはモーフを含むシーンは下記の頂点変形経路を使う。

English: Rigid scenes keep local-space vertices and indices on the GPU and upload changed world matrices.

简体中文：刚体场景将局部空间顶点和索引保留在 GPU，仅上传发生变化的世界矩阵。

### スキン・モーフのGPU変形

ローカル頂点、モーフの位置差分、正の関節ウェイトをGPUに保持する。CPUは既存のアニメーション補間・階層評価を行い、変わったモーフ重みと関節行列を送信する。コンピュートシェーダーはモーフ、スキンの順で頂点位置を計算し、既存の描画バッファの位置欄だけを更新する。mip選択はモーフ後の境界と関節ごとの変換範囲から求める。追加のgeometry入力が64 MiBの予算、またはGPUのストレージバインディング・ディスパッチ上限を超える場合はCPU変形を使う。

English: GPU compute applies morph targets before skinning and updates positions in the existing vertex buffer. Playback falls back to CPU deformation when the geometry budget or GPU limits are exceeded.

简体中文：GPU 计算先应用形变目标，再进行骨骼蒙皮，直接更新已有顶点缓冲区中的位置。超出几何预算或 GPU 限制时回退到 CPU 变形。
