# 判断の記録の書き出し（#207）

`crates/deck-api/src/export.rs`（形）、`crates/deck-service/src/service/export.rs`（集める）、`crates/deck-cli/src/export.rs`（ファイルに書く）。

Deck の開発が止まっても、何を採用し・何を見送り・どう答えたかの記録が残るように、判断の記録を1つの JSON に書き出せます。GitHub の Issue・PR との対応も、書き出したファイルの中で辿れます。

## 書き出し方

```bash
deck-cli export                      # 今のフォルダの deck-export-<書き出した時刻（UTC）>.json に書く
deck-cli export --project <企画のID>  # 1つの企画の分だけ
deck-cli export --out <ファイル>      # 書く先を決める（あるファイルは上書きしない）
deck-cli export --json               # ファイルに書かず、標準出力に出す
```

`deck-cli` は `GET /v2/export` の本文をそのまま書きます（型に通して書き直すと、新しいサービスが足した欄が落ちるため）。書いたあとに、Idea（Issue にしたもの）・閉じた判断待ち（答えた・答えずに閉じた）・Track（PR をつないだもの）・レビューの採点の人数を出します。接続先とトークンは、ほかの `deck-cli` のコマンドと同じです（[deck-cli のコマンド](cli.md#共通のこと)）。

`deck-cli` が読める書き出しは 256 MiB までです。超えたときは、ファイルを作らずに失敗します。`--project` で1つの企画に絞るか、下のように `curl` でファイルに取ってください（失敗したときの文にも、そのまま使える `curl` を出します）。

API を直接呼ぶこともできます。ほかの `/v2/…` と同じく、Host・API のトークン・`Origin` の確かめを通ります。読むだけで、何も書き換えません。

```bash
curl -s -H "Authorization: Bearer $(cat <トークンのファイル>)" http://127.0.0.1:18765/v2/export > deck-export.json
```

`?project=<企画のID>` で企画を絞れます。ない企画は 404 です。

`?conversations=true` で、会話の本文（セッションのやり取り）も入れます。大きくなるので、頼んだときだけです（`deck-cli export` はまだこの指定を持たないので、`curl` で呼びます）。

```bash
curl -s -H "Authorization: Bearer $(cat <トークンのファイル>)" "http://127.0.0.1:18765/v2/export?conversations=true" > deck-export.json
```

## 中身

| 欄 | 中身 |
|---|---|
| `format` | 形の版（今は `1`）。下の「形の版」 |
| `exported_at` | 書き出した時刻 |
| `project` | 企画を絞ったときだけ、その企画 |
| `ideas` | Idea のすべて。採用・見送りと、Issue にしたものはその番号と URL（`issue`） |
| `decisions` | 閉じた判断待ち。答え（`answer`）と、期限切れ・失効など答えではない理由（`resolution`）を含む。閉じたのが新しい順に 5000 件まで |
| `decisions_truncated` | 閉じた判断待ちが 5000 件を超えて、古いものを書き出さなかったら `true` |
| `tracks` | しまっていない Track（最初に作った順）。それぞれ `track`（保存した Track そのもの）と `pr`（つないだ PR のうち、開いているものか、いちばん新しいもの） |
| `review_scores` | レビュー担当ごとの採点表。さかのぼれるだけ（365日）。`GET /v2/review-scores` と同じ形 |
| `measurements` | Idea・Track に付けた計測の契約（#205）。付けた先（`target`）・契約（`contract`）・決めた時刻（`fixed_at`）。企画を絞ったときは、書き出す Idea・Track の分だけ |
| `measurement_results` | 候補ごとの計測の結果（#205）。`items` は残した順で、候補の名前・値・計った時刻と人・残したときの契約の写し・判定（`verdict`）と理由、「人が決める」への利用者の答え（`ask`）。企画を絞ったときは、`measurements` と同じく、書き出す Idea・Track の分だけ。`unreadable` は読めずに飛ばした行の数で、絞っても全体の数（0 なら省く）。この欄を知らない前の版の書き出しにはない。結果のファイルを開けないときは、欠けたまま書き出さず、書き出し全体を断る |
| `conversations` | `?conversations=true` のときだけ。セッションごとの会話（下の「会話の本文」） |
| `conversations_truncated` | 会話の発言が全体の上限（2万件）を超えて、書き出さなかった発言があれば `true`（ないときは欄を省く） |

それぞれの欄の形は `deck-api` の型（`DeckExport`・`Idea`・`AttentionItem`・`Track`・`ReviewScores`）のとおりです。今は CLI と手で読むためのもので、Swift の型と JSON Schema は作っていません。

## 会話の本文

`conversations` は、出さないセッションを除いたセッションごとに、次の欄を持ちます（セッションの ID の順）。

| 欄 | 中身 |
|---|---|
| `session` | セッションの ID |
| `project` | 紐づく企画（最初に見つかった紐づけ）。紐づいていなければ省く |
| `name`・`role`・`started_at` | セッションの名前・役割・始めた時刻（分かるものだけ） |
| `messages` | 発言（`seq` の昇順）。画面で「全部見る」にしたときと同じく、本文を省かずに入れる。添付の画像の本体は入れない（種類と大きさだけ） |
| `truncated` | 上限で古い発言を書き出さなかったら `true` |

- **上限：** 1つのセッションで新しいものから 2000 件、全体で 2万件まで。全体の上限を超えたあとのセッションは、発言なしで並びます。
- **伏字：** 鍵らしい文字列（GitHub のトークンなど）と個人情報の形（電話番号・カード番号・マイナンバー・メールアドレス）は、保存の前と同じく `[伏字: <種類>]` にしてから入れます（[#228](https://github.com/sorairodesk/projectdeck/issues/228)）。伏字は形のはっきりしたものだけを見つけるので（住所や名前は見ません）、書き出したファイルを外に渡す前には中身を確かめてください。
- **企画で絞ったとき：** その企画に紐づくセッションだけです。紐づいていないセッションは除きます。

## 外の正本（GitHub）との対応

Issue・PR の本文と議論は GitHub が正本で、書き出しには入れません。書き出しからは、次の欄で GitHub の Issue・PR へ辿れます。

- **Idea：** `issue`（Issue にしたときの番号と URL）と、`target`（企画とリポジトリ）
- **判断待ち：** `work`（企画・リポジトリ・Issue の番号）
- **Track：** `track.links`（つないだ Issue・PR・書類と、つなぎ方）と、`pr`（番号・URL・状態）

## 入れないもの

- **会話の本文**（セッションのやり取り）：`?conversations=true` のときだけ入れます（上の「会話の本文」）。
- **権限の確認**（`permission` の判断待ち）：数が多く、判断の記録ではないため。答え方の数は `GET /v2/attention-stats` で見られます（[判断待ち](attention.md#判断待ちの答え方の集計get-v2attention-stats)）。
- **出さないセッションの判断待ち**：ほかの読み出しと同じく除きます。
- **画面の文言**（判断待ちの `display`）：画面のための表示で、記録ではないため。
- **しまった Track**：保存先には行と出来事の記録が残っています。

企画を絞ったときは、企画の分からないもの（企画を決めていない Idea、作業に結び付かない判断待ち）も除きます。

## 形の版

`format` は形の版です。読む側は版を見て読み方を決めます。

- 欄を足すだけなら、版は上げません。読む側は知らない欄を読み飛ばしてください。
- 欄の意味を変える・消すときに、版を上げます。

## Deck が止まったときに残るもの

- **保存先：** Deck の記録は、サービスの PC の `data_dir` の中（SQLite の `deck.sqlite3` と、その横のファイル）にあり、外のサービスには預けていません。毎日の写しと復元の確かめは [版の切り替え](release-switch.md#定期のバックアップ) の「定期のバックアップ」です。
- **書き出し：** 上の JSON は Deck がなくても読めるテキストで、GitHub の Issue・PR の番号と URL を持ちます。
- **GitHub：** Issue・PR・CI と、看板（GitHub Projects）の列は、もともと GitHub にあります（[GitHub との分担](github.md)）。
