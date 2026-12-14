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

`deck-cli` は `GET /v2/export` の本文をそのまま書きます（型に通して書き直すと、新しいサービスが足した欄が落ちるため）。書いたあとに、Idea（Issue にしたもの）・閉じた判断待ち（答えた・答えずに閉じた）・Track（PR をつないだもの）・レビューの採点の人数を出します。接続先とトークンは、ほかの `deck-cli` のコマンドと同じです（[見張りと記録](observability.md#ターミナルから見る267)）。

API を直接呼ぶこともできます。ほかの `/v2/…` と同じく、Host・API のトークン・`Origin` の確かめを通ります。読むだけで、何も書き換えません。

```bash
curl -s -H "Authorization: Bearer $(cat <トークンのファイル>)" http://127.0.0.1:18765/v2/export > deck-export.json
```

`?project=<企画のID>` で企画を絞れます。ない企画は 404 です。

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

それぞれの欄の形は `deck-api` の型（`DeckExport`・`Idea`・`AttentionItem`・`Track`・`ReviewScores`）のとおりです。今は CLI と手で読むためのもので、Swift の型と JSON Schema は作っていません。

## 外の正本（GitHub）との対応

Issue・PR の本文と議論は GitHub が正本で、書き出しには入れません。書き出しからは、次の欄で GitHub の Issue・PR へ辿れます。

- **Idea：** `issue`（Issue にしたときの番号と URL）と、`target`（企画とリポジトリ）
- **判断待ち：** `work`（企画・リポジトリ・Issue の番号）
- **Track：** `track.links`（つないだ Issue・PR・書類と、つなぎ方）と、`pr`（番号・URL・状態）

## 入れないもの

- **会話の本文**（セッションのやり取り）：鍵らしい文字列を伏字にする仕組み（#546）が入ってから、次の段で足します。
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
