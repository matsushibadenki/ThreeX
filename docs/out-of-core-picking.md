# アセットの範囲限定ピッキング / Out-of-core picking / 外存拾取

`AssetReader::pick` は、呼び出し側が選んだ1つのアセットinstanceについて、ワールド座標のレイと保存済みgeometryの交点を求める。階層境界をチェックし、レイに当たる葉ページだけを読み込む。結果の距離はワールド座標の単位で返す。量子化形式では復号した保存形状を対象とする。

`Exact` は最も近い確定交点またはヒットなし。`Incomplete` は予算超過・破損で未判定の候補が残ることを示し、未判定候補の最短可能距離と、検証できた交点があればその情報を返す。ノード訪問、ページ読み込み、ディスク上のページバイト数を独立に制限し、失敗した読み込みも予算に数える。ハード上限は65,536訪問、128ページ、128 MiB。ページの検証・展開・交差判定は1ページずつ行う。

The synchronous storage API picks one caller-selected instance against its finest stored geometry. A bounded traversal loads only intersected leaf pages. Incomplete results provide the closest possible unresolved distance and any verified hit. The scene-level Rust API adds asynchronous picking as described below. Tauri clients can use the viewport binding below.

同步存储 API 对调用方选择的单个实例执行拾取，只读取射线穿过的叶页面。结果区分确定命中、确定未命中和未完成，并返回未完成候选的最小可能距离。下文的 Rust API 支持场景级异步拾取。Tauri 端使用下文的视口绑定。

```sh
cargo test --offline -p threex-storage picking::tests
```

## シーンの非同期ピッキング / Asynchronous scene picking / 场景异步拾取

`ScenePicker` はビュー単位に作り、既存のinstance空間階層を使って可視アセットinstanceを絞る。検証済みmanifestとファイルを登録し、`submit` でレイを渡す。アセットページの読み込みは別スレッドで行い、ノード・ページ・バイトの予算を候補間で共有する。ワーカーレーンは1本、待機要求は1件。instance索引はSceneリビジョンが変わったときに再構築する。

`poll` は現在のSceneリビジョン・identityと要求世代を検証する。カメラやポインターが変わった場合は `invalidate` を呼ぶ。新しい要求も以前の世代を無効にする。返却時点で古い結果は `Stale` となる。アセット未登録、訪問・読み込み上限、ページ破損で最短候補を確認できない場合には `Incomplete` を返す。

Register authenticated asset bounds and paths, submit a ray, and poll with the current scene. The picker shares the instance broad-phase implementation with rendering and uses one bounded loading lane. Invalidate the ticket generation on view operations; scene edits invalidate delivery through the scene stamp. This API covers asset-backed instances.

注册经过验证的资源边界与路径，提交射线并用当前场景轮询。拾取复用渲染的实例空间索引，使用有界的后台加载线程。视图操作使请求失效，场景编辑通过版本校验拒绝过时结果。当前 API 覆盖关联资源的实例。

```sh
cargo test --offline -p threex-storage asynchronous_scene_pick_filters_instances_and_rejects_stale_results
```

## Tauriの選択操作 / Tauri selection / Tauri 选择

ネイティブホストは認可済みのウインドウ・Document・surfaceにピッキング要求を紐づける。フロントエンドから渡すのはレイと調査トークンだけ。アセットファイルはRustの既存ローダーが検証したメタデータとパスを使う。メタデータがない候補は未確定として扱う。カメラ・ウインドウ寸法・Sceneの変更やsurface差し替え後は古い結果を拒否する。

`bindNativePicking` は既存のWebViewビューポート要素に接続する。呼び出し側は画面座標をワールド座標のレイへ変換し、カメラ操作中など結果を破棄したい時は `invalidate()` を呼ぶ。`statusElement` は任意で、英語・日本語・简体中文の表示を持つ。`onState` に渡る `incomplete` のヒットは暫定値として扱い、`exact` のヒットで選択を確定する。

```js
const selection = bindNativePicking(viewport, {
  invoke,
  documentId: hello.state.document_id,
  rayForPointer,
  statusElement,
  locale: 'ja',
  onState(result) {
    if (result.status === 'exact') setSelectedEntity(result.hit?.entity ?? null);
  },
});
```

The viewport binding starts a pick on click, polls while pending, and passes incomplete or confirmed results to its consumer. Tickets are scoped to the authorized window and native surface.

视口绑定在点击时启动拾取请求，在处理中轮询，并把未完成或已确认的结果交给界面。请求令牌仅适用于已授权的窗口与原生表面。
