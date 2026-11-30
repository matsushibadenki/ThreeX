# Geometryページの部分編集 / Partial geometry edits / 几何页面局部编辑

`HierarchyAssetReader::prepare_edit` は葉ページの差し替えから差分ドラフトを作る。変更した葉とその祖先だけを再生成し、祖先の再生成に必要な未変更の子ページを読み込む。未変更の子部分木を葉まで走査する必要はない。ドラフトに含まれないページは、元のアセット参照とページ番号で特定できる。

編集は既存の木と各葉の境界内で行う。祖先の誤差は子の最大誤差に今回の簡略化誤差を加え、上向きに丸める。ページ数、読み込み回数、三角形数、簡略化の試行回数に上限を設ける。生成時点ではファイルやDocumentを更新しない。新しいアセットrevisionには下記の公開APIを使う。Documentから参照するには下記の有効化取引を使う。

The offline API regenerates edited leaves and their ancestors. Unchanged pages are referenced through the immutable source asset. An ancestor reads only the immediate child pages needed to rebuild its geometry. The draft keeps the existing hierarchy and bounds, applies explicit work budgets, and is available for a subsequent publication step.

离线 API 仅重新生成被编辑的叶页面及其祖先。未修改页面继续引用不可变的源资源。祖先只读取重建所需的直接子页面。草稿保留现有层级和边界，受显式预算约束，供后续发布。

```sh
cargo test --offline -p threex-storage sparse_edit_regenerates_only_leaf_and_ancestors
```

## 不変revisionの公開 / Immutable publication / 不可变版本发布

`AssetRevisionStore::publish` はページをSHA-256で識別し、同じストア内のrevision間で同じページファイルを共有する。従来の単一ファイルから最初に公開するときは、ページを標準の展開済み表現で取り込む。共有済みの未変更ページは再エンコードせず、同じハッシュを参照する。

すべての参照ページと階層を検証し、ページを同期した後にだけ、最終manifestを原子的かつ上書きなしで公開する。描画ローダーは最終manifestがあるrevisionだけを開く。中断後には参照されないページやステージングファイルが残り得る。既存revisionは引き続き読み込める。

The renderer's asset reader opens a shared revision only after its verified manifest is published. Identical pages are stored once per revision store. The original packed file remains readable and importing it can create canonical raw blobs.

渲染加载器仅打开已发布并验证清单的版本。同一存储中的相同页面共用文件。首次从单文件导入时可创建标准原始页面，原文件仍可读取。

```sh
cargo test --offline -p threex-storage revision_marker_is_atomic_and_unchanged_pages_share_storage
```

## Documentからの有効化 / Document activation / 在 Document 中启用

`AssetRevisionStore::for_document` はDocumentディレクトリの `assets` を使う。先にrevisionを公開し、続いて信頼されたRust側から `WorkerAction::ActivateAssetRevision` または `AutosaveDocument::request_asset_revision` を呼ぶ。対象エンティティのasset IDを維持し、revisionを進める。公開済みmanifestを認証してルートページが読めることを確認し、公開先を同期してから通常のbind命令をjournalへ耐久化する。

未公開のrevisionを指定してもDocumentとセッション番号は進まない。公開後に同じ要求を再試行できる。受理済みの再送は既存の永続receiptを返し、Undo後も再適用しない。既存のパス指定型ローダーには `AssetRevisionStore::path` を渡せる。旧revisionはUndoなどのために保管する。

The trusted Rust activation request authenticates the final manifest and verifies that the root page can be read before journaling the binding. An unpublished revision leaves the request sequence available for retry. Durable replays return the original receipt, including after undo or restart.

Rust 端在写入绑定日志前校验最终清单和可读的根页面。未发布版本不会消耗会话序号，可在发布后重试。重启或撤销后重发已接受的请求仍返回原回执。

## Revisionのガベージコレクション / Revision GC / 版本回收

ネイティブの信頼されたRustから `WorkerAction::CollectAssetRevisions` を要求する。Documentの現行参照、Undo／Redo、保持中の保存checkpointとjournalの起点、アセットjob、アクティブな描画surfaceとGPU退役待ちを保護する。共有ページは、保護されたrevisionが1つでも参照していれば回収しない。

Documentの外で作業する場合は `AssetRevisionStore::lease` で必要なrevisionを保持する。公開からDocumentへの有効化まで時間があく場合は `publish_pinned` を使い、有効化後にリースを解放する。管理ストアを開いたreaderとキューに入ったピッキングもリースを保持する。公開・読み込み開始とGCの印付けはファイルロックで調整する。

GCは参照の確認が終わってから不要なmanifestを退役し、同期した後に未参照のページを回収する。退役済みrevision番号の再利用を防ぐため小さなマーカーを残す。中断された公開の一時ファイルは現行の回収対象外。

The native worker protects the current document, history, checkpoints, jobs, render surfaces and GPU retirement. Readers and external jobs can pin revisions. A blob is removed only after every referencing revision has been retired. Collected revision numbers remain reserved.

原生工作进程保护当前文档、历史、检查点、任务与 GPU 渲染引用。读取及外部任务可通过租约保留版本。共享页面只有在没有保留版本引用时才会删除，已回收的版本号不可复用。

## ページ単位の解析と出力 / Page batch / 分页批处理

`AssetBatch::open` は不変アセットの `AssetReader`、出力先、モード、作業メモリ上限を受け取る。`run(max_pages, cancelled)` は葉ページだけを最大指定数処理し、ページ間で中断を確認する。`progress()` は完了ページ数・総ページ数・頂点数・三角形数・表面積を返す。頂点数はページ単位の合計で、ページ境界の共有頂点は重複して数える。表面積は保存geometryのアセット座標系で算出する。

エクスポートは各葉を独立したWavefront OBJとして出力し、インデックスはファイル内で1から始まる。書き込みを同期してからページの最終名を原子的に公開する。再開時はrevision・出力モードに紐づいた確定済みファイルのヘッダー・長さ・チェックサムから進捗を復元し、元のページを再読み込みしない。メモリ上限は保持済みmetadata、1ページの入力と展開、作業バッファの見積もりを対象とする。

Process one leaf at a time with a bounded memory estimate, record progress at durable page boundaries, and resume without re-reading committed source pages. OBJ export produces independent page files. Vertex counts include duplicates across pages.

逐页处理叶节点并检查内存预算；在每页持久化后记录进度。恢复时不重新读取已提交的源页面。OBJ 导出为独立的页面文件，顶点统计包含跨页重复项。

```sh
cargo test --offline -p threex-storage page_batches_resume_without_reading_committed_pages
```

## Tauriジョブ / Tauri jobs / Tauri 任务

信頼されたRust側で `IpcHost::register_asset_batch` に入力アセット、出力先、モード、メモリ上限を登録する。WebViewからは認可されたDocument IDとジョブIDで `inspect`、`resume`、`pause` を要求できる。Rust側のネイティブレーンは1本。中断はページ境界で成立し、進捗と出力は残る。登録はDocumentのストレージに永続化する。再起動時は信頼されたRust側で `IpcHost::asset_batch_ids` を使って同じウインドウに割り当てられたIDを取得できる。確定済み出力から進捗を復元した状態で待機し、再開操作で残りを処理する。

`bindNativeAssetBatch` は既存WebViewの進捗要素と中断・再開ボタンに接続する。英語、日本語、简体中文を選べる。

```js
bindNativeAssetBatch({
  invoke, documentId, job, progressElement, statusElement, pauseButton, resumeButton,
  locale: 'ja',
});
```

Trusted Rust registers paths and the memory limit. The authorized WebView controls its job by ID. The trusted host discovers the same durable job IDs after restart. Progress is restored from committed outputs before resume. The UI binding updates a progress element and provides pause/resume controls.

由可信 Rust 端注册路径和内存限制，授权 WebView 通过任务 ID 查看进度、暂停或继续。重启后可获取原来的任务 ID，并在继续前从已提交的输出恢复进度。界面绑定提供进度和暂停、继续按钮。

```sh
cargo test --offline -p threex-tauri-host native_asset_batch_pauses_and_reuses_committed_output
npm test
```

### 実ウインドウでの再起動検証 / Native window restart test / 原生窗口重启测试

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke --example window_asset_batch
```

macOSの独立したTauri WebviewWindowで、実際のボタンと進捗要素を自動操作する。解析とOBJ出力をそれぞれ途中で中断し、アプリを終了する。各入力の確定済みページを破損させてから別プロセスで再開し、両方とも1,536ページまで完了することを確認する。4 MiBの作業予算では完了し、64バイトの予算ではページ処理や出力の作成前に拒否される。予算はバッチ作業メモリの見積もりに適用される。

The test drives the controls in a real macOS WebviewWindow, pauses both jobs, and exits. It corrupts every committed source page, then relaunches the app. Both jobs must reach 1,536 pages under the 4 MiB working budget. A separate 64-byte budget must reject the job before processing or creating output.

测试在 macOS 原生 WebviewWindow 中操作按钮，暂停两个任务后退出。破坏各任务已提交的源页面，再启动应用。两个任务必须在 4 MiB 工作预算下完成全部 1,536 页。64 字节预算必须在处理页面或创建输出前拒绝任务。

### 実行中の強制終了 / Forced termination / 运行中强制终止

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke --example window_asset_batch -- --crash
```

解析とOBJ出力を別々のWebviewWindowプロセスで開始する。各ウインドウが処理中の進捗を表示したら、親プロセスが `SIGKILL` を送り、終了後に確定済みの出力ページを数える。そのページに対応する入力をすべて破損させてから再起動し、両ジョブが4 MiBの作業予算で全1,536ページを完了することと、64バイトの予算では処理・出力作成前に拒否されることを確認する。

The harness sends `SIGKILL` to each app process after its WebviewWindow shows active progress. It counts committed outputs after termination, corrupts the corresponding inputs, and relaunches. Both jobs must complete under the 4 MiB working budget, and a separate 64-byte check must reject work before processing or creating output.

WebviewWindow 显示运行进度后，测试向各应用进程发送 `SIGKILL`。终止后统计已提交的输出，破坏对应输入并重启。两个任务都必须在 4 MiB 工作预算下完成。另用 64 字节预算确认任务在处理页面或创建输出前被拒绝。

### ページ確定境界での強制終了 / Crash at the page commit boundary / 页面提交边界的强制终止

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke --example window_asset_batch -- --crash-boundaries
```

解析とOBJ出力のそれぞれを、2ページ目の暫定ヘッダーを書いた時点と、最終名を公開してディレクトリを同期した直後に停止させる。いずれも一時ファイルを残した状態で `SIGKILL` し、確定済み出力がそれぞれ1ページと2ページであることを確認する。確定済みページに対応する入力を破損させてから独立したWebviewWindowで再開し、4 MiBの作業予算で全1,536ページを完了する。64バイトの予算ではページ処理・出力作成前に拒否される。

For each job, the smoke test sends `SIGKILL` with the second page's temporary file present, first after writing its provisional header and then in a separate run after syncing its published output. It verifies that one or two pages were committed, respectively, corrupts those source pages, and relaunches the WebviewWindow. Both jobs must reach 1,536 pages under the 4 MiB working budget. A separate 64-byte check rejects work before processing or creating output.

测试在第二页临时文件仍存在时发送 `SIGKILL`，分别覆盖临时页头写入后和最终输出同步后。确认已提交页数分别为一页和两页，破坏对应源页面后重启独立窗口。两个任务都必须在 4 MiB 工作预算下完成 1,536 页，64 字节预算则必须在处理或创建输出前拒绝任务。

再開時は出力の排他ロックを取得し、ジョブの識別情報を検証してから、予約済みの `.stage-<pid>-<sequence>` 名に一致する通常ファイルを回収する。確定済みページと同じ実体を指す一時ハードリンクも、一時名だけを削除する。上記の検証は、両境界で残った一時名の消滅、確定済み出力の内容の保持、無関係なファイル・ディレクトリ・シンボリックリンクの保持も確認する。

On restart, the batch validates its output identity under the exclusive lock, then unlinks regular files in its reserved staging namespace. The same smoke test checks that abandoned staging names disappear and committed outputs and unrelated entries survive.

重启时先获取输出目录的排他锁并验证任务标识，再清理保留命名空间中的普通临时文件。同一测试确认残留临时名称已删除，已提交输出和无关目录项仍保留。


`--crash-boundaries` は最初に一度だけジョブを登録する。以降のWebviewWindowプロセスは保存されたIDを取得し、再開ボタンを押す前に確定済みページ数を表示できることを検証する。登録の保存と削除は一時ファイルの同期、置き換え、ディレクトリ同期の順で確定する。`release` は登録だけを削除し、出力を保持する。

The crash-boundary test registers jobs once. Relaunched WebviewWindows discover their existing IDs and display the committed count before resuming. Releasing a job removes its registration and preserves its outputs.

边界崩溃测试只注册一次任务。重启后的 WebviewWindow 使用原任务 ID，并在继续前显示已提交的页数。释放任务只删除注册记录，保留输出。

### ジョブ一覧ウインドウ / Job list window / 任务列表窗口

独立した `asset-jobs` WebviewWindowでは `mountNativeAssetJobs` を使い、Document IDとウインドウラベルで認可されたジョブの種別、状態、ページ進捗を表示する。Rust側でこのラベルにジョブを登録する。IPCの `list_asset_batches` は入出力パスを返さない。一覧から中断・再開・登録解除ができ、登録解除は確定済み出力を保持する。

Use `mountNativeAssetJobs` in a dedicated WebviewWindow and register jobs for that window label in Rust. The list shows mode, state and page progress. Pause, resume and unregister are available per job. Unregistering preserves committed files.

在独立的 WebviewWindow 中挂载 `mountNativeAssetJobs`，并在 Rust 中为该窗口标签注册任务。列表显示处理类型、状态和页数进度，可逐项暂停、继续或取消注册。取消注册保留已提交的文件。

`--crash-boundaries` は実ウインドウでジョブの進捗を確認して再開し、完了後に一覧から登録を解除する。さらにアプリを起動して一覧が空であることを確認し、解除前後で全出力ページの内容を比較する。4 MiBの作業予算と64バイトでの拒否も同じテストで確認する。

### 選択中のアセットから新規登録 / Register from selection / 注册选中的资产

デスクトップの `asset-job-dialog` 機能を有効にする。`threex_tauri_host::attach` はダイアログプラグインを初期化する。独自のBuilderでIPCハンドラーを組み合わせる場合は `tauri_plugin_dialog::init()` を登録する。Rust側で `IpcHost::set_asset_batch_selection` に対象ウインドウ、入力アセットのrevisionと作業メモリ上限を渡し、ジョブ一覧を `registration: true` でマウントする。解析結果はDocumentストレージ内に、OBJ出力はネイティブダイアログで選んだフォルダ内のジョブ専用サブフォルダに保存する。ダイアログをキャンセルした場合は登録しない。再起動後は元の選択を復元しなくても、永続ジョブを一覧から再開できる。

Enable `asset-job-dialog`, publish the current asset with `IpcHost::set_asset_batch_selection` and mount the list with `registration: true`. Analysis writes within Document storage. OBJ export uses a per-job subdirectory of the folder selected in the native dialog. Restarted jobs resume without restoring the editor selection.

启用 `asset-job-dialog`，由 Rust 发布选中的资产，并以 `registration: true` 挂载任务列表。分析写入文档存储，OBJ 写入原生对话框所选文件夹中的任务子目录。重启后可从列表继续，无需恢复编辑器选择。

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --register
```

表示された検証用フォルダをネイティブダイアログで選ぶ。両ジョブは一覧から途中で中断された後に別プロセスで再起動され、再登録せずに4 MiBの作業予算で全512ページまで再開する。

### ビューポート連動 / Viewport selection / 视口选择联动

信頼されたRust側で `host.bind_asset_batch_viewport("viewport", "asset-jobs", memory_limit)` を設定し、ビューポートには `bindNativePicking`、ジョブウインドウには `mountNativeAssetJobs({ …, registration: true })` を使う。ジョブ一覧は確定ピックのアセットIDとrevisionを表示する。新しいクリックはRust側で以前の選択を解除する。一覧は次回の状態取得で表示とボタンを更新し、更新前の登録操作もRust側で現在の選択を照合する。Escapeまたは `invalidate()` はRust側の選択も解除する。ダイアログで出力先を確定しても、開始時の選択が失効していれば登録は拒否される。

Configure the viewport-to-jobs link in Rust. The jobs window displays the asset from an exact pick. Escape clears the Rust selection, and the destination callback checks the selection again before committing a job. The configured working memory cap is preserved.

在 Rust 中配置视口和任务窗口的关联。任务列表显示已确认的资产。按 Escape 清除 Rust 端选择，确认输出位置后再次检查选择是否有效，注册时沿用工作内存上限。

```sh
cargo test --offline -p threex-tauri-host --features asset-job-dialog trusted_asset_load_drives_only_its_target_redraw_without_document_edit
npm test
```

TauriのIPCテストでは、別ウインドウに実際のRustピッキング結果を読み出し、解除後の遅延ピックと、ダイアログの確定処理までに別アセットへ切り替わるケースで登録が増えないことを確認する。ダイアログ後の確定処理はRust内で呼び出し、OSのダイアログ操作はシミュレートする。

### ネイティブダイアログ表示中の選択変更 / Selection changes while the native dialog is open / 原生对话框打开时更改选择

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-selection
```

ビューポートとジョブ一覧を別々のWebviewWindowで開く。テストはアセットAをピックしてネイティブダイアログを開き、3秒後にビューポート側で選択解除またはアセットBへのピックを実行する。両ケースで、コンソールに表示された検証用フォルダをダイアログで選び、表示後に3秒以上経過してから確定する。テストは選択変更が登録応答より前に一覧へ届いたこと、応答が `asset_selection_changed` であること、永続ジョブ一覧とOBJ出力先が空であることを確認する。続けてアセットBを解析し、4 MiBでの完了と64バイトでの拒否を検証する。表示には検証用バックエンドを使い、ピックはRustの通常経路を通す。

The test opens separate viewport and jobs WebviewWindows and uses the OS folder picker. Confirm the printed test folder in both dialogs after the viewport has had at least three seconds to clear or switch the selection. Stale registration must fail and leave the destination empty. The follow-up analysis checks completion at 4 MiB and rejection at 64 bytes.

测试在独立的视口窗口和任务窗口中使用系统文件夹对话框。两次都选择终端显示的测试目录，并在视口清除或切换选择后确认。旧资产的注册必须被拒绝，输出目录保持为空。后续分析验证 4 MiB 预算下完成、64 字节预算下拒绝。

### 選択変更後の再試行 / Retry after selection changes / 更改选择后重试

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry
```

1回目はダイアログ表示から3秒以上待ち、コンソールの `rejected` フォルダを選ぶ。選択変更による拒否を受け取ると、ジョブ一覧からアセットBのダイアログを開き直す。2回目は `accepted` フォルダを選ぶ。テストはOBJ出力を途中で中断してアプリを再起動し、同じジョブIDと途中経過が一覧に復元されることを確認する。確定済みページの入力をあえて破損させてから再開し、既存出力が変化せずに256ページを完了すること、新しいアセットだけが永続登録され、作業メモリ予算が4 MiBであることを検証する。

Confirm the printed `rejected` folder in the first picker after the viewport switches assets. In the second picker choose `accepted`. The test pauses export, restarts the app, and resumes from the visible saved progress. It checks that only the replacement asset is registered, committed pages are reused and the 4 MiB budget persists.

首次对话框在视口切换资产后选择 `rejected` 文件夹，重试时选择 `accepted`。测试暂停导出并重启，从列表中的持久进度继续。它验证注册表只包含新资产、复用已提交页面，并保留 4 MiB 工作内存预算。

### 再試行したOBJ出力の強制終了 / Crash after retrying OBJ export / OBJ 重试后的强制终止

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-crash
```

ネイティブダイアログの操作は上記の再試行テストと同じ。新しいアセットの1ページ目が確定し、2ページ目の一時ファイルに暫定ヘッダーを書いた時点で、テストがアプリを `SIGKILL` する。確定済みの入力ページを破損させて再起動し、独立したジョブ一覧で同じジョブと1ページ分の進捗を確認する。再開後は一時ファイルを回収し、元の出力を保持したまま2ページ目から全256ページまで進む。登録と出力は新しいアセット・出力先に限られ、作業メモリ予算は4 MiBのまま。

After the second picker, the test kills the app while staging page two. It corrupts the committed source page, restarts, and resumes from the job list. It verifies the saved asset, destination and 4 MiB budget, preservation of the committed output, removal of the temporary file, and completion of all 256 pages.

第二次确认目录后，测试在写入第二页临时文件时强制终止应用。破坏已提交的源页面并重启，从任务列表继续。测试确认新资产、输出目录和 4 MiB 预算保持不变，已提交输出保留，临时文件被清理，并完成全部 256 页。

### 再試行したOBJ出力の確定直後に強制終了 / Crash just after publishing retried OBJ output / OBJ 重试输出提交后立即强制终止

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-committed-crash
```

上記と同じ手順で2回のネイティブダイアログを確定する。このケースでは2ページ目の最終名を公開してディレクトリを同期した直後、一時ハードリンクが残っている状態でアプリを `SIGKILL` する。再起動後は一覧に確定済み2ページが表示される。確定済み2ページの入力を意図的に破損させても、既存出力を保持して一時名だけを回収し、同じアセットと出力先で3ページ目から全256ページまで再開する。登録された予算は4 MiB。

Confirm both native pickers as above. The test kills the app after page two is published and the directory is synced, while the temporary hard link remains. Restart restores two committed pages in the jobs window. Resume removes the temporary name, preserves both outputs and processes only pages 3 through 256 with the same asset, destination and 4 MiB budget.

按上述步骤确认两次原生对话框。在第二页发布并同步目录后、临时硬链接仍存在时强制终止。重启后列表恢复两页进度。继续时只清理临时名称并保留两页输出，沿用相同资产、输出位置和 4 MiB 预算完成第 3 至 256 页。

### 最終名の公開直後・ディレクトリ同期前の強制終了 / Crash after publication and before directory sync / 发布后、目录同步前强制终止

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-published-crash
```

同じ手順でネイティブダイアログを2回確定する。テストは2ページ目の最終名を作った直後、出力ディレクトリを同期する前に `SIGKILL` する。macOSでのプロセス強制終了では最終名と一時名の両方が残った。再起動後は一覧で確定済み2ページを復元し、一時名を回収して同じアセット・出力先・4 MiBの作業予算で3ページ目から全256ページまで処理する。確定済み2ページの入力を事前に破損させ、再読み込みなしで出力を保持することを確認する。

The test kills the process immediately after publishing page two, before syncing its directory. On macOS both links survived the process kill. Restart restores two pages, removes the temporary name and resumes at page three with the original asset, destination and 4 MiB budget.

测试在第二页最终名称发布后、目录同步前强制终止进程。macOS 上两个名称均保留。重启后恢复两页进度并清理临时名称，沿用原资产、输出位置和 4 MiB 预算从第三页继续。

### 未同期の最終名が失われた場合 / Lost unsynced final name / 未同步的最终名称丢失

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-lost-name
```

ネイティブダイアログを2回確定する。2ページ目の公開直後、ディレクトリ同期前にアプリを `SIGKILL` する。プロセス強制終了後もOSは動作しているため、テストが未同期の最終名だけを削除し、一時名が残る状態を再現する。1ページ目の確定済み入力を破損させてから再起動し、ジョブ一覧で同じジョブIDと確定済み1ページを復元することを確認する。再開時は一時名を回収し、1ページ目の出力を維持して2ページ目から全256ページを処理する。アセット、出力先、4 MiBの作業予算は登録時の値を維持する。

After the process kill, the harness removes only the unsynced name of page two to simulate its loss. Restart restores page one in the jobs window, removes the abandoned temporary name, and resumes at page two with the same asset, destination and 4 MiB budget.

进程强制终止后，测试仅移除第二页未同步的最终名称，以模拟名称丢失。重启后任务列表恢复第一页进度，清理临时名称，并沿用同一资产、输出位置和 4 MiB 预算从第二页继续。

### 未同期の最終名と一時名の両方が失われた場合 / Both unsynced names lost / 两个未同步的名称均丢失

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-lost-both
```

上記と同じく2回のネイティブダイアログを確定する。2ページ目を公開してディレクトリを同期する前に `SIGKILL` し、テスト用の最終名と一時名を取り除いて両方が失われた状態を再現する。1ページ目の入力を破損させてから再起動し、独立ジョブウインドウで同じジョブIDと確定済み1ページを復元する。再開後は1ページ目の出力を保持し、2ページ目を元の内容で再生成して全256ページを完了する。アセット、出力先、4 MiBの作業予算が保持されることも照合する。

After the process kill, remove both names for page two from the fixture. Restart restores the first page in the jobs window and regenerates page two before completing the remaining pages with the same asset, destination and 4 MiB budget.

强制终止进程后，从测试数据中移除第二页的最终名称和临时名称。重启后的任务窗口恢复第一页的进度，使用相同的资产、输出位置和 4 MiB 预算重新生成第二页并完成剩余页面。

### 一時名だけが失われた場合 / Only the temporary name lost / 仅临时名称丢失

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-lost-temporary
```

ネイティブダイアログを2回確定する。2ページ目の最終名を公開した直後、ディレクトリ同期前に `SIGKILL` する。テスト用の一時ハードリンクだけを取り除き、最終名で読める内容が変化していないことを確認する。確定済み2ページの入力を破損させてから再起動する。独立ジョブウインドウの一覧には同じジョブIDと確定済み2ページが戻り、その2ページの出力を保持したまま、同じアセット・出力先・4 MiBの作業予算で3ページ目から全256ページを完了する。

After the process kill, the harness removes only the temporary link and leaves the final output intact. The jobs window restores two pages. The test corrupts their source pages to prove that resume preserves their outputs and starts at page three with the original job, asset, destination and 4 MiB budget.

强制终止进程后，测试仅移除临时硬链接，保留最终输出。任务窗口重启后恢复两页进度。测试事先破坏对应源页面，验证继续时保留已有输出，并沿用原任务、资产、输出位置和 4 MiB 预算从第三页开始。

### 最終名が残った破損ページ / Corrupt output with the final name present / 最终名称保留但内容损坏

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-corrupt-final
```

ネイティブダイアログを2回確定する。2ページ目の最終名を公開してディレクトリを同期する前にアプリを `SIGKILL` し、テスト側で最終名・ヘッダー・ファイル長を保持したまま頂点座標の1バイトを書き換える。再起動後はジョブ一覧に正常な1ページ分が表示され、同じアセット・出力先・4 MiBの作業予算で2ページ目から再開し、全256ページを完了する。

新規ページの `THREEX-OBJ2` ヘッダーはSHA-256でヘッダー項目と本文を検証する。検証は固定サイズのバッファで行う。破損ページは再生成した出力を同期してから原子的に置き換える。旧 `THREEX-OBJ1` は引き続き読み込める。同じ長さの本文破損をチェックサムで検出できるのは新形式のみ。

The fixture changes one coordinate byte after the crash, keeping the final name, header and length. Restart preserves page one and regenerates page two onward. New pages carry a streaming SHA-256 checksum. Legacy pages remain readable with their original header and length checks.

强制终止后，测试只修改一个坐标字节，保留最终名称、页头和长度。重启后保留第一页，从第二页重新生成。新格式使用流式 SHA-256 校验，旧格式仍按原页头和长度规则读取。

### 破損ページの置き換え直前に再度強制終了 / Second crash before replacing corrupt output / 替换损坏输出前再次强制终止

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-repair-crash
```

上記と同じ手順で2回のネイティブダイアログを確定する。初回の強制終了後に2ページ目の最終出力を破損させる。独立ジョブウインドウから再開し、2ページ目を再生成して一時ファイルを同期した直後、最終名の置き換え前に再度 `SIGKILL` する。この時点で一時ファイルは正しく、最終名にはまだ破損データが残る。再起動後は同じジョブ・アセット・出力先・4 MiBの作業予算で、1ページ目の出力を維持する。一時ファイルを回収し、2ページ目から全256ページを完了する。

The second process is killed after syncing a valid regenerated page but before replacing the corrupt final file. A third process restores the same job, cleans up the regenerated temporary file, preserves page one and completes pages 2 through 256 under the original 4 MiB budget.

第二次强制终止发生在正确的重新生成文件已同步、尚未替换损坏的最终文件时。再次重启后恢复原任务，清理临时文件，保留第一页，并在原 4 MiB 预算下完成第 2 至 256 页。

### 破損ページの置き換え直後・ディレクトリ同期前に再度強制終了 / Second crash after replacement and before directory sync / 替换完成后、目录同步前再次强制终止

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-replaced-crash
```

上記と同じ手順で2回のネイティブダイアログを確定する。初回の強制終了後に2ページ目の最終出力を破損させ、独立ジョブウインドウから再開する。正常に再生成した2ページ目で最終名を置き換えた直後、ディレクトリ同期前に再度 `SIGKILL` する。最後の起動前に入力の1・2ページ目を検証不能にし、一覧に同じジョブと確定済み2ページが表示されることを確認する。再開後は両ページの出力を保持し、同じアセット・出力先・4 MiBの作業予算で3～256ページだけを処理する。

The second process is killed after replacing the corrupt page but before syncing the directory. The final launch restores two committed pages and finishes pages 3–256 with the original asset, destination and 4 MiB budget. The first two source pages are unreadable during the final attempt.

第二次在完成替换后、同步目录前强制终止进程。最后一次启动恢复两页进度，沿用原资产、输出位置和 4 MiB 预算继续第 3 至 256 页。此时前两页的源数据已无法读取。

### 同期前の置き換えが失われた場合 / Unsynced replacement lost / 未同步的替换丢失

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-rollback
```

ネイティブダイアログを2回確定する。破損した2ページ目を置き換えた直後、ディレクトリ同期前に再度 `SIGKILL` し、テストが最終名に旧い破損バイト列を戻す。次の起動で同じジョブの確定済み1ページを表示し、正常な1ページ目を保持して2～256ページだけを処理する。同じアセット・出力先・4 MiBの作業予算を照合する。

After the second process kill, the fixture restores the old corrupt bytes under the final name to model the lost replacement. The jobs window preserves page one and resumes pages 2–256 with the original asset, destination and 4 MiB budget.

第二次强制终止后，测试将旧的损坏数据写回最终名称，以模拟替换丢失。任务窗口保留第一页，并沿用原资产、输出位置和 4 MiB 预算继续第 2 至 256 页。

### 置き換え後に再生成済みの一時名だけが残った場合 / Only the regenerated temporary name survives / 仅保留重新生成的临时名称

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-repair-stage-only
```

上記と同様にネイティブダイアログを2回確定する。破損した2ページ目の置き換え直後、ディレクトリ同期前に再度 `SIGKILL` する。テストは再生成したファイルを元の一時名に戻し、最終名だけが失われた状態を再現する。次に独立ジョブウインドウで同じジョブIDと確定済み1ページを確認する。再開すると、一時ファイルを回収し、1ページ目を保持して2～256ページだけを処理する。同じアセット・出力先・4 MiBの作業予算を照合する。

The fixture moves the regenerated file back to its temporary name after the second process kill. The jobs window restores one committed page. Recovery removes the temporary file and processes pages 2–256 with the original asset, destination and 4 MiB budget.

第二次强制终止后，测试将重新生成的文件恢复为临时名称。任务窗口恢复一页进度。恢复时清理临时文件，保留第一页，并沿用原资产、输出位置和 4 MiB 预算处理第 2 至 256 页。

### 置き換え後に最終名と一時名の両方が失われた場合 / Both replacement names lost / 替换后的两个名称均丢失

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-repair-lost-both
```

ネイティブダイアログを2回確定する。破損した2ページ目を正常な出力で置き換えた直後、ディレクトリ同期前に再度 `SIGKILL` する。置き換えで一時名が消えていることを確認し、テスト用の最終名も取り除いて両方の消失を再現する。独立ジョブウインドウで同じジョブIDと確定済み1ページを復元し、1ページ目の出力を保持して2～256ページだけを処理する。再生成した2ページ目の内容と、同じアセット・出力先・4 MiBの作業予算を照合する。

After the second process kill, remove the fixture's final name after verifying that the rename consumed the temporary name. The jobs window restores page one and completes pages 2–256 with the original asset, destination and 4 MiB budget.

第二次强制终止后，确认重命名已消耗临时名称，再移除测试文件的最终名称。任务窗口恢复第一页，并沿用原资产、输出位置和 4 MiB 预算完成第 2 至 256 页。

### 置き換え後の最終出力が破損した場合 / Corrupt replacement at the final name / 替换后的最终文件损坏

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-corrupt-replacement
```

ネイティブダイアログを2回確定する。破損した2ページ目を正常な出力で置き換えた直後、ディレクトリ同期前に再度 `SIGKILL` する。テストが置き換え後の頂点座標を1バイト変更し、最終名・ヘッダー・ファイル長を保持したまま新たな破損を再現する。独立ジョブウインドウでは同じジョブIDと確定済み1ページを復元する。1ページ目を保持し、同じアセット・出力先・4 MiBの作業予算で2～256ページだけを処理する。再生成後の2ページ目が元の正常な出力と一致することも照合する。

After the second process kill, change one coordinate byte in the replacement, preserving its name, header and length. The jobs window restores one committed page and resumes at page two with the same asset, destination and 4 MiB budget.

第二次强制终止后，仅修改替换文件中的一个坐标字节，保留最终名称、页头和长度。任务窗口恢复一页进度，沿用原资产、输出位置和 4 MiB 预算从第二页继续。

### 置き換え後の最終出力が切り詰められた場合 / Truncated replacement output / 替换后的最终输出被截断

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-truncated-replacement
```

ネイティブダイアログを2回確定する。2ページ目を置き換えた直後、ディレクトリ同期前に再度 `SIGKILL` する。最終名とヘッダーを保ち、テストがOBJ本文を半分まで切り詰める。独立ジョブウインドウで同じジョブIDと確定済み1ページを復元し、1ページ目を保持して2～256ページを処理する。再生成後の2ページ目が正常時と一致し、同じアセット・出力先・4 MiBの作業予算が保持されることを確認する。

After the second process kill, truncate the OBJ body halfway while preserving its final name and header. The jobs window restores one committed page and resumes at page two with the same asset, destination and 4 MiB budget.

第二次强制终止后，将 OBJ 正文截断至一半，保留最终名称和页头。任务窗口恢复一页进度，沿用原资产、输出位置和 4 MiB 预算从第二页继续。

### 置き換え後のヘッダーが切り詰められた場合 / Truncated replacement header / 替换后的页头被截断

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-truncated-header
```

ネイティブダイアログを2回確定する。2ページ目を置き換えた直後、ディレクトリ同期前に再度 `SIGKILL` する。最終名を残したまま、テストがヘッダーの途中でファイルを切り詰め、ヘッダー終端の改行がないことを確認する。独立ジョブウインドウで同じジョブIDと確定済み1ページを復元し、1ページ目を保持して2～256ページを処理する。再生成した2ページ目は正常時と一致し、アセット・出力先・4 MiBの作業予算を維持する。

After the second process kill, truncate the file inside its header while preserving its final name. The jobs window restores one committed page and resumes at page two with the original asset, destination and 4 MiB budget.

第二次强制终止后，在页头中间截断文件并保留最终名称。任务窗口恢复一页进度，沿用原资产、输出位置和 4 MiB 预算从第二页继续。

### 置き換え後の最終ファイルが0バイトになった場合 / Empty replacement at the final name / 替换后的最终文件为空

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-empty-replacement
```

ネイティブダイアログを2回確定する。破損した2ページ目を置き換えた直後、ディレクトリ同期前に再度 `SIGKILL` する。テストで最終名を残したままファイルを0バイトに切り詰め、一時名がないことを確認する。独立ジョブウインドウでは同じジョブIDと確定済み1ページを復元する。1ページ目の出力を保持し、同じアセット・出力先・4 MiBの作業予算で2～256ページを処理する。再生成した2ページ目が正常時の内容と一致することを照合する。

After the second process kill, truncate the replacement to zero bytes while preserving its final name. The jobs window restores one committed page and resumes at page two with the same asset, destination and 4 MiB budget.

第二次强制终止后，将替换文件截断为零字节并保留最终名称。任务窗口恢复一页进度，并沿用原资产、输出位置和 4 MiB 预算从第二页继续。

### 置き換え後にチェックサム欄だけが破損した場合 / Corrupt checksum field after replacement / 替换后仅校验和字段损坏

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-corrupt-checksum
```

ネイティブダイアログを2回確定する。破損した2ページ目を置き換えた直後、ディレクトリ同期前に再度 `SIGKILL` する。テストはチェックサム欄の16進数字1文字だけを置換し、最終名、ファイル長、本文とヘッダーの他の項目を維持する。独立ジョブウインドウで同じジョブIDと確定済み1ページを復元し、同じアセット・出力先・4 MiBの作業予算で2～256ページを処理する。1ページ目の出力を保持し、再生成した2ページ目が正常時の内容と一致することを確認する。

After the second process kill, change one hexadecimal digit in the checksum field. The final name, file length and all other bytes remain intact. The jobs window restores page one and resumes at page two with the same asset, destination and 4 MiB budget.

第二次强制终止后，仅修改校验和字段中的一个十六进制字符，保留最终名称、文件长度和其余内容。任务窗口恢复第一页，沿用同一资产、输出位置和 4 MiB 预算从第二页继续。

### 置き換え後のヘッダーに別のページ番号がある場合 / Wrong page number after replacement / 替换后的页码错误

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-wrong-page
```

ネイティブダイアログを2回確定する。破損した2ページ目を置き換えた直後、ディレクトリ同期前に再度 `SIGKILL` する。テストは最終名・ファイル長・その他のバイトを保ったまま、ヘッダーのページ番号を2から3に変更する。独立ジョブウインドウで同じジョブIDと確定済み1ページを復元し、1ページ目の出力を保持する。同じアセット・出力先・4 MiBの作業予算で2～256ページを処理し、再生成した2ページ目が正常時の内容と一致することを確認する。

After the second process kill, change only the header page number from 2 to 3. The final name and length remain intact. The jobs window restores page one and resumes at page two with the same asset, destination and 4 MiB budget.

第二次强制终止后，仅将页头中的页码从 2 改为 3，保留最终名称和文件长度。任务窗口恢复第一页，并沿用原资产、输出位置和 4 MiB 预算从第二页继续。

### 置き換え後の頂点数が一致しない場合 / Wrong vertex count after replacement / 替换后的顶点数不匹配

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-wrong-vertices
```

ネイティブダイアログを2回確定する。破損した2ページ目を置き換えた直後、ディレクトリ同期前に再度 `SIGKILL` する。OBJ本文に頂点が3個あることを確認し、最終名・ファイル長・その他のバイトを保ったまま、ヘッダーの頂点数だけを3から4に変更する。独立ジョブウインドウで同じジョブIDと確定済み1ページを復元し、1ページ目の出力を保持する。同じアセット・出力先・4 MiBの作業予算で2～256ページを処理し、再生成した2ページ目を正常時の内容と照合する。

After the second process kill, change only the header vertex count from 3 to 4. The OBJ still contains three vertices. The jobs window restores page one and resumes at page two with the same asset, destination and 4 MiB budget.

第二次强制终止后，仅将页头中的顶点数从 3 改为 4，OBJ 正文仍有三个顶点。任务窗口恢复第一页，沿用同一资产、输出位置和 4 MiB 预算从第二页继续。

### 置き換え後の三角形数が一致しない場合 / Wrong triangle count after replacement / 替换后的三角形数量不匹配

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-wrong-triangles
```

ネイティブダイアログを2回確定する。破損した2ページ目を置き換えた直後、ディレクトリ同期前に再度 `SIGKILL` する。テストはOBJ本文の三角形が256個であることを確認し、最終名・ファイル長・その他のバイトを保ったまま、ヘッダーの三角形数だけを256から257に変更する。独立ジョブウインドウで同じジョブIDと確定済み1ページを復元する。1ページ目の出力を保持し、同じアセット・出力先・4 MiBの作業予算で2～256ページを処理して、再生成した2ページ目を正常時の内容と照合する。

After the second process kill, change only the header triangle count from 256 to 257. The OBJ still contains 256 triangles. The jobs window restores page one and resumes at page two with the same asset, destination and 4 MiB budget.

第二次强制终止后，仅将页头中的三角形数从 256 改为 257，OBJ 正文仍有 256 个三角形。任务窗口恢复第一页，沿用同一资产、输出位置和 4 MiB 预算从第二页继续。

### 置き換え後の面積が一致しない場合 / Wrong area after replacement / 替换后的面积不匹配

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-wrong-area
```

ネイティブダイアログを2回確定する。2ページ目の置き換え直後、ディレクトリ同期前に再度 `SIGKILL` し、テスト側でヘッダーの面積だけを128から64に変更する。最終名、ファイル長、本文、チェックサム欄はそのまま。独立ジョブウインドウで確定済み1ページを復元し、同じアセット・出力先・4 MiBの作業予算で2～256ページを処理する。1ページ目の保持と、再生成した2ページ目が正常時の内容と一致することを確認する。

After the second process kill, change only the header area from 128 to 64. The jobs window restores page one and resumes at page two with the same asset, destination and 4 MiB budget.

第二次强制终止后，仅将页头中的面积从 128 改为 64。任务窗口恢复第一页，沿用同一资产、输出位置和 4 MiB 预算从第二页继续。

### 置き換え後の記録サイズが一致しない場合 / Wrong recorded size after replacement / 替换后的记录大小不匹配

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-wrong-size
```

ネイティブダイアログを2回確定する。破損した2ページ目を置き換えた直後、ディレクトリ同期前に再度 `SIGKILL` する。テストで最終名と実際のファイル長を保ち、ヘッダーの記録サイズ欄の16進数字を1文字だけ変更する。再起動後の独立ジョブウインドウで同じジョブIDと確定済み1ページを復元する。1ページ目を保持し、同じアセット・出力先・4 MiBの作業予算で2～256ページを処理して、再生成した2ページ目を正常時の内容と照合する。

After the second process kill, change one hexadecimal digit in the recorded size while preserving the filename and actual file length. The jobs window restores page one and resumes at page two with the original asset, destination and 4 MiB budget.

第二次强制终止后，只修改记录大小字段中的一个十六进制字符，保留最终名称和实际文件长度。任务窗口恢复第一页，并沿用原资产、输出位置和 4 MiB 预算从第二页继续。

### 置き換え後の形式識別子が不正な場合 / Invalid format marker after replacement / 替换后的格式标识无效

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-invalid-format
```

ネイティブダイアログを2回確定する。破損した2ページ目を置き換えた直後、ディレクトリ同期前に再度 `SIGKILL` する。テストで `THREEX-OBJ2` を `THREEX-OBJX` に変え、ファイル名と長さを含む他の内容を保つ。独立ジョブウインドウで確定済み1ページを復元し、同じアセット・出力先・4 MiBの作業予算で2～256ページを処理する。

After the second process kill, replace only the format marker. The jobs window preserves page one and resumes at page two with the same asset, destination and 4 MiB budget.

第二次强制终止后，仅修改格式标识。任务窗口保留第一页，沿用同一资产、输出位置和 4 MiB 预算从第二页继续。

### 置き換え後のヘッダー終端が破損した場合 / Invalid header terminator after replacement / 替换后的页头结束符损坏

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-invalid-header-terminator
```

ネイティブダイアログを2回確定する。破損した2ページ目の置き換え直後、ディレクトリ同期前に再度 `SIGKILL` する。テストでヘッダー終端の改行1バイトだけを空白に変え、最終名、長さ、本文を維持する。独立ジョブウインドウで同じジョブと確定済み1ページを復元し、同じアセット・出力先・4 MiBの作業予算で2〜256ページを処理する。

After the second process kill, replace only the header newline with a space. Restart restores one committed page and resumes at page two with the same asset, destination and 4 MiB budget.

第二次强制终止后，只把页头的换行符替换为空格。重启后恢复一页进度，沿用原资产、输出位置和 4 MiB 预算从第二页继续。

### 置き換え後にヘッダー項目間の区切りが破損した場合 / Invalid header delimiter after replacement / 替换后的页头分隔符损坏

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-invalid-header-delimiter
```

ネイティブダイアログを2回確定する。破損した2ページ目の置き換え直後、ディレクトリ同期前に再度 `SIGKILL` する。ページ番号と頂点数を区切る半角空白だけをコロンに変更し、最終名、ファイル長、他のバイトを維持する。独立ジョブウインドウで同じジョブIDと確定済み1ページを復元し、1ページ目を保持して、同じアセット・出力先・4 MiBの作業予算で2〜256ページを処理する。

After the second process kill, replace only the space between the page number and vertex count with a colon. The jobs window preserves page one and resumes at page two with the same asset, destination and 4 MiB budget.

第二次强制终止后，仅将页码与顶点数之间的空格替换为冒号。任务窗口保留第一页，并沿用同一资产、输出位置和 4 MiB 预算从第二页继续。

### ヘッダーに不正なUTF-8が混入した場合 / Invalid UTF-8 in the header / 页头包含无效 UTF-8

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-invalid-header-utf8
```

ネイティブダイアログを2回確定する。破損した2ページ目の置き換え直後、ディレクトリ同期前に再度 `SIGKILL` する。テストでヘッダー内の1バイトだけを `0xFF` に置き換え、最終名とファイル長を保つ。独立ジョブウインドウで同じジョブIDと確定済み1ページを復元する。1ページ目の出力を保持し、同じアセット・出力先・4 MiBの作業予算で2～256ページを処理する。

After the second process kill, replace one header byte with invalid UTF-8 while preserving the filename and file length. The jobs window restores page one and resumes at page two with the original asset, destination and 4 MiB budget.

第二次强制终止后，将页头的一个字节替换为无效 UTF-8，保留最终名称及文件长度。任务窗口保留第一页，并沿用原资产、输出位置和 4 MiB 预算从第二页继续。

### ヘッダーにNULバイトが混入した場合 / NUL byte in the header / 页头包含 NUL 字节

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-header-nul
```

ネイティブダイアログを2回確定する。破損した2ページ目の置き換え直後、ディレクトリ同期前に再度 `SIGKILL` する。テストでページ番号の先頭1バイトだけを `0x00` に変え、最終名・ファイル長・残りのバイトを保つ。独立ジョブウインドウで確定済み1ページを復元し、同じアセット・出力先・4 MiBの作業予算で2～256ページを処理する。

After the second process kill, replace the first byte of the page number with NUL. Restart preserves page one and resumes at page two with the original asset, destination and 4 MiB budget.

第二次强制终止后，仅将页码字段的首字节替换为 NUL。任务窗口保留第一页，沿用原资产、输出位置和 4 MiB 预算从第二页继续。

### 数値欄に不正なASCII文字が混入した場合 / Invalid ASCII hexadecimal digit / 数值字段包含无效的 ASCII 十六进制字符

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-invalid-hex
```

ネイティブダイアログを2回確定する。破損した2ページ目の置き換え直後、ディレクトリ同期前に再度 `SIGKILL` する。テストは頂点数欄の末尾の `3` を `G` に変え、最終名、ファイル長、その他のバイトを保持する。独立ジョブウインドウで同じジョブIDと確定済み1ページを復元し、同じアセット・出力先・4 MiBの作業予算で2～256ページを処理する。

After the second process kill, change the last digit of the vertex count from `3` to `G`. The jobs window preserves page one and resumes at page two with the original asset, destination and 4 MiB budget.

第二次强制终止后，将顶点数字段的末位由 `3` 改为 `G`。任务窗口保留第一页，沿用原资产、输出位置和 4 MiB 预算从第二页继续。

### 数値欄が大文字の16進表記になった場合 / Uppercase hexadecimal in a numeric field / 数值字段使用大写十六进制

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-uppercase-hex
```

ネイティブダイアログを2回確定する。破損した2ページ目の置き換え直後、ディレクトリ同期前に再度 `SIGKILL` する。テストはサイズ欄の16進数字1文字を大文字に変え、最終名、長さ、数値、他のバイトを保持する。独立ジョブウインドウで同じジョブIDと確定済み1ページを復元し、同じアセット・出力先・4 MiBの作業予算で2～256ページを処理する。

After the second process kill, uppercase one hexadecimal digit in the recorded size without changing its numeric value. The jobs window preserves page one and resumes at page two with the original asset, destination and 4 MiB budget.

第二次强制终止后，将记录大小中的一个十六进制字母改为大写，保持数值不变。任务窗口保留第一页，沿用原资产、输出位置和 4 MiB 预算从第二页继续。

### 16進数欄の先頭にプラス記号がある場合 / Leading plus in a hexadecimal field / 十六进制字段包含前导加号

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-signed-hex
```

ネイティブダイアログを2回確定する。破損した2ページ目の置き換え直後、ディレクトリ同期前に再度 `SIGKILL` する。テストはページ番号欄の `00000002` を `+0000002` に変え、最終名・ファイル長・数値と残りのバイトを保持する。独立ジョブウインドウで同じジョブIDと確定済み1ページを復元し、同じアセット・出力先・4 MiBの作業予算で2～256ページを処理する。

After the second process kill, change `00000002` to `+0000002` without changing its numeric value. The jobs window preserves page one and resumes at page two with the original asset, destination and 4 MiB budget.

第二次强制终止后，将 `00000002` 改为 `+0000002`，保持数值不变。任务窗口保留第一页，沿用原资产、输出位置和 4 MiB 预算从第二页继续。

### ヘッダーの区切りがタブになった場合 / Tab delimiter in the header / 页头使用制表符分隔

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-header-tab
```

ネイティブダイアログを2回確定する。破損した2ページ目の置き換え直後、ディレクトリ同期前に再度 `SIGKILL` する。テストでページ番号と頂点数の間の半角空白1バイトだけをタブに変更する。最終名とファイル長を維持し、空白で区切って読んだ項目が一致することを確認する。独立ジョブウインドウで同じジョブIDと確定済み1ページを復元し、同じアセット・出力先・4 MiBの作業予算で2～256ページを処理する。

After the second process kill, replace the space between the page number and vertex count with a tab. The filename, file length and parsed fields stay the same. The jobs window preserves page one and resumes at page two with the original asset, destination and 4 MiB budget.

第二次强制终止后，将页码与顶点数之间的空格换成制表符，保留文件名、长度和字段值。任务窗口保留第一页，沿用原资产、输出位置和 4 MiB 预算从第二页继续。

### ヘッダー末尾がCRになった場合 / CR at the end of the header / 页头以 CR 结束

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-header-cr
```

ネイティブダイアログを2回確定する。破損した2ページ目の置き換え直後、ディレクトリ同期前に再度 `SIGKILL` する。テストでヘッダー末尾のLF 1バイトだけをCRに変更し、最終名・長さ・数値と残りのバイトを保持する。独立ジョブウインドウで同じジョブIDと確定済み1ページを復元し、同じアセット・出力先・4 MiBの作業予算で2～256ページを処理する。

After the second process kill, replace only the header LF with CR. The jobs window preserves page one and resumes at page two with the original asset, destination and 4 MiB budget.

第二次强制终止后，仅将页头末尾的 LF 替换为 CR。任务窗口保留第一页，沿用原资产、输出位置和 4 MiB 预算从第二页继续。

### ヘッダー末尾がCRLFになった場合 / CRLF at the end of the header / 页头以 CRLF 结束

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-header-crlf
```

ネイティブダイアログを2回確定する。破損した2ページ目の置き換え直後、ディレクトリ同期前に再度 `SIGKILL` する。テストでヘッダー末尾のLFの直前にCRを挿入する。最終名とヘッダーの数値はそのまま、実際の長さは1バイト増える。独立ジョブウインドウで同じジョブIDと確定済み1ページを復元し、同じアセット・出力先・4 MiBの作業予算で2～256ページを処理する。

After the second process kill, insert CR before the header LF. The filename and numeric fields stay the same, and the file grows by one byte. The jobs window preserves page one and resumes with the original asset, destination and 4 MiB budget.

第二次强制终止后，在页头末尾的 LF 前插入 CR，保留文件名和数值字段，实际长度增加一个字节。任务窗口保留第一页，沿用原资产、输出位置和 4 MiB 预算从第二页继续。

### 記録サイズが実長と一致するCRLFヘッダー / CRLF header with matching recorded size / 记录大小与实际长度一致的 CRLF 页头

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-header-crlf-matching-size
```

ネイティブダイアログを2回確定する。破損した2ページ目の置き換え直後、ディレクトリ同期前に再度 `SIGKILL` する。ヘッダー末尾をCRLFに変え、増えた1バイトを記録サイズに反映する。記録サイズが実際の長さと一致し、他のフィールドと本文が保持されることを確認する。実ジョブウインドウで同じジョブIDと確定済み1ページを復元し、同じアセット・出力先・4 MiBの作業予算で2～256ページを処理する。

After the second process kill, change the header ending to CRLF and update the recorded size to match the actual length. The jobs window preserves page one and resumes with the original asset, destination and 4 MiB budget.

第二次强制终止后，将页头末尾改为 CRLF，并更新记录大小使其与实际长度一致。任务窗口保留第一页，沿用原资产、输出位置和 4 MiB 预算从第二页继续。

### サイズとチェックサムを更新したCRLFヘッダー / CRLF header with updated size and checksum / 更新大小与校验和的 CRLF 页头

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-crlf-matching-checksum
```

ネイティブダイアログを2回確定する。破損した2ページ目の置き換え直後、ディレクトリ同期前に再度 `SIGKILL` する。ヘッダー末尾をCRLFに変更し、記録サイズを実長に合わせる。更新後のサイズを含む正規のLFヘッダーと元の本文を使い、検証器と同じ規則でチェックサムを再計算する。独立ジョブウインドウで確定済み1ページを復元し、出力を保持して同じアセット・出力先・4 MiBの作業予算で2～256ページを処理する。

After the second process kill, change LF to CRLF and update the recorded size and checksum. Compute the checksum using the canonical LF header with the new size and the original body. The jobs window preserves page one and resumes at page two.

第二次强制终止后，将 LF 改为 CRLF，更新记录大小，并用包含新大小的规范 LF 页头及原正文重算校验和。任务窗口保留第一页，从第二页继续。

### サイズとチェックサムを更新した末尾空白 / Trailing space with updated size and checksum / 更新大小与校验和的行尾空格

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-trailing-space
```

ネイティブダイアログを2回確定する。破損した2ページ目の置き換え直後、ディレクトリ同期前に再度 `SIGKILL` する。ヘッダーのLF直前に半角空白を1バイト追加し、記録サイズを実際の長さに合わせる。チェックサムは更新後のサイズを含む正規ヘッダーと元の本文から再計算する。独立ジョブウインドウで確定済み1ページを復元し、同じアセット・出力先・4 MiBの作業予算で2～256ページを再開する。

After the second process kill, insert one ASCII space immediately before the header LF. Update the recorded size and recompute the checksum from the canonical header and original OBJ body. Restart preserves page one and resumes at page two.

第二次强制终止后，在页头 LF 前插入一个 ASCII 空格，更新记录大小，并用规范页头和原正文重算校验和。任务窗口保留第一页，从第二页继续。

### サイズとチェックサムを更新した先頭空白 / Leading space with updated size and checksum / 更新大小与校验和的行首空格

```sh
cargo run --offline -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dialog-retry-leading-space
```

ネイティブダイアログを2回確定する。破損した2ページ目の置き換え直後、ディレクトリ同期前に再度 `SIGKILL` する。ヘッダーの先頭に半角空白を1バイト追加し、記録サイズを実長に合わせる。チェックサムは更新後のサイズを含む正規ヘッダーと元のOBJ本文から再計算する。再起動後は独立ジョブウインドウから同じアセット・出力先で再開し、4 MiBの作業予算で確定済みの1ページ目を保持して2～256ページを処理する。

After the second process kill, insert one ASCII space at the start of the header. Update the recorded size and recompute the checksum from the canonical header and original OBJ body. The independent jobs window resumes the same asset and destination within a 4 MiB working budget, preserving page one and processing pages 2–256.

第二次强制终止后，在页头开头插入一个 ASCII 空格，更新记录大小，并用规范页头和原 OBJ 正文重算校验和。重启后，独立任务窗口以同一资产和输出位置继续，在 4 MiB 工作预算内保留第一页并处理第 2 至 256 页。

### アセットジョブパネルのドッキング

Tauriのセットアップで、フローティング用のラベルを `WorkspacePanels` に登録する。`bind_asset_batch_viewport` でビューポートの確定ピックをそのラベルに接続し、`bind_docked_asset_jobs` でワークスペースにも同じジョブ一覧の操作を許可する。ジョブID、選択、作業メモリ予算はRustホストが保持する。委譲の対象はジョブ一覧・操作・登録で、Document編集やピッキングの権限には影響しない。

両方のWebViewで `mountDockableNativeAssetJobs` を使う。ワークスペース側は切り離し時に一覧のポーリングを停止し、復帰時にRustから最新の一覧と選択を取得する。

```sh
cargo run -p threex-tauri-host --features native-gpu-smoke,asset-job-dialog --example window_asset_batch -- --dock-jobs
```

検証では、ビューポートで選択したアセットの解析をドッキング状態から登録する。2ページ目の書き込みを一時的に待機させ、実行中の同じジョブID、処理済みページ数、アセットIDとrevisionを切り離し前・独立WebviewWindow・再ドッキング後で比較する。待機解除後は、同じジョブで全ページの完了を確認する。
