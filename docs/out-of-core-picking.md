# アセットの範囲限定ピッキング / Out-of-core picking / 外存拾取

`AssetReader::pick` は、呼び出し側が選んだ1つのアセットinstanceについて、ワールド座標のレイと保存済みgeometryの交点を求める。階層境界をチェックし、レイに当たる葉ページだけを読み込む。結果の距離はワールド座標の単位で返す。量子化形式では復号した保存形状を対象とする。

`Exact` は最も近い確定交点またはヒットなし。`Incomplete` は予算超過・破損で未判定の候補が残ることを示し、未判定候補の最短可能距離と、検証できた交点があればその情報を返す。ノード訪問、ページ読み込み、ディスク上のページバイト数を独立に制限し、失敗した読み込みも予算に数える。ハード上限は65,536訪問、128ページ、128 MiB。ページの検証・展開・交差判定は1ページずつ行う。

The synchronous storage API picks one caller-selected instance against its finest stored geometry. A bounded traversal loads only intersected leaf pages. Incomplete results provide the closest possible unresolved distance and any verified hit. Scene-wide candidate selection and asynchronous UI delivery remain roadmap work.

同步存储 API 对调用方选择的单个实例执行拾取，只读取射线穿过的叶页面。结果区分确定命中、确定未命中和未完成，并返回未完成候选的最小可能距离。全场景候选筛选和异步 UI 传递仍在路线图中。

```sh
cargo test --offline -p threex-storage picking::tests
```
