# 作業の終わりの報告

作業のセッションは、ターンを終えるとき、最後の返答の終わりに決まった形の JSON を付けます（#1224）。Deck がそれを読み、bot への知らせ（「［Deck からの作業の知らせ］」）を要点だけにします。頼む文は `crates/deck-service/src/service/merge_queue/notices.rs` の `WORK_GUIDE`、読む所は `crates/deck-service/src/service/worker_report.rs` です。

````text
```deck-report
{"result":"question","did":"画面を2案作った","checks":["cargo test → exit 0"],"left":"どちらの案にするか",
 "question":{"ask":"どちらにしますか？","options":["案A","案B"],"recommended":"案A"}}
```
````

| 欄 | 中身 | 上限 |
|---|---|---|
| `result` | `done`（できた）、`failed`（できなかった）、`question`（答えがないと進めない） | |
| `did` | したこと | 200文字 |
| `checks` | 確かめたこと（コマンドと結果）。`{"command","result"}` の並びも読む | 300文字 |
| `left` | 残りと未確認 | 300文字 |
| `question` | 質問（`ask` 300文字）、選択肢（`options` 合わせて250文字）、おすすめ（`recommended` 80文字）。なければ `null` | |

どの欄も1行にして、秘密の形を伏せてから使います。

## 扱い

- **開いた PR があるとき：** `done` なら今までどおり bot に知らせません（PR の結果を待つための終わり）。質問があるか `failed` なら知らせます。
- **形どおりでないとき：** 印がない・JSON が壊れている・`result` が知らない値・どこかの欄が読めない形・表にない欄に中身があるなら、今までどおり最後の返答を先頭の1,500文字まで渡します。失敗にはしません。中身を落としたまま要点にしないためです。質問か「できなかった」が書いてあれば、読めなくても、開いた PR があっても知らせます。形どおりでも、`did`・`checks`・`left`・`question` がどれも空か、`question` なのに質問の中身がなければ、最後の返答を渡します。
- **頼む相手：** Deck と bot が始めた作業には、最初の指示で頼みます。利用者が始めた作業には頼みません（PR の節目の知らせには、頼む文が付きます）。
- **読む範囲：** そのターンの間に届いた、本文のある最後の返答だけを読みます。サブエージェントの返答は読みません。中断・失敗・プロセスの終了で終わったターンの報告も使いません。
- **列は動かさない：** 報告は作業の言い分です。Track の列は、今までどおり PR と CI の状態で動きます。
- 全文は `read_session` で読めます。会話の画面では、報告の JSON もそのまま見えます。

## 記録

`<data_dir>/worker-reports.jsonl` に1ターン1行で残します（4 MiB を超えたら、新しい方の半分を残します）。DB には入れません。

- `at`・`session`・`turn`・`tracks`・`asked`（最初の指示で形を頼んだ、企画の bot がいる作業か）
- `format`：`ok`・`missing`（印がない）・`broken`（読めない）。bot が受け持つ作業は形どおりでなくても残します。ほかの作業は、読めた報告があったときだけ残します。中断・失敗・プロセスの終了で終わったターンと、版の切り替えで止めたターンは残しません。
- `report`：読んだ欄
- `notice`：bot に知らせたときの文字数。`chars` は送った文字数、`before` は報告を読まなかったら送っていた文字数（送らなかったなら 0）

形を忘れた割合と、知らせの文字数の前後は、次で数えます（形を頼んだ作業の行だけ。読めない行は飛ばします）。この版より前に始めた作業は形を頼まれていないので、入れた直後は多めに出ます。

```sh
jq -nRr '[inputs | fromjson? | select(.asked)] | (map(select(.format != "ok")) | length) as $bad |
  "ターン \(length)、形どおりでない \($bad)（\(if length == 0 then 0 else 100 * $bad / length | round end)%）",
  "知らせの文字数: 前 \(map(.notice.before // 0) | add // 0) → 後 \(map(.notice.chars // 0) | add // 0)"' \
  worker-reports.jsonl
```
