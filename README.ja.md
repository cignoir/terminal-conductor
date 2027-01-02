# Terminal Conductor

<img src="src-tauri/icons/128x128@2x.png" width="96" align="right" alt="">

[English](README.md) | 日本語

Windows 用のターミナルアプリです。数十のプロジェクトで [Claude Code](https://code.claude.com/docs/en/overview) を並行して使う人向けに作りました。

## できること

- **プロジェクトごとに上下 2 ペイン**：上は AI の CLI 用、下はコマンド用（cmd / PowerShell）です。どちらも普通のシェルで、設定でオンにしない限り AI が勝手に起動することはありません。下のペインを開く場所は、プロジェクトの編集画面でプロジェクトのフォルダとは別に決められます。
- **再起動しても戻る**：開いていたプロジェクトと分割の比率を覚えています。前回 Claude Code の会話があったペインには「再開する」ボタンが出て、押すと `claude --resume <セッション ID>` で同じ会話に戻ります（設定で自動起動をオンにすると、押さなくても再開します）。
- **状態が一目で分かる**：各プロジェクトの AI が 作業中 / 許可待ち / 完了 / エラー のどれかをサイドバーに出します。Claude Code・Codex CLI・Antigravity CLI に対応しています。裏のプロジェクトが許可待ちや完了になったら、Windows の通知でも知らせます。
- **「これ何だっけ」をなくす**：一言説明、タグ、Claude の最後の返答、git のブランチと変更の有無、最終活動日時を一覧に出します。README などから Claude に要約を作らせることもできます。Ctrl+K で検索して開けます。
- **今の会話から移行できる**：追加したプロジェクトには、そのフォルダの直前の Claude Code の会話を `claude --continue` で続けるボタンが出ます。ほかのターミナルで続けていた会話を、そのまま持ってこられます（ほかのターミナルの Claude は先に終了してください）。
- **どのフォルダで話したかを探せる**：Ctrl+Shift+F で、Claude Code・Codex CLI・Antigravity CLI（`agy`）との過去の会話を、言葉・ファイル名・エラー・フォルダ名で検索できます。結果を選ぶと、そのフォルダを開いて会話を再開します。オンにするまでは何もしません（[会話の検索](#会話の検索)）。
- **Claude が触れたメディアをその場で見られる**：上のペインの Claude が返答の中で画像・動画・音声・HTML のファイル（撮ったスクリーンショット、描いたグラフ、作った音、レポートのページなど）に触れると、右側のパネルに並びます。クリックで拡大表示や動画・音声の再生ができ、HTML はブラウザで開きます。パネルは開くまで閉じています（Ctrl+Shift+I。[メディア](#メディア)）。
- **プロジェクトごとのメモ**：同じパネルの「メモ」タブ（Ctrl+Shift+M）に、そのプロジェクトの状況や次にやることを書いておけます。打つそばから自動で保存されます（設定と同じフォルダの `notes.json`）。
- **Tailscale 経由のリモート操作**（既定はオフ）：tailnet 上の別のプログラムから、許可したペインの AI に入力したり、画面を読んだり、返答を待ったりできます。いつでも自分の手に取り戻せます。[リモート操作](#リモート操作) を参照してください。
- **英語と日本語の UI**：設定で切り替えられます（既定は Windows の表示言語に従います）。
- **自動更新**：新しい版が GitHub Releases に出ると、設定画面からダウンロードできます。ダウンロードした更新は、次にアプリを終了したときにインストールされます（すぐに再起動して更新することもできます）。
- **× を押すと確認する**：ウィンドウの × を押すと、終了するかタスクトレイに最小化するかを選べます。最小化している間も、ペインはすべて動き続けます。タスクトレイのアイコンをクリックすると戻ります。設定で「常に最小化」「常に終了」にもできます。

## インストール

[Releases](https://github.com/cignoir/terminal-conductor/releases/latest) から `terminal-conductor_<版>_x64-setup.exe` をダウンロードして実行します。インストールはユーザー単位で、管理者権限は要りません。

- インストーラーにはコード署名（Authenticode）をしていないため、初回は SmartScreen の警告が出ることがあります。「詳細情報」→「実行」で進めてください。
- 更新ファイルは Tauri の updater 用の鍵で署名しています。アプリは、この署名を確かめられた更新しか適用しません。

### 必要なもの

- Windows 10 1809 以降（ConPTY を使います）。動作確認は Windows 11 で行っています。
- [Claude Code](https://code.claude.com/docs/en/overview)。`claude` が PATH にあること。動作確認は Claude Code 2.1.322 で行っています。

## Claude Code との連携のしかた

- 状態表示には Claude Code の [hooks](https://code.claude.com/docs/en/hooks) を使います。hook の設定は、アプリが Claude を起動するたびに `claude --settings <アプリのデータフォルダ>\tc-hooks.json` で渡します。**`~/.claude/settings.json` は書き換えません**。ユーザー設定の hook もそのまま動きます。
- 各ペインのシェルでは、`claude` が `--settings` 付きで動くようにエイリアスを定義しています（cmd は doskey、PowerShell は関数）。どちらのペインで手で `claude` と打っても状態が表示されます。
- **Codex CLI と Antigravity CLI** は、OSC 7501（`ESC ] 7501 ; state=working:app=codex BEL`）でターミナルに状態を送ります。アプリはこれをペインの出力から読み取り、`~/.codex/config.toml` や Antigravity の設定ファイルは書き換えません。設定画面でローカルLLMの接続先を登録した場合に限り、接続先ごとの別ファイル（`~/.codex/<id>.config.toml`）のみを書き出します（既存の手動ファイルは上書きしません）。Antigravity CLI は対応していると判定したターミナルにしか送らないため、ペインには `AGY_CLI_OSC7501=on` を設定しています。再開バーは Claude Code・Codex CLI（ローカル接続先を含む）・Antigravity CLI に対応しています。
- hook から届くのは、イベント名、セッション ID、Claude の最後の返答などです。これらは同じユーザーだけが書き込める named pipe でアプリに渡り、アプリのデータフォルダにだけ保存されます。外部には送りません。
- 外部と通信するのは、更新の確認（GitHub）と、ボタンを押したときの要約の生成（`claude -p`。Claude Code 自身の通信）だけです。

## 会話の検索

Ctrl+Shift+F（またはサイドバーの「会話を検索」）で、ツールをまたいで過去の AI との会話を検索し、その会話に戻れます。

| ツール | 読むもの | 検索の対象 | 再開のコマンド |
|---|---|---|---|
| Claude Code | `~/.claude/projects/*/*.jsonl` | あなたの発言と Claude の返答 | `claude --resume <id>` |
| Codex CLI | `~/.codex/sessions/**/rollout-*.jsonl[.zst]` | あなたの発言と Codex の返答 | `codex resume <id>` |
| Antigravity CLI | `~/.gemini/antigravity-cli/conversation_summaries.db` | タイトルとプレビュー | `agy --conversation <id>` |

プライバシーとセキュリティ：

- **既定ではオフ**です。初めて開いたときに何をするかを説明し、同意を得てから索引を作ります。
- すばやく検索するため、索引に**会話のテキストのコピー**を持ちます（ツールの出力は除く）。会話に貼り付けたキーやパスワードなども、このコピーに含まれます。
- 索引は `%LOCALAPPDATA%\io.github.cignoir.terminal-conductor\history.db` に置きます。ローミングしないローカルのフォルダなので、ローミングプロファイルでサーバーにコピーされることはありません。外部にも送りません。消えた会話は SQLite の `secure_delete` で索引から消します。
- 設定の「索引を削除」でファイルごと消せます。元の会話の記録は書き換えません。Antigravity の DB は読み取り専用で開きます。
- 再開のコマンドは、会話 ID が単純な ID（英数字・`-`・`_`）のときだけ上のペインに打ち込みます。ペインがすでに動いていた場合は先に確認し、断るとコマンドをコピーします。

## メディア

Ctrl+Shift+I（またはプロジェクトのヘッダーの画像ボタン）で右側のパネルを開きます。上のペインの Claude が触れた画像・動画・音声・HTML のファイルが、新しい順に並びます。パネルを閉じている間は、新しく見つかった件数がボタンに出ます。agy など Claude 以外の CLI が上下どちらかのペインでリンクにして出したファイルも並びます。

- 対象は Claude 自身の出力だけです（返答の本文と、ツールに渡したファイルパス）。ユーザーの発言やツールの実行結果（ディレクトリの一覧など）は見ません。このために、会話の検索のオン・オフに関係なく、`~/.claude/projects` にある今のセッションの会話ファイルを読みます。
- Claude 以外の CLI は、触れたファイルに付けた `file://` のリンクから拾います。リンクを付けずにパスを書くだけの CLI は対象外です。一覧から外したファイルは、同じリンクがまた出ても戻りません。
- 絶対パス（スペースを含んでもかまいません）、Claude の作業フォルダからの相対パス、`~\…`、`/c/…`、`file:///C:/…` を認識します。ネットワークのパス（`\\server\share\…`）とネットワークドライブ上のファイルは開きません。
- 画像は png・jpg・gif・webp・bmp・ico・avif・svg（50MB まで）、動画は mp4・m4v・webm・mov・mkv・ogv です。動画が再生できるかは、システムの WebView2 が対応するコーデックによります（H.264 と VP9 は再生できます）。音声は mp3・wav・flac・ogg・oga・opus・m4a・aac です。HTML（html・htm）はアイコンで並び、クリックすると既定のブラウザで開きます（アプリの中では表示しません）。
- サムネイルにマウスを乗せると、上のペインの見えている範囲で、そのファイル名が書かれている箇所を枠で囲みます。
- サムネイルをクリックすると拡大表示します。ホイールで拡大縮小、ドラッグで移動、ダブルクリックか 0 / 1 キーで全体表示と 100% を切り替え、← / → で前後へ移動します。閉じるには、画像か背景をクリック（ドラッグせずに）、右上の × ボタン、または Esc です。右クリックで、既定のアプリで開く、エクスプローラーで表示、パスのコピー、画像のコピー、一覧から外す、ができます。
- ファイルはその場所のまま読み、コピーはしません。一覧はメモリにだけ持ち、アプリを再起動した後は、パネルを開いたときにそのペインの直前のセッションから作り直します。

## リモート操作

Tailscale の同じネットワークにある別のプログラム（別の PC で動くアシスタントなど）から、ペインの AI に入力したり、画面を読んだり、返答を待ったりできます。設定でオンにするまで何もしません。操作できるのは許可したペインだけです。

1. この PC に Tailscale を入れてサインインします。
2. 設定の「リモート操作」で **トークンを作る** を押し、接続する側にコピーします。表示は一度だけで、保存するのはハッシュだけです。
3. **Tailscale 経由のリモート操作を受け付ける** をオンにします。この PC の Tailscale のアドレス（`tailscale ip -4`）だけで、既定ではポート 47821 で待ち受けます。Windows がファイアウォールの許可を聞いてきたら、プライベートネットワークで許可してください。
4. 右パネルの「リモート」タブで、操作を許すペインにチェックを入れます。

接続する側ができること、できないこと：

- すべての要求に `Authorization: Bearer <トークン>` が必要です。送り元は Tailscale のアドレス（100.64.0.0/10 か fd7a:115c:a1e0::/48）か、設定で挙げたマシンに限ります。`Origin` ヘッダーの付いた要求（Web ページから来たもの）は断ります。
- 操作できるのは、ペインで Claude Code か agy が動いている間だけです。AI が終わるとロックも外れるので、ふつうのシェルに入力されることはありません。
- 入力の前にペインのロックを取ります（`POST /sessions/{id}/lock`）。60 秒有効のリースが返り、ハートビートか入力で延びます。ロック中のペインにはオーバーレイがかかり、キー入力とクリックは届きません。オーバーレイの **自分で操作する** を押せばすぐに自分の手に戻ります。そのあとは **操作を終える（空きに戻す）** を押すまで、相手はロックを取れません。どちらかが手を離すと（相手がロックを解放する、リースが切れる、自分が「操作を終える」を押す）、ペインは空きに戻り、自分も入力でき、相手もロックを取れます。ペインの上でマウスを動かしても入力とは数えません（マウスを追跡するプログラムには、動かすたびに報告が届くため）。直近 30 秒以内に自分が打っていたときも取れません。プロンプトに送っていない文字が残っているときは、最後のキーから 2 分まで取れません（Esc・Ctrl+C・Ctrl+U でその場で解除）。
- 文字とキーは、AI が指示を待っているときと作業中に受け付けます。作業中に届いたメッセージは Claude Code と agy が溜めておいて次に送ります。Esc で中断できます。許可の確認中は何も受け付けません（設定で許可への回答を許したときを除く）。`/` や `!` で始まる行、行頭の `#`、制御文字は断ります。キーは Esc、Enter、Tab、矢印だけです。

| 要求 | 内容 |
|---|---|
| `GET /sessions` | ペインの一覧とロック（許可したペインは AI の種類、状態、最後の返答、`queuedMessages`・`unreadMessages` も）、および未配送キューを持つプロジェクト一覧 `queuedInboxes`（閉じていてセッション未起動のプロジェクトも含む） |
| `POST /sessions/{id}/lock` | ロックを取る。`lease` と `expiresAt` を返す |
| `POST /sessions/{id}/lock/heartbeat` | 延長（`{"lease": …}`） |
| `DELETE /sessions/{id}/lock` | 解放（`{"lease": …}` か `?lease=`） |
| `POST /sessions/{id}/input` | `{"lease", "text", "enter"}` か `{"lease", "keys": ["esc", "enter", "tab", "up", …]}` |
| `GET /sessions/{id}/screen` | 見えている画面のテキスト（許可したペインで AI が動いている間） |
| `GET /sessions/{id}/media` | そのプロジェクトのメディアパネルの一覧。`id`・`kind`（image・video・audio・html）・`name`・`path`・`size`・`modified`・`foundAt`（許可したペインで AI が動いている間） |
| `GET /sessions/{id}/media/{mediaId}` | 一覧の画像をそのまま返す。`?size=thumb` で縮小版。画像以外は断る（415） |
| `GET /sessions/{id}/output?since=n` | `n` バイト目からの生の出力（base64。`start`・`end`・`truncated` 付き。許可したペインで AI が動いている間）。AI を起動する前にペインに出ていた分も含むことがある |
| `POST /sessions/{idOrName}/messages` | キュー付きメッセージ送信（`{"text": "…", "from": "…"}`）。`deliveryState`（`delivering`／`queued_busy`／`queued_no_session`）と `notice` を返す |
| `GET /sessions/{idOrName}/messages` | メッセージ一覧と `unreadCount`（`?unread=1` または `?status=unread\|queued\|delivered\|acked\|expired\|all`） |
| `POST /sessions/{idOrName}/messages/{msgId}/ack` | メッセージを既読（`acked`）にする（`POST /sessions/{idOrName}/messages/ack` に `{"all": true}` でも一括既読可） |
| `GET /messages/{msgId}` | 指定メッセージの配送・既読・期限切れ状態を取得 |

`{id}` / `{idOrName}` には `paneId`（`<uuid>:claude`）のほかプロジェクト名も指定できます。また同じ PC 上のセッション同士は、Tailscale 設定なしで内蔵 MCP サーバー（`terminal-conductor.exe mcp`）および各ペインに自動定義される `tc-msg` コマンドで直接やりとりできます（**設定 → メッセージ連携** から共有スキルの配置と MCP 登録をワンクリックで行えます。詳細は [`skills/conductor-messaging/SKILL.md`](skills/conductor-messaging/SKILL.md) 参照）。

セッション間メッセージの保持・配送仕様：

- **不在時の保持と起動時自動配送**：登録済みプロジェクト宛てのメッセージは、宛先セッションが閉じていたり AI 未起動のときもプロジェクト単位の受け箱（`messages.json`）に保持されます（送信時に `deliveryState: "queued_no_session"` を返し、左サイドバーのプロジェクト行に `✉ 件数` バッジを表示）。その後、対象プロジェクトで AI セッションが起動して `idle` / `done` かつ入力ロックが空いた時点で、古い順（FIFO）に 1 ターン 1 通ずつ自動入力・送信されます。
- **`ack` による重複注入スキップ**：複数件たまっている間に受信側が `check_messages` 等で未配送（`queued`）分も確認して先に `ack` した場合、`queued → acked` となって次ターンの自動打鍵はスキップされます。
- **保持期間と件数上限**：未配送（`queued`）メッセージの自動配送有効期間は **7 日間** です。7 日を超えた古い未配送分は `expired` となり起動時の自動打鍵だけが止まります（本文の確認は引き続き可能）。1 プロジェクトあたりの未配送上限は **50 件**（超過時は既存分を捨てず `queue_full` エラーを返却）、既読・期限切れ履歴は最新 500 件まで保持します。

ロックの取得・解放、入力、断った要求（トークン違いを含む）を、設定と同じフォルダの `remote-log.jsonl` に記録します。「リモート」タブの **すべて止める** で、すべてのロックを外して待ち受けを止めます。

## 操作

| キー | 動作 |
|---|---|
| Ctrl+K | プロジェクトを検索して開く |
| Ctrl+Tab / Ctrl+Shift+Tab | 開いているプロジェクトを順に切り替え |
| Ctrl+1〜9 | n 番目のプロジェクトへ |
| Alt+↑ / Alt+↓ | Claude ペインとシェルペインの間を移動 |
| Ctrl+C（選択中）/ Ctrl+Shift+C | コピー |
| Ctrl+V / 右クリック | 貼り付け（選択中に右クリックするとコピー）。Claude Code のようにペイン内のプログラムがマウスを読み取っているときは、右クリックはそのプログラムに届き、プログラム側が貼り付けます。Shift+右クリックでアプリ側の貼り付けとコピーになります |
| Shift+Enter | Claude の入力欄で改行 |
| Ctrl+Shift+F | 過去の AI との会話を検索 |
| Ctrl+Shift+I | メディアパネルの表示・非表示 |
| Ctrl+Shift+M | メモの表示・非表示 |
| Ctrl+Shift+R | フォーカスのあるペインを描き直す（表示がずれたとき） |
| Ctrl+, | 設定 |
| プロジェクトを右クリック | エクスプローラーで開く・開く・編集・閉じる |

ツールバーのボタンはアイコンです。マウスを乗せるかフォーカスすると、何をするボタンかとショートカットが出ます。

## データの保存先

`%APPDATA%\io.github.cignoir.terminal-conductor\`

| ファイル | 内容 |
|---|---|
| `projects.json` | プロジェクト台帳 |
| `workspace.json` | 開いているプロジェクトと並び順 |
| `settings.json` | 設定 |
| `sessions.json` | ペインごとの Claude のセッション ID と最後の返答 |
| `remote.json` | リモート操作の設定（トークンはハッシュで保存） |
| `messages.json` | セッション間メッセージの永続キューと未読・既読状態 |
| `remote-log.jsonl` | リモート操作の要求の記録 |
| `tc-hooks.json` | `claude --settings` に渡す hook 設定（起動のたびに作り直す） |
| `shell/` | シェルに `claude` エイリアスを定義する初期化ファイル（起動のたびに作り直す） |

アンインストールしてもこのフォルダは残ります。不要なら手で消してください。

## 開発

必要なもの: Rust（stable）、Node.js 20.19 以降

```sh
npm install
npm run tauri dev        # 開発起動
npm test                 # tc-core のテスト (cargo test -p tc-core)
npx tsc --noEmit         # フロントエンドの型チェック
npm run build:local      # 署名なしのリリースビルド（更新用ファイルは作らない）
```

`npm run tauri build` は更新用ファイルの署名に `TAURI_SIGNING_PRIVATE_KEY` が要ります。鍵がない環境では `npm run build:local` を使ってください。

| 環境変数 | 効果 |
|---|---|
| `TC_DEBUG_INPUT=1` | PTY へ送った入力を標準エラーに出す（開発版のみ） |
| `TC_UPDATE_ENDPOINT=<url>` | 更新の確認先を差し替える（更新の流れを手元で試す用。署名の確認は変わらない） |
| `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9333` | WebView2 に DevTools プロトコルで接続できるようにする |

構成:

```
crates/tc-core/   PTY 管理、hook 受信、状態判定、起動設定、永続化（Tauri 非依存）
src-tauri/        Tauri のコマンド、自動更新。`<exe> hook` で hook クライアントとして動く
src/              React フロントエンド（xterm.js）
docs/             設計書とリリース手順
```

設計の詳細は [docs/design.md](docs/design.md)、リリースの手順は [docs/RELEASING.md](docs/RELEASING.md)（英語）を参照してください。UI の文言は `src/i18n.ts` にあります。

## ライセンス

[MIT](LICENSE)

インストーラーには、[Windows Terminal](https://github.com/microsoft/terminal) の `conpty.dll` と `OpenConsole.exe` を同梱しています（MIT。[src-tauri/conpty](src-tauri/conpty) を参照）。Windows に組み込みの疑似コンソールは、ZWJ でつないだ絵文字（🙇‍♀️ など）の幅を、それを描く CLI と違う数え方で扱うため、画面が崩れるからです。
