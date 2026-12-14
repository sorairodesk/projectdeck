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
  "remove": ["dropdb --if-exists \"$DECK_DB_NAME\""]
}
```

- `setup`：作業用のセッションを起こすときに動かします。セッションは待たせず、別に動かします。
- `pre-commit`：作業用のセッションの中の `git commit` の前に動かします。失敗したらコミットを止めます。
- `post-commit`：作業用のセッションの中の `git commit` の後に動かします。失敗してもコミットは止めません。
- `remove`：Deck が worktree を片付ける（`git worktree remove`）前に動かします。
- コマンドは worktree のフォルダで `sh -c` で順に動かし、1つ失敗したらそこで止めます。`setup` は 15 分、`remove` は 2 分で止めます（子のプロセスも止めます）。
- コマンドには上の環境変数と、`DECK_WORKTREE`（worktree のフォルダ）、`DECK_HOOK_EVENT`（`setup`・`pre-commit`・`post-commit`・`remove`）を渡します。GitHub のトークン（`GH_TOKEN`・`GITHUB_TOKEN`）は渡しません。
- 出力と結果は worktree の git フォルダの `deck-hooks.log` に残ります。
- 同じ中身の `setup`・`remove` は、worktree ごとに1回だけ動かします。失敗しても、起動のたびに動かし直しません。直すときは中身を変えます。`pre-commit`・`post-commit` はコミットのたびに動かします（1つのコマンドは 15 分で止めます）。

### コミットの前後のフックの仕組み

- 承認した中身のコマンドを埋め込んだ小さな sh のスクリプト（shim）を、worktree の git フォルダの `deck-hooks/` に書きます。
- 作業用のセッションにだけ、`GIT_CONFIG_COUNT`・`GIT_CONFIG_KEY_n`・`GIT_CONFIG_VALUE_n` で `core.hooksPath` を `deck-hooks/` に向けて渡します（サービスの環境に `GIT_CONFIG_COUNT` があれば、その続きの番号）。clone の設定ファイルは書き換えません。Deck が自分で動かす git や、`setup`・`remove` のコマンドには渡しません。
- shim はまず、もともとのフック（clone の `core.hooksPath` か、clone の git フォルダの `hooks/` にある同じ名前の実行できるファイル）を動かし、そのあと Deck のコマンドを動かします。もともとの `pre-commit` が失敗したら、そこで止めます。`commit-msg` などのほかのもともとのフックには、そのまま渡す shim を置きます。
- shim は作業用のセッションを起こす前と、承認したときに書き直します。セッションの途中で承認したときは、次にセッションを起こしたとき（起こし直しを含む）から動きます。
- `.deck/hooks.json` からコミットのフックを消したら、shim はもともとのフックへ渡すだけになり、次に起こすセッションからは向けません。

### 承認

リポジトリに書いたコマンドを、利用者が見ないまま動かさないようにします。

- フックは、中身（ファイル全体の SHA-256）を利用者が承認したものだけ動かします。承認は clone ごとに、clone の git フォルダの `deck-hooks-approved` に残ります。
- 承認されていない中身の `setup`・`pre-commit`・`post-commit` があると、Deck はコマンドを見せて「承認して動かす／動かさない」の判断待ちを出します。承認すると記録して、その worktree の `setup` を動かし、コミットのフックの shim を書きます。
- 承認されていない中身の shim は書きません。中身が変わったら、承認し直すまで、前に承認した中身のコミットのフックが動きます。
- 判断待ちを出したあとにファイルが書き換えられていたら、承認しても記録せず、動かしません（次にセッションを起こしたとき、新しい中身でもう一度聞きます）。
- 中身が1文字でも変わったら、もう一度聞きます。
- 承認されていない `remove` は動かさずに、worktree を片付けます。
- `.deck/hooks.json` がリンクだったり、64 KiB を超えたり、コマンドが 20 個を超えたりするときは、読みません。

### ほかのツールのフックとの対応

Worktrunk などにある名前のうち、Deck では次のものが同じ役を受け持ちます。`.deck/hooks.json` に書いても動かさず、作業用のセッションを起こすときにサービスのログに1行残します。

| 名前 | Deck での受け持ち |
|---|---|
| `switch`（`pre-switch`・`post-switch`） | Deck は worktree を切り替えません。作業ごとに worktree を作るので、始めるときのコマンドは `setup` に書きます |
| `pre-merge` | マージの前の確かめは、CI の必須のチェックが受け持ちます。CI に書きます |
| `post-merge` | マージのあとの片付けは `remove`（worktree を外す前）が受け持ちます |

ほかの知らない名前も動かしません（中身のハッシュには入るので、承認の対象にはなります）。

## 参考にしたもの

- Worktrunk（worktree のフック、プロジェクトのフックの承認、ブランチ名からのポートと DB 名）
- Conductor（ワークスペースごとのポート `CONDUCTOR_PORT`、setup と archive のスクリプト）
