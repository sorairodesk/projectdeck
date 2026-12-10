# 版の切り替え（一瞬のメンテナンスで版を変える）

本番の deck-service を、止まる時間を数秒にとどめて新しい版へ入れ替え、だめならすぐ前の版へ戻すための仕組みと手順です。
道具は [`deploy/deckctl`](../deploy/deckctl)、データの形の決まりは [data-compat.md](data-compat.md) にあります。

## 仕組み

```text
画面・CLI・アプリ ──→ 入口 deck-entry（決まったポート: API 18765、クラウドの MCP 18766）
                         │ active.json を接続ごとに読む
                         ├─→ 枠 a: deck-service（版 X、127.0.0.1:18781 / 18782）
                         └─→ 枠 b: deck-service（版 Y、127.0.0.1:18791 / 18792）
```

- 利用者がつなぐ先は入口だけで、入口は版を変えても止めません。版は枠 a・b を交互に使い、このPCの中（loopback）だけで待ち受けます。
- 入口は HTTP を解かず TCP のまま中継するので、`Host` のヘッダーや SSE はそのまま deck-service に届きます。中継先はこのPCの中に限ります。
- 統括 bot・定期の取得・通知・マージキューは、同じ保存先に対して2つ同時に動くと二重に働くので、**全部の仕事をする版は常に1つ**です。そのため切り替えは「前の版を止める → 新しい版を立てる → 確かめる → 入口を向け直す」の順で、その間に来た接続は入口が待たせます（`hold_secs`、既定120秒）。手元の試験では止まっていた時間は1〜2秒でした。前の版が動かしている claude を終わらせるのに時間がかかると、そのぶん延びます（最長で停止60秒と起動確認60秒）。利用者からは少し遅い応答に見えるだけで、失敗にはなりません。
- 前の版はファイルも設定も残すので、戻すのも同じ手順で数秒です。
- 新しい版を本番で立てる前に、本番の保存先の写しで「待機の起動」（`deck-service --standby`。読むだけの要求に答える API と画面の配信だけで、裏方の処理も書き込みも動かさない）を確かめます。本番には触りません。
- `switch` と `rollback` は同時に1つしか動かず（`DECK_HOME/.lock`）、前の版を止めてから入口を向け直すまでに失敗したり中断したりしたら、前の版を立て直します。Deck の中（deck-service が起こした claude など）から呼ぶと、前の版を止めた時点で自分も止まるので、別のユニット（`deck-switch-<時刻>`）として動かし直します。

## 置き場所

`DECK_HOME`（既定 `~/.local/share/projectdeck-deploy`）の下に置きます。保存先（`data_dir`）は今までの場所のままで、版の間で共有します。

| 場所 | 中身 |
|---|---|
| `config.json` | 本番の設定。`bind`・`web_dir`・`cloud_mcp.bind` は版ごとに deckctl が上書きする |
| `entry.json` | 入口の設定（雛形 [`deploy/entry.example.json`](../deploy/entry.example.json)） |
| `active.json` | 今の版と中継先。deckctl が書き、入口が読む |
| `previous` | 1つ前の版の名前 |
| `bin/deck-entry` | 入口のプログラム（入口を更新するときだけ置き換える） |
| `releases/<版>/` | `bin/`（deck-service・deck-store-admin・deck-entry）、`site/web/`（画面）、`config.json`、`release.json`（版・`commit`・`repo`（`owner/name`）・作った時刻。マージキューは `repo` が同じリポジトリの件だけ、本番に入ったかを `commit` で見る。`repo` は `DECK_SOURCE_REPO` か origin の URL から読む） |
| `backups/` | 切り替えの直前に取った保存先の写し |

## 初めての準備（1回だけ）

1. `DECK_HOME` を作り、本番の設定を `config.json` として置く（`bind` などは deckctl が上書きするので、そのままでよい）。
2. 入口の設定 `entry.json` を作る。今までの待ち受け（`config.json` の `bind` と `cloud_mcp.bind`）と同じ場所を `listen` に書き、`active_file` に `DECK_HOME/active.json` を書く。
3. [`deploy/systemd/`](../deploy/systemd/) の2つのユニットを `~/.config/systemd/user/` に置き、`systemctl --user daemon-reload`。`deck-service@.service` の `Environment` は今の本番のユニットに合わせる。ログアウト中も動かすには `loginctl enable-linger`。
4. 最初の版を `deckctl install` で作り、その `bin/deck-entry` を `DECK_HOME/bin/` に置く。

## 毎回の手順

```bash
deploy/deckctl install 2026-12-11-abc1234 ~/src/projectdeck   # 版を作る（ソースは develop を取ったもの）
deploy/deckctl preflight 2026-12-11-abc1234                   # 本番の写しで確かめる。本番は触らない
deploy/deckctl switch 2026-12-11-abc1234                      # 切り替える（数秒）
deploy/deckctl status
```

- `preflight` は保存先の形が進むかも出します（例: `本番 v22 → この版で開いたあと v23`）。進む場合は [data-compat.md](data-compat.md) の決まりで、前の版でも読めるかが分かります。
- `switch` は、新しい版が60秒以内に起動確認を通らなければ、新しい版を止めて前の版を立て直し、入口は向け直しません。
- 起動確認は、`GET /v2/state` が JSON を返すこと、画面を配る版なら `GET /web/` が 200、クラウドの MCP の待ち受けがあれば `GET /mcp-cloud` が 405（POST だけを受ける）を返すことです。本番の設定に `api_token_file` があれば、そのトークンを送ります（`DECK_TOKEN_FILE` で別のファイルも渡せます）。

## 戻す

```bash
deploy/deckctl rollback   # 1つ前の版へ。その版が前に使った設定のまま立てる
```

保存先の形が、前の版では読めない形に進んでいた場合（[data-compat.md](data-compat.md) の `MIN_READER` を上げた版）は、前の版が起動確認を通らず、今の版に戻ります。そのときは保存先を写しから戻します。

写しは2か所にあります。

- `<data_dir>/backups/deck-v<n>-<時刻>.sqlite3`: 新しい版が移行する直前に自動で取る（`<n>` は移行の前の版）
- `DECK_HOME/backups/deck-<時刻>.sqlite3`: `deckctl switch` が切り替えの直前に取る

```bash
systemctl --user stop deck-service@<今の版>
mv <data_dir>/deck.sqlite3 <data_dir>/deck.sqlite3.broken    # -wal・-shm も一緒に
releases/<前の版>/bin/deck-store-admin restore <data_dir>/backups/deck-v<n>-<時刻>.sqlite3 <data_dir>/deck.sqlite3
deploy/deckctl rollback
```

写しから戻すと、写しのあとの書き込みは失われます。

## 本番の設定で明示しておく欄

省いたときの既定が「何もしない・何も除かない」になる欄があります。本番の設定（`DECK_HOME/config.json`）では次を明示します。

- `exclude_names`: 見せたくない作業フォルダの名前。書かなければ何も除かれず、業務のフォルダも外のセッションの一覧・Orca の窓・Vault の書類に出ます。
- `cloud_mcp.board.labels`: 掲示板のトークンで付けてよいラベル。省くと何も付けられません。
- `cloud_mcp.board.confirmed_label`: 確認済みのラベル。省くと `確認済み` になります。掲示板のリポジトリで使っている名前と違うなら明示し、リポジトリにそのラベルがなければ作ります。
- `cloud_mcp.board.repo`: 掲示板の対象。公開リポジトリへ移す場合はここを切り替えます。`projects` の `repos` と `merge_queue` の対象も同じリポジトリへ向けます。
- 知らない欄は書き間違いとして断ります。`preflight` が断られた欄を出すので、消してから切り替えます。

### 切り替えのあとに確かめること

- 画面（`/web/`）が開き、企画・作業・セッションが前と同じに見える
- 業務のフォルダのセッションが一覧に出ていない（`exclude_names`）
- 統括 bot が動き、判断待ちが画面に出る
- クラウドの MCP がトンネルの先から答える（トークンなしで 401）
- 掲示板の確認済みの数が前と同じ（`confirmed_label`）
- 通知（ntfy）が届く
