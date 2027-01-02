# 版の切り替え（一瞬のメンテナンスで版を変える）

本番の deck-service を、止まる時間を数秒にとどめて新しい版へ入れ替え、だめならすぐ前の版へ戻すための仕組みと手順です。
道具は [`deploy/deckctl`](../deploy/deckctl)、データの形の決まりは [data-compat.md](data-compat.md) にあります。
版の切り替えでは変わらない、サービスが起こす Claude Code の版を固定する手順は [claude-version-pin.md](claude-version-pin.md) にあります。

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
- 同じ保存先で deck-service が2つ動かないように、`deck-service` は保存先を開く前に `<data_dir>/service.lock` の排他を取り、プロセスが終わるまで放しません。ほかの deck-service が持っていれば、30秒まで待ってから起動を断ります。前の版を止めたあとの切り替えには影響しません。
- 前の版はファイルも設定も残すので、戻すのも同じ手順で数秒です。
- 新しい版を本番で立てる前に、本番の保存先の写しで「待機の起動」（`deck-service --standby`。読むだけの要求に答える API と画面の配信だけで、裏方の処理も書き込みも動かさない）を確かめます。本番には触りません。
- `switch` と `rollback` は同時に1つしか動かず（`DECK_HOME/.lock`）、前の版を止めてから入口を向け直すまでに失敗したり中断したりしたら、前の版を立て直します。Deck の中（deck-service が起こした claude など）から呼ぶと、前の版を止めた時点で自分も止まるので、別のユニット（`deck-switch-<時刻>`）として動かし直します。

## 置き場所

`DECK_HOME`（既定 `~/.local/share/projectdeck-deploy`）の下に置きます。保存先（`data_dir`）は今までの場所のままで、版の間で共有します。

| 場所 | 中身 |
|---|---|
| `config.json` | 本番の設定。`bind`・`web_dir`・`cloud_mcp.bind`・`preview.bind` は版ごとに deckctl が上書きする |
| `claude-accounts.json` など | サービスが設定の隣から読むファイル。進めるとき、deckctl が版のフォルダへ写す（[設定の隣のファイル](#設定の隣のファイル)） |
| `entry.json` | 入口の設定（雛形 [`deploy/entry.example.json`](../deploy/entry.example.json)） |
| `active.json` | 今の版と中継先。deckctl が書き、入口が読む |
| `previous` | 1つ前の版の名前 |
| `bin/deck-entry` | 入口のプログラム（入口を更新するときだけ置き換える） |
| `bin/deckctl` | 定期のバックアップのユニットが呼ぶ deckctl（`deploy/deckctl` の写し） |
| `releases/<版>/` | `bin/`（deck-service・deck-store-admin・deck-entry）、`site/web/`（画面）、`config.json`、`release.json`（版・`commit`・`repo`（`owner/name`）・作った時刻・`reads_store`（この版が読める保存先の版）。マージキューは `repo` が同じリポジトリの件だけ、本番に入ったかを `commit` で見る。`repo` は `DECK_SOURCE_REPO` か origin の URL から読む） |
| `backups/` | 切り替えの直前に取った保存先の写し |
| `backups/daily/` | 定期のバックアップ（`deckctl backup`）の写し。`DECK_BACKUP_DIR` で別の場所にできる |
| `backups/.staging/` | 定期のバックアップが、保存先を `DECK_BACKUP_DIR` へ写す前に置く一時の置き場所 |

### 設定の隣のファイル

サービスは、設定の欄にしていない決まりを、読んだ `config.json` と同じフォルダのファイルから読みます。本番では `DECK_HOME/config.json` の隣に置きます。`releases/<版>/` に直に置くと、次の版では使われません。

`claude-accounts.json`・`claude-prices.json`・`second-review.json`・`github-identities.json`・`work-autonomy.json`・`codex.json`・`agent-traces-off`（空のファイル）

- **進めるとき**（`switch`・`auto`）と **`preflight`**：この7つだけを、版の設定の隣へ写します。`DECK_HOME` から消したものは、版のフォルダからも消します。置いたり書き換えたりした中身が効くのは、次に版を切り替えたときです。
- **戻すとき**（`rollback`）：戻す版のフォルダにあるファイルをそのまま使い、写しも消しもしません（`config.json` と同じ。新しい書き方を古い版が読めず、起動しないのを避けるため）。今の `DECK_HOME` と違うものは、名前だけを注意に出します（`auto` が戻したときは、知らせにも書きます）。
- **すぐ効かせる・すぐ止める**：起動し直しただけでは、版のフォルダの写しが読まれます。`DECK_HOME` のファイルを変える（消す）のと同じことを、`releases/<今の版>/` の中でもします。次に `releases/<今の版>/bin/deck-service --check releases/<今の版>/config.json` が 0 で終わるのを見てから（書き間違いがあると、起動を断って本番が止まったままになる）、`systemctl --user restart deck-service@<今の版>` で起動し直します。切り替えと違って待たないので、動いている作業は割り込まれ、起動のあとに続きを頼みます（bot の停止中とリポジトリの保護中の作業は、解けたあと）。まだ始まっていない会話の最初の指示は消えます。
- 前の版へ `rollback` でなく `switch` で移ると、その版が前に使ったファイルは、今の `DECK_HOME` の中身に替わります。
- `auto` は、前からある `deckctl` で切り替えたあとで、自分を新しくします。写す名前を足した版では、その版へ移る1回だけ、新しい名前のファイルは写りません（次の切り替えから写ります。急ぐなら、先に `deckctl` を新しくします）。
- 写したファイルは、持ち主だけが読めます（0600。元がそれより狭ければ合わせます）。symlink は、リンクでなく中身を写します。リンク先がないなど読めないものがあれば、前の版を止める前にやめます。
- `deckctl backup` は `data_dir` だけを写すので、この6つと `config.json` は入りません。
- 一覧は `deploy/deckctl` の `SIDE_FILES` と、サービスの `CONFIG_SIDE_FILES` の2か所にあります。ずれると試験が落ちます。

## 初めての準備（1回だけ）

1. `DECK_HOME` を作り、本番の設定を `config.json` として置く（`bind` などは deckctl が上書きするので、そのままでよい）。
2. 入口の設定 `entry.json` を作る。今までの待ち受け（`config.json` の `bind` と `cloud_mcp.bind`）と同じ場所を `listen` に書き、`active_file` に `DECK_HOME/active.json` を書く。Tailscale Serve の利用者の見出しで入る設定（`tailscale_identity`）を使うなら、Serve は `api` の loopback の待ち受けへ HTTP の形で向ける。見出しを使う版へは、入口が中継の初めに PROXY の行で本当の相手を伝える（`deckctl switch` が `active.json` の `proxy_targets` に書く。古い入口はその版へ中継しないので、`bin/deck-entry` を新しくして入口を起こし直す。[security.md](security.md#tailscale-serve-の利用者で認証する任意既定は使わない) の「Tailscale Serve の利用者で認証する」）。
3. [`deploy/systemd/`](../deploy/systemd/) の2つのユニットを `~/.config/systemd/user/` に置き、`systemctl --user daemon-reload`。`deck-service@.service` の `Environment` は今の本番のユニットに合わせる。ログアウト中も動かすには `loginctl enable-linger`。
4. 最初の版を `deckctl install` で作り、その `bin/deck-entry` を `DECK_HOME/bin/` に置く。
5. 定期のバックアップを有効にする（[定期のバックアップ](#定期のバックアップ)）。

### プレビューの入口を使うとき

作っているアプリを Deck を通して見る入口（[security.md](security.md#作っているアプリのプレビューの入口任意既定は使わない)）を本番で使うには、次の2つを足します。

1. `config.json` に `"preview": { "bind": "127.0.0.1:28767" }` を書く（ブラウザに見せるポートを `bind` に書く。deckctl が版の設定で枠のポートに替え、元のポートを `public_port` に残す）。https で別の名前にするときは `public_origin` を足す。
2. `entry.json` の `listen` に、そのポートの待ち受けを足して、入口を起こし直す（例：`{ "bind": "100.64.0.1:28767", "target": "preview" }`）。

次の `switch` から効きます。枠ごとのポートは、クラウドの MCP の次の番号（18783 と 18793）です。`DECK_SLOT_A`・`DECK_SLOT_B`・`DECK_CHECK` の3つ目で変えられます。入口を知らない版（`deck-service --features` に `preview-v1` を出さない）へ切り替えるときは、deckctl が版の設定から外して知らせます。そのあいだ、この入口は答えません。`rollback` はその版が前に動いたときの設定で戻すので、`preview` を書く前に動かした版へ戻したときも、次に進めるまでこの入口は答えません。

## 毎回の手順

```bash
deploy/deckctl install 2026-12-11-abc1234 ~/src/projectdeck   # 版を作る（ソースは develop を取ったもの）
deploy/deckctl preflight 2026-12-11-abc1234                   # 本番の写しで確かめる。本番は触らない
deploy/deckctl switch 2026-12-11-abc1234                      # 切り替える（数秒）
deploy/deckctl status
```

- `preflight` は保存先の形が進むかも出します（例: `本番 v22 → この版で開いたあと v23`）。進む場合は [data-compat.md](data-compat.md) の決まりで、前の版でも読めるかが分かります。
- `deck-service` は起動の前に危ない設定（トークンなしの loopback の外の待ち受け、だれでも書ける設定ファイルや `data_dir` など）を調べ、断るものがあれば起動しません。deckctl が作る版の設定は `bind` と `cloud_mcp.bind` を `127.0.0.1` の枠のポートにするので、トークンの有無では断られません（`api_token_file` は本番の設定のものをそのまま使い、そのファイルとフォルダの権限は調べます）。注意（`data_dir` の権限など）は `preflight` の記録と journal に出ます。本番の設定は、切り替えの前に `releases/<版>/bin/deck-service --check DECK_HOME/config.json` でも確かめられます。入口（deck-entry）の `listen` はこの検査の外なので、`deckctl preflight` と `deckctl switch` は、本番に手を入れる前に `entry.json` を読み、`target` が `api` の待ち受けに loopback の外（IPv4 の `127.0.0.0/8` と IPv6 の `::1` 以外。tailnet の `100.64.0.1` など）があるのに、版の設定の元（本番の設定か、`rollback` では戻す版が前に使った設定）に `api_token_file` がなければ止めます（`rollback` は急ぎで戻すためのものなので止めず、注意を出してそのまま戻します。deckctl は deck-service と同じ利用者で走らせます（版の設定は 0600 なので）。この変更より前に作った版の設定は 0644 のままなので、`chmod 600 DECK_HOME/config.json DECK_HOME/releases/*/config.json` で合わせます）。tailnet で待ち受けるなら本番の設定に `api_token_file` を書きます。`cloud` の待ち受けはクラウドの MCP が自分のトークンで守るので、この確かめの外です。版の設定（`releases/<版>/config.json` と `preflight` の写しの設定）は、ntfy の topic などの秘密が入ることがあるので、持ち主だけが読めるように作ります（0600。本番の設定がそれより狭ければ合わせます）。`preflight` の写しの `data` フォルダも 0700 で作ります。
- 画面ごとに分けた WASM は、ファイルの名前にも版ごとの印が入ります。切り替えたあと、開いたままの古い画面がまだ読んでいない画面を開くと 404 になり、「画面を読み直す」を勧める知らせが出ます。読み直せば直ります。
- `switch` は、新しい版が60秒以内に起動確認を通らなければ、新しい版を止めて前の版を立て直し、入口は向け直しません。前の版が保存先を読めなくなっていれば、前の版は起こしません（[前の版が保存先を読めないとき](#前の版が保存先を読めないとき)）。
- 起動確認は、`GET /v2/state` が JSON を返すこと、画面を配る版なら `GET /web/` が 200、クラウドの MCP の待ち受けがあれば `GET /mcp-cloud` が 405（POST だけを受ける）を返すことです。本番の設定に `api_token_file` があれば、そのトークンを送ります（`DECK_TOKEN_FILE` で別のファイルも渡せます）。

## 戻す

```bash
deploy/deckctl rollback   # 1つ前の版へ。その版が前に使った設定のまま立てる
```

bot が送る発言を別の表（`bot_outbox`、#773）にためる前の版へ戻している間、そこで待っている発言（CI の直しの依頼、dot への知らせなど）は渡りません。前の版はこの表を読まないので、利用者の発言として渡ることも、二重に渡ることもありません。新しい版に戻すと渡ります。前の版が動いている間に足された発言は、だれのものか分からないので、新しい版に戻ったあとは bot のものと同じ確認を通してから渡します（停止中と、リポジトリの保護中は待ちます）。

テストの案の表（`bot_test_ideas`、#773）も、前の版は読みません。前の版へ戻している間に「Track にする」と答えた案は、前の版が Issue と Track を作ることがあります。新しい版は、作られた Issue を本文の印で見つけて使います。

Codex の変更の取り込み（#90）を知らない前の版へ戻すときは、先に、取り込みの途中のものがないかを見ます。

```bash
grep -lE '"state":("writing"|\{"stopped")' <data_dir>/codex-results/*/plan.json
```

出たものは、作業フォルダ（その `plan.json` の `worktree`）に半分だけ書かれているかもしれません。前の版は計画を読まないので、印も知らせもなく、そのフォルダで作業を始めます。できれば、今の版で取り込みを終えてから戻します（`writing` は、今の版を起動し直すと続きから書きます）。急ぐときは、戻した後、そのフォルダでは作業を始めず、新しい版に戻してから続けます。フォルダの中の `.deck-import-*.tmp` は書きかけの仮のファイルで、新しい版に戻さないなら消してかまいません。

保存先の形が、前の版では読めない形に進んでいた場合（[data-compat.md](data-compat.md) の `MIN_READER` を上げた版）は、前の版が起動確認を通らず、今の版に戻ります。そのときは保存先を写しから戻します。

写しは2か所にあります。

- `<data_dir>/backups/deck-v<n>-<時刻>.sqlite3`: 新しい版が移行する直前に自動で取る（`<n>` は移行の前の版）
- `DECK_HOME/backups/deck-<時刻>.sqlite3`: `deckctl switch` が切り替えの直前に取る

```bash
systemctl --user stop deck-service@<今の版>
db=<data_dir>/deck.sqlite3
old="$db.broken-$(date +%Y%m%dT%H%M%S)"    # 打ち直しても、前にどけた保存先を消さない
for s in "" -journal -wal -shm; do [ ! -e "$db$s" ] || mv "$db$s" "$old$s"; done
<DECK_HOME>/releases/<前の版>/bin/deck-store-admin restore <data_dir>/backups/deck-v<n>-<時刻>.sqlite3 "$db" &&
    deploy/deckctl rollback    # restore が失敗したら戻さない（空の保存先で動き出す）
```

写しから戻すと、写しのあとの書き込みは失われます。定期のバックアップ（`DECK_BACKUP_DIR`、既定 `DECK_HOME/backups/daily/`）の `deck-<時刻>.sqlite3` からも同じ手順で戻せます。

### 新しい版が移行の途中で落ちたとき

新しい版が保存先の移行の途中で落ちると（電源が切れた、強制終了したなど）、保存先に書きかけの記録（`deck.sqlite3-journal`）が残ることがあります。`deckctl` の `switch`・`rollback` と、切り替えに失敗したときの切り戻しは、これを見つけると、どの版も動いていないと確かめてから、保存先を1回開いて書きかけを巻き戻し、そのまま続けます（#1895）。形の移行は当てません。データは失われません。

次のどれかなら、保存先を触らずに、わけを出して断ります（終了コードは 3。切り替えに失敗したあとの切り戻しの中なら、前の版の代わりに新しい版を起こし直し、終了コードは 1）。

- `releases/` のどれかの版が動いている。起動に失敗してやり直しを待っている間も、動いているとみなす。その版が画面を開けるほど動いているなら、大きい書き込みの途中なので、止めずに少し待ってやり直す。そうでなければ、止めてから（`systemctl --user stop deck-service@<版>`）やり直す
- 版が動いているかを systemd に聞けない
- ユニットのほかに、保存先を開いているプロセスがある（番号を出す）
- ほかの `deckctl` が切り替えかバックアップをしている

`deckctl status` は読むだけなので巻き戻さず、「書きかけの記録が残っている」と出します。

`deckctl` も一緒に落ちたとき（電源が切れたときなど）、入口はまだ切り替える前の版を向いています。先に `deckctl status` を見ます。切り替える前の版が動いていて画面も開けるなら、書きかけはもう巻き戻っています。どちらの場合も、`deckctl switch <新しい版>` をやり直します。**`deckctl rollback` は使いません**（切り替える前の版ではなく、さらに1つ前の版へ戻ります）。

移行に60秒より長くかかる版は、起動確認で落ちて切り戻されます。`journalctl --user -u deck-service@<新しい版>` に失敗が出ていなければ、`DECK_HEALTH_SECS=600 deckctl switch <新しい版>` のように、待つ秒を延ばしてやり直します。

やり直しても新しい版が起きず、切り替える前の版にも戻らないときは、上から順に試します。起動は失敗しても3秒おきにやり直され、`systemctl start` はすぐ戻るので、起きたかは `deckctl health 127.0.0.1:<ポート>` で確かめます（ポートは `releases/<版>/config.json` の `bind`）。60秒で「答えない」と出ても、`journalctl --user -u deck-service@<版>` に失敗が出ていなければ、移行に時間がかかっているので、もう1度打ちます。

1. 新しい版を止めて（`systemctl --user stop deck-service@<新しい版>`）、切り替える前の版を起こす：`systemctl --user start deck-service@<切り替える前の版>`。起きれば、本番は前の版で戻っているので、ここで終わりです（新しい版は、直してから入れ直します）。前の版も書きかけを巻き戻して開けます。ただし、その移行が `MIN_READER` を上げるものなら、前の版は開けません。
2. それも起きなければ、**両方の版を止めてから**、移行の前の写しから戻して、切り替える前の版を起こす。前の版を止めずに保存先をどけると、起こし直された前の版が、空の保存先を作って動き出します。写しは、名前の時刻（UTC）が、**今回の `deckctl switch` を打ったあとのもののうち、いちばん古いもの**を使います。落ちるたびに途中の版の分もでき、前の移行の写しも残っているので、`<n>` の大小や、いちばん新しいかどうかでは選びません。`switch` をやり直したなら、初めに打ったときから数えます。`deckctl auto` が切り替えたなら、`DECK_HOME/backups/` のいちばん新しい `deck-<時刻>.sqlite3` の時刻が、切り替えを始めたときです。見つからなければ、`switch` が切り替えの直前に取った `DECK_HOME/backups/deck-<時刻>.sqlite3` を使います。写しのあとの書き込みは失われます。

```bash
systemctl --user stop deck-service@<新しい版>
systemctl --user stop deck-service@<切り替える前の版>
db=<data_dir>/deck.sqlite3
old="$db.broken-$(date +%Y%m%dT%H%M%S)"    # 打ち直しても、前にどけた保存先を消さない
for s in "" -journal -wal -shm; do [ ! -e "$db$s" ] || mv "$db$s" "$old$s"; done
<DECK_HOME>/releases/<切り替える前の版>/bin/deck-store-admin restore <data_dir>/backups/deck-v<n>-<時刻>.sqlite3 "$db" &&
    systemctl --user start deck-service@<切り替える前の版>    # restore が失敗したら起こさない（空の保存先で動き出す）
```

### 前の版が保存先を読めないとき

保存先には、読める最も古い版（`min_reader`）が書いてあります。bot を停止している間や、結果の分からない GitHub への書き込みが残っている間などは、停止の仕組みを知らない版（移行 V45 より前）に開かせないように、この値が 45 になります（理由の一覧と決め方は [data-compat.md](data-compat.md)）。前の版で開くと、停止中の bot が動き出したり、Issue が二重にできたりするためです。

Codex の会話が動いている間と、前に起動した Deck が残した Codex がもういないとまだ確かめていない間は、47 になります（移行 V47 より前の版は、残った Codex と同じ作業フォルダで別の作業を始めてしまうため）。

`deckctl` は、`rollback`、`switch`、自動の切り戻しのどれでも、版の `reads_store` と `min_reader` を2回比べます。

1. 今の版を止める前。読めなければ、何も変えずに断ります。
2. 今の版を止めたあと。その間に値が上がっていれば、戻す先を起こさず、止めた版をそのまま起こし直してから断ります。

どちらも終了コードは 3 です。`deckctl status` も、前の版へ戻せないときは理由を出します。切り替えが途中で失敗し、前の版が保存先を読めなくなっていたときは、新しい版を起こし直します。起動確認を通り、入口と次に起動するユニットを向け直し、入口から答えたときだけ「新しい版で復旧した」と出します。起こし直した版が答えないときは、読めない版を代わりに起こすことはせず、通知します。

`reads_store` のない版（この欄を書かない `deckctl` で置いた版）は、41 までしか読めないとみなします。移行 V45 を含む最初の版を前の `deckctl` で置いた場合も同じで、その版へ戻そうとすると、停止中などは断られます。戻す先にするなら、新しい `deckctl` で、同じ commit を別の名前で `install` し直します。

**代償**：この間に新しい版が動かなくなっても、自動では前の版に戻りません。`deckctl auto` も戻さずに「前の版に戻せません」と通知します。

手で直すときは、次の順に試します。

1. 今の版が答えるなら、値を上げている理由をなくしてから `deckctl rollback` をやり直す。停止しているなら再開するか取り消し、残った保護を解除し、聞かれているテストの案に答える（停止の状態は `GET /v2/bot-control`）。戻した版には停止の仕組みがないので、戻すと bot は動きます。
   - 値が 47 なら、Codex の会話を終えるか、今の版が前の Codex の残りを確かめ終えるのを待つ（1分ごとに見直す）。値が下がらなければ、PC を再起動して、今の版を1回起こす。それでも下がらなければ、前の起動の記録が壊れていて確かめられないので、3 へ進む。
2. 今の版が答えないなら、`journalctl --user -u deck-service@<今の版>` で理由を調べ、直した版を `install` して `switch` する。
3. どちらもできなければ、値が上がる前に取った写しから戻す（上の手順）。写しのあとの書き込みは失われます。写しのあとに bot が作った Issue や Track を保存先が覚えていないので、同じものがもう1度できることがあります。`min_reader` を手で書き換えて開かせることはしません。写しから戻す版は、残っている Codex を知りません。今の版を止めた後に、引数なしの `systemctl --user status` が出す木に `deck-exec-…` が残っていないかを見て、残っていれば PC を再起動してから戻します。

### 採用したテストの案の Issue が二重になることがある

テストの案に「Track にする」と答え、Issue と Track ができたあとは、切り戻しを断りません。移行 V44 までの版は、答えてから7日以内に起動し直すと、同じ答えをもう1度処理します。このとき、利用者が Issue の本文から目印を消していると、Issue を作り直します。その版を再起動するだけでも起きる動きで、切り戻しで増えるものではありません。新しい版では、採用を終えた記録（`bot_test_ideas`）が残るので起きません。戻したあとに同じ題の Issue が2つあれば、新しいほうを閉じます。

## bot の停止を最後まで進める設定（#773）

bot を停止したとき、動いていた実行のプロセスが残っていないと確かめるには、実行ごとの cgroup（v2）が要ります。`deploy/systemd/deck-service@.service` の次の2行で使えるようになります。

```ini
Delegate=yes
Environment=DECK_EXEC_CGROUP=1
```

この2行がないと、bot の実行が終わったことを確かめられません。停止しても、画面が「bot を止めています」のまま「bot は停止中です」にならないことがあります（停止の途中のまま、新しい着手だけが止まります）。この起動で bot の実行がなく、前の起動の実行も残っていないと分かれば、停止中になります。ほかの動きは変わりません。

- **入れる**：`~/.config/systemd/user/deck-service@.service` に2行を足し、`systemctl --user daemon-reload` したあと、次の版へ切り替えます。動いている版には効きません。`KillMode=mixed` は変えません。
- **入れる前に確かめる**：カーネルが 5.14 以上、cgroup が v2 だけの構成（`/sys/fs/cgroup/cgroup.controllers` がある）。
- **入れたあとに確かめる**：`systemctl --user show -p Delegate deck-service@<版>` が `yes`、journal に「実行ごとの cgroup を使う」と出ている、作業を1つ動かすと `systemctl --user status deck-service@<版>` に `deck-exec-…/e-…` が出て、終えると `e-…` が消える。
- **使えないとき**：2行があっても条件に合わなければ、サービスは今まで通り動き、理由を journal と停止の状態に出します。版を戻す必要はありません。
- **戻す**：2行を外し、`systemctl --user daemon-reload` して、次の版へ切り替えます。
- 2行のないまま同じ版を再起動すると、再起動の前の実行が残っていないことを確かめられず、次の停止が「停止中」にならないことがあります。別の版への切り替えなら、前のユニットの cgroup が空になったことで確かめます。

- この2行があっても、Deck が ssh で別の端末に起動した bot の実行は、終わったことを確かめられません。残っていると「停止中」にならず、版の切り替えや PC の再起動でも解消しません。解除のしかたは [github.md](github.md#停止済みが言えること) の「別の端末で動かす実行」にあります。

### 本体をユニットの1段下で動かす（`DelegateSubgroup=`）

Deck の本体は、ユニットの cgroup の直下でも、1段下でも動きます。1段下にするのは、Codex の実行に上限（`memory.max` 4 GiB、`pids.max` 1024）を付けるためです。本体が直にいる cgroup の下では、コントローラーを有効にできません。**Claude の実行に上限は付けません。** スワップ（`memory.swap.max`）は絞りません。

同梱のユニットは、まだ変えていません。変えるときは、次の順に進めます。

1. 1段下でも動く版を、今のユニットのまま本番に入れる。こうしておくと、ユニットを変えた後に1つ前の版へ戻しても動きます。
2. **本番のユニットを変える前に、試しの Deck を `DelegateSubgroup=` を足したユニットで動かし、Claude の実行の停止と bot の停止が最後まで通ることを確かめる。**
3. 利用者の了承を取って、`[Service]` に `DelegateSubgroup=deck` を足す（systemd 254 以上）。`systemctl --user daemon-reload` して、次の版へ切り替える。

本体が直下にいるとき、`memory`・`pids` のコントローラーが委任されていないときは、Codex の実行を起こしません。そのとき Codex の隔離の確認を「未確認」にする処理は、まだつないでいません（つなぐ予定）。Claude の動きは変わりません。コントローラーを有効にするのは Codex を使うときだけです。有効にすると、同じ実行の親にある Claude の実行の cgroup にも上限のファイルができますが、値は `max`（無制限）のままです。

「bot は停止中です」の表示が何を確かめたものかも、[github.md](github.md#停止済みが言えること) にあります。

## 定期のバックアップ

切り替えの前と移行の前の写しだけでは、ディスクの故障や誤操作に備えられません。1日1回、サービスを止めずに次を行います（`deckctl backup`）。

1. 保存先 `<data_dir>/deck.sqlite3` を SQLite の Online Backup API で、一時の置き場所 `DECK_HOME/backups/.staging/` に写す（`deck-store-admin backup`）。動いている保存先のファイルを `cp` すると WAL を取りこぼすので、ファイルのコピーでは写しません。写す間は保存先の読むロックを持ち、サービスの書き込みを待たせるので、まず `data_dir` と同じディスク（の速い置き場所）に写して早く放します。`DECK_HOME` は `data_dir` と同じ、速いディスクに置きます。
2. 一時の置き場所の写しを、同じ名前 `deck-<時刻>.sqlite3` で `DECK_BACKUP_DIR` に写す（`deck-store-admin place`）。置き場所が遅くても（NAS や外付けのディスク）、サービスは待たされません。
3. SQLite の外にあるデータを `deck-files-<時刻>/` に写す（`deck-store-admin backup-files`）。写すものと写さないものは下の表のとおりです。
4. 今作った写しを一時フォルダに復元し、サービスと同じように開けて（古い形なら移行も当てて）読めるかを確かめる（`deck-store-admin drill`）。
5. 確かめに通ったら、古い写しを種類ごとに新しい `DECK_BACKUP_KEEP` 個（既定 14）だけ残して消す（`deck-store-admin prune`）。確かめに通らなければ消さずに失敗で終わります。

どの段で失敗しても、途中で止められても、本番の設定の `ntfy` で「バックアップに失敗しました」と、わけ・最後に成功した時刻を知らせます（写しが壊れていたときは、監査の知らせだけを送ります）。終わるたびに、結果と時刻を `DECK_HOME/backups/last.json` に残し、`deckctl status` の「バックアップ」の行に出します（#1519）。**タイマーが動いておらず、走らなかったことと、停電や強制終了（SIGKILL）で途中で終わったことは知らせません**（後のほうは、`deckctl status` に前の回の結果が残ります）。`deckctl status` の時刻が古いか「まだ記録がない」なら、`systemctl --user list-timers deck-backup.timer` で次の時刻が出るかを見ます。わけの詳しい記録は `journalctl --user -u deck-backup` です。

切り替えのロック（`DECK_HOME/.lock`）は、今の版を読んで 1 を終えるまでだけ持ちます。2 から先は、ロックの間に選んだ版の `deck-store-admin` で、ロックを放してから行うので、`deckctl switch` を長く待たせません（重なったときは、switch は「ほかの deckctl が切り替えかバックアップをしている」で断り、backup は switch が終わるのを最長10分待ちます）。

写しはどれも新しい名前で置き、既存のファイルは上書きしません。写しと、新しく作る置き場所のフォルダは、持ち主だけが読めるように作ります（`umask 077`、フォルダは 0700。トークンなどが入ることがあるため）。写しの置き場所は、`data_dir` と別のディスク（外付けや NAS）にするのを勧めます。置き場所は、ハードリンク・symlink・unix の権限が使えるファイルシステム（ext4・btrfs・NFS など）にします。exFAT や FAT では、写しを置けない（ハードリンクで上書きせずに置くため）か、symlink や権限を写せません。

残すのは数で決めるので、写せなかった日があっても古い写しは消えませんが、日付でそろうわけではありません。手で何度も走らせると、その分だけ残る日数が短くなります（14 個なら、1日に2回走らせた日が続くと 7 日分）。

| `<data_dir>` の下 | 写すか | 理由 |
|---|---|---|
| `deck.sqlite3` | 写す（1） | 保存先。Online Backup API で写す |
| `ideas/`・`icons/`・`reports/`・`thread-posts/`・`attachments/`・`ui-picks/`・`coordinators/`・`docs/`・`devices.json`・`cloud.json`・`slack-seen.json`・`run-outcomes.jsonl`・`worker-reports.jsonl`・`track-attempts.json`・`limit-resume.json`・`role-models.json`・`start-policy.json`・`start-waits.json`・`start-log.jsonl`・`delegated-acts.jsonl`・`measurement-contracts.json`・`measurement-results.jsonl`・`attention-feedback.json`・`idea-judgments.json`・`release-candidates.json`・`search-log.jsonl`・`gateway.json`・`gateway-events.json`・`gateway-reads.json`・`gateway-answers.json`・`mcp-servers.json`・`schedules.json`・`notifications.json`・`overnight.json`・`pr-notices.json`・`incidents.jsonl`・`review-findings.jsonl`・`review-costs.jsonl`・`mcp-calls.jsonl`・`perf.jsonl`・`decision-packs.jsonl`・`claude-account-choices.json`・`projects.json`・`terminal-log.jsonl`・`terminal-log.old.jsonl` | 写す（3） | Idea、アイコン、報告と投稿の本体、添付・ピックの画像、統括 bot の記憶、Vault（企画ごとの書類。正本は `docs/<企画 ID>/` で、SMB はそれを見せているだけ。上書きした前の中身の `docs/.history/` も写す）、端末とクラウドの MCP の状態、Slack の読んだ位置、実績の台帳、作業の終わりの報告の記録、失敗が続いた Track の回数と止めた印、枠切れで止まった会話を自動で続けるかの設定、画面で保存した役割ごとの既定のモデル、企画ごとの同時に動かす作業の上限と、始めるのを待つ作業の控えと記録、聞かずに行った bot の書き込みの記録、計測の契約と候補ごとの結果、答えたあとの「材料が足りなかった」の印、Idea の一括の判定とその費用、main へ入れる前の材料と作った PR、検索の記録、窓口のトークンの指紋と出来事の控えと読んでよい企画と届いた答え、MCP サーバーの一覧、決めた時刻に Track を作る予定（別の場所に写した Deck では、画面で認めるまで動かない）、通知とおやすみモードの設定、PR の知らせ済みの印、失敗・レビュー・独立レビューの費用・MCP の呼び出し・表示時間の記録、判断の控え、画面で選んだ企画の Claude アカウント、画面から足した企画、端末を開いた・閉じた記録（打った文字と出力は入っていない）。ほかから作り直せない |
| `chat/`・`drafts/`・`reviews/`・`judges/` | 写さない | 使い捨ての claude の作業フォルダ。会話の記録と保存先に残る |
| `duet-gateway/`・`duet-gateway-settings.json` | 写さない | 起動のたびに設定から書き直す |
| `vault-index.sqlite3` | 写さない | Vault の検索の索引。`docs/` から作り直す |
| `codex-home/` | 写さない | Codex の認証と設定（まだ作らない。[Codex を使う設定](settings.md#codex-を使う設定まだ使えない)）。認証は写しに入れない。なくしたらログインし直す |
| `codex-results/` | 写さない | Codex に渡す写しの控えと、取り込む前の中身（まだ作らない）。写しから作った Deck が、途中の取り込みを続けて本番の作業フォルダに書かないように外す。なくすと、取り込む前だった分は取り込めない |
| `ssh/` | 写さない | 端末に入る SSH の鍵。鍵は写しに入れない。なくしたら作り直して端末に登録し直す |
| `backups/` | 写さない | 移行の前の写しの置き場所 |
| `screen.json`・`mcp-launch/`・`screen-browsers/`・`screen-photos/` | 写さない | [bot が作っているアプリの画面を開く道具](security.md#bot-が作っているアプリの画面を開く道具任意既定は使わない)の設定、起動ごとの MCP の設定、ブラウザの使い捨てのフォルダ、残した写真。写しから作った Deck で、知らないうちにブラウザを動かさない。写真は撮り直せて、秘密が写ることがある |
| `agent-check/` | 写さない | `deck-service --agent-check` の使い捨ての作業フォルダ |
| `claude-account-limits.json` | 写さない | Claude のアカウントの枠切れの記録。なくしても次の枠切れで書き直す |
| `limit-stops.json` | 写さない | 利用枠が切れて止まり、枠が戻ったら続ける会話。写しから作った Deck が、同じ会話に続きを頼まないように外す。なくしても、続けないだけになる |
| `attention-pushes.json` | 写さない | 判断待ちの最初の知らせ（ntfy）を[送り終えたかの覚え](attention.md#開いたときの知らせと送り直し1850)。写しから作った Deck が、送り残しを同じ携帯へ送らないように外す。なくしても、そのとき開いている分を送り直さないだけになる |
| `service.lock` | 写さない | 同じ保存先で動く deck-service を1つにする排他。中身はない |
| `gh-gate/` | 写さない | 会話の中の `gh` の[名義の関門](gh-identity.md)。起動のたびに置き直す。止めた記録は1分ほどで判断待ちになる |
| `terminal.json` | 写さない | 端末のスイッチ。写しから作った Deck で、知らないうちに端末が使えるようにならないように外す。戻したあとは画面で入れ直す |
| `integrity-backups/` | 写さない | 整合性の監査で直す前に取った保存先の写し（新しい3つだけ残す）。写しそのもの |

表にない名前が `data_dir` にあると、`backup-files` が「知らない名前なので写していない」と出します。サービスに新しいデータの置き場所を足したら、`crates/deck-store/src/data_files.rs` の表にも足します。足し忘れは deck-service のテスト（`tests/data_files.rs`）が、`data_dir.join(…)` の名前を拾って落とします。写すもの（`attachments/` など）が `data_dir` の直下で symlink（別のディスクを指す、など）なら、写さずに「symlink なので写していない」と出すので、指す先は別に守ります。その下の symlink は、指す先をたどらず symlink のまま写します。

### ターンの切れ目で切り替える（ドレイン）

版を止めると、ターンの途中の claude は割り込んで止められ、次の版が同じ会話を `--resume` で続けます。会話は失われませんが、ツールの途中で止まると、やりかけの作業をやり直すことがあります。そこで `deckctl auto` と手の `deckctl switch` は、作業中のセッションがあれば切り替えの直前に今の版を**ドレイン**に入れ、ターンの切れ目で切り替えます（#377）。`rollback` は急ぐので待ちません。

- ドレインの間、作業のセッションと統括 bot（dot）への発言は CLI に渡さず、保存先の順番待ちにためます。ためた発言は、切り替えたあとの版がターンの終わった相手に古い順に渡します（前の版のセッションは `--resume` で起こし直してから）。順番待ちは保存先にあるので、版をまたいでも消えません。
- bot が送った発言（PR の知らせ、dot の `send_to_session`、dot への知らせなど）は、利用者の発言とは別の表（`bot_outbox`）にためます。渡すときに、bot の停止と保護をもう一度確かめます。待つ間に、利用者が作業の Track を採用の列（Todo・作業中・Preview）から外したか、作業が終わったら、渡さずに取り消して bot に知らせます（#1709）。採用していない作業へあとから送ったものは取り消しません。
- 新しいセッションは始めません（API は 409 で「切り替えの準備中」と断ります。切り替えのあとにやり直します）。統括 bot の定期整理（引き継ぎ・起こし直し）、Track の自動の開始、順番待ちの取り出しも止めます。
- スレッドの会話（`chat`）は止めません（読むだけで短く終わるため）。
- 今の版が**作業を一時停止できる**とき（`GET /v2/drain` の `can_pause` が真。#1237）は、ターンの終わりを待たず、動いている作業を今の操作（ツールの呼び出し）が終わったところで止め、止まっていない作業（`blocking`）が0件になったら切り替えます。切り替えたあとの版が、止めた作業の全部に続きを頼みます。見送ったときは今の版が頼みます。待つのは操作1つ分なので、上限は `DECK_AUTO_PAUSE_MINUTES`（既定 20、0〜300。0 で一時停止を使わない）分にします。止め方と続きの頼み方は、下の「作業を一時停止して切り替える」にあります。
- 一時停止できない版（この仕組みの前の版）と、bot の停止中は、作業中のセッションが0件になったら切り替えます。
- 待つ間の見直しは `DECK_AUTO_DRAIN_POLL`（既定 10）秒おき。
- `deckctl auto` は `DECK_AUTO_DRAIN_MINUTES`（既定 30、0〜300）分を過ぎても終わらなければ、既定では切り替えを**見送り**、ドレインを解きます（ためた発言は今の版が渡し始めます）。`DECK_AUTO_DRAIN_COOLDOWN_MINUTES`（既定 30）分あいだを置いてから、次の回にまたドレインします（続けてドレインすると、新しいターンが始まらず作業が止まったままになるため）。待ち始めから `DECK_AUTO_BUSY_HOURS`（既定 6）時間を過ぎたら、知らせてから割り込んで切り替えます（次の版が続ける）。`DECK_AUTO_DRAIN_ON_TIMEOUT=interrupt` にすると、前のように上限を過ぎたらすぐ割り込みます。`DECK_AUTO_DRAIN_MINUTES=0` にするとドレインを使わず、前のように作業中の間は待ちます。
- 手の `deckctl switch` は `DECK_SWITCH_DRAIN_MINUTES`（既定は、一時停止できる版で 20、ほかは 30。1〜300）分まで待ち、過ぎても終わらなければ切り替えをやめます（ドレインを解いて、0 でない終了コードで終わる）。割り込んでよければ `--force`、待たずに切り替えるなら `--no-drain`。待つ間はロックを取らないので、定期のバックアップは止めません。
- ドレインには期限（待ちの上限＋10分。API の上限は6時間）があり、`deckctl` が途中で止まっても自然に解けます。切り替えに失敗したときは `deckctl` が解きます（`DELETE /v2/drain`）。
- API: `GET /v2/drain`（`draining`・`until`・`busy`＝切り替えると割り込まれるセッション・`queued_messages`・`can_pause`・`blocking`・`unstarted`・`paused`・`waiting_on`・`background`）、`POST /v2/drain`（本文 `{"secs": 秒, "pause": true}`。`pause` を省くとターンの終わりを待つ）、`DELETE /v2/drain`。ほかの API と同じトークンで守ります。
- `/v2/drain` を持たない古い版が動いているとき（この仕組みが入る最初の切り替え）は、前の待ち方のままです。

### 作業を一時停止して切り替える

動いているターンの終わりを待つと、1回の切り替えに30分を超えることがあります。そこで、作業の会話を「操作の切れ目」で中断し、切り替えたあとに同じ会話の続きを頼みます。

`deckctl auto` は、待った結果に合わせて次のどれかをします。

| とき | すること |
|---|---|
| 上限に届いた1回目 | 切り替えを見送る。今の版が、止めた作業に続きを頼む |
| 同じ版のまま、続けて2回目（`DECK_AUTO_PAUSE_TRIES`、既定 2、0 で割り込まない） | 残った操作に割り込んで切り替える。次の版が続きを頼む |
| まだ始まっていない会話（`unstarted`）が残っているか、途中で bot が停止されたか、ドレインの様子を読めない | 割り込まない。回数にも数えず、そのわけを `auto.json` に残す（始まる前に割り込むと最初の指示が消え、bot の停止中は割り込んだ作業を次の版が起こせないため） |
| 作業を止めたあとで bot が停止された | 残りが止まるのを待たずに見送る（6時間を過ぎていても）。今の版が、止めた手動の作業に続きを頼む（bot の作業は、再開したあと）。次の回も停止中なら、一時停止を使わずにターンの終わりを待つ |
| ドレインに入れない（返事が30秒を超えたときも） | 解いて見送り、`DECK_AUTO_DRAIN_COOLDOWN_MINUTES` 分あけてまた試す。`DECK_AUTO_BUSY_HOURS` 時間続いたら1度だけ知らせる（割り込まない） |
| 版を作り始めてから切り替えるまで（見送って次の回を待つ間も）に、手の `rollback` などで版が替わった | 切り替えをやめて知らせる。その commit へは、`deckctl auto --retry` まで試さない |
| `DECK_AUTO_DRAIN_ON_TIMEOUT=interrupt` | 1回目から割り込む（上の行のときは割り込まない） |
| 待ち始めから `DECK_AUTO_BUSY_HOURS` 時間を過ぎた | 知らせてから割り込む（割り込む回数に数えない回でも。例外は、この表の「bot が停止された」と「ドレインに入れない」）。まだ始まっていない会話があれば、その数も知らせる |

- 続けて届いた回数は `auto.json` の `pause_timeouts` に残します。版が切り替わったら（手で切り替えたときも）0 に戻り、間のあいた古い回数は使いません。main が進んで切り替える先が替わっても、数え続けます。
- 手の `switch` も、待っている間に bot が停止されたか、ほかの `deckctl` が版を替えたら、切り替えをやめます。bot が停止されたときは、`--force` で切り替えられます（止めた作業は、bot を再開すると次の版が続けます）。
- 割り込むときに「まだ始まっていない会話が N 個ある」と出たら、切り替えたあとに、最初の指示が届いているかを見ます。枠のために止めた会話への発言は保存先に残って届くので、届いていないものだけを送り直します。
- `DECK_AUTO_DRAIN_MINUTES=0` のときは、一時停止も使いません。
- 止めている間と、続きに返事が来るまでは、画面の会話・Agent の一覧・看板のカードに「更新のため一時停止中」と出ます（続きが動き出したら「作業中」。利用枠の戻りも待っているときは「利用枠の戻り待ち」だけ）。bot の停止かリポジトリの保護で続きをまだ頼めないときは、会話の画面と、看板のカードの説明に、何をすれば続くかを出します。ほかに待つもの（起動の空き・前のプロセス・失敗が続いて止めた Track の再開など）があるときは、わけは出さず、「更新が済んで、続けられるようになったら」とだけ言います。
- 裏で動いているコマンドとサブエージェントは、版と一緒に止まります。何が止まったかは、続きを頼む文に書いて Claude に渡します。

ドレインが終わるたびに、`DECK_HOME/auto/drain.jsonl` に1行足します（新しい1000行だけ残す）。会話の中身・コマンド・リポジトリの名前・会話の ID は書きません。

| 欄 | 中身 |
|---|---|
| `result` | `switch`（切り替えた）・`postpone`（見送った）・`interrupt`（割り込んだ）。まだ始まっていない会話だけが残って切り替えたときは、動いている作業に割り込んでいないので `switch` |
| `pause` | 一時停止を使ったか |
| `sessions`・`waited_secs` | 入る前に作業中だった数と、待った秒 |
| `still_running` | 最後まで止まらなかった操作の名前と秒 |
| `paused`・`paused_secs` | 一時停止した数と、止まっていた秒の合計 |
| `lost_background` | 失った裏の作業の種類と、動いていた秒。見送ったときは、一時停止で止まったものだけ |

一時停止を使わなかったドレインでは、`still_running`・`paused`・`paused_secs`・`lost_background` は見ていないので `null` です。使ったときでも、最後の様子を読めなければ、`still_running`・`paused`・`paused_secs`・`lost_background` は `null` です。

`result` は切り替える直前に書きます。そのあと新しい版の起動に失敗して前の版に戻ったかは、`auto.json` と版ごとの記録で見ます。

直近10回の切り替えか2週間の遅いほうで見て、次のどれかに当てはまったら、作業のプロセスを版の外で動かし続ける形に進むかを決めます（#1237）。

- 上限に届いたドレインが5回に1回より多い
- 待ちの90%が15分を超える
- 失った裏の作業が、切り替え1回あたり平均2つを超える

### 切り替えのあと、作業セッションをどう扱ったか

切り替えたあとの版は、前の版が止まったときのセッションを次のどれかで扱い、理由と時刻をセッションに残します（`restart_handling`、#491）。画面のセッションと、統括 bot の `deck_state` の `sessions` から読めます。そのセッションの状態が変わっても残り、次に扱いを決めたときに置き換わります（次の切り替えで扱わなかったセッションには前の扱いが残るので、時期は `at` で見ます）。

| `action` | 扱い |
|---|---|
| `resumed` | ターンの途中だったので、同じ会話の続きを頼んだ |
| `dot_notified` | 統括 bot に止まったことを知らせた（手すきだった、続きを頼めなかった、頼んだが届いたか分からない） |
| `awaiting_pr` | 手すきで、開いた PR の結果を待っている。PR の知らせで起き直す |
| `asked_user` | 権限の確認を待っていたので、作業を再開するかを利用者の判断待ちにした（#331） |
| `left` | 何もしなかった（PR が済んでいる、Track が Done、知らせる bot がいない、前の版が落ちて様子が分からない、続きを頼んだが届いたか分からず、知らせる bot もいない、続きを頼む前に利用者が発言したか、会話を閉じたか、同じ作業を画面から新しく始めたか、Track を採用の列から外した、手すきで止まり、起動のあとに発言が渡って続いている） |

ターンの途中だった作業でも、bot の停止中か、そのリポジトリの保護中は続きを頼みません。中断した作業として残し、解けたあとに頼みます。その前に利用者が会話に発言したか、会話を閉じたか、Track を採用の列（Todo・作業中・Preview）から外したら、頼みません（止まったターンの間に Idea に戻したか見送っていた作業にも頼みません（#2162）。採用しないまま進めていた作業と、取り消したあとに届いた頼み（利用者の発言、許可した送信、CI の失敗などの Deck の知らせ）で進めていた作業には頼みます。取り消したあとに権限の確認や質問へ答えただけのターンには、答えが頼みとして残らないので頼みません。例外は [github.md](github.md#deck-が代わりに答えることと続きを頼むこと)）。続きを頼んだ文が届いたか分からないときは、二重に頼まないように送り直しません。

知らせる bot がいないまま止まった作業は、取り残しの見張り（#49）が 30 分後に知らせます。

### エージェントで確かめる

起動確認（API が答えるか）だけでは、エージェントを起こせない版でも通ってしまいます。Deck の bot が Deck 自身のハーネスを直すので、`deckctl auto` は切り替えの前とあとに `deck-service --agent-check <設定.json>` を動かします。その版のハーネス（作業のセッションと同じ起動の設定・stream-json の読み取り）で小さなエージェントを1つ起こし、決めた印を返して1ターンを終えられるかを見ます。

- 前（`preflight` のあと）は本番の設定で、あと（切り替えて入口が答えたあと）は切り替えた版の設定で動かします。どちらも、版のサービスと同じ環境（`deck-service@<版>.service` の `Environment=`）で動かすので、サービスの PATH で claude が見つからない、といった違いも見つかります。
- 前で通らなければ切り替えず（3回まで試す）、あとで通らなければ前の版へ `rollback` して知らせます。
- 会話の記録は残さず（`--no-session-persistence`）、ツールは使わせず、保存先にも書きません。作業フォルダは `data_dir/agent-check`（外のセッションの一覧には出しません）。
- モデルは `DECK_AGENT_CHECK_MODEL`（既定 `haiku`。空にすると claude の既定）、待つ長さは `DECK_AGENT_CHECK_TIMEOUT`（秒、既定 180）。`DECK_AGENT_CHECK=0` で飛ばします。手で確かめるときは `releases/<版>/bin/deck-service --agent-check ~/.local/share/projectdeck-deploy/config.json`。

### 有効にする（1回だけ）

```bash
install -m 755 deploy/deckctl ~/.local/share/projectdeck-deploy/bin/deckctl
cp deploy/systemd/deck-backup.service deploy/systemd/deck-backup.timer ~/.config/systemd/user/
# 写しを別のディスクに置くなら、deck-backup.service の DECK_BACKUP_DIR を書く（DECK_HOME を変えたなら DECK_HOME も）
systemctl --user daemon-reload
systemctl --user enable --now deck-backup.timer
systemctl --user start deck-backup.service      # 1回走らせて確かめる
journalctl --user -u deck-backup -n 20
```

`deckctl backup` は今の版（`active.json`）の `deck-store-admin` を使い、切り替えの途中なら終わるまで待ちます（最長10分）。`deckctl` を更新したら、`DECK_HOME/bin/deckctl` も写し直します。

途中で止まる（電源が落ちる、kill される）と、置き場所と `backups/.staging/` に書きかけ `.deck-partial-*` が残ります。次の `prune`（定期のバックアップの最後）が、1時間より前のものを消します。

### 復元の確かめ（ドリル）

定期のバックアップは毎回、今作った写しを確かめますが、手でも確かめられます。写しは読むだけで、一時フォルダ（`TMPDIR` の下の `.deck-partial-drill-*`）に戻して開き、終わったら消します。定期のバックアップは `TMPDIR` を `backups/.staging/` にします。

```bash
B=~/.local/share/projectdeck-deploy
$B/releases/<今の版>/bin/deck-store-admin drill $B/backups/daily                       # いちばん新しい写し
$B/releases/<今の版>/bin/deck-store-admin drill $B/backups/daily/deck-<時刻>.sqlite3   # 決めた写し
# 復元を確かめた: …/deck-<時刻>.sqlite3 を一時フォルダに戻して開けた（形 v22 → v22、rev …、企画 5、作業 40、…）
```

形の版が「v21 → v22」のように変わるのは、古い写しをこの版が移行して開けたということです。開けなければ失敗で終わり（終了コードが 0 でない）、理由を出します。

ときどき（月に1回ほど）は、写しを別の `data_dir` に戻して、待機の起動で画面まで確かめます。本番には触りません。

```bash
T=$(mktemp -d)
$B/releases/<今の版>/bin/deck-store-admin restore $B/backups/daily/deck-<時刻>.sqlite3 $T/deck.sqlite3
cp -a $B/backups/daily/deck-files-<時刻>/. $T/
# 本番の設定を写し、data_dir を $T、bind と cloud_mcp.bind を空いたポート（例 127.0.0.1:18799）にして待機の起動
$B/releases/<今の版>/bin/deck-service --standby <写した設定.json>
```

### DB の外のファイルを戻す

保存先と同じく、サービスを止めてから戻します。今のファイルは消さずに脇へ動かしておきます。

```bash
systemctl --user stop deck-service@<今の版>
mv <data_dir>/ideas <data_dir>/ideas.broken                      # 戻すものだけ
cp -a $B/backups/daily/deck-files-<時刻>/ideas <data_dir>/
systemctl --user start deck-service@<今の版>                     # 同じ版をまた起こす（入口はそのまま）
```

### 古い写しの片付け

`prune` は、フォルダの直下の `deck-*.sqlite3`（名前の最後が時刻のもの）と `deck-files-<時刻>/` だけを、種類ごとに新しい順に数えて残し、それより古いものを消します。あわせて、途中で止まって残った書きかけ `.deck-partial-*` のうち1時間より前のものを消します。ほかのファイルとサブフォルダには触らず、残す数 0 は断ります。切り替えの直前の写し（`DECK_HOME/backups/`）は自動では片付けないので、たまったら手で片付けます。

```bash
$B/releases/<今の版>/bin/deck-store-admin prune $B/backups 10
```

## 自動の切り替え（deckctl auto）

`deck-auto-switch.timer` が5分おきに `deckctl auto` を起こし、main に新しい commit があれば、だれも頼まなくても本番をその版にします。手順は「毎回の手順」と同じで、止めどころを足しています。

1. `origin/main` の先頭が今の版の `release.json` の commit と同じなら、何もしない。今の版が main より先（手で新しい版を入れた）なら、古い main へは戻さない。
2. 今の版がドレイン（下の「ターンの切れ目で切り替える」）を使えなければ、Deck が持っているセッションがターンの途中（`working`・`queued`・`waiting_permission`。観測が古いものは除く）の間は、切り替えで止めないように待つ（次の回にまた見る）。今の版の状態を読めないときも待つ。`DECK_AUTO_BUSY_HOURS`（既定 6、整数）時間を超えたら1度だけ知らせる。ドレインを使える版では、作業中のセッションがあっても先へ進み、6 の前にドレインで待つ。今の版の commit が clone にない（手で入れた、push していない版）ときは何もしない。
3. `DECK_HOME/auto/src`（なければ clone する）をその commit にして `install`（ビルドは `DECK_HOME/auto/target` を使い回す）。同じ commit で作った版が `releases/` にあれば使い回す。新しい版の名前は `<日付>-<commit の7文字>`。
4. `preflight`。そのうえで、新しい版で開いたあとの保存先の写しを、今の版の `deck-store-admin drill` で開けるかを確かめる。開けなければ「古い版で読めない形の変更」なので、切り替えずに止めて知らせる（手で切り替える。docs/data-compat.md）。続けて、新しい版で小さなエージェントを1つ動かす（下の「エージェントで確かめる」）。通らなければ切り替えない。
5. （ドレインを使えない版では）確かめている間に作業が始まっていれば、次の回に回す。
6. 切り替えのロックが空くのを待つ。作業中のセッションがあれば今の版をドレインに入れ、作業を一時停止するか、できない版ではターンが終わるのを待ってから `switch --no-drain`（上限を過ぎたら見送る。上の「ターンの切れ目で切り替える」）。新しい版が起動確認を通らなければ、`switch` が前の版に戻す。ビルド・確かめ・切り替えの失敗は、同じ commit で3回まで試し（一時の失敗のため）、そのあとは止めて知らせる。失敗のあと入口が答えなければ「本番が答えていません」と知らせる。
7. `DECK_AUTO_SETTLE`（既定 30）秒待ってから、入口で60秒まで確かめ直し、そのあと切り替えた版の環境で小さなエージェントを1つ動かす。どちらかが通らなければ `rollback`。前の版が保存先を読めなければ戻さずに知らせる（「前の版が保存先を読めないとき」）。
8. 成功したら、`DECK_HOME/bin/deckctl` を新しい版の `deploy/deckctl` にそろえる。

結果は本番の設定の `ntfy` で知らせ、journal にも出します。版ごとの記録は `DECK_HOME/auto/<版>.log`、最後の結果は `DECK_HOME/auto/auto.json` です。失敗した commit（`failed`）と、形の変更で止めた commit（`blocked`）は試し直しません。直した commit が main に入れば、その commit で試します。同じ commit を試し直すときは `deckctl auto --retry` です。

main に入ったものは、人が見る前に本番に出ます。止めたいときは timer を止めます（`systemctl --user disable --now deck-auto-switch.timer`）。手の `deckctl switch`・`rollback` はそのまま使えます（同じロックで重なりません）。自動で入れた版を手で `rollback` したら、main に次の commit が入るまで入れ直しません。

### 有効にする（1回だけ）

```bash
install -m 755 deploy/deckctl ~/.local/share/projectdeck-deploy/bin/deckctl
cp deploy/systemd/deck-auto-switch.service deploy/systemd/deck-auto-switch.timer ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user start deck-auto-switch.service   # 1回走らせる（main が今の版と同じなら何もしない）
journalctl --user -u deck-auto-switch -n 30
cat ~/.local/share/projectdeck-deploy/auto/auto.json 2>/dev/null
systemctl --user enable --now deck-auto-switch.timer
systemctl --user list-timers deck-auto-switch.timer
```

`DECK_AUTO_SOURCE` は auto 専用の置き場所にします（毎回 `git clean -fdx` するので、普段の作業用の checkout を指すと手元のファイルが消えます）。ソースは公開のリポジトリから https で取るので、鍵は要りません（`DECK_AUTO_REMOTE` で変えられます）。ビルドには手の `install` と同じ道具（cargo と deck-web の `build.sh` が使うもの）が要ります。PATH は service の `Environment=PATH=` で合わせます。

## 本番の設定で明示しておく欄

省いたときの既定が「何もしない・何も除かない」になる欄があります。本番の設定（`DECK_HOME/config.json`）では次を明示します。

- `exclude_names`: 見せたくない作業フォルダの名前。書かなければ何も除かれず、業務のフォルダも外のセッションの一覧・Vault の書類に出ます。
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
