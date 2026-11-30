# 静的glTF／GLBの階層アセット取り込み

`threex_storage::gltf_geometry` は既定のシーン、または先頭のシーンから静的三角形を取り込み、`HierarchyBuilder::try_submit` に渡せる `BuildInput` を返す。GLBは単一の内蔵BINチャンクを使用する。JSON glTFは、呼び出し元が取得・デコードしたバッファを宣言順で入力する。取り込み側がURIを解決する処理はない。

親子変換を適用し、反転を含む変換のときは面の向きを反転する。ファイルとバッファの合計、ノード訪問数、頂点数、三角形数に上限がある。三角形リスト、float32の位置と8／16／32ビットの符号なしインデックスを受け付ける。インデックスを省略した三角形リストも扱う。入力の内容ハッシュは後段の生成キャッシュで使われる。

描画用のマテリアル、テクスチャ、アニメーションは取り込み範囲外。必須拡張、sparseアクセサー、スキン、モーフ、三角形リスト以外のトポロジーはエラーを返す。テストでは負のスケール、不正インデックス、上限超過、バッファ差し替え時のハッシュ変更、および階層アセットの生成・再読込を検証する。 [Khronos glTF 2.0](https://registry.khronos.org/glTF/specs/2.0/glTF-2.0.html)

## English

Import a static triangle scene from embedded GLB or JSON glTF with explicitly supplied buffers. The importer bakes world transforms, handles reflected winding, and returns bounded geometry for the native hierarchy builder. Materials, textures, animation, and compressed mesh extensions remain separate.

## 简体中文

支持从内嵌 GLB 或显式提供缓冲区的 JSON glTF 导入静态三角网格。导入过程应用世界变换并处理镜像绕序，在数据量限制内生成原生层次构建器的输入。材质、纹理、动画与压缩网格扩展另行处理。
