> 2026-10-17：現行保存形式はcheckpoint／journal v6、content hash v2。旧v1–5を移行。Plane／Sphere分割数を保持。[仕様](../subdivisions.md)。

# Tauri async接続とIPC境界

🟢 [Done] `threex-tauri-host` はTauri 2の実invoke handler、async command、認可、3言語のエラーDTOを提供する。
Documentの所有者は従来どおりRustのJournalWorkerだけ。Tauriのmanaged stateはworkerへの接続と認可情報を持つ。
複数ウインドウは同じworkerを利用し、DocumentやGPUデータをIPCで複製しない。

## 接続

Rustホストで信頼できる保存先とWindowGrantを決め、`IpcHost::open(root, config).await` を呼ぶ。
`attach(builder, host)` はmanaged stateとinvoke handlerを登録する。Wryを有効にした実アプリの
Builderへ接続できるgeneric Runtime実装であり、このcrate自体はWryやGUIアプリを起動しない。
他のcommandと併用する場合は `invoke_handler()` を統合すること。attachは既存handlerを置き換える。
Remote ACL検査を含むこのhandlerを使い、commandだけを直接generate_handlerへ登録しない。

WebViewからTauriのinvokeを呼ぶ例：

```js
const hello = await invoke('document_ipc', { payload: { type: 'hello', locale: 'ja' } });
const request = {
  type: 'edit', document_id: hello.state.document_id,
  session_id: hello.session_id, sequence: '1',
  action: { type: 'commit', expected_revision: hello.state.revision, commands: bytes },
  locale: 'ja'
};
const result = await invoke('document_ipc', { payload: request });
```

`bytes` は既存64-byte command形式のbyte配列。応答不明時には元のrequest全体を保持して同じ内容を再送する。
再接続時にsession、sequence、expected_revisionを書き換えて再送しない。
同じsessionからの新規編集は呼出側で順序を直列化する。複数windowは別sessionとして競合revisionを検出する。
Inspect、ContentHash、Session、Saveも同じcommandから指定できる。保存先はRustで固定し、IPCにpathはない。

### Saved changes

Documentインスペクターの「⇄」で直近2回の保存を比較する。「⤓」で編集ウインドウから保存できる。比較結果には両方の保存世代番号とDocument revisionを表示する。ジャーナルだけにある未保存の編集は、次の保存で比較対象に入る。

Use the compare button in the docked or floating inspector to compare two saved checkpoints. The read-only panel can inspect the result. The editing window can also save. Expand an object ID to inspect its changed attributes and their previous and current values.

在停靠或浮动的文档检查器中点击“⇄”可比较最近两次保存。展开对象 ID 可以查看属性的前后值。在编辑窗口中点击“⤓”即可保存。

```sh
cargo run --offline -p threex-storage --bin threex-saved-diff -- DOCUMENT_DIRECTORY
cargo run --offline -p threex-storage --bin threex-saved-diff -- DOCUMENT_DIRECTORY 3 4
```

The CLI writes JSON. With no generation arguments, fewer than two retained saves produces `null`. Explicit generation numbers select the exact pair in the supplied order. A missing or corrupt requested generation returns an error. A normal save retains the newest checkpoint and its previous valid checkpoint.

Counts cover all changed objects. Details cover the first 64 changed IDs in numeric order, with the remainder in `omitted_objects`. Asset bindings include persistent ID, decimal revision and content digest. UV materials and textured meshes are counted separately by slot, including changes within an existing slot. Live selection, playback state and request receipts are outside the comparison. The host decodes both checkpoints on a background thread and permits one comparison at a time per Document host.

### Edit proposals

編集権限のあるDocumentインスペクターで「編集提案」を開く。連動するビューポートで対象を選ぶと、そのIDが表示される。ビューポートが未接続のインスペクターでは、対象IDをカンマで区切って入力できる。提案のJSON配列を入力し、「⌕」で前後の値を確認してから「✓」で適用する。

In an editable Document inspector, select an object in the linked viewport and paste a JSON array of proposed edits. An inspector without a linked viewport accepts a list of object IDs. Review the before and after values before applying the changes.

在关联的视口中选择对象，并在可编辑的文档检查器中粘贴编辑提案的 JSON 数组。未关联视口时可以手动输入对象 ID。预览属性的前后值后应用更改。

```json
[
  {"target": 42, "position": [2, 0, -1], "visible": true}
]
```

`review_proposal` accepts `document_id`, `base_revision` and an `edits` array. A linked editor supplies `pick_token` from `proposal_selection`. Rust uses the confirmed hit and its Document revision to scope the review. An editor without a viewport supplies an explicit `selection` array. Each array accepts up to 256 entries. Supported edits are local position, XYZ rotation in radians, scale, RGB color and visibility.

When a viewport is attached to the editor label, the host links it automatically. For separate authorized WebviewWindows, register the route in Rust with `IpcHost::bind_proposal_viewport(editor, viewport)`. An exact hit enables review. A new click, selection clear, or surface replacement invalidates the previous selection even if a pending pick later finishes. After the selection or Document revision changes, select the object again and review a fresh preview.

`approve_proposal` accepts `document_id` and the token. The Document worker assigns the next sequence and applies its retained commands as one durable journal commit and one Undo entry. Retrying the approval token while it is retained uses the same protocol envelope. The worker retains the latest review per editor session in memory. After restart the committed Document is recovered and an old token requires a new preview.

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke --example window_workspace_panels -- --selection-smoke
```

The selection smoke runs native asynchronous ray picking against two fixture assets from a dedicated Wry viewport controller and drives the editor in another WebviewWindow. It verifies approval after reselecting and checks the recovered journal state.

## 認可

- Rust設定に登録したラベルだけを許可。Editorは編集・保存・自分のsession照会、ReadOnlyは読取だけ。
- Tauriが注入したWebviewの実ラベル・所属window・実URLを検査する。本文のラベル／URLは受け付けない。
- WebviewWindowのラベル一致を要求。埋込webviewなど別形態は明示対応まで拒否する。
- アプリorigin `tauri://localhost` と `http(s)://tauri.localhost` を許可。開発originはRust設定のloopback完全一致のみ。
- Tauri ACLがremote frameを拒否する。誤ってremote capabilityを付けた場合もhandlerがRemote contextを拒否する。
  任意remote capabilityを追加しない。フロントエンドは信頼したアプリコードとCSPで運用する。
- Document IDと割当session IDを検査。これらは認証secretではなく、Rustのwindow認可を併用する。
- Rustのrevoke_windowは新規受付を停止する。受理済み処理は完了する。

## async・永続化

起動復旧、std channelの応答待ち、終了joinはspawn_blockingへ分離する。
受付は64件まで、workerの既存有界queue／group commitを維持。満杯はqueue_fullを返す。
受付番号の発行とenqueueを同じ短いlockで直列化し、await中にmutexを保持しない。
応答futureの破棄は受理済み編集を取り消さない。shutdownは新規受付を停止してworkerをdrainする。

`ipc-sessions.json` v1はDocument IDとwindowラベル別のsession IDを保存する。
workerのwriter lock取得後、初回hello前にtemp書込・fsync・rename・directory fsyncで公開する。
最大64ラベル／64KiB、文書不一致・破損・重複sessionは起動失敗とし、黙ってIDを交換しない。
このファイルは文書checkpoint／journalと一緒に保持する。旧manifestがない場合だけ初期割当を行う。
旧sessionを含む再送を新sessionへ自動変換しない。window閉鎖はEndSessionではない。
明示終了後も同じbindingを維持し、過去の再送は既存receipt／watermarkで重複実行を防ぐ。
新sessionへの明示的な再割当UIは未実装。

編集はすべて永続ProtocolRequestを経由する。IPC transport番号はRustで採番し再起動でリセットしてよい。
永続的な重複排除はDocument ID／session ID／sequence／元payloadが担う。
受理済み失敗の結果もv4 journalで保存され、再起動後に当時のエラー・revisionを返す。
ディスク形式は既存v4のまま。

## DTO

version 1のrequestはtype付きenumで未知fieldを拒否する。command byte列は256KiBまで。
この上限はDTO検証の上限であり、TauriがJSONを解析する前の通信サイズ制限ではない。
u64のrevision、sequence、generation、統計値は正規化10進文字列で渡し、JavaScriptの整数丸めを避ける。
負数・指数・小数・先頭ゼロ・範囲外・JSON数値のsequenceは受付前に拒否する。
stateはID、revision、object数、dirty等の小さい状態だけを返す。

ErrorDtoは `code`, `message`, `observed_revision`, `retry`。
英語・日本語・简体中文でmessageを翻訳し、codeと数値契約は共通。
OSの詳細エラーや保存先は公開しない。永続失敗のobserved_revisionは失敗当時の値で、現在値はInspectで読む。
retryはsame_request／new_request／resynchronize／none。受理済み編集失敗はsequenceを消費するため、
修正した新しい編集は次のsequenceを使う。通信／IOの結果不明は元requestの再送で確認する。

## 検証と制約

🟢 [Done] Tauri MockRuntimeの実invoke経路を使う9テスト：複数window共有・保存・再起動再送、
永続エラーの同一DTO、認可／origin／別session／revoke、strict DTOとu64精度、有界待機、
応答破棄とdrain、明示session終了、破損manifest、全worker codeの3言語翻訳。
既存storageの切断位置・破損末尾・process exitテストも回帰実行する。

⭕️ [Pending] 実Wry WebView／OS別capability・CSP運用、native surfaceの実OS表示、
ドッキング／フローティングUI、実電源断。MockRuntimeは実ウインドウやGPUの検証ではない。

English: Tauri async IPC shares one Rust-owned Document worker, authorizes the actual caller,
and preserves durable request identity across restart. Errors have stable codes and localized messages.
简体中文：Tauri异步IPC共享Rust持有的Document worker，验证实际调用窗口，重启后保留请求去重。
错误代码稳定，消息支持英语、日语和简体中文。实际WebView与GPU验证仍待完成。

🟢 [Done] Rust Renderer／native surface接続・世代付きlifecycleとworker Scene借用：[仕様・検証](native-renderer.md)。実OS／GPU表示は⭕️ [Pending]。

🟢 [Done] native Windowイベント自動配線とon-demand redraw scheduler：[仕様・検証](native-redraw.md)。実OS／GPUイベント・表示は⭕️ [Pending]。

## ワークスペースパネル／Workspace panels／工作区面板

Rust側で `WorkspacePanels::new` にワークスペースとパネルのラベル、同梱ページ、タイトルを登録し、Tauriの managed state に追加する。各ラベルの Document は従来どおり `HostConfig.windows` で認可する。Documentインスペクターには読み取り専用権限を付与する。既存の独自ハンドラーと合成する場合は `invoke_handler()` と `WorkspacePanels::on_window_event` を接続する。`attach` は両方を登録する。

Use `mountWorkspacePanel` for the dock and float controls. The workspace collapses the panel content when Rust opens a standalone `WebviewWindow`. Docking or closing that window restores the workspace content. Read current state through `document_ipc` when mounting or docking. The host retains the same worker, revision, and request history throughout.

停靠和浮动只改变面板的显示位置。浮动窗口独立创建，关闭后主工作区会恢复面板。文档状态保存在 Rust 中，界面可以使用英语、日语和简体中文。

独立したWryウインドウで確認するには以下を実行する。引数を既存または新規のDocumentディレクトリに変更すると、検証ロジックなしでインスペクターを開ける。

```sh
cargo run -p threex-tauri-host --features native-gpu-smoke --example window_workspace_panels -- --smoke
```

macOSの実Wryウインドウで、フローティング先とワークスペースの両方からの再ドッキング、ネイティブウインドウを閉じたときの復帰、再度の切り離しを確認した。未保存の2件の編集は同じDocument IDとrevisionで参照でき、2件目を再送しても重複適用されなかった。

### パネルレイアウトの保存と復元

`WorkspacePanels::with_layout_file` にアプリが管理するディレクトリ内の保存先を渡す。Tauriのセットアップでワークスペースを作成した後に `restore(app.handle())` を呼ぶ。既存の実行イベントハンドラーがある場合は、そこから `WorkspacePanels::on_run_event` にイベントを渡す。ウインドウイベントは従来の `on_window_event` で受け取る。

レイアウトにはドッキング状態、フローティングウインドウの物理座標とコンテンツサイズを保存する。移動・リサイズの通知が250ミリ秒途切れると、バックグラウンドで最新の値をファイルに反映する。配置変更・通常終了時にも保存する。保存された矩形が現在のディスプレイの作業領域に収まらない場合は中央に開く。ファイルが未作成、破損、または未対応のバージョンの場合は既定のドッキング状態を使う。

フローティング状態で終了し、再起動後に同じアセットジョブを一覧から再開する検証と、再ドッキング後の再起動検証を実行できる。

```sh
cargo run -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dock-layout
```

macOSの実Wryで、フローティングウインドウの座標 `(144, 179)` とコンテンツサイズ `390 × 350` の一致を確認した。復元した一覧から同じ解析ジョブを処理済み2ページの状態で再開し、全256ページを完了した。ドッキング後の再起動ではパネルをワークスペース内に復元し、完了済みジョブを表示した。

自動保存と強制終了を検証するには `--dock-layout-crash` を指定する。レイアウトファイルに移動・リサイズ後の値が現れ、解析の2ページ目が書き込み途中にある時点で、テスト用アプリを強制終了する。再起動前に確定済み1ページ目の入力を壊し、再処理に頼らず未確定ページから完了できることを確認する。

置き換え直前の障害を検証するには `--dock-layout-before-replace` を指定する。最初の位置・サイズが自動保存されたことを確認してから再度移動・リサイズする。2回目の一時ファイルを同期して閉じた直後、最終ファイルへ置き換える前に保存スレッドを止める。確定ファイルには最初の値、一時ファイルには2回目の値があることを確認し、解析の2ページ目を書き込み中のテスト用アプリを強制終了する。

置き換え直後の障害を検証するには `--dock-layout-after-replace` を指定する。2回目の移動・リサイズで最終ファイルを置き換えた直後、親ディレクトリを同期する前に保存スレッドを止める。最終ファイルが2回目の値になり、一時名が消えたことを確認して、解析の2ページ目を書き込み中の実Wryアプリを強制終了する。再起動後は2回目の位置・サイズが戻り、解析を一覧から未確定ページだけで再開できることを確認する。

置き換えが失われる状態は `--dock-layout-rollback` で検証する。置き換え直前に確定ファイルのバイト列をテスト用に退避し、置き換え直後・親ディレクトリ同期前に実Wryアプリを強制終了する。終了後、テスト用ディレクトリの最終ファイルを退避したバイト列へ戻して、再起動時に以前の位置・サイズが選ばれることを確認する。解析は一覧から再開し、確定済み1ページ目を保持して未確定ページのみを処理する。

最終ファイルが失われて一時名だけが残る状態は `--dock-layout-staged-only` で検証する。最終名への置き換え直後・親ディレクトリ同期前に実Wryアプリを強制終了する。終了後、テスト用ディレクトリで最終ファイルを元の一時名に戻す。再起動時には独立したジョブウインドウが開かず、既定のドッキング状態で一覧を表示することと、一時ファイルが読み込みに使われず、確定済み1ページ目を保持して未確定ページだけで解析を再開できることを確認する。

最終ファイルと一時ファイルの両方が失われる状態は `--dock-layout-lost-both` で検証する。最終名への置き換え直後・親ディレクトリ同期前に、解析の2ページ目を書き込み中の実Wryアプリを強制終了する。置き換えで一時名が消えたことを確認し、テスト用ディレクトリから最終ファイルを取り除く。既定のドッキング状態で再起動し、確定済み1ページ目を保持して一覧から未確定ページのみを処理する。

最終ファイルの内容だけが破損する状態は `--dock-layout-corrupt-final` で検証する。置き換え直後・親ディレクトリ同期前に解析を実行中のアプリを強制終了し、テスト用の最終ファイルの先頭1バイトを書き換える。ファイル名と長さを保った状態で再起動し、既定のドッキング状態で一覧から解析を再開する。確定済み1ページ目が保持され、未確定ページだけを処理できることを確認する。

JSONが途中で切れる状態は `--dock-layout-truncated-final` で検証する。置き換え直後・親ディレクトリ同期前に解析を実行中の実Wryアプリを強制終了し、テスト用の最終ファイルをウインドウ幅の値の途中で切り詰める。ファイル名を保持し、JSONパーサーが入力途中の終端を検出することを確認する。再起動時には既定のドッキング状態で一覧を開き、確定済み1ページ目を保持して未確定ページのみを処理する。

最終ファイルが0バイトになる状態は `--dock-layout-empty-final` で検証する。置き換え直後・親ディレクトリ同期前に解析を実行中の実Wryアプリを強制終了し、テスト用の最終ファイル名を残して内容を空にする。再起動後、既定のドッキング状態で一覧を開き、確定済み1ページ目を保持して未確定ページのみを処理できることを確認する。

有効なJSONのバージョン番号だけが未対応になる状態は `--dock-layout-unsupported-version` で検証する。置き換え直後・親ディレクトリ同期前に解析を実行中の実Wryアプリを強制終了し、テスト用の最終ファイルの `version` を `1` から `2` に変更する。配置とウインドウ座標・サイズが同じ有効なJSONを与え、再起動後は既定のドッキング状態の一覧から、確定済み1ページ目を保持して未確定ページのみを処理できることを確認する。

必須の `panels` だけが欠落する状態は `--dock-layout-missing-panels` で検証する。置き換え直後・親ディレクトリ同期前に解析中の実Wryアプリを強制終了し、テスト用の最終ファイルから `panels` だけを取り除く。対応する `version: 1` と有効なJSONを保持した状態で再起動し、既定のドッキング状態の一覧から、確定済み1ページ目を保持して未確定ページのみを処理できることを確認する。

`panels` が配列になる状態は `--dock-layout-array-panels` で検証する。置き換え直後・親ディレクトリ同期前に解析中の実Wryアプリを強制終了し、テスト用最終ファイルの `panels` を元のオブジェクトを要素とする配列に変える。有効なJSONと対応バージョンを保持した状態で再起動し、既定のドッキング状態の一覧から、確定済み1ページ目を保持して未確定ページのみを処理できることを確認する。

`panels` が `null` になる状態は `--dock-layout-null-panels` で検証する。置き換え直後・親ディレクトリ同期前に解析中の実Wryアプリを強制終了し、テスト用最終ファイルの `panels` だけを `null` に変える。有効なJSONと対応バージョンを保持した状態で再起動し、既定のドッキング状態の一覧から、確定済み1ページ目を保持して未確定ページのみを処理できることを確認する。

`panels` が文字列になる状態は `--dock-layout-string-panels` で検証する。置き換え直後・親ディレクトリ同期前に解析中の実Wryアプリを強制終了し、テスト用最終ファイルの `panels` だけを、元のオブジェクトをJSON化した文字列に変える。有効なJSONと対応バージョンを保持した状態で再起動し、既定のドッキング状態の一覧から、確定済み1ページ目を保持して未確定ページのみを処理できることを確認する。

`panels` が数値になる状態は `--dock-layout-numeric-panels` で検証する。置き換え直後・親ディレクトリ同期前に解析中の実Wryアプリを強制終了し、テスト用最終ファイルの `panels` だけを数値 `42` に変える。有効なJSONと対応バージョンを保持した状態で再起動し、既定のドッキング状態の一覧から、確定済み1ページ目を保持して未確定ページのみを処理できることを確認する。

`panels` が真偽値になる状態は `--dock-layout-boolean-panels` で検証する。置き換え直後・親ディレクトリ同期前に解析中の実Wryアプリを強制終了し、有効なJSONと対応バージョンを保ったまま `panels` だけを `true` または `false` に変える。それぞれ再起動後に既定のドッキング状態で一覧を開き、確定済み1ページ目を保持して未確定ページのみを処理できることを確認する。

対象パネルの必須項目 `floating` が欠落する状態は `--dock-layout-missing-floating` で検証する。置き換え直後・親ディレクトリ同期前に解析中の実Wryアプリを強制終了し、テスト用最終ファイルの `panels.asset-jobs.floating` だけを削除する。対応バージョンと有効なJSON、対象パネルの位置・サイズを保持した状態で再起動し、既定のドッキング状態で一覧から解析を再開する。確定済み1ページ目を保持し、未確定ページのみを処理できることを確認する。

対象パネルの `floating` が文字列の `"true"` になる状態は `--dock-layout-string-floating` で検証する。置き換え直後・親ディレクトリ同期前に解析中の実Wryアプリを強制終了し、テスト用最終ファイルの `panels.asset-jobs.floating` だけを書き換える。対応バージョンと有効なJSON、対象パネルの位置・サイズを保持した状態で再起動し、既定のドッキング状態の一覧から確定済み1ページ目を保持して未確定ページだけを処理できることを確認する。

対象パネルの `floating` が数値の `1` になる状態は `--dock-layout-numeric-floating` で検証する。置き換え直後・親ディレクトリ同期前に解析中の実Wryアプリを強制終了し、テスト用最終ファイルの `panels.asset-jobs.floating` だけを数値に変える。有効なJSONと対応バージョンを保持した状態で再起動し、既定のドッキング状態の一覧から、確定済み1ページ目を保持して未確定ページのみを処理できることを確認する。

対象パネルの `floating` が `null` になる状態は `--dock-layout-null-floating` で検証する。置き換え直後・親ディレクトリ同期前に解析中の実Wryアプリを強制終了し、有効なJSONと対応バージョンを保ったまま、テスト用最終ファイルの `panels.asset-jobs.floating` だけを `null` に変える。再起動後は既定のドッキング状態で一覧を開き、確定済み1ページ目を保持して未確定ページのみを処理できることを確認する。

対象パネルの `floating` が配列になる状態は `--dock-layout-array-floating` で検証する。置き換え直後・親ディレクトリ同期前に解析中の実Wryアプリを強制終了し、有効なJSONと対応バージョンを保ったまま、テスト用最終ファイルの `panels.asset-jobs.floating` だけを `[true]` に変える。再起動後は既定のドッキング状態で一覧を開き、確定済み1ページ目を保持して未確定ページのみを処理できることを確認する。

対象パネルの `floating` がオブジェクトになる状態は `--dock-layout-object-floating` で検証する。置き換え直後・親ディレクトリ同期前に解析中の実Wryアプリを強制終了し、有効なJSONと対応バージョンを保ったまま、テスト用最終ファイルの `panels.asset-jobs.floating` だけを `{"value": true}` に変える。再起動後は既定のドッキング状態で一覧を開き、確定済み1ページ目を保持して未確定ページのみを処理できることを確認する。

対象パネルの `bounds` が文字列になる状態は `--dock-layout-string-bounds` で検証する。置き換え直後・親ディレクトリ同期前に解析中の実Wryアプリを強制終了し、テスト用最終ファイルの `panels.asset-jobs.bounds` だけを元の座標・サイズをJSON化した文字列に変える。有効なJSON、対応バージョン、`floating: true` を保った状態で再起動し、既定のドッキング状態の一覧から、確定済み1ページ目を保持して未確定ページだけを処理できることを確認する。

対象パネルの `bounds` が数値になる状態は `--dock-layout-numeric-bounds` で検証する。置き換え直後・親ディレクトリ同期前に解析中の実Wryアプリを強制終了し、テスト用最終ファイルの `panels.asset-jobs.bounds` だけを数値 `42` に変える。有効なJSON、対応バージョン、`floating: true` を保った状態で再起動し、既定のドッキング状態で一覧を開く。確定済み1ページ目を保持して未確定ページだけを処理できることを確認する。
