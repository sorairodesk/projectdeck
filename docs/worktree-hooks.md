# worktree ごとのポート・DB 名とフック

Deck は Issue の作業ごとに worktree を作ります（`<worktree の置き場所>/<owner>/<repo>/issue-<番号>`）。同じリポジトリの作業を並べて動かしても、開発用のサーバーや DB がぶつからないように、worktree ごとにポートの帯と DB 名を決めます。また、リポジトリに書いたコマンド（フック）を、作業を始めるときと worktree を片付けるときに動かせます（#94）。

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
  "remove": ["dropdb --if-exists \"$DECK_DB_NAME\""]
}
```

- `setup`：作業用のセッションを起こすときに動かします。セッションは待たせず、別に動かします。
- `remove`：Deck が worktree を片付ける（`git worktree remove`）前に動かします。
- コマンドは worktree のフォルダで `sh -c` で順に動かし、1つ失敗したらそこで止めます。`setup` は 15 分、`remove` は 2 分で止めます（子のプロセスも止めます）。
- コマンドには上の環境変数と、`DECK_WORKTREE`（worktree のフォルダ）、`DECK_HOOK_EVENT`（`setup` か `remove`）を渡します。GitHub のトークン（`GH_TOKEN`・`GITHUB_TOKEN`）は渡しません。
- 出力と結果は worktree の git フォルダの `deck-hooks.log` に残ります。
- 同じ中身のフックは、worktree ごとに1回だけ動かします。失敗しても、起動のたびに動かし直しません。直すときは中身を変えます。

### 承認

リポジトリに書いたコマンドを、利用者が見ないまま動かさないようにします。

- フックは、中身（ファイル全体の SHA-256）を利用者が承認したものだけ動かします。承認は clone ごとに、clone の git フォルダの `deck-hooks-approved` に残ります。
- 承認されていない中身の `setup` があると、Deck はコマンドを見せて「承認して動かす／動かさない」の判断待ちを出します。承認すると記録して、その worktree の `setup` を動かします。
- 判断待ちを出したあとにファイルが書き換えられていたら、承認しても記録せず、動かしません（次にセッションを起こしたとき、新しい中身でもう一度聞きます）。
- 中身が1文字でも変わったら、もう一度聞きます。
- 承認されていない `remove` は動かさずに、worktree を片付けます。
- `.deck/hooks.json` がリンクだったり、64 KiB を超えたり、コマンドが 20 個を超えたりするときは、読みません。

## 参考にしたもの

- Worktrunk（worktree のフック、プロジェクトのフックの承認、ブランチ名からのポートと DB 名）
- Conductor（ワークスペースごとのポート `CONDUCTOR_PORT`、setup と archive のスクリプト）
