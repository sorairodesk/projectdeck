# worktree ごとのポート・DB 名とフック

Deck は Issue の作業ごとに worktree を作ります（`<worktree の置き場所>/<owner>/<repo>/issue-<番号>`）。同じリポジトリの作業を並べて動かしても、開発用のサーバーや DB がぶつからないように、worktree ごとにポートの帯と DB 名を決めます。また、リポジトリに書いたコマンド（フック）を、作業を始めるとき、コミットの前後、worktree を片付けるときに動かせます（#94）。

## ポートの帯と DB 名

- worktree を作業に渡すとき、`<owner>/<repo>:<ブランチ名>` から決めます。同じブランチなら、作り直しても同じ値になります（FNV-1a の 64 ビットのハッシュ。Rust の版で変わりません）。
- ポートは 10000〜19999 を 10 個ずつの帯（1000 帯）に分け、その先頭を使います。ほかの worktree が使っている帯とぶつかったら、次の帯にずらします。
- DB 名は、ブランチ名を英小文字・数字・`_` にして、ハッシュの 4 文字を付けたもの（48 文字まで）です。
- 決めた値は worktree の git フォルダの `deck-slot` に残し、作業用のセッションに環境変数で渡します。

| 環境変数 | 中身 |
|---|---|
| `DECK_PORT` | 帯の先頭のポート |
| `DECK_PORT_COUNT` | 帯のポートの数（10）。`DECK_PORT` から `DECK_PORT + 9` まで使えます |
| `DECK_DB_NAME` | DB 名 |

ほかの端末で動かす作業（SSH）には渡しません。

## フック（`.deck/hooks.json`）

リポジトリの `.deck/hooks.json` に、動かすコマンドを書きます。

```json
{
  "setup": ["npm ci", "createdb \"$DECK_DB_NAME\" || true"],
  "pre-commit": ["npm run lint"],
  "post-commit": ["./scripts/notify.sh"],
  "remove": ["dropdb --if-exists \"$DECK_DB_NAME\""],
  "preview": "npm run dev -- --port \"$PORT\""
}
```

- `setup`：作業用のセッションを起こすときに動かします。セッションは待たせず、別に動かします。
- `pre-commit`：作業用のセッションの中の `git commit` の前に動かします。失敗したらコミットを止めます。
- `post-commit`：作業用のセッションの中の `git commit` の後に動かします。失敗してもコミットは止めません。
- `remove`：Deck が worktree を片付ける（`git worktree remove`）前に動かします。
- `preview`：作っているアプリの dev server です。ほかと違い、1つのコマンドを文字列で書きます。プレビューを開いたときに動かし、止めるまで動かし続けます（下の「プレビュー（dev server）」）。
- コマンドは worktree のフォルダで `sh -c` で順に動かし、1つ失敗したらそこで止めます。`setup` は 15 分、`remove` は 2 分で止めます（子のプロセスも止めます）。
- コマンドには上の環境変数と、`DECK_WORKTREE`（worktree のフォルダ）、`DECK_HOOK_EVENT`（`setup`・`pre-commit`・`post-commit`・`remove`・`preview`）を渡します。GitHub のトークン（`GH_TOKEN`・`GITHUB_TOKEN`）は渡しません。
- 出力と結果は worktree の git フォルダの `deck-hooks.log` に残ります。
- 同じ中身の `setup`・`remove` は、worktree ごとに1回だけ動かします。失敗しても、起動のたびに動かし直しません。直すときは中身を変えます。`pre-commit`・`post-commit` はコミットのたびに動かします（1つのコマンドは 15 分で止めます）。

### プレビュー（dev server）

`preview` のコマンドは、作業の worktree の中で動かす dev server です（#102）。Track ごとに、始める・止める・様子と出力の最後を見る API（`/v2/track-preview`、`crates/deck-api/src/preview.rs`）があります。画面では、Track に紐づいた作業のセッションの「アプリを見る」で、始める・止める・出力を見る・枠の中（スマホ・タブレット・PC の大きさ）か新しいタブで見る、ができます。看板の作業中・Preview・完了のカードの「アプリ」からも、同じ所を開けます。

- `.deck/hooks.json` のほかのフックと同じく、承認した中身だけを動かします。作業用のセッションを起こしたとき、`preview` が書いてあれば承認を聞きます。
- **見本のデータで動くコマンドにします。** 作業の bot も、この画面を自分で開いてボタンを押します（#1225）。本物の外のサービス・本物の DB・本番の鍵につながっていると、本当に送る・消すことが起きます。
- ポートは、worktree の帯の先頭（`DECK_PORT` と同じ値）を `PORT` で渡します。dev server はそのポートで待ち受けるように書きます。帯のほかのポート（`DECK_PORT + 1` から）は、セッションがテストなどに使えます。始める前にそのポートがもう開いていたら、始めません。
- 1つの worktree（Track）に1つまでです。動いているうちにもう一度開いても、2つ目は起こしません。
- ポートが開くまで待ちます（3 分。開かなければ止めます）。開いたら使える状態になります。
- だれも見なくなって 30 分たったら止めます。
- コマンドが自分で終わったら、終了コードを残します。もう一度開けば、また始めます。
- 止めるときは、子と孫をまとめて（プロセスのまとまりごと）TERM で止め、5 秒たっても終わらなければ KILL します。
- PR がマージされたか閉じられて Deck が worktree を片付けるときは、外す前に必ず止めます（動いているセッションがあるうちは止めません）。
- 出力は Deck のデータのフォルダの `previews/<DB 名>.log` に残ります。前の回の出力は `.log.old` に回します。
- 動かしているプロセスのまとまりの番号を、worktree の git フォルダの `deck-preview.pid` に書きます。Deck をふつうに止めたときは、動いている dev server も一緒に止めます（自動では始め直しません）。Deck が異常終了して残ったものは、次に開くときと片付けるときに、そのプロセスが worktree の中で動いていると確かめてから止めます。
- 見るときは、Deck を通す入口を使います（config.json の `preview`。[security.md](security.md#作っているアプリのプレビューの入口任意既定は使わない)）。dev server は `127.0.0.1` で待ち受けるように書いてください（例：`npx vite --port $PORT --strictPort --host 127.0.0.1`）。`0.0.0.0` にすると、入口を通さずに tailnet の相手から直接届き、`http://<機械の名前>:<ポート>` で開いたブラウザは Deck の Cookie もそのまま送ります。
- 入口からの要求の `Host` は `localhost:<ポート>` になります（Vite などの host の確かめを通すため）。アプリが `Host` から作る絶対 URL（OAuth の戻り先など）は、ほかの端末からは開けません。https だけで待ち受ける dev server は通せません。
- 自動の更新（HMR の WebSocket）は、ページと同じポートへつなぐ形なら通ります（Vite・Next・webpack-dev-server のふつうの設定）。HMR だけ別のポートにする設定（Vite の `server.hmr.port` など）では、ページは出ても自動で更新されません。
- `setsid` などで自分でまとまりから抜ける（デーモンになる）dev server は止められません。そのプロセスが worktree の中で動いていると、片付けはその worktree を外しません（`target/` だけを消します）。

#### 組み立てが要るアプリ：`/.deck-build`

ソースを直しても、組み立て直すまで画面に出ないアプリがあります。画面を開いて確かめる側（bot が画面を開く道具、#1225）が「開いた画面は今のソースのものか」を見分けられるように、dev server は `/.deck-build` で次の JSON（1 KB まで）を返せます。返さなくてもかまいません。

```json
{"deck_build":1,"id":"1798018376995-1","state":"ready"}
```

- `id`：**いま配っている画面**の組み立ての名前。組み立てごとに変えます。組み立て中と失敗のあとは前のもののままにし、まだ1度も済んでいなければ空にします。
- `state`：`ready`（今のソースの画面）・`stale`（ソースが変わったのに、まだ組み立てが始まっていない）・`building`・`failed`。聞かれたその場でソースを見て決めます。

#### Deck 自身のプレビュー

このリポジトリの `.deck/hooks.json` の `preview` は、`crates/deck-web/examples/preview/` を動かします。

- すぐに待ち受け、最初の組み立てが済むまでは「組み立て中」の画面を返します。そのあとは、画面（deck-web）か見本のサーバー（deck-service の `dev_server`）が使う crate のソースが変わるたびに、変わった方を debug のビルドで組み立て直して差し替えます。失敗したら、画面にエラーを出します。開いている画面は読み直しません。
- `/web/` は組み立てた物、ほかは `dev_server --sample` です。データは作りもので、GitHub にも本物の保存先にも触りません。
- `wasm32-unknown-unknown` と、`Cargo.lock` と同じ版の `wasm-bindgen` が要ります。なければ、何が足りないかを画面に出します（勝手には入れません）。
- 組み立ては、この PC で同時に1つだけです（`~/.cache/project-deck/preview-build.lock`）。ほかの worktree の組み立てが終わるのを待ちます。組み立てた物は worktree の `target/deck-preview/` に、作業の `cargo test` などとは分けて置きます（合わせて 4 GB ほど。worktree を片付けると消えます）。
- 控えを `mv` や `cp -p` で戻すと、中身が変わっても更新時刻は古いままで、cargo は組み立て直しません。そのときは、その crate の組み立てた物を消してから組み立てます（1分ほどかかります）。
- この道具そのものを直したときは、プレビューを止めて始め直します。

### コミットの前後のフックの仕組み

- 承認した中身のコマンドを埋め込んだ小さな sh のスクリプト（shim）を、worktree の git フォルダの `deck-hooks/` に書きます。
- 作業用のセッションにだけ、`GIT_CONFIG_COUNT`・`GIT_CONFIG_KEY_n`・`GIT_CONFIG_VALUE_n` で、`includeIf.gitdir:<worktree の git フォルダ>` を渡します。読ませるのは、`core.hooksPath` を `deck-hooks/` に向けた設定ファイル（git フォルダの `deck-hooks.config`）です。そのため、向け先はその worktree の git にだけ効き、同じセッションでほかのリポジトリ（clone 本体やテストの一時のリポジトリ）でコミットしても、Deck のコマンドは動かず、そのリポジトリのフックが動きます。サービスの環境に `GIT_CONFIG_COUNT` があれば、その続きの番号に足します。clone の設定ファイルは書き換えません。Deck が自分で動かす git や、`setup`・`remove` のコマンドには渡しません。
- shim は動くたびに、もともとのフックのフォルダ（clone の `core.hooksPath`、なければ clone の git フォルダの `hooks/`）を探し、同じ名前の実行できるファイルをまず動かして、そのあと Deck のコマンドを動かします。もともとの `pre-commit` が失敗したら、そこで止めます。`commit-msg`・`pre-push` などのほかのフックの名前にも、もともとのフックへそのまま渡す shim を置きます（あとで足したフックも動きます。`reference-transaction`・`post-index-change` は何度も呼ばれるので、書いたときにもともとのフックがあったときだけ置きます）。
- shim は作業用の worktree をセッションに渡すときと、承認したときに書き直します。セッションの途中で承認したときは、次にセッションを起こしたときから動きます。
- `.deck/hooks.json` からコミットのフックを消したら、承認の前でも、shim はもともとのフックへ渡すだけになり、次に起こすセッションからは向けません（動くコマンドが減るだけなので）。
- 作業用のセッションの中で `git config core.hooksPath` を見ると `deck-hooks/` を指します。そこへフックを入れる道具（lefthook など）を動かすと、次に shim を書き直すときに上書きされます。フックの道具は、セッションの外で入れてください。
- 時間の上限は `timeout -k` が使える環境だけで効きます（macOS には `timeout` がないので、上限なしで動きます）。

### ほかのツールのフックとの対応

Worktrunk などにある名前のうち、Deck では次のものが同じ役を受け持ちます。`.deck/hooks.json` に書いても動かさず、作業用のセッションを起こすときにサービスのログに1行残します。`deck-service --check` と起動のときの調べ（doctor）も、設定の `repos` の clone ごとに1行の注意を出します。

| 名前 | Deck での受け持ち |
|---|---|
| `switch`（`pre-switch`・`post-switch`） | Deck は worktree を切り替えません。作業ごとに worktree を作るので、始めるときのコマンドは `setup` に書きます |
| `pre-merge` | マージの前の確かめは、CI の必須のチェックが受け持ちます。CI に書きます |
| `post-merge` | マージのあとの片付けは `remove`（worktree を外す前）が受け持ちます |

ほかの知らない名前も動かしません（中身のハッシュには入るので、承認の対象にはなります）。

## 参考にしたもの

- Worktrunk（worktree のフック、プロジェクトのフックの承認、ブランチ名からのポートと DB 名）
- Conductor（ワークスペースごとのポート `CONDUCTOR_PORT`、setup と archive のスクリプト）
