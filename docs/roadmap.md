# ThreeX implementation roadmap

- 🟢 [Done] Cargo workspace: core / renderer / wasm; JavaScript facade.
- 🟢 [Done] Scene hierarchy, XYZ transforms, inherited visibility, entity deletion.
- 🟢 [Done] Binary batched commands, complete validation before mutation.
- 🟢 [Done] wgpu cube pipeline, depth testing, shared geometry, instanced draw.
- 🟢 [Done] Retained GPU buffer capacity; unchanged scene skips instance upload.
- 🟢 [Done] On-demand example; English / 日本語 / 简体中文 text.
- 🟢 [Done] Rust and JS contract regression tests.
- 🟢 [Done] Transactional changed-entity validation; empty batch performs no scene work.
- 🟢 [Done] Coalesced dirty-range GPU writes, including buffer reallocation handling.
- 🟢 [Done] SoA transform/visibility/material arrays with private reusable slots.
- 🟢 [Done] Cached local/world transforms; affected subtree updates and parent-first iterative evaluation.
- 🟢 [Done] Retained packed instances, in-place transform/color edits, no-op batches skip work.
- 🟢 [Done] Iterative cycle validation and deep hierarchy regression tests.
- 🟢 [Done] SoA before/after CPU benchmark, startup/all-dynamic costs, process peak RSS.
- 🟢 [Done] custom meshのgeneration付きresource handle、pool epoch・pending予約・失効判定（resource-handles.md）。
- 🟢 [Done] Revision-aware GPU upload ranges; removed full Instance comparison/copy.
- 🟢 [Done] Bounded dirty journal, skipped-update merging, independent renderer stamps, safe full-upload fallback.
- 🟢 [Done] Upload-preparation before/after release benchmark and repeated all-dynamic comparisons.
- 🟢 [Done] Incremental membership packing: append/swap-remove, entity-index lookup, shrink-safe dirty ranges.
- 🟢 [Done] Visibility/Mesh/entity lifecycle before/after CPU and planned-upload benchmarks.
- 🟢 [Done] Incremental structural validation and adjacency for create/delete/reparent.
- 🟢 [Done] Shared material RGB changes and material replacement mark affected meshes dirty.
- 🟢 [Done] Perspective camera rotation／parent TRS／zoom／world lookAt、Rust view／projection math（camera.md）。
- 🟢 [Done] Plane／Sphere geometry、共有GPU mesh・差分描画区間、Box wire／Instance互換（geometry.md）。
- 🟢 [Done] geometry別GPU batching、最大3 draws、dirty slotのGPU内コピー・差分membership（geometry.md）。
- 🟢 [Done] 対応limits内の交互配置の初回／全更新をcompute gatherへ集約、少数差分copy・limits fallback維持（gather-performance.md）。
- 🟢 [Done] binding上限超過時のaligned window・task／dispatch分割gather、差分copy・分割不能fallback（partitioned-gather.md）。
- 🟢 [Done] 構成revisionに基づく分割gather計画・GPU索引再利用、部分gather後の再送・fallback維持（gather-cache.md）。
- 🟢 [Done] Plane／Sphereの任意分割（上限256）、shared mesh・spec差分draw・Uint32 index、保存v6／v1–5移行（subdivisions.md）。
- 🟢 [Done] custom分割spec別batching、移動slotの差分copy・gather索引cacheの再検証（spec-batching.md）。
- 🟢 [Done] custom spec構成変更を境界slotの局所交換へ置換、移動slotのみ転送、gather cache契約維持（local-spec-packing.md）。
- 🟢 [Done] custom meshのbyte／件数budget、同kind既定meshへのfallback・状態照会、解放・再利用とgather cache維持（mesh-budget.md）。
- 🟢 [Done] G01-B：永続asset ID／revision・期待hash、Document／worker、保存v7／hash v3、restart再送・古い結果拒否（assets.md）。
- 🟢 [Done] G02-A：最小asset page形式・root／detail LOD・固定容量pool、Rust Renderer接続（asset-pages.md）。
- 🟢 [Done] G02-B：native専用2 thread／8 lease loader、完了配送・surface世代guard・対象別redraw（native-asset-loader.md）。
- 🟢 [Done] G03-AのCPU bounds／frustum判定・LOD選択（[詳細](cpu-lod.md)）。
- 🟢 [Done] G03-B1のinstance空間階層・asset coverage階層・正確なcluster分割（[詳細](hierarchies.md)）。
- 🟢 [Done] G03-B2aの境界保持簡略化と保守的error評価（[詳細](parent-simplification.md)）。
- 🟢 [Done] G03-B2b1の多段page保存と有界読み込み（[詳細](hierarchy-asset-format.md)）。
- 🟢 [Done] G03-B2b2のworker／GPUコード接続（[詳細](native-hierarchy-delivery.md)）。
- 🟢 [Done] G03-B2b3のbackground builder／生成結果cache（[詳細](background-hierarchy-builder.md)）。
- 🟢 [Done] view全体のasset階層訪問budget（[仕様](view-hierarchy-budget.md)）。
- 🟢 [Done] 詳細LOD履歴と有界cut cache（[仕様](lod-cut-cache.md)）。
- 🟢 [Done] instance階層の訪問budgetと移動蓄積による再分割（[仕様](instance-spatial-budget.md)）。
- 🟢 [Done] view全体のcluster／triangle描画budgetとcoverage floor診断（[仕様](view-draw-budget.md)）。
- 🟢 [Done] cut cache優先度・巡回受付・有界退避履歴（[仕様](cut-cache-fairness.md)）。
- 🟢 [Done] view依存streaming batch・SSE優先度・共有request budget（[仕様](view-streaming.md)）。
- 🟢 [Done] 常駐pageの再要求抑制、互換batch統合、asset横断優先queue。
- 🟢 [Done] PerspectiveCameraのview offsetとfilm設定互換。
- 🟢 [Done] PerspectiveCameraの焦点距離APIと投影行列・逆行列の公開。
- 🟢 [Done] Metalでcompute gatherの実GPU readbackと索引再利用を検証。
- 🟢 [Done] Metalでcopy／gatherのエンコード・送信とGPU完了時間を区間数別に比較（[計測結果](gather-performance.md)）。
- ⭕️ [Pending] 複数機種でのgather閾値校正。
- 🟢 [Done] Release CPU scene benchmark at 100 / 1k / 10k / 100k objects, before/after CSV.
- 🟢 [Done] G05でGPU cullingと10万Boxの固定・動的視点比較を実施（[計測結果](gpu-culling.md)）。
- 🟢 [Done] 粗いasset LOD・固定容量page poolのRust API：巨大geometry計画G02-A。
- 🟢 [Done] G02のproxy／root／detailをMetalで描画し、破損・容量不足時のフォールバックを実GPUで検証。
- 🟢 [Done] 階層LOD／streaming／indirect draws／Hi-ZをG03〜G06で導入。
- 🔴 [Later] Forward+／render graph／PBR。
- 🟢 [Done] 静的glTF／GLBの三角形をRustで読み込み、階層アセットとして生成・再読込する（[仕様](gltf-geometry.md)）。
- 🟢 [Done] 静的な不透明GLBのベースカラーとUVをDocument編集コマンドに変換。準備済みRGBA8 mipを既存のテクスチャ経路へ接続（[仕様](gltf-geometry.md)）。
- 🟢 [Done] 静的GLBの埋め込みPNG／JPEGをデコードし、ベースカラーのRGBA8 mipを生成してDocumentの詳細mipサイドカーへ格納（[仕様](gltf-geometry.md)）。
- 🟢 [Done] 静的JSON glTFの外部バッファとURI参照PNG／JPEGを呼び出し元から受け取り、GLBと同じmip生成・Document編集経路へ接続（[仕様](gltf-geometry.md)）。
- 🟢 [Done] GLBのノードアニメーションを指定時刻で評価し、階層アセット用の三角形に変換。移動・回転・スケールのSTEP／LINEAR／CUBICSPLINEに対応（[仕様](gltf-geometry.md)）。
- 🟢 [Done] 外部バッファを使うJSON glTFのアニメーション姿勢を、既存のGLBと同じ補間・モーフ・スキン処理で取り込む（[仕様](gltf-geometry.md)）。
- 🟢 [Done] glTFのモーフターゲット位置差分を階層ビルダー向けに適用。既定の重みとGLBの重みアニメーションに対応（[仕様](gltf-geometry.md)）。
- 🟢 [Done] モーフの位置差分と重みアニメーションでsparseアクセサーを読み込み、インデックス順序とバッファ範囲を検証（[仕様](gltf-geometry.md)）。
- 🟢 [Done] glTFのスキン姿勢を頂点位置に適用するCPUインポート。GLBアニメーションのサンプルと、頂点あたり最大8組・32関節の影響に対応（[仕様](gltf-geometry.md)）。
- 🟢 [Done] glTF／GLBのノード・モーフ・スキンをTauriのネイティブ描画面で連続再生するプレビュー。既存の描画スケジューラーで駆動しGPUメッシュを再利用（[仕様](gltf-geometry.md)）。
- 🟢 [Done] glTF／GLBの連続再生で不透明なベースカラーマテリアルとUVを表示。再生中はテクスチャとメッシュバッファを再利用（[仕様](gltf-geometry.md)）。
- 🟢 [Done] glTF／GLBアニメーションのmipを視点と変形後の描画範囲に応じて切り替え。既存の読み込み・常駐予算と粗いmipへのフォールバックを共有（[仕様](gltf-geometry.md)）。
- 🟢 [Done] glTF／GLBアニメーションで不透明なメタリック・ラフネス材質を表示。ベースカラーとメタリック・ラフネスの両テクスチャで視点依存mipを共有（[仕様](gltf-geometry.md)）。
- 🟢 [Done] glTF／GLBアニメーションでPBR法線マップを表示。UVとスケールを反映し、既存の視点依存mip予算を共有（[仕様](gltf-geometry.md)）。
- 🟢 [Done] glTF／GLBアニメーションのPBRにIBLを適用。事前フィルタリング済み環境マップを使い、メタリック・ラフネス、法線マップ、視点依存mip選択を維持（[仕様](gltf-geometry.md)）。
- 🟢 [Done] Radiance HDRパノラマから拡散・GGX鏡面環境マップとBRDF LUTをCPUで生成し、glTF／GLBアニメーションのIBLへ適用（[仕様](gltf-geometry.md)）。
- 🟢 [Done] glTF／GLBアニメーションのPBRでアルファマスクと半透明を描画。視点依存mip、法線マップ、メタリック・ラフネス、HDR IBLを共有（[仕様](gltf-geometry.md)）。
- 🟢 [Done] glTF／GLBアニメーションで、交差する半透明メッシュを Weighted Blended OIT で合成。不透明とMASKの深度を維持し、動的解像度の拡大前に合成（[仕様](gltf-geometry.md)）。
- 🟢 [Done] Meshopt圧縮glTF／GLBの連続再生。読み込み時に上限付きで展開し、以降のフレームで再利用（[仕様](gltf-geometry.md)）。
- 🟢 [Done] KTX2（KHR_texture_basisu）付きglTF／GLBの連続再生。ETC1S／UASTCを展開して既存の視点依存mipストリーミングに接続（[仕様](gltf-geometry.md)）。
- 🟢 [Done] スキン・モーフを使わないglTF／GLBアニメーションのノード変換をGPU化。頂点・索引を再利用し、変更されたワールド行列だけを送信（[仕様](gltf-geometry.md)）。
- 🟢 [Done] glTF／GLBアニメーションのスキン・モーフをGPUで頂点変形。ポーズ差分を送信し、予算やGPUの上限に達した場合はCPUで変形（[仕様](gltf-geometry.md)）。
- 🟢 [Done] JSでシーンを共有する複数レンダラーが個別に差分を確認。送信準備後に到着した変更を次回の描画へ保持。
- 🟢 [Done] JS→Rustの階層編集を差分化。同一シーンの親変更は1レコードで、参加・離脱は対象部分木だけを送る。未確認IDはレンダラーごとに65,536件まで保持し、超過時は次回に全体を照合する。2万メッシュの親変更は1,280,256→64バイト、CPU中央値は16.973→0.007 ms（Node 26.12.1、準備2回・計測11回、編集から送信確定まで。GPU時間は含まない）。[再現スクリプト](benchmarks/bridge-structure.mjs)
- 🟢 [Done] GPUパーティクル。単一エミッターの弾道運動・寿命を頂点シェーダーで計算し、加算合成で描画する。Rust／ブラウザから粒子数・時刻を設定できる（[使用例](../README.md#gpu-particles)）。
- 🟢 [Done] Chromeの専用Workerへ転送したOffscreenCanvasでWebGPU描画と回転を確認。
- 🟢 [Done] Tauri 2のDocumentインスペクターを独立したWebviewWindowに切り離し、ワークスペースへ戻す。macOSの実Wryウインドウで再ドッキング、ネイティブの閉じる操作、未保存編集と再送重複排除の維持を確認（[接続と検証](four/tauri-ipc.md#ワークスペースパネルworkspace-panels工作区面板)）。
- 🟢 [Done] WASMを実ビルドし、ChromeのMetal WebGPUで画面表示・回転・リサイズ・3言語を確認。
- ⭕️ [Pending] Browserの長時間GPUプロファイル。

## AI-assisted scene editing

Three.js風のAPIを入口とし、大きなシーンの一部を編集・検証・復旧できることをThreeXの強みとする。生成AIの初期対象は、既存シーンの限定範囲に対する編集提案とする。Documentとjournalを使い、人の編集と同じ単位で適用・取り消しできるようにする。

The initial use case is AI-assisted changes to a bounded selection in an existing scene, with review, undo, and recovery through the existing Document workflow.

首个用例是在现有场景的选定范围内提出 AI 编辑建议，通过现有 Document 流程审阅、撤销和恢复。

- 🟢 [Done] **編集提案のローカル契約**。Rust側で選択範囲、永続Document ID、基準revisionを検証し、既存オブジェクト最大256件の変換・色・可視性をプレビューする。承認した提案は一つのjournalトランザクションとして適用できる。
- 🟢 [Done] **JavaScript APIの型定義**。パッケージからシーン、カメラ、レンダラー、ネイティブパネルの型を公開。ブラウザサンプルを `npm run check:types` で型検査する。
- 🟢 [Done] 保存世代の差分要約。ドッキング／フローティングしたDocumentインスペクターから直近2回の保存を比較できる。全件の追加・変更・削除を集計し、安定したID順で最大64件の属性の前後値とasset revisionを返す。CLIでは世代を指定できる。[比較方法と対象範囲](four/tauri-ipc.md#saved-changes)
- 🟢 [Done] UVシーンのcontent hash v3をストリーミングで計算。保存用エンコーダーと正規化を共有し、52万頂点でハッシュ計算中のヒープ確保・再確保が21回から0回になった。[計測条件と互換性](four/content-hash.md)
- 🟢 [Done] Documentインスペクターでローカル編集提案を確認・承認。入力した対象IDと基準revisionをRust側で検証し、承認した内容を一つのjournalトランザクションとして適用する。macOSの実ウインドウで古い提案の拒否、再確認、適用、Undoを確認。[操作とIPC](four/tauri-ipc.md#edit-proposals)
- 🟢 [Done] ビューポートの確定ピックを編集提案に連動。選択変更・解除・surfaceの置き換えで古い提案の承認を拒否し、確定済みの承認は再送時に元の結果を返す。独立したmacOSのTauriウインドウで選び直しと適用を確認。[操作とIPC](four/tauri-ipc.md#edit-proposals)
- 🔴 [Later] 外部生成サービスへの接続、プロンプトからのシーン生成。生成物は通常の編集提案として扱い、content hashは同一性と再利用の判定に使う。
- 🔴 [Later] 生成アセットの差分配信。既存のTHREEXAページ、LOD、asset revision、共有ページの再利用を測定し、追加の形式は表現できない要件が判明した時点で検討する。
- 🟢 [Done] ローカルのブラウザ開発時リロード。`npm run dev`でJS・HTMLの変更を反映し、Rust・WGSLはWASM生成後にページを再読み込みする。ビルド失敗時は直前の生成物を配信する。
- 🔴 [Later] 公開Playground。
- 🟢 [Done] ブラウザの連続描画。`setAnimationLoop` で開始・停止し、サンプルでは停止後も操作やリサイズで描画できる。
- 🔴 [Later] WebGL2対応は対象環境の要件が確定した時点で判断する。
- 🔴 [Later] Gaussian SplattingとMeshのハイブリッド描画。独立した描画・常駐予算で小規模な試作を行う。

ネイティブの連続再生用PBR、glTF／GLB読み込み、GPUカリング、パネルのドッキングは上記の実装済み項目を参照。Web向けAPIの対応範囲とネイティブの機能は個別に管理する。

Historical CPU results are in benchmark-before.csv / benchmark-after.csv.
Current SoA measurements are in benchmarks/soa-_.csv and benchmarks/soa-memory-_.json.
Historical transactional-overlay results are in performance.md; current SoA results
and limitations are in soa-performance.md. GPU/power measurements remain pending.

## 巨大geometry：MacBook Airで数千億ポリゴンのデータを扱う計画

本節は設計・実装計画であり、数千億ポリゴン対応を実装済みとするものではない。
目標は「総データ量が増えても、常駐量と1フレームの処理量を予算内に保ち、操作を継続できること」。
全ポリゴンの同時常駐・全件更新・毎フレーム描画は目標にしない。
2,000億三角形は32bit indexを3つずつ持つだけで約2.4TB（decimal）になるため、
頂点・材質・階層を含む実データには外部ストレージなども必要になる。
反復Instanceから算出した見かけのポリゴン数と、固有geometryの実データ量は分けて報告する。

### 現在の土台と、着手順

- 🟢 [Done] Rust側のDocument／Scene／Renderer所有、差分Instance更新、spec別描画と局所再配置。
- 🟢 [Done] 分割gather、revisionに基づく計画・GPU索引cache、limits非対応時のcopy fallback。
- 🟢 [Done] custom meshの64MiB／128件budget、超過時の同kind既定mesh、解放・再利用（[mesh-budget.md](mesh-budget.md)）。
- 🟢 [Done] G01-A：custom meshと共通poolのgeneration付きhandle・失効・pending公開（[resource-handles.md](resource-handles.md)）。
- 🟢 [Done] G01-B：永続asset参照とDocument／workerの制御面、checkpoint／journal v7・hash v3（[assets.md](assets.md)）。
- 🟢 [Done] Document checkpointを再読込し、ディスク上の実アセットを新規RendererでMetal描画。画像一致と復元前のjob guard拒否を検証。
- 🟢 [Done] G02-A：最小asset形式、root／detail選択、固定容量page pool、seek/readとRenderer API（[asset-pages.md](asset-pages.md)）。
- 🟢 [Done] G02-B：native hostの有界loader dispatch・完了配送・対象別redraw（[仕様](native-asset-loader.md)）。
- 🟢 [Done] G03-A：CPU基準のbounds／frustum判定・screen-space errorによるLOD選択（[詳細](cpu-lod.md)）。
- G03以降はG01／G02の回帰・容量試験を基準として段階的に導入する。
- ⭕️ [Pending] MacBook Air実機での描画・GPU時間・長時間負荷・実メモリ測定。

推奨実装順：G01 → G02 → G03 → G04 → G05 → G06 → G07。
G08の計測項目はG01から記録し、実機確認が可能になった段階で性能の合否を判定する。
既存のcamera view offset／film APIなどの互換作業は独立項目として維持する。

### データ境界

| 所有層 | 保持するもの | 巨大化への対応 |
| --- | --- | --- |
| Rust Document | 永続asset ID、配置、材質参照、編集差分、asset revision | 三角形ごとのObject化・全geometryのsnapshot複製を避ける |
| Asset store | version付きmanifest、粗いLOD、圧縮geometry page、空間階層、checksum | SSD／外部ストレージから必要範囲だけ読む。詳細metadata自体もページ化 |
| Rust worker | 読み込み・検証・展開・LOD生成job、要求優先度 | job数・bytes・同時実行数・CPU時間を有界化 |
| Residency manager | CPU／GPU page table、generation、pin／使用中情報、退避候補 | renderer／windowを跨ぐ重複保持を抑え、device／process単位の予算を管理 |
| wgpu Renderer | 常駐page、可視cluster、描画引数、粗い代替LOD | frameごとに処理するnode／cluster／bytesに上限を設ける |
| Tauri WebView | 操作・選択・進捗・budget状態・小さいエラーDTO | geometry本体・全Instance・フレーム画像の大量IPC転送を追加しない |

Universal-3Dとは固定形状bank・共有geometry・差分更新の責務を比較しながら進める。
参照した設計とThreeX固有の差異を[collaboration.md](collaboration.md)へ記録する。
シンボリックリンクへのimport／include／Cargo path／実行時依存は追加しない。

### G01：resource handle・asset ID・世代管理

🟢 [Done] G01-A：一時resource poolとcustom mesh接続。
🟢 [Done] G01-B：永続asset参照とDocument／worker／保存・結果受理制御面。
実geometry payloadの生成・読み込み・描画はG02へ進める。

- 永続asset IDと内容revision／hashをDocument側に持ち、GPU slot番号を保存形式へ埋め込まない。
- 🟢 [Done] 一時resource handleはpool epoch＋slot＋generationとし、解放・再利用後の古いhandleを拒否する。
- 🟢 [Done] slot上限とgeneration枯渇時の廃止、pool／Renderer再作成時のepoch分離。古いhandleが再び有効になる再利用を避ける。
- 🟢 [Done] pending予約の取消・遅延結果・二重publish拒否の共通pool。
- 🟢 [Done] workerのBegin／Finishにasset参照・Document guard・要求handleを接続し、削除・置換・Undo・再起動後の結果を拒否する。実loaderはG02。
- request再送の同一性とresource jobの同一性を分離し、既存の永続receipt／session終了保証を維持する。
- asset参照を永続化する際はcheckpoint／journalのversion移行・hash・旧形式読込を一緒に設計する。

完了条件：解放後のslot再利用、古いjob完了、device交換、複数window、Undo／Redo、
保存／再起動／request再送で誤参照・二重公開・リソース漏れが起きないCPUテスト。
性能比較は通常の1件差分更新・idle・gather cache再利用を対象とする。

### G02：粗いLOD・最小page形式・固定容量pool

🟢 [Done] G02-A：fixtureによる検証付きseek/read・固定pool・粗い表示計画・Renderer API。
🟢 [Done] G02-B：native worker／surfaceへの有界loader dispatch・完了配送・対象別redraw。
2 thread・8 lease、staging予約8MiB、古い結果拒否・終了drainの詳細：[native-asset-loader.md](native-asset-loader.md)。
🟢 [Done] 実GPU描画とreadbackをMetalで検証（[実装・制限](asset-pages.md)）。

- 最初はテスト生成asset用の最小独自形式を使う。汎用importerや特定圧縮方式の完成を前提にしない。
- manifestにbounds、asset revision、page参照、root LOD、誤差指標、整合性情報を持たせる。
- offset／lengthは64bitで扱い、加算overflow・ファイル範囲外・異常な展開サイズを読み込み前に拒否する。
- 詳細pageには小さなtriangle clusterとlocal indexを格納する。pageサイズ・cluster数は計測して決め、wire定数として早期固定しない。
- 同じモデルの粗いroot LODを先に読み、詳細未到着・budget超過・読み込み失敗でも親LODで描画を継続する。
- 既存custom meshの同kind既定mesh fallbackは維持し、asset描画にはasset自身の粗いLODを使う別経路を用意する。
- rootもbudget対象に含める。rootだけで収まらない場合はbounds proxyと理由を返し、全assetのroot常駐を無条件に要求しない。
- CPU stagingとGPU page poolを固定容量で運用し、source geometry全体を一度にVecへ展開しない。
- メモリ上の小さなroot indexから開始し、詳細階層metadataもオンデマンドで読む。

完了条件：詳細pageなしで粗い表示計画を作れること、pageの追加・解放・再読込、容量0／上限ちょうど／超過、
破損manifest／欠落page／部分読み込み・展開失敗をCPU fixtureで検証する。
既存Box／Plane／Sphere・保存・差分転送を変更せずに共存させる。
実GPU表示は別のPending gateとし、CPUでのページ選択成功と混同しない。

### G03：階層LOD builder・空間階層・CPU可視選択

🟢 [Done] G03-A：G02のbounds／root・detailを使うCPU参照版のfrustum判定・LOD選択。instance単位のhysteresis、root／proxy fallback、疎な再判定とgather cache維持を実装（[詳細](cpu-lod.md)）。
🟢 [Done] G03-B1：asset内coverage階層・正確なcluster分割builder・instance空間階層と差分refit。現行root／detail Rendererへ接続（[仕様・検証](hierarchies.md)）。
🟢 [Done] G03-B2a：境界保持の親geometry簡略化と保守的error評価、node error envelopeとexisting pageへのroundtrip回帰（[仕様・検証](parent-simplification.md)）。
🟢 [Done] G03-B2b1：THREEXA2の多段page形式・親geometryのpage化・immutable保存・有界seek/read（[仕様・検証](hierarchy-asset-format.md)）。
🟢 [Done] G03-B2b2：v2の有界worker配送・lease内metadata共有・resident cut／GPU drawコード接続（[仕様・検証](native-hierarchy-delivery.md)）。
🟢 [Done] G03-B2b3：専用CPU lane、admission／生成／disk LRU上限、guard付き反映と耐久出力（[仕様・検証](background-hierarchy-builder.md)）。
🟢 [Done] G03-C1：view全体のasset階層訪問budget、使い切った後のroot／proxy coverage（[仕様・検証](view-hierarchy-budget.md)）。
🟢 [Done] G03-C2：詳細nodeのhysteresis・256 instance上限cut cache、view／Transform／residency変更時の再計算（[仕様・検証](lod-cut-cache.md)）。
🟢 [Done] G03-C3：instance階層の訪問budget・保守的frontier候補化・移動蓄積による再分割（[仕様・検証](instance-spatial-budget.md)）。
🟢 [Done] G03-C4：view全体のcluster／triangle描画budget、root予約・cut単位fallback・coverage floor診断（[仕様・検証](view-draw-budget.md)）。
🟢 [Done] G03-C5：詳細要求／階層規模の優先枠と巡回枠、有界退避履歴、容量圧迫時のcoverage維持（[仕様・検証](cut-cache-fairness.md)）。
🟢 [Done] G04-A：view依存streaming batch、SSE優先度・共有request budget（[仕様・検証](view-streaming.md)）。
🟢 [Done] 階層ビルダーの永続キャッシュと、起動時の不完全なインデックス・一時ファイル回収（[仕様](background-hierarchy-builder.md)）。

- 🟢 [Done] G03-B1：元頂点を変更しないcluster分割と複数段coverage treeのCPU選択、容量不足／子欠落時の親維持。
- 🟢 [Done] G03-B2a：境界vertex／edgeを固定したendpoint縮約、元surface全体への対応に基づく誤差上限、各親を元triangleから直接生成。
- 🟢 [Done] G03-B2b1：生成した多段pageの保存・再読込、参照／hash／階層検証と宛先上書き拒否。
- 🟢 [Done] G03-B2b2：幅優先配送で粗いcoverageを先に完成させ、部分常駐時は親を維持。page到着でもInstance／gatherを再送しない。
- 🟢 [Done] v2の多段ページ描画と容量・退避時フォールバックをMetalで確認。
- 原形のbounding volumeと簡略化誤差を保持し、画面上の誤差を基準に親／子を選ぶ。
- 🟢 [Done] G03-A：既存のbounds／root・detailでCPU frustum判定・screen-space errorの選択を実装。hierarchy traversalはG03-Bで拡張する。
- ⭕️ [Pending] 実GPU画像のclip境界・LOD poppingとMacBook Air性能。LODの画像評価と機種別性能測定は、基本描画のMetal検証と区別する。
- 🟢 [Done] 登録asset instanceの階層node単位の不可視除外とdirty leaf祖先のみのrefit。camera変更時のmetadata走査・draw plan再構築はO(instance数)で残る。
- 🟢 [Done] instance階層の訪問budget・再分割と、asset内clusterの階層描画（G03-C3／G03-B2b2）。
- 各枝は親または必要な子の集合で面を覆う。子が揃う前に親を消して穴を作らない。
- cluster境界の亀裂、異なるLOD間の継ぎ目、急な詳細度切替を検証し、境界保持とhysteresisを導入する。
- viewごとのnode訪問数・cluster数・triangle数・request数に上限を設け、打ち切り時は親へ戻す。
- 複数viewの要求を統合し、不可視view／休止windowによる不要な詳細pageの保持を抑える。

完了条件：同じcamera入力で決定的な選択、境界上のcamera、急移動、巨大bounds、異なるscale、
budget縮小でもcoverageを維持するCPUテスト。実画像の亀裂・popping確認はPendingで管理する。

### G04：非同期streaming・複数budget・退避

🟢 [Done] G04-A：CPUのview依存詳細要求を共有request／訪問budget付きで有界workerへ接続（[仕様・検証](view-streaming.md)）。
🟢 [Done] G04-A1：常駐詳細pageの再I/O抑制（[仕様・検証](view-streaming.md)）。
🟢 [Done] G04-A2：有界root metadata cacheと同一実行中batchの合流（[仕様・検証](view-streaming.md)）。
🟢 [Done] G04-A3：互換部分重複batchのjob／残りbudget共有とasset横断root優先dispatch（[仕様](view-streaming.md)）。
🟢 [Done] G04-A4：asset横断の有界詳細page優先queue、待機中旧要求の取消・降格（[仕様・検証](view-streaming.md)）。
🟢 [Done] 待機pageのaging。後着の有効要求による追い越しを最大8回に制限し、取消済み要求を先に処理してleaseを返す。
🟢 [Done] view streaming batchのI/O byte budget。rootは最大読込量、詳細pageは子グループの実サイズを予約（[仕様](view-streaming.md)）。
🟢 [Done] native surface間でCPU loader予約とGPU asset pageを合わせた共有予算（[仕様](view-streaming.md)）。
🟢 [Done] proxyバッファとrenderer側の展開済みLOD metadataを共有予算に追加（[仕様](view-streaming.md)）。
🟢 [Done] loader leaseとroot cacheの展開済みmetadata予約を共有予算に追加（[仕様](view-streaming.md)）。
🟢 [Done] native surfaceの解放待ちアセット領域を共有予算に計上（[仕様](view-streaming.md)）。
🟢 [Done] Apple M4のMetalで退役通知・共有予算の再利用・proxyからrootへの切替をオフスクリーン検証。
🟢 [Done] 独立したTauri WebviewWindow 2枚でMetalの完了通知・予算再利用・proxyとrootのpresentを確認（[再現手順](view-streaming.md)）。

- page状態を未要求／待機／読込中／CPU常駐／GPU常駐／退避待ち／失敗などで明示し、重複要求をまとめる。
- root／画面上の誤差改善が大きいpageを優先し、camera移動予測による先読みは余剰budget内に限定する。
- 読み込み中bytes、展開済みCPU bytes、GPU geometry bytes、metadata bytes、texture bytesを別々に制限する。
- CPU／GPUが共有物理メモリを消費することを考慮し、合計budgetと重複copy・一時展開の上限も設ける。
- geometry poolはbuffer内のsuballocationを基本とし、alignment、断片化、再利用、世代付きpage tableを管理する。
- 使用中pageとcoverageに必要な親をpinし、GPU submission完了前に領域を上書きしない。
- 退避済みだが実行中GPUから参照されるbytesを別計上し、単なる論理dropで空き容量を過大評価しない。
- LRUだけでなく、最近の可視性・再読込コスト・LODのcoverageを使って退避候補を選ぶ。
- 遅いSSD・外部ドライブ切断・容量不足・破損pageには有界retryと親LOD fallbackを使う。描画threadでI/O完了を待たない。
- rendererごとのbudgetに加え、複数window／deviceの合計上限と共有asset cacheを設計する。

完了条件：読み込み／展開jobのfault injection、途中cancel、asset交換、window終了、device lossで漏れ・誤公開なし。
容量を超える要求を繰り返しても常駐量とqueueが上限内で安定し、thrashingの回数を測定できること。

### G05：GPU culling・indirect draw・occlusion

🟢 [Done] G05の最初の段階として、既存Instance bankを使うプリミティブのGPU frustum cullingとindirect drawを実装（[仕様](gpu-culling.md)）。
🟢 [Done] GPU可視Instance圧縮とstorage binding上限に応じた分割。Metalで差分更新・gather cache・直接描画fallbackを検証。
🟢 [Done] 2段のcluster LODをGPUで選択し、MetalでCPU版のcoverageと照合（[仕様](gpu-culling.md)）。
🟢 [Done] 多段cluster LODのGPU走査。CPU版とMetalで768ケースのcutを照合。
🟢 [Done] 静止viewでプリミティブを対象にHi-Z occlusionを実装。カメラと遮蔽物の変更直後をMetalのピクセル読み戻しで検証。
🟢 [Done] アセットを含むviewでのHi-Zと10万instanceのMetal性能比較（[測定条件と結果](gpu-culling.md)）。
🟢 [Done] resident asset clusterのHi-Z遮蔽判定と動的viewの10万instance比較（[測定条件と結果](gpu-culling.md)）。
🟢 [Done] 動的viewでHi-Z構築と深度保存を延期し、Metalで10万instanceの実装前後を比較（[測定結果](gpu-culling.md)）。

- computeでInstance／clusterのfrustum cullingとLOD選択を行い、可視リスト・描画引数をGPU内で生成する。
- storage binding／dispatch上限に合わせて分割し、固定容量queue・可視リストのoverflow時は粗いLODへ退く。
- capabilityを確認してindirect drawを使い、非対応時はCPU選択＋通常drawへfallbackする。
- readbackを毎frameの必須経路にせず、統計・streaming要求の読出しも遅延可能な有界bufferで行う。
- 次段階でHi-Z occlusionを追加する。camera急移動や遮蔽物変更時は保守的に扱い、誤った不可視判定を避ける。
- 既存の差分Instance bank／gatherを流用できる経路は維持し、GPU専用最適化のために全Instance再送へ戻さない。

完了条件：CPU参照版との可視判定比較、上限超過・非対応limits・device lossのfallbackテスト。
🟢 [Done] プリミティブのGPU引数readbackのCPU照合とMetal indirect描画。
🟢 [Done] MetalでHi-Zの描画引数と可視ピクセルを検証。
🟢 [Done] 10万instanceのCPU送信からGPU完了までの比較。
🟢 [Done] GPU timestampによる段階別計測と、固定・動的視点の10万instance比較（[測定結果](gpu-culling.md)）。
10万cube比較では全描画／CPU culling／GPU culling／LOD＋streamingの差を、同じ入力で測る。
反復cubeの結果だけで固有geometry数千億ポリゴンへの対応を主張しない。

### G06：圧縮・共有・品質の自動制御

基本streamingの正しさを維持して圧縮・共有・品質制御を導入する。

- 同じassetはgeometryを共有し、Instanceは配置・必要な状態だけ保持する。materialも参照共有する。
- 🟢 [Done] THREEXA3の可逆geometry page圧縮と上限付き展開。旧形式・破損fallbackを検証（[仕様と測定結果](hierarchy-asset-format.md)）。
- 🟢 [Done] THREEXA4のアセット局所頂点量子化と16-bit local index。誤差・容量・読み込みを比較（[仕様と測定結果](hierarchy-asset-format.md)）。
- 🟢 [Done] THREEXA4のGPU直接描画と常駐容量削減。Metalで旧形式との画像照合、破損fallback、性能を検証（[測定結果](hierarchy-asset-format.md)）。
- 🟢 [Done] RGBA8 mipページの上限付き読み込み、GPU常駐、粗いmipへのfallback。Metalで描画を検証し、全mip一括ロードと比較（[仕様と測定結果](texture-mip-streaming.md)）。
- 🟢 [Done] Rust RendererのUV付きメッシュとマテリアルにmip streamingを接続。画面上の投影サイズに応じた詳細要求とテクスチャ間の共有予算を実装し、Metalで予算超過・破損時の描画を検証（[仕様と再現手順](texture-mip-streaming.md)）。
- 🟢 [Done] UV付きマテリアルと粗いmipをDocument checkpoint v8に保存し、ネイティブworkerで詳細mipを非同期に読み込む。Metalで再起動、完了通知後の再描画、予算超過・破損時のフォールバックを検証（[保存仕様と再現手順](texture-mip-streaming.md)）。
- 🟢 [Done] UV付きマテリアルの編集・インポートをDocumentのjournalとundo/redoに接続。保存前のプロセス中断、journal末尾の破損、再起動後の再送を検証（[編集仕様と再現手順](texture-mip-streaming.md)）。
- 🟢 [Done] マテリアル・メッシュ単位の追加・置換・削除。全体置換がコマンド上限を超えるシーンで部分編集、Undo／Redo、journal復旧と再送重複排除を検証（[仕様と再現手順](texture-mip-streaming.md)）。
- 🟢 [Done] 部分編集後も変更対象外のmip常駐・メッシュバッファを再利用する。MetalでGPUハンドルと描画結果を照合し、古い結果の拒否と予算・破損時のfallbackを検証（[仕様と再現手順](texture-mip-streaming.md)）。
- 圧縮率だけでなく展開時間・一時メモリ・誤差・random access効率を比較して方式を選ぶ。
- 🟢 [Done] GPU timestampに応じたLOD誤差しきい値とmip読み込み量の4段階制御。Metalで交互負荷・持続負荷・回復・fallbackを検証（[仕様と再現手順](texture-mip-streaming.md)）。
- 🟢 [Done] 同じGPU時間の品質段階で内部描画解像度とgeometry詳細先読み量を制御。Metalで解像度の低下・回復、LOD／mip fallbackを検証（[仕様と再現手順](texture-mip-streaming.md)）。
- 🟢 [Done] 独立したTauri WebviewWindowで動的解像度の有効・無効と60秒の負荷変動をMetalで計測。線形サンプラーと400 msの最短切り替え間隔を導入し、ルートLOD・粗いmipのfallbackを検証（[測定結果と再現手順](texture-mip-streaming.md)）。
- 🟢 [Done] 隣接段階のGPU時間差から復帰コストを予測。独立WebviewWindowのMetal境界負荷で品質変更31→4回、区間内の方向反転30→2回。ルートLODと粗いmipのfallbackを確認（[測定結果と再現手順](texture-mip-streaming.md)）。
- 🟢 [Done] カメラ操作とリサイズ中は応答性を優先し、停止後は2段階でLOD・mipを詳細化。独立WebviewWindowのMetal描画でfallbackとアイドル時の描画停止を確認（[仕様と再現手順](texture-mip-streaming.md)）。
- 🟢 [Done] macOSの電源・低電力・熱状態と持続GPU負荷で品質プロファイルを選択。独立WebviewWindowのMetalで4設定のGPU時間、LOD／mip fallback、アイドル停止を検証（[測定結果](texture-mip-streaming.md)）。
- ⭕️ [Pending] 実際のバッテリー切り替え・低電力モード・熱状態の遷移と消費電力をMacBook Airで測定する。
- Metal固有のheap等はwgpu経路の計測後に検討し、必須機能にせずportableなbuffer poolを維持する。

完了条件：圧縮前後の誤差・容量・展開時間比較、品質制御の有界性、idle停止と差分更新の回帰テスト。
⭕️ [Pending] MacBook Air上の画質・電力・発熱・長時間のframe安定性。

### G07：選択・編集・解析・保存のout-of-core化

🟢 [Done] 選択・差分編集・解析・OBJ出力を、対象のページだけで実行する。

- 🟢 [Done] 1アセットinstanceの階層境界で候補を絞り、交差する葉ページだけを検証・読み込むピッキングAPI。予算不足・破損による未確定結果を区別（[仕様と再現手順](out-of-core-picking.md)）。
- 🟢 [Done] 既存のinstance空間階層を使う有界の非同期ピッキング。レイが外れるアセットのI/Oを省き、操作世代・Sceneリビジョンで古い結果を拒否（[仕様と再現手順](out-of-core-picking.md)）。
- 🟢 [Done] ネイティブWebViewの選択操作をTauri IPCに接続。処理中・未確定・確定を返し、ウインドウをまたぐ要求と古い結果を拒否（[接続手順](out-of-core-picking.md)）。
- 🟢 [Done] 編集した葉ページと影響する祖先LODだけを再生成する差分ドラフト。未編集ページは元のimmutable revisionを参照（[仕様と再現手順](out-of-core-edit.md)）。
- 🟢 [Done] 差分ドラフトを不変revisionとして検証・公開。共有ページを再利用し、中断・検証失敗時は未完成revisionを読み込み経路から隔離（[仕様と再現手順](out-of-core-edit.md)）。
- 🟢 [Done] 公開済みasset revisionをDocumentの耐久取引で参照。未公開時の再試行、journal復旧、Undo／Redoと再起動後の重複排除を検証（[仕様と再現手順](out-of-core-edit.md)）。
- 🟢 [Done] ページ同期・検証→manifest公開→Document journal同期の順で参照を切り替える。
- 🟢 [Done] Undo／Redo・checkpoint・未完了job・描画／GPU退役待ちのrevisionと共有ページを保護してGCを実行（[仕様と再現手順](out-of-core-edit.md)）。
- 🟢 [Done] アセット全体の解析とOBJ出力を葉ページ単位で処理。予算、進捗、中断と確定済みページを読み直さない再開を検証（[仕様と再現手順](out-of-core-edit.md)）。
- 🟢 [Done] 解析・OBJバッチをネイティブジョブとTauriの進捗／中断／再開に接続。再開時のページ再利用とメモリ上限をIPC試験で確認（[接続手順](out-of-core-edit.md)）。
- 🟢 [Done] 独立したTauri WebviewWindowで解析・OBJ出力の進捗と中断・再開を確認。再起動後に確定済みページが破損していても残りの処理を完了し、メモリ予算不足時は処理を停止（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] 独立したTauri WebviewWindowで解析とOBJ出力をそれぞれ実行中に強制終了。再起動後に確定済みページを再処理せず、未確定ページだけで完了し、メモリ予算も維持することを検証（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] 独立したTauri WebviewWindowで、解析・OBJ出力のページ書き込み中と確定直後に強制終了。一時ファイルを無視し、再起動後は作業メモリ予算内で未確定ページだけを処理（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] 再起動時に出力のロックとジョブの識別情報を確認してから、強制終了で残った一時ファイルを回収。独立WebviewWindowで確定済み出力の保持と未確定ページからの再開を検証（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] 解析・OBJ出力の登録とジョブIDを永続化。独立したWebviewWindowで強制終了後に再登録せず進捗を表示し、作業メモリ予算内で未確定ページから再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] 独立したWebviewWindowに永続ジョブ一覧を表示。再起動後の進捗確認・再開・登録解除、解除後の確定済み出力の保持とメモリ予算を検証（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] 独立したWebviewWindowのジョブ一覧から、選択中のアセットの解析とOBJ出力を登録。OBJの出力先をネイティブダイアログで選択し、再起動後に一覧から再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] ビューポートの確定ピックを独立ジョブウインドウに連動。選択解除・再選択で保留中の登録を無効化し、遅れて届くピック結果と作業メモリ予算を検証（[仕様と再現手順](out-of-core-edit.md)）。
- 🟢 [Done] アセットジョブパネルを独立したWebviewWindowに切り離してワークスペースへ戻す。macOSの実Wryでビューポート選択と実行中のジョブID・進捗を保持し、同じ解析で全256ページの完了を確認（[再現手順](out-of-core-edit.md#アセットジョブパネルのドッキング)）。
- 🟢 [Done] パネルのドッキング状態とフローティングウインドウの位置・サイズを保存。macOSの実Wryで再起動後に同じ位置・サイズを復元し、一覧から処理済み2ページの続きで解析を再開。再ドッキング後の再起動も確認（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] フローティングウインドウの移動・リサイズ後にレイアウトをバックグラウンドで自動保存。macOSの実Wryで解析の2ページ目の書き込み中にアプリを強制終了し、位置・サイズの復元と、一覧から未確定の2〜256ページだけを処理できることを確認（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] レイアウト自動保存の一時ファイルを同期した直後、最終ファイルへの置き換え前に、解析実行中のアプリを強制終了。macOSの実Wryで最後に確定した位置・サイズを復元し、一覧から未確定の2〜256ページだけを処理（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] レイアウト自動保存で最終ファイルを置き換えた直後、親ディレクトリの同期前に解析実行中のアプリを強制終了。macOSの実Wryで置き換え済みの位置・サイズを復元し、一覧から未確定の2〜256ページだけを処理（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] レイアウトの置き換え直後・親ディレクトリ同期前の強制終了後に、テスト用の最終ファイルを以前の確定内容へ戻して置き換えの消失を再現。macOSの実Wryで以前の位置・サイズを復元し、一覧から未確定の2〜256ページだけを処理（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] レイアウトの置き換え直後・親ディレクトリ同期前の強制終了後に、最終ファイルが失われ一時名だけが残る状態を再現。macOSの実Wryで既定のドッキング状態に戻り、一覧から未確定の2〜256ページだけを処理（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] レイアウトの置き換え直後・親ディレクトリ同期前の強制終了後に、最終名と一時名の両方が失われる状態を再現。macOSの実Wryで既定のドッキング状態に戻り、確定済み1ページ目を保持して一覧から未確定の2〜256ページだけを処理（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] レイアウト置き換え直後・親ディレクトリ同期前の強制終了後、最終ファイルの名前と長さを保ったまま内容の破損を再現。macOSの実Wryで既定のドッキング状態に戻り、確定済み1ページ目を保持して一覧から未確定の2〜256ページだけを処理（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] レイアウト置き換え直後・親ディレクトリ同期前の強制終了後、最終ファイルのJSONがウインドウ幅の途中で切れる状態を再現。macOSの実Wryで既定のドッキング状態に戻り、確定済み1ページ目を保持して一覧から未確定の2〜256ページだけを処理（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] レイアウト置き換え直後・親ディレクトリ同期前の強制終了後、最終ファイル名だけが残り内容が0バイトになる状態を再現。macOSの実Wryで既定のドッキング状態に戻り、確定済み1ページ目を保持して一覧から未確定の2〜256ページだけを処理（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] レイアウト置き換え直後・親ディレクトリ同期前の強制終了後、有効なJSONのバージョン番号だけが未対応になる状態を再現。macOSの実Wryで既定のドッキング状態に戻り、確定済み1ページ目を保持して一覧から未確定の2〜256ページだけを処理（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] レイアウト置き換え直後・親ディレクトリ同期前の強制終了後、有効なJSONと対応バージョンを保ち、必須の `panels` だけが欠落する状態を再現。macOSの実Wryで既定のドッキング状態に戻り、確定済み1ページ目を保持して一覧から未確定の2〜256ページだけを処理（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] レイアウト置き換え直後・親ディレクトリ同期前の強制終了後、有効なJSONと対応バージョンを保ち、`panels` だけをオブジェクトから配列に変更。macOSの実Wryで既定のドッキング状態に戻り、確定済み1ページ目を保持して一覧から未確定の2〜256ページだけを処理（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] レイアウト置き換え直後・親ディレクトリ同期前の強制終了後、有効なJSONと対応バージョンを保ち、`panels` だけを `null` に変更。macOSの実Wryで既定のドッキング状態に戻り、確定済み1ページ目を保持して一覧から未確定の2〜256ページだけを処理（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] レイアウト置き換え直後・親ディレクトリ同期前の強制終了後、有効なJSONと対応バージョンを保ち、`panels` だけを文字列に変更。macOSの実Wryで既定のドッキング状態に戻り、確定済み1ページ目を保持して一覧から未確定の2〜256ページだけを処理（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] レイアウト置き換え直後・親ディレクトリ同期前の強制終了後、有効なJSONと対応バージョンを保ち、`panels` だけを数値に変更。macOSの実Wryで既定のドッキング状態に戻り、確定済み1ページ目を保持して一覧から未確定の2〜256ページだけを処理（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] レイアウト置き換え直後・親ディレクトリ同期前の強制終了後、有効なJSONと対応バージョンを保ち、`panels` だけを `true` または `false` に変更。macOSの実Wryで両方とも既定のドッキング状態に戻り、確定済み1ページ目を保持して一覧から未確定の2〜256ページだけを処理（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] レイアウト置き換え直後・親ディレクトリ同期前の強制終了後、有効なJSONと対応バージョンを保ち、対象パネルの必須項目 `floating` だけを削除。macOSの実Wryで既定のドッキング状態に戻り、確定済み1ページ目を保持して一覧から未確定の2〜256ページだけを処理（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] レイアウト置き換え直後・親ディレクトリ同期前の強制終了後、有効なJSONと対応バージョンを保ち、対象パネルの `floating` だけを文字列の `"true"` に変更。macOSの実Wryで既定のドッキング状態に戻り、確定済み1ページ目を保持して一覧から未確定の2〜256ページだけを処理（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] レイアウト置き換え直後・親ディレクトリ同期前の強制終了後、有効なJSONと対応バージョンを保ち、対象パネルの `floating` だけを数値の `1` に変更。macOSの実Wryで既定のドッキング状態に戻り、確定済み1ページ目を保持して一覧から未確定の2〜256ページだけを処理（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] レイアウト置き換え直後・親ディレクトリ同期前の強制終了後、有効なJSONと対応バージョンを保ち、対象パネルの `floating` だけを `null` に変更。macOSの実Wryで既定のドッキング状態に戻り、確定済み1ページ目を保持して一覧から未確定の2〜256ページだけを処理（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] レイアウト置き換え直後・親ディレクトリ同期前の強制終了後、有効なJSONと対応バージョンを保ち、対象パネルの `floating` だけを配列 `[true]` に変更。macOSの実Wryで既定のドッキング状態に戻り、確定済み1ページ目を保持して一覧から未確定の2〜256ページだけを処理（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] レイアウト置き換え直後・親ディレクトリ同期前の強制終了後、有効なJSONと対応バージョンを保ち、対象パネルの `floating` だけをオブジェクト `{"value": true}` に変更。macOSの実Wryで既定のドッキング状態に戻り、確定済み1ページ目を保持して一覧から未確定の2〜256ページだけを処理（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] レイアウト置き換え直後・親ディレクトリ同期前の強制終了後、有効なJSONと対応バージョンを保ち、対象パネルの `bounds` だけを文字列に変更。macOSの実Wryで既定のドッキング状態に戻り、確定済み1ページ目を保持して一覧から未確定の2〜256ページだけを処理（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] レイアウト置き換え直後・親ディレクトリ同期前の強制終了後、有効なJSONと対応バージョンを保ち、対象パネルの `bounds` だけを数値に変更。macOSの実Wryで既定のドッキング状態に戻り、確定済み1ページ目を保持して一覧から未確定の2〜256ページだけを処理（[再現手順](four/tauri-ipc.md#パネルレイアウトの保存と復元)）。
- 🟢 [Done] macOSの実WebviewWindowとネイティブOBJ出力先ダイアログで、ダイアログ表示中の選択解除・別アセットへの変更を検証。どちらも古い登録と出力作成を拒否し、作業メモリ予算を維持（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] 古い選択によるOBJ登録の拒否後に、実WebviewWindowからネイティブダイアログを開き直す。新しいアセットだけを永続登録し、元の作業メモリ予算で再起動後に未確定ページから再開できることを検証（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] 古い選択の拒否後に登録したOBJ出力を実WebviewWindowで実行中に強制終了。再起動後に同じアセット・出力先・メモリ予算で未確定ページから再開することを検証（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] 再登録したOBJ出力をページ確定直後に強制終了し、残存ハードリンクを回収。実WebviewWindowで同じアセット・出力先・メモリ予算を復元し、未確定ページだけを処理（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] 再登録したOBJ出力を最終名の公開直後・ディレクトリ同期前に強制終了。独立した実WebviewWindowで残存出力を復元し、一時名を回収して未確定ページから再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] 再登録したOBJ出力をディレクトリ同期前に強制終了し、未同期の最終名だけが失われる状態を再現。実WebviewWindowで確定済み出力を保持し、一時ファイルを回収して失われたページから再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] 再登録したOBJ出力のディレクトリ同期前に強制終了し、最終名と一時名がともに失われる状態を再現。実WebviewWindowで確定済み出力を保持し、同じアセット・出力先・予算で失われたページから再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] 再登録したOBJ出力の同期前に強制終了し、一時名だけが失われる状態を再現。実WebviewWindowで有効な最終出力を保持し、同じアセット・出力先・予算で未確定ページから再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] ページごとのチェックサムで同じ長さのOBJ破損を検出。再登録後の同期前クラッシュと出力破損を実WebviewWindowで再現し、正常な出力を保持して破損ページから再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] 再登録したOBJ出力の破損ページを再生成し、最終名の置き換え直前に再度強制終了。実WebviewWindowで確定済み出力を保持し、残った一時ファイルを回収して破損ページから再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] 再登録したOBJ出力の破損ページを置き換えた直後、ディレクトリ同期前に再度強制終了。実WebviewWindowで正常な確定済み出力と置き換え済みページを保持し、未確定ページだけを処理（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJ破損ページの置き換え直後・同期前に強制終了し、旧い破損内容が最終名に戻る状態を再現。実WebviewWindowから正常出力を保持して破損ページ以降だけを再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJ破損ページの置き換え直後・同期前に強制終了し、再生成済みの一時名だけが残る状態を再現。実WebviewWindowから一時ファイルを回収し、正常な出力を保持して失われたページ以降だけを処理（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJ破損ページの置き換え直後・同期前に強制終了し、最終名と再生成済みの一時名がともに失われる状態を再現。実WebviewWindowから確定済み出力を保持して欠落ページ以降だけを再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJページの置き換え直後・同期前に強制終了し、最終名を保持したまま再生成内容が破損する状態を再現。実WebviewWindowで正常出力を保持し、破損ページ以降だけを処理（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJページの置き換え直後・同期前に強制終了し、最終名とヘッダーを残したまま本文が切り詰められる状態を再現。実WebviewWindowで正常出力を保持し、破損ページ以降だけを処理（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJページの置き換え直後・同期前に強制終了し、最終名が残ったままヘッダーが途中で欠ける状態を再現。実WebviewWindowで正常出力を保持し、破損ページ以降だけを処理（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJページの置き換え直後・同期前に強制終了し、最終名だけが残る0バイト出力を再現。実WebviewWindowで正常出力を保持し、破損ページ以降だけを処理（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJページの置き換え直後・同期前に強制終了し、最終名と長さを保ってヘッダーのチェックサム欄だけを破損。実WebviewWindowから正常な出力を保持して破損ページ以降を再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJページの置き換え直後・同期前に強制終了し、最終名と長さを保ったままヘッダーのページ番号を変更。実WebviewWindowで確定済み出力を保持し、破損ページ以降だけを処理（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJページの置き換え直後・同期前に強制終了し、最終名と長さを保ったままヘッダーの頂点数だけを変更。実WebviewWindowで確定済み出力を保持し、破損ページ以降だけを処理（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJページの置き換え直後・同期前に強制終了し、最終名と長さを保ったままヘッダーの三角形数だけを変更。実WebviewWindowで確定済み出力を保持し、破損ページ以降だけを処理（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJページの置き換え直後・同期前に強制終了し、最終名と長さを保ったままヘッダーの面積だけを変更。実WebviewWindowで確定済み出力を保持し、破損ページ以降だけを処理（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJページの置き換え直後・同期前に強制終了し、最終名と実際の長さを保ったままヘッダーの記録サイズだけを変更。実WebviewWindowで確定済み出力を保持し、破損ページ以降だけを処理（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJの置き換え直後・同期前に強制終了し、最終名と長さを保って形式識別子だけを無効化。実WebviewWindowで確定済み出力を保持し、破損ページ以降だけを処理（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJの置き換え直後・同期前に強制終了し、最終名と長さを保ってヘッダー終端の改行だけを破損。実WebviewWindowで確定済み出力を保持し、破損ページから再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJの置き換え直後・同期前に強制終了し、最終名と長さを保ってヘッダー項目間の区切り1バイトだけを破損。実WebviewWindowで確定済み出力を保持し、破損ページから再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJの置き換え直後・同期前に強制終了し、最終名と長さを保ってヘッダーに不正なUTF-8を混入。実WebviewWindowで確定済み出力を保持し、破損ページから再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJの置き換え直後・同期前に強制終了し、最終名と長さを保ってヘッダーにNULを混入。実WebviewWindowで確定済み出力を保持し、破損ページから再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJの置き換え直後・同期前に強制終了し、最終名と長さを保って数値欄に16進数として不正なASCII文字を混入。実WebviewWindowで確定済み出力を保持し、破損ページから再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJの置き換え直後・同期前に強制終了し、最終名・長さ・数値を保ってサイズ欄の16進数字を大文字化。実WebviewWindowで確定済み出力を保持し、破損ページから再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJの置き換え直後・同期前に強制終了し、最終名・長さ・数値を保って16進数欄の先頭をプラス記号へ変更。実WebviewWindowで確定済み出力を保持し、破損ページから再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJの置き換え直後・同期前に強制終了し、最終名・長さ・数値を保ってヘッダーの区切りを半角空白からタブへ変更。実WebviewWindowで確定済み出力を保持し、破損ページから再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJの置き換え直後・同期前に強制終了し、最終名・長さ・数値を保ってヘッダー末尾のLFをCRへ変更。実WebviewWindowで確定済み出力を保持し、破損ページから再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJの置き換え直後・同期前に強制終了し、最終名と数値を保ってヘッダー末尾をLFからCRLFへ変更。実WebviewWindowで確定済み出力を保持し、破損ページから再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJの置き換え直後・同期前に強制終了し、CRLFへの変更後に記録サイズを実長と一致させても非正規のヘッダーを拒否。実WebviewWindowで確定済み出力を保持し、破損ページから再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJの置き換え直後・同期前に強制終了し、記録サイズとチェックサムを更新したCRLFヘッダーも拒否。実WebviewWindowで確定済み出力を保持し、破損ページから再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJの置き換え直後・同期前に強制終了し、記録サイズとチェックサムを更新してもLF直前の余分な半角空白を拒否。実WebviewWindowから確定済み出力を保持して再開（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJの置き換え直後・ディレクトリ同期前に強制終了し、記録サイズとチェックサムを更新してもヘッダー先頭の余分な半角空白を拒否。独立WebviewWindowから同じアセット・出力先で再開し、確定済み出力を保持（[再現手順](out-of-core-edit.md)）。
- 🟢 [Done] OBJの再開時にチェックサム欄の桁数と小文字16進表記を本文の検証前に確認。正規ヘッダーと空白・改行・数値表記の異常をRust単体テストで検証。
- 🔴 [Later] 重い前処理を別マシンへ移す場合もasset形式とjob APIで分離し、MacBook Air単体での閲覧を維持する。

完了条件：変更領域の限定、Undo／Redo、再送、保存中断・末尾破損・process exit復旧、
GCと履歴参照・読み込みjobが競合しても必要assetを失わないテスト。

### G08：規模を分けた評価と、実機の合格基準

性能目標は以下の手順で段階的に判定する。

- 🟢 [Done] G08-Bの初回計測基盤。共有Boxの4規模で固定・移動・局所編集を実行し、段階別GPU時間とCPU時間の生サンプルおよび分位数を記録する（[再現手順](g08-benchmark.md)）。
- 🟢 [Done] G08-Bの描画・差分転送・gatherの実行時カウンターを追加。10万インスタンスで単一編集の80バイト転送と、全更新時のgather索引再利用をMetalで確認（[計測結果](g08-benchmark.md)）。
- 🟢 [Done] G08-Cの固有geometry 31ページを使用し、MetalでRendererのページ常駐量・保留件数・転送量の上限と親LODの描画維持を確認（[計測結果](g08-benchmark.md)）。
- 🟢 [Done] G08-Cの固有geometryをネイティブI/Oキューから読み込み、実キュー深度・実読込量・GPUページ転送と常駐の上限を確認。詳細ページ容量超過後も親LODの全ピクセルを維持（[計測結果](g08-benchmark.md)）。
- 🟢 [Done] G08-Dの基準計測として、固有geometry 127／1,023／4,095ページをSSDに生成し、固定したカメラ経路で初回表示・ネイティブI/Oレイテンシ・GPUページヒット率をMetalで比較（[計測結果](g08-benchmark.md)）。
- 🟢 [Done] G08-Dの同一経路で詳細ページを段階的に退避し、再読み込みとヒット率の変化をMetalで計測。退避直後の親LODをピクセル比較（[計測結果](g08-benchmark.md)）。
- 🟢 [Done] G08-DでmacOS通常設定と `F_NOCACHE` を比較し、Metalでの描画・退避確認とネイティブI/Oレイテンシを記録（[計測結果](g08-benchmark.md)）。
- 🟢 [Done] G08-Eの基準計測で、反復インスタンスと固有アセットを別々に3,200億論理三角形としてモデル化し、必要な階層だけをディスクから読み込み代表ルートをMetalで描画（[計測結果](g08-benchmark.md)）。
- 🟢 [Done] G08-Eの複数可視タイルを製品のinstance空間階層で選別し、ネイティブI/Oから読み込んでMetalで描画。訪問、キュー、階層メタデータ、常駐量を計測（[再現手順](g08-benchmark.md)）。

| 段階 | データ | 確認すること |
| --- | --- | --- |
| A | 小規模・全件展開できるfixture | 参照画像／CPU結果、LOD coverage、page lifecycle、破損時の復旧 |
| B | 100／1k／10k／100k Instanceと共有asset | 既存差分更新・gather cache・draw数・CPU時間の回帰 |
| C | 設定した常駐budgetを超える固有geometry | 全件読込なし、常駐量・queue・upload量の上限、親LOD fallback |
| D | SSD容量に収まる複数規模の固有dataset | 初回表示・camera経路・cache hit／miss・seek・thrashingの比較 |
| E | 数千億三角形相当の論理scene | Instance反復と固有assetを分け、階層metadataが全常駐しないことを確認 |
| F | 実際の数千億三角形の固有dataset | 保存bytes・圧縮率・読込bytes・参照画像を伴う実証。論理scene試験で代替しない |

計測ではMacBook Airのchip／GPU、統合メモリ容量、macOS、電源・低電力設定、解像度、
SSD／外部ストレージ、データhash、build設定、budget、cacheのcold／warmを記録する。
定義済みcamera経路を同条件で複数回走らせ、中央値だけでなくp95／p99・最大値も保存する。

- CPU：frame準備、階層node訪問数、LOD選択、展開時間、変更slot数、copy／gather命令数。
- GPU：frame時間、実描画triangle／cluster／draw数、可視リストoverflow、upload bytes。
- メモリ：CPU staging、metadata、geometry／texture pool、pin中／退避待ちbytes、process footprint、memory pressure／swap。
- I/O：要求数、読込bytes、latency、取消・再要求、cache hit率、圧縮／展開bytes。
- 操作性：初回の粗い表示までの時間、選択応答、camera移動時の停止、LOD穴・popping、idle復帰。

🟢 [Done] G08-EのMetalオフスクリーン試験で、I/Oと描画完了を含む各姿勢の処理時間を33.33 msと比較した（[計測結果](g08-benchmark.md)）。

🟢 [Done] 独立Tauri WebviewWindow用に、同じ9姿勢でMetal描画とdrawableの提示時刻を計測する例を追加（[計測結果](g08-benchmark.md)）。
🟢 [Done] 独立起動したTauriウインドウの短時間試験で、共有・固有シーン各180フレームをMetal実提示時刻で確認。両ケース30.00 fps（[計測結果](g08-benchmark.md)）。
🟢 [Done] Metalの連続移動・停止用の計測モードを追加。固定姿勢ではDocumentを再利用し、インスタンス転送0バイトを検証する（[再現手順](g08-benchmark.md)）。
🟢 [Done] 連続試験でmacOSの熱状態、メモリ圧力、プロセスフットプリント、適応品質の変化を提示間隔と一緒に記録する（[再現手順](g08-benchmark.md)）。
🟢 [Done] 提示欠落の前後にウインドウ・ディスプレイの状態を取得し、連続欠落長を記録する診断を追加（[計測結果](g08-benchmark.md)）。
🟢 [Done] G08の計測経路を単一Documentの可視タイル差分更新に切り替え、固有アセットの実GPU試験でインスタンス転送を8.8%削減（[計測結果](g08-benchmark.md)）。
🟢 [Done] 連続提示欠落時のサーフェス再構成を追加し、制御試験で常駐ページ保持と再構成後のMetal提示を検証（[再現手順](g08-benchmark.md)）。
🟢 [Done] 固有アセットで20分のMetal描画を完走し、提示欠落・熱・メモリ圧力・品質・I/O予算を測定（[結果](g08-benchmark.md)）。
⭕️ [Pending] 連続試験の提示欠落を解消し、独立測定条件で30 fpsの安定と熱・品質プロファイル遷移を確認する。
🟢 [Done] MetalのGPU readbackとChromeのWASM／WebGPU実描画を別経路で検証した。
CPUでのbytes照合・合成datasetの成功だけでは、MacBook Airの実描画や数千億固有ポリゴン対応をDoneにしない。

### この計画の参考と3言語要約

階層LOD・細粒度streamingの参考：[Epic Nanite公式資料](https://dev.epicgames.com/documentation/en-us/unreal-engine/nanite-virtualized-geometry-in-unreal-engine)。
Metal固有のメモリ再利用の参考：[Apple Resource Heaps](https://developer.apple.com/library/archive/documentation/Miscellaneous/Conceptual/MetalProgrammingGuide/ResourceHeaps/ResourceHeaps.html)。
これらの製品・APIを直接採用済みという意味ではなく、ThreeXのRust／wgpu経路へ段階的に設計を適用する。

English: The goal is bounded, interactive access to datasets containing hundreds of billions of triangles,
not simultaneous rendering of all triangles. Generational mesh handles and persistent asset references are implemented. The minimal coarse LOD/page-pool/Renderer API is implemented. Bounded native loader dispatch and target-specific redraw are implemented. CPU bounds/frustum and screen-space LOD selection with hysteresis are implemented. Next: hierarchical cluster building and selection. Later stages add hierarchical selection, asynchronous streaming,
GPU culling/indirect draws, compression, adaptive quality and page-local editing/recovery. Report unique
geometry separately from instanced logical counts. MacBook Air frame times, memory pressure, sustained
performance and actual GPU correctness remain pending until measured on a specified device.

简体中文：目标是在固定内存和每帧工作量预算内交互访问数千亿三角形数据集，而不是同时绘制全部三角形。
已实现generation资源句柄和持久asset引用。已实现最小粗LOD和page pool的Renderer API；已实现native有界loader配送和redraw连接；已实现CPU可见性与屏幕误差LOD选择和迟滞；下一步是层级cluster构建与选择；后续依次加入层级选择、异步流式读取、
GPU剔除／间接绘制、压缩、自适应质量、局部编辑和故障恢复。实例重复的逻辑数量与独立geometry数据量分别统计。
MacBook Air实机帧时间、内存压力、持续负载和GPU正确性在完成指定设备测试前保持Pending。

## Verification results

- Native workspace compilation, formatting and Clippy: passed.
- Rust core: 75 passed; storage: 87 passed; renderer: 56 passed; Tauri host: 18 passed in the current debug suite. Tauri IPC / native scheduler: 18 passed. Renderer lifecycle: 5 passed; WGSL validation: 2 passed.
- Current native suite: 236 passed in debug; JS: 13 passed. The earlier G03-B2b3 release baseline passed 221 tests; G03-C1–C5／G04-A have not been rerun in release.
- JS compatibility tests: 13 passed.
- Metal renderer opt-in suite: 20 passed, including gather readback, native drawing, culling, cluster LOD and Hi-Z.
- WASM: compiled with the Rustup wasm32 target and wasm-bindgen 0.2.129. Chrome 158 on Apple Metal WebGPU displayed Box, subdivided Plane and Sphere, with rotation, resize and camera options verified.

## 関連プロジェクトとの協調

- 🟢 [Done] Universal-3Dとの役割・データ境界・互換性の差異をcollaboration.mdに記録。
- 🟢 [Done] Surface Lost/Outdatedへの復旧処理をWASM Runtimeに追加。
- 🟢 [Done] Surface復旧コードを含むWASMビルドとChromeの通常リサイズを検証。
- 🟢 [Done] WebGPUのCanvasコンテキスト解除からの復帰をChrome実機で検証し、再設定後に同じシーンへ新規メッシュを追加して描画。
- 🟢 [Done] ブラウザのデバイス喪失を検知し、`WebGPURenderer.recover()` で新規デバイスを取得。ChromeのWebGPUでデバイスを明示的に破棄し、復旧前後の描画一致、復旧後の編集反映、同時復旧と初期化中の破棄を検証。

- 🟢 [Done] Universal-3D conversion and world mirror verified through the new incremental SoA path.

Current upload-preparation comparisons and limits: upload-performance.md; raw data: benchmarks/upload-\*.csv.

Current membership packing measurements and limitations: packing-performance.md; raw data: benchmarks/packing-\*.csv.

## Four設計の統合

- 🟢 [Done] ThreeX互換APIを維持してFourのRust所有・取引編集・有界履歴を採用。
- 🟢 [Done] Documentサービス：revision競合検出、Undo/Redo、安定ID復元、明示読取snapshot。
- 🟢 [Done] FX-01〜06の日本語・英語・简体中文仕様と実装対応表（four/README.md）。
- 🟢 [Done] version付きDocument checkpoint、Undo/Redo永続化、世代復旧、障害・プロセス終了テスト（storage 30件）。
- 🟢 [Done] 意味内容hash v1、snapshot／保存receipt／worker明示query、正規化と保存・復旧検証（four/content-hash.md）。
- 🟢 [Done] Tauri asyncホスト接続・window/origin/session認可・3言語エラーDTO（four/tauri-ipc.md）。
- 🟢 [Done] Tauriの取引的surface再接続。候補GPUの準備後にウインドウの生存・サイズと接続世代を確認し、描画スケジューラーと同じ世代を公開する。
- 🔴 [Later] WorkspaceStateと評価World分離。
- ⭕️ [Pending] OS別native surface・GPU喪失、およびWindows／Linuxでのドッキングの実機検証。

- ⭕️ [Pending] 保存の実電源断・容量不足・Windows／Linux durability検証。

- 🟢 [Done] AutosaveDocument：commit／Undo／Redoの自動journal、末尾の最後の正常transaction復旧。
- 🟢 [Done] journal append／圧縮の中断、全切断位置・破損、process exit・追記再開のテスト。
- 🟢 [Done] journal差分transaction prepare/apply、全Document複製廃止、CPU／fsync込み前後比較。
- 🟢 [Done] bounded group commit、1syncで複数revisionを公開、正常prefix復旧・前後性能比較。
- 🟢 [Done] Tauri async接続、有界応答待機・受理後の中断／終了drain。
  最新仕様と制約：four/autosave-journal.md。

最新の差分journal性能と制約：four/journal-staging-performance.md。

Group commit仕様・計測・制約：four/group-commit-performance.md。

- 🟢 [Done] group累積prefixの再検証・再適用を変更ID overlayへ差分化、障害復旧維持、前後性能比較。
- 🟢 [Done] 構造編集の階層検証／隣接表を変更経路・辺の差分へ置換、復旧と性能比較。
  最新のgroup準備仕様・計測：four/group-prefix-performance.md。

最新仕様・性能・残るコスト：four/structure-performance.md。

- 🟢 [Done] Rust Document worker、有界queue、時間／件数batching、session内request結果cache・再送拒否。
- 🟢 [Done] worker7テスト、3言語error、headless実行例。
- 🟢 [Done] Tauri async接続、Rust worker単一所有とrestart再送検証。
- 🟢 [Done] Rust Renderer接続とnative surface lifecycle：worker Scene借用・世代付きtarget・resize／休止／再接続／破棄。
仕様と保証範囲：four/worker.md。

- 🟢 [Done] 永続Document ID、checkpoint／journal v2とv1移行、request/session protocol v1。
- 🟢 [Done] 編集＋receiptの原子的記録、restart／Undo／圧縮後の再送拒否、watermarkと期限切れ。
- 🟢 [Done] Tauri IPC接続、永続window session割当と再送重複排除。
仕様・保証範囲：four/request-protocol.md。

- 🟢 [Done] ProtocolRequest Commitのgroup commit、worker自動併合、1syncで編集＋receiptを公開。
- 🟢 [Done] restart／正常prefix復旧・再送抑止、no-op圧縮中断、fsync回数と前後2組の性能比較。
仕様・実測・制約：[four/protocol-group-performance.md](four/protocol-group-performance.md)。

- 🟢 [Done] worker ProtocolRequest候補prefixの差分検証、受理済み準備結果の直接journal送信。
- 🟢 [Done] 不正候補後のprefix維持・restart重複排除・障害復旧、候補CPU／実workerの前後比較。
最新の仕様・性能：[four/worker-prefix-performance.md](four/worker-prefix-performance.md)。

- 🟢 [Done] 裸Commit worker候補prefixの差分検証、prepared group直接journal送信。
- 🟢 [Done] no-op／transport再送cache／障害復旧維持、候補CPU・実worker前後比較。
最新仕様・実測：[four/bare-prefix-performance.md](four/bare-prefix-performance.md)。

- 🟢 [Done] session lifecycle：明示終了・Active枠再利用・永続終了記録、checkpoint／journal v3とv1／v2移行。
- 🟢 [Done] 終了後／restart／receipt淘汰後の再送抑止、書込／圧縮中断・process exit復旧。
仕様・上限・検証：[four/session-lifecycle.md](four/session-lifecycle.md)。

- 🟢 [Done] 受理済み編集エラー結果の永続化・当時の結果／revisionの再送、失敗時の連番消費。
- 🟢 [Done] checkpoint／journal v4・旧v1〜3移行、restart後の同一結果・重複実行防止・障害復旧。
仕様と受理境界：[four/durable-errors.md](four/durable-errors.md)。

- 🟢 [Done] Tauri MockRuntimeのIPC／native接続17テスト：認可・DTO・共有所有・永続失敗・restart再送・session終了。
- ⭕️ [Pending] 実Wry WebView／OS別IPC設定とGUIの検証。
仕様・接続例：[four/tauri-ipc.md](four/tauri-ipc.md)。

- 🟢 [Done] native wgpu Surface backendとTauri Window接続、Lost／Outdatedの有界再試行、Device Lost／OOMの描画側隔離。
- 🟢 [Done] native lifecycle 5テスト＋実invoke追加2テスト、Scene単一所有・GPU障害後の編集保存・restart再送重複排除。
- ⭕️ [Pending] 実OS surface／Wry表示とDPI・GPU喪失、製品UI全体への統合。
仕様・API・検証境界：[four/native-renderer.md](four/native-renderer.md)。

- 🟢 [Done] native Window callback自動配線、worker公開後のScene変更通知、on-demand redraw scheduler。
- 🟢 [Done] 最新サイズ／camera集約、backpressure時の閉鎖保持、休止・再開、再試行上限・公平な複数target処理。
- 🟢 [Done] 追加6テスト：idle停止・描画中変更・応答破棄・GPU失敗・restart成功／エラー再送と非重複描画。
- ⭕️ [Pending] 実Wry／OSのイベント配送・実GPU表示とexpose／hide-show・DPI検証。
仕様・接続・検証境界：[four/native-redraw.md](four/native-redraw.md)。

- 🟢 [Done] camera CPU計算・互換テスト追加（Rust 3／JS 5）、既存Document／native scheduler回帰を検証。
- 🟢 [Done] 新WASM camera bindingをビルドし、ChromeのMetal WebGPUで焦点距離とview offsetを設定して描画。
仕様と制約：[camera.md](camera.md)。

- 🟢 [Done] geometry・分割flags、checkpoint／journal v6とv1–5移行、content hash v2。
- 🟢 [Done] Box・混在形状の差分描画計画、形状のみの更新・history・末尾復旧・再送、writer unlockの回帰検証。
- 🟢 [Done] 3形状のMetal実GPUテストとChrome WASM／WebGPU表示を確認。
仕様・制約：[geometry.md](geometry.md)。

## MuTracerの設計参照

- 🟢 [Done] 一時配置されたMuTracerの設計資料を確認し、[設計参考方針](mutracer-reference.md)を記録。コード・shader・テスト・生成物・assetは流用せず、配置ディレクトリへの依存も追加しない。
- 🟢 [Done] G03-Bのasset内LOD階層・instance空間階層・bounds差分更新・有界background builderを独立実装。
- 🔴 [Later] G04／G06／G07で構築cache・品質制御・局所編集の設計参考にする。既存の差分更新・gather cache・root／proxy fallbackは維持する。
- ⭕️ [Pending] 同条件の実GPU描画・性能比較。今回MuTracerのビルド・実行・性能測定は行っていない。
