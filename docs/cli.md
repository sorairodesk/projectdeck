# deck-cli のコマンド

`crates/deck-cli/`。使い方の全文は `deck-cli --help` で出ます（この文書と同じ並び）。

`deck-cli` は、画面を開かずにサービスの API を呼ぶためのコマンドです。人がターミナルから見る・答えるのにも、bot や作業の手順（スクリプト）から投稿するのにも使います。使うのは画面と同じ `/v2/…` の API だけで、サービスの外のもの（GitHub など）には触りません。

## 共通のこと

- **送り先：** `--server <URL>` か環境変数 `PROJECT_DECK_URL`。どちらもなければ `http://127.0.0.1:18765`。TLS は入れていないので、同じ PC か tailnet などの信頼できる経路で使います。
- **API のトークン：** サービスが `api_token_file` を設定しているときは、トークンを書いたファイルの場所を環境変数 `PROJECT_DECK_TOKEN_FILE` に入れます（[セキュリティと信頼の前提](security.md#セキュリティの前提と-api-のトークン)）。
- **`--json`：** 付けると、人向けの行の代わりに API の型をそのまま（整形した JSON で）出します。型は `crates/deck-api/` にあり、JSON Schema があるものは `schema/api/` にあります。どのコマンドが何を出すかは [`--json` で出る形](#--json-で出る形) の表にまとめました。
- **`--key <再送の鍵>`：** 書き込むコマンド（`idea add`・`thread new`/`post`・`report post`・`board take`・`attention answer`・`attention limits set`・`queue move`/`remove`・`measurement record`）は、同じ鍵で送り直しても二重に作られません。省くとコマンドが鍵を作ります。途中で切れたときに確実に1つにしたいなら、自分で決めた鍵を付けて送り直します。
- **終わりの値：** 成功は 0、使い方の誤り（知らないコマンド・足りない引数）は 2。ほかの失敗は種類ごとに決まった値です（下の[終わりの値](#終わりの値)）。誤りの文は標準エラーに `deck-cli: …` で出ます。
- **補完：** `deck-cli completion bash` か `deck-cli completion zsh` が補完のスクリプトを出します。`~/.bashrc` に `source <(deck-cli completion bash)` のように書きます。ID と MCP サーバーの名前の補完は、そのときのサービスから一覧を取ります。

### 終わりの値

スクリプトが、やり直せる失敗と人に知らせる失敗を見分けるための値です（#2075）。決めた番号は変えません。「種類」は API の失敗の `kind` で、MCP の道具の失敗の文に付く `kind` と同じ名前です（[bot-gateway.md](bot-gateway.md#失敗の種類kind)）。

| 値 | 種類 | 起きること | 次にすること |
|---|---|---|---|
| 0 | なし | 成功 | |
| 1 | なし | 送る前に、今の状態を見て止めた（判断待ちがもう閉じている、Track がない）。確かめに `y` と答えなかった。試した先（通知・MCP サーバー）につながらなかった | 文を読んで決める |
| 2 | なし | 使い方の誤り。何も送っていない | コマンドを直す |
| 3 | なし | サービスに届かないか、応答を読めない | 送り先とサービスを確かめて、やり直す。書き込みは届いていることがあるので、同じ `--key` で送り直す |
| 4 | `not_found` | 指したものがない | ID を確かめる |
| 5 | `not_fetched` | Deck がまだ一度も取得できていない | 少し待ってやり直す |
| 6 | `invalid` | 値が正しくない | 直して送り直す |
| 7 | `forbidden` | 許されていない（トークンがない・違うときも） | やり直さず、利用者に知らせる |
| 8 | `conflict` | 今の状態と食い違う（ほかで先に答えた、bot が停止中 など） | 読み直してから決める |
| 9 | `upstream` | GitHub か Claude Code が失敗した | 少し待ってやり直す。書き込みは、できていないか先に確かめる |
| 10 | `storage_full` | 保存先がいっぱい | 利用者に知らせる |
| 11 | `internal` | Deck の中の失敗 | 続くなら利用者に知らせる |

3〜11 は、前の版ではどれも 1 でした。「1 なら失敗」と見ていたスクリプトは、「0 でなければ失敗」に直します。

## どれを使うか

| したいこと | コマンド |
|---|---|
| 答えていない判断待ちを見て、答える | [`attention list`・`attention answer`](#判断待ちattention) |
| 判断待ちが溜まりすぎていないか、材料不足の割合 | [`attention stats`](#判断待ちattention) |
| 企画ごとの判断待ちの上限と1日の目安を見る・決める、いま止めている企画 | [`attention limits`・`attention limits set`](#判断待ちattention) |
| 採用と見送りの判断が当たっていたか（的中率・取りこぼし率） | [`attention calibration`](#判断待ちattention) |
| 看板のカード（Track）の状態、PR と CI | [`track list`・`track show`](#看板のカードtrack) |
| Track をだれが作り、いつだれが採用したか、Track か PR の作業をどのモデルと設定で動かしたか | [`track provenance`](#看板のカードtrack) |
| Track の作業がどの端末のどの worktree とブランチにあり、どの PR か | [`track places`](#看板のカードtrack) |
| 仕事の種類ごとに、どのモデルが向いていそうか（振り分けの提案） | [`track model-suggestion`](#看板のカードtrack) |
| 番号や語で Track・Idea・判断待ちを探す | [`search`](#探すsearch) |
| 思いつきを Idea として残す | [`idea add`](#ideaidea) |
| 1週間の振り返り | [`weekly`](#週の振り返りweekly) |
| どの企画・Track・実行役にいくら使ったか | [`cost`](#費用の台帳cost) |
| 仕事の種類・モデルごとに、作業セッションがどれだけ採用・差し戻しになったか | [`run-tally`](#実績表run-tally) |
| Track がどの列・判断待ちにどれだけいたか | [`time-use`](#時間の使い方time-use) |
| 選べるハーネスと、企画ごとにどれを選んでいるか | [`harness`](#ハーネスharness) |
| Idea・Track に付けた計測の契約を見る・付ける・外す | [`measurement`](#計測の契約measurement) |
| 候補を計った結果と、採る・捨てるの判定を残す・見る | [`measurement record`・`measurement results`](#計測の契約measurement) |
| マージキューの並びと PR の状態を見る・順を変える・外す | [`queue`](#マージキューqueue) |
| bot やエージェントが MCP の道具をいつ・どう呼んだか | [`mcp-calls`](#mcp-の呼び出しmcp-calls) |
| おやすみモードの ON・OFF と、夜のまとめ | [`overnight`](#おやすみモードovernight) |
| bot の一時停止と再開 | [`bot`](#bot-の一時停止bot) |
| つないでいる機械の空きと、サービスの PC の稼働状況 | [`hosts`](#機械の空きhosts) |
| 判断待ちの通知（ntfy）の設定を見る・変える・テストの1通 | [`notify`](#通知の設定notify) |
| Deck の側が使う MCP サーバーの一覧・試す・取り込む・消す | [`mcp-servers`](#mcp-サーバーmcp-servers) |
| 画面が遅くなっていないか | [`perf`](#表示の速さperf) |
| 検索がどれだけ空振りしているか | [`search-stats`](#検索の記録search-stats) |
| レビュー担当ごとの的中率と見落とし率 | [`review-scores`](#レビューの採点review-scores) |
| 判断の記録を JSON に書き出す | [`export`](#書き出しexport) |
| 動画や画像つきで進捗を報告する（bot・作業の手順から） | [`report post`・`thread`](#報告と投稿reportthread) |
| GitHub の看板とのずれを見て、Deck に取り込む | [`board drift`・`board take`](#看板のずれboard) |

## 判断待ち（attention）

`GET /v2/state` の開いている判断待ちを読み、答えは `POST /v2/attention/{id}/answer` に送ります。止まりの見張りが開いた判断待ちも並びます。

```sh
deck-cli attention list [--project <企画のID>]              # 開いている判断待ちを、答えるコマンドの例つきで
deck-cli attention answer --id <ID> --choice recommended    # 推す選択肢で答える
deck-cli attention answer --id <ID> --choice 2,3            # 選択肢を選ぶ（番号は一覧の 1 から。複数は選べるものだけ）
deck-cli attention answer --id <ID> --choice recommended --edits "テストも足す"  # 修正して承認
deck-cli attention answer --id <ID> --text "来週にする"      # 文で答える
deck-cli attention answer --id <ID> --allow once            # 権限の確認を許可（always は、このセッションでは以後も）
deck-cli attention answer --id <ID> --deny "本番には触らない" # 権限の確認を拒否
deck-cli attention answer --id <ID> --seen <印> --allow once # 中身の版を確かめて答える確認。印は一覧の「答える」に出る
deck-cli attention answer --id <ID> --dismiss ""            # 答えずに閉じる（権限の確認には使えない）
deck-cli attention stats [--utc-offset +09:00]              # 注意の予算と材料不足の割合・出し手ごとの材料の質
deck-cli attention calibration [--weeks 8] [--project <企画のID>]  # 答え合わせの的中率と取りこぼし率を週ごとに
deck-cli attention limits                                   # 企画ごとの上限と1日の目安、いま止めている企画
deck-cli attention limits set --project <企画のID> --limit 5 --daily 8  # 上限と目安を決める
deck-cli attention limits set --project <企画のID> --clear  # 設定を消して既定に戻す
```

- 答えは `--choice`・`--text`・`--allow`・`--deny`・`--dismiss` のどれか1つです。送る前に状態を取り直し、もう閉じた判断待ちには送りません。
- 中身の版を確かめて答える確認（#90。今はまだ出ません）では、一覧の「答える」に出る `--seen <印>` を付けます。一覧で見たあとに中身か選べる答えが変わっていたら、送らずに断ります。印がないときも断ります。断る理由は、エージェントに渡りません。
- `attention stats` は `GET /v2/attention-stats` を読みます。開いている数・いちばん古い待ち・今日答えた数（[注意の予算](observability.md#判断待ちが多いときの止め272②)）と、材料不足の割合（[判断待ちと答え方](attention.md)）、出し手ごとの材料の質（[答えたあとの「材料が足りなかった」](attention.md#答えたあとの材料が足りなかった226)）です。「今日」の区切りは `--utc-offset` で決め、省くとこの機械の時差（`date +%z`）を使います。
- `attention calibration` は `GET /v2/calibration-stats`（#216②）を読みます。直近の週ごと（既定は4週）と企画ごとに、採用と見送りの当たり・外れ・答えなし・待ちと、的中率・取りこぼし率を出します。数え方は[答え合わせの集計](attention.md#答え合わせの集計216②)です。`--json` は API の型をそのまま出します。
- `attention limits` は `GET /v2/attention-limits`（#272）を読みます。企画ごとの上限（開いている判断待ちがこの数以上なら、新しい作業の始まりを止める。設定のない企画は既定の 10）と1日の目安（今は表示と記録だけ）、いま上限に届いて止めている企画です。
- `attention limits set` は `POST /v2/attention-limits` に送ります。`--limit` を省くと上限は既定、`--daily` を省くと目安なしで、どちらも 1 以上です。両方を省くと設定が消えるので、うっかり消さないよう、消すときは `--clear` を付けます。ほかの書き込みと同じく `--key` で送り直せます。

## 看板のカード（Track）

`GET /v2/state` の看板のカードを読みます。

```sh
deck-cli track list [--project <企画のID>] [--column <列>]  # 列の順に。列は idea todo in_progress preview done all（既定は done 以外）
deck-cli track show --id <Track の ID>                    # 判断待ちの数、PR と CI、区画、セッション
deck-cli track provenance --id <Track の ID>              # だれが作ったか、いつだれが採用したか、どのモデルと設定で動かしたか
deck-cli track provenance --repo <owner/name> --pr <番号>  # 同じものを PR から引く
deck-cli track places [--project <企画のID>] [--id <Track の ID>]  # 作業の worktree・ブランチ・PR の場所
deck-cli track model-suggestion --kind implement [--project <企画のID>]  # 振り分けの提案
```

`track provenance` だけは `GET /v2/track-provenance?track=…`（#319）を読みます。作った人（利用者・統括 bot・Duet・窓口・Issue から取り込み）と、Idea から上げた記録を古い順に出し、窓口の `adopt_track` で上げたときは承認の文も出します。時刻はこの機械の時間帯です。

続けて、カードに出る作業セッションごとに、起動の記録（#225）を古い順に出します。実行役・モデル・モデルを決めた層・予算で下げたなら下げる前のモデル・推論の強さ・権限のモード・設定のハッシュ・CLI の版・アカウントの名前で、途中で設定が変わればその分だけ行が増えます。記録のないセッション（記録を残す前の版で起動した、Deck が起動していない）は「記録なし」です。起動の記録のモデルは `opus` のような別名のことがあるので、解いた名前はセッションの行の「最後のモデル」で見ます。`--repo` と `--pr` で引くと `GET /v2/pr-provenance?repo=…&number=…` を読み、PR をつないだ Track と、PR が今対応している Issue の Track を全部出します（前に対応していただけで link の残っていない Track は出ません）。Deck は「どのセッションがどの PR を出したか」までは持たないので、Track に PR が複数あれば、その Track のセッションが全部出ます。しまった Track は出ません。

`track places` は `GET /v2/track-places?project=…&track=…`（#488）を読みます。Track ごとに、作業のセッションの worktree（端末と絶対パス）、ブランチ、つないだ PR を1行ずつ出します。worktree やブランチが2つ以上ある Track も全部出し、worktree がもう片付いている・別の端末にある・worktree として読めない、ブランチを push していない・分からない、を書き分けます。別の端末の worktree は、まだあるかを確かめません。clone の本体で動いたセッションは「clone の本体」と印を付け、そのブランチは作業のブランチに数えません。push の有無は、開いている PR と、サービスの PC の clone が最後に見た origin から決めます（GitHub には聞きません）。

`track model-suggestion` は `GET /v2/model-suggestion`（#247 の④）を読みます。種類は implement・research・review・optimize・docs のどれかで、知らない種類はサービスが断ります。おすすめの実行役（実行役・モデル・推論の強さ）と、2番手が上回るかもしれないときの試す候補を、根拠の件数（何件中何件採用）と費用の中央値つきで出し、サービスの根拠の文を添えます。割合は [`run-tally`](#実績表run-tally) と同じく出しません。`--project` を省くと全部の企画の実績から決めます。目安で、Deck はこの提案でモデルを変えません（Track・企画の設定のモデルが先）。

## 探す（search）

```sh
deck-cli search ログイン 遅い             # すべての語を含むもの（大文字と小文字は区別しない）
deck-cli search '#123' --project <企画のID>  # Issue・PR の番号で
```

Track（題・タグ・Issue と PR の番号）、Idea（本文・下書きの題・Issue の番号）、開いている判断待ち（問い・選択肢）から探します。終わった・片付けた Track も探します。`GET /v2/state` と `GET /v2/ideas` を読み、絞るのは CLI の中です。`--json` を付けない検索は、[検索の記録](#検索の記録search-stats) に `terminal` として残ります（残せなくても結果は変わりません）。

## Idea（idea）

```sh
deck-cli idea add --text "週の振り返りに費用も出す"
echo "…" | deck-cli idea add                         # --text も --file もなければ標準入力の全部
deck-cli idea add --file メモ.md --project <企画のID>  # その企画の Issue の候補にする（リポジトリが複数なら --repo owner/name）
deck-cli idea list [--state saved|creating|column_pending|promoted] [--project <企画のID>]
deck-cli idea show --id <Idea の ID>
```

Idea から Todo への採用は人が決めるので、ここでは残すところまでです（[設定と採用の判断](settings.md)）。

## 週の振り返り（weekly）

```sh
deck-cli weekly [--days 7] [--project <企画のID>]  # 日数は既定 7、上限 31
```

`GET /v2/weekly-review` を、画面と同じ節（決めた判断・答えていない判断待ち・終わった Track・止まっている Track・失敗・費用）と、Track ごとの時間の使い方（列にいた時間と判断待ちが開いていた時間、#254。画面にはまだ出ない）で出します。時刻はこの機械の時間帯です。1つの節は 20 行までで、残りは数だけ出します（全部は `--json`）。

## 費用の台帳（cost）

```sh
deck-cli cost [--days 7] [--project <企画のID>]  # 日数は既定 7、上限 90
```

`GET /v2/cost-ledger`（#229）を、合計・企画ごと・Track ごと・実行役（役割とモデル）ごとに出します。金額は API の単価に直した目安で、請求額とは違います。Deck が動かしたセッションだけを数えます。台帳の API には企画で絞る口がないので、`--project` は受け取った台帳を手元で絞ります（合計はその企画の行、Track はその企画のもの）。実行役の行は企画に分かれていないので、絞っても全部の企画の分を出し、見出しにそう書きます。`--json` は絞らずに台帳をそのまま出します。

## 実績表（run-tally）

```sh
deck-cli run-tally [--days 30] [--project <企画のID>]  # 日数は省けば全部、上限 365
```

`GET /v2/run-tally`（#247）を、仕事の種類（implement・research・review など）ごとの節に分け、実行役（名前・モデル・推論の強さ）ごとの行で出します。1行は件数、採用・差し戻し・取りやめ・失敗の内訳、費用と所要時間の中央値です。割合は出しません。件数が 5 より少ない行は省かずに「件数が少ない」の印を付けます（振り分けの根拠にしない行）。台帳のファイルが読めず記録を止めているときは、見出しの下にそう書きます。`--days` は最後の決着がその日数の中のものに絞ります。

## 時間の使い方（time-use）

```sh
deck-cli time-use [--days 7] [--project <企画のID>]  # 日数は既定 7、上限 31
```

`GET /v2/time-use`（#254）を、Track ごとに、着手待ち・作業中・Preview・止まり・ほかの判断待ちにいた時間と、開いた判断待ちの数で出します。行は週の振り返りの「Track ごとの時間の使い方」と同じ形で、並びは API のまま（列にいた時間の長い順）です。そのあとに「判断ごとの人の時間（最初に見てから答えるまで）」の節で、期間に利用者が答えた判断ごとの時間と、答えたが見た記録がなくて時間の分からない判断の数を出します（#237・#254）。権限の確認と、Deck が閉じたもの（設定・期限・おやすみモードで答えた・失効・答えのないまま閉じた）は数えません（#819）。仕組みを見直すための数字で、人の評価には使いません。

## ハーネス（harness）

```sh
deck-cli harness [--project <企画のID>]  # 選べるハーネスと、企画ごとの選択
```

`GET /v2/harnesses`（#296）を読みます。今選べるハーネス（AI の構成の別リポジトリの `harnesses/` にあるもの。確かめた commit の頭7桁と説明つき）と、企画ごとの選択です。選んだハーネスが今読めない企画は、作業を始めずに判断待ちにするので、そう書きます。`--project` を付けると、その企画の選択だけを出し、選んでいなければ「組み込みのハーネス」と出します。選ぶ・既定に戻す（`POST /v2/project-harness`）のは画面からで、CLI では読むだけです（[ハーネス](harness.md)）。

## 計測の契約（measurement）

```sh
deck-cli measurement list
deck-cli measurement set --track <Track の ID> --metric "p95 の応答時間（ms）" --direction lower \
  --baseline 120 --target 100 --noise 5 --seeds 3 --held-out "本番の1日分の要求" \
  --forbidden "計測のスクリプトを書き換えない" --rule both
deck-cli measurement remove --track <Track の ID>   # Idea なら --idea <Idea の ID>
```

最適化の作業で、候補を試す前に決めておく計測の契約（#205）を、`GET/PUT /v2/measurement-contracts` と `POST /v2/measurement-contracts/remove` で見る・付ける・外します。`set` は付いていれば置き換え、決めた時刻を新しくします。`--direction` は `higher`（大きいほど良い）か `lower`、`--rule` は `beats_baseline`（基準より誤差の幅を超えて良い）・`reaches_target`（目標に届く）・`both` です。`--forbidden` は何回でも書けます。送る前に手元でも契約の欠け（目標が基準より良い向きにない、取り置きのデータがない、など）を確かめ、欠けがあれば送らずに中身を出します。`--track`・`--idea` は補完で今ある ID を出します。

候補を計ったら、結果を残します。

```sh
deck-cli measurement record --track <Track の ID> --candidate "索引を足す" \
  --value 98 --value 101 --value 99 --by bot       # --value は seed の数だけ。人が計ったら --by user
deck-cli measurement results [--track <Track の ID>]   # 残した結果と判定
```

`POST /v2/measurement-results` は、残すときに付いている契約の判定の式へ値の平均を当て、判定を1つ付けます。

- **採る：** 式を満たした。
- **捨てる：** 式を満たさない。誤差の幅を超えていない・目標に届いていない、の理由も残す。
- **人が決める：** 式では決められない。契約が付いていない、契約を決める（付け直す）前に計っている、値の数が契約の seed の数と違う、のどれか。

判定は記録だけで、コードや Track には何もしません。「人が決める」は、採るか捨てるかを聞く判断待ちに出します（期限なし。推す案は付けない）。答えは結果に添えて出し（`ask`）、判定の「人が決める」は変えません。同じ候補を計り直したとき、Track が Done になったかしまわれたとき、Idea を消したときは、答えを待っている判断待ちを閉じます。この判断待ちは、企画の判断待ちの上限と、止まりの見張りの「利用者の答え待ち」には数えません。答えも記録だけなので、窓口（Duet・Muse）からも答えられます。判断待ちに出せなかったときは、結果を残したまま失敗を返すので、同じ `--key` で送り直すと判断待ちだけを出し直します。同じ結果は、画面の作業の詳細と Idea の詳細の「計測の契約」を開いたときにも新しい順に出し、[書き出し](export.md)にも入ります。結果には残したときの契約の写しが付くので、あとで契約を変えても外しても、前の結果と判定は変わりません。同じ候補を計り直したら、別の結果として並びます。計った時刻は `--measured-at`（省けば今）、計った人は送った側の申告です。記録は `<data_dir>/measurement-results.jsonl` に1件1行で足します（合わせて 8 MB まで。超えたら断り、古い結果は消しません）。Idea から Track に写った契約は、写した時刻が決めた時刻になるので、それより前の `--measured-at` を付けた結果は「人が決める」になります。

## マージキュー（queue）

```sh
deck-cli queue list [--project <企画>] [--all]
deck-cli queue move --pr <PR の番号> --to 1      # 今はいつも断られる（下）
deck-cli queue remove --pr <PR の番号>           # --id <キューの件の ID> でも選べる。確かめの1行に y で外す。--yes で確かめを省く
```

マージキューの並びと各 PR の状態を、全体の状態（`GET /v2/state` の `merge_queue`）からリポジトリと merge 先ごとに出します。待っている件には順番の番号（1 が先頭）を振り、merge 済み・本番に投入中の件はそのあとに並べます。`--all` は終わった件（本番に入った・止まった・外した）の新しいものも出します。止まった理由や最後の動きは件の下の行に出ます。

`move` は `POST /v2/merge-queue/{entry}/move` を呼びますが、**今はいつも断られます**（`conflict`）。並びは、Actions のキューがラベルを付けた順に決めるためです。先に入れたい PR には、キューに入る前に優先の印を付けます（[github.md](github.md#マージの保留と優先93)）。`--to` は list の番号です。`remove` は `POST /v2/merge-queue/{entry}/remove` で、待っている件をキューから外します。入れ直すと承認からやり直しになるので、送る前に標準エラーに確かめの1行を出し、`y` を待ちます（`y` 以外や入力がなければ外さず、終わりの値は 1）。スクリプトからは `--yes` で確かめを省きます。`--pr` で選ぶとき、別のリポジトリに同じ番号の待っている件があれば、ID を並べて断ります。`--id` は補完で待っている件の ID を出します。キューに入れる（承認する）口は、画面の承認だけに残しています。

## MCP の呼び出し（mcp-calls）

```sh
deck-cli mcp-calls [--days 1] [--tool <道具>] [--project <企画>] [--via dot|duet|cloud_track|cloud_board|cloud_agent]
                   [--caller <呼んだもの>] [--failed] [--limit 50]
```

Deck の MCP の窓口で呼ばれた道具の記録（#244 の①、[MCP の呼び出しの履歴](observability.md#mcp-の呼び出しの履歴244)）を `GET /v2/mcp-calls` から新しい順に出します。1件は「時刻・入口・呼んだもの・道具・返した文字数か失敗・かかった時間」の1行と、伏せて切った引数の要約、失敗の文です。`--tool`・`--via`・`--caller`・`--failed` はサービスで絞ります。期間（`--days`、既定 1、上限 30）と企画（`--project`）は API の問い合わせにないので手元で絞ります。企画は、呼んだものがその企画の Track か、その企画を受け持つ統括 bot（`GET /v2/coordinators` の `scope`）のもの、または引数の要約に `"project":"<企画>"` があるものです。合うものを `--limit`（既定 50、上限 500）件まで出し、まだあれば最後の行にそう書きます。

## おやすみモード（overnight）

```sh
deck-cli overnight                      # 今の状態と、最後に終わった夜
deck-cli overnight on [--until 08:00]   # 次に来る 08:00 まで ON（ON の間なら終わる時刻だけ変える）
deck-cli overnight off
deck-cli overnight summary              # 最後に終わった夜のまとめ（戻し方つき）
```

[おやすみモード](overnight-mode.md)（#412）を、画面の上のバーの月のボタンと同じ口（`GET/POST /v2/overnight`、`GET /v2/overnight/summary`）で使います。切り替えは利用者の操作なので、bot の道具には出しません。終わる時刻は次に来る `--until` の時刻で、既定は画面と同じ 08:00、今から 24 時間までです。時刻は手元の時間帯で読みます（`--utc-offset +09:00` で変えられます）。`summary` は、答えを待っている判断、Deck が決めた判断（選んだ案と戻し方）、断った権限の確認、期限で閉じた判断、止まりとぶつかりの知らせを、中身のある区分だけ出します。まだ終わった夜がなければ、サービスが断った文をそのまま出します。

## bot の一時停止（bot）

```sh
deck-cli bot                                       # 動いているか、だれがいつ止めたか、妨げているもの、残っている保護
deck-cli bot pause [--note <文>] [--yes]            # 止める
deck-cli bot resume [--yes]                        # 停止中の bot を再開する
deck-cli bot cancel [--yes]                        # 止めている途中の停止を取り消す
deck-cli bot release <ID> --evidence <確かめたこと>  # 取り消したあとに残った保護を1つ解く
```

[bot を止める・再開する](github.md#画面と-cli-から止める再開する)（#773）を、画面の上のバーの「bot の一時停止」と同じ口（`GET/POST /v2/bot-control`）で行います。使えるのは API のトークンを持つ所有者だけなので、`PROJECT_DECK_TOKEN_FILE` が要ります。止める・再開する・取り消すは、画面と同じ確かめの文を出して `y` を待ちます（`--yes` で省く）。確かめている間に状態が変わっていれば、送らずにわけを出します。`release` の ID は `bot` の「残っている保護」に出ます。会話がまだ終わっていなければ断られます。

停止中は、API のトークンの要求（`deck-cli`・アプリ・エージェント）では、作業を始めることも、止まっている会話を起こすこともできません。[Deck の画面からはできます](github.md#停止中の-bot-の質問と止めないもの)。

## 機械の空き（hosts）

```sh
deck-cli hosts                       # つないでいる機械ごとの空き（約1分ごとに測った値）
deck-cli hosts status [--jobs 10]    # サービスの PC の今の稼働状況（呼んだときに測る）
```

`hosts` は `GET /v2/host-capacity` で、サービスの PC と SSH で入れる端末（設定の `devices`）ごとに、CPU のコア数・使用率・負荷、作業フォルダを置くディスクの空き、動いている作業用のセッションの数、runner の様子（止まっている・ジョブ待ち・ジョブ中）を出します。つながらなかった端末は「つながらない」と、最後に測れた値と、測れなかったわけを出します。企画に作業の PC とデータの PC を結びつけていれば、最後に「企画ごとのホスト」を並べます。

`hosts status` は `GET /v2/host-status` で、サービスの PC の CPU（うち Deck とほかの使用）・メモリ・スワップ・GPU・ディスク、動いている `claude` の数と上限、Deck が動かしているもの（CPU の多い順に `--jobs` 件、既定 10。順番待ちのセッションは後ろ）、Claude の5時間の利用枠の今のブロック（使った量・回数・金額の目安と、今の速さで終わりまでに使う見込み）を出します。どちらも読むだけで、ホストの割り当てを変える口は画面に残しています。

## 通知の設定（notify）

```sh
deck-cli notify                       # 今の設定と、最後に送った結果
deck-cli notify on                    # off で知らせない
deck-cli notify set --renotify-after 120 --renotify-max 3
deck-cli notify set --detail on --click https://<Deck の Web 版>/web/
deck-cli notify reset                 # 確かめの1行に y で、設定ファイルの値に戻す。--yes で確かめを省く
deck-cli notify test                  # 今の設定でテストの1通
deck-cli notify log [--attention <判断待ちの ID>] [--limit 20]
```

判断待ちをスマホに知らせる通知（ntfy、#355）を、画面の通知の設定と同じ口（`GET/POST /v2/notification-settings`）で見て変えます。設定を変えるのは利用者の操作なので、bot の道具には出しません。`set` は書いた項目だけを変えます：送り先（`--ntfy-server`・`--topic`）、中身も送るか（`--detail on|off`）、押したら開く URL（`--click`、`''` で開かない）、送るまで待つ秒（`--delay`、0〜3600）、答えのない重い判断待ちを知らせ直す間隔と回数（#237：`--renotify-after` は 30〜1440 分、`--renotify-max` は 0〜5 回で 0 なら知らせ直さない）。範囲の外は送る前に断ります（終わりの値は 2）。鍵（トークン）は設定ファイルの `ntfy.token_file` でだけ変えられます。`reset` は画面やここで変えた値をすべて消すので、送る前に標準エラーに確かめの1行を出して `y` を待ちます。

`test` は `POST /v2/notification-settings/test` で、今の設定のままテストの1通を送り、ntfy のサーバーが受け取ったかを出します（スマホに届いたかまでは分かりません）。送れなければわけを出し、終わりの値は 1 です。`log` は `GET /v2/renotify-log` で、知らせ直した回（何回目か・送れたか・判断待ちの問いと今の状態）を新しい順に出します。

## MCP サーバー（mcp-servers）

```sh
deck-cli mcp-servers                                   # 一覧と、最後に試した結果
deck-cli mcp-servers test --name <名前>                # initialize と tools/list でつながるか試す
deck-cli mcp-servers remove --name <名前>              # 確かめの1行に y で消す。--yes で確かめを省く
deck-cli mcp-servers import --preview                  # サービスの PC の Claude Code の設定から候補を見る
deck-cli mcp-servers import --file mcp.json --preview  # 手元の設定のファイルから（- で標準入力）
deck-cli mcp-servers import --file mcp.json --pick <候補の鍵>   # --all で取り込めるものすべて
```

Deck の側が作業のセッションや bot に使わせる MCP サーバー（#88）を、画面の MCP サーバーの設定と同じ口（`/v2/mcp-servers`）で扱います。環境変数とヘッダーは名前だけを出し、値は出しません（`--json` も同じ）。`test` はつながれば名乗った名前・版・MCP の版と道具の一覧を、つながらなければわけを出します（終わりの値は 1）。`remove` は環境変数とヘッダーの値も消えて戻せないので、送る前に確かめの1行を出して `y` を待ちます。

`import --preview` は `POST /v2/mcp-servers/import/preview` で、取り込みの候補を「名前・つなぎ方・つなぎ先（読んだ場所）」と候補の鍵で出します。元は既定でサービスの PC の Claude Code の設定（`--from claude-code`）、`--file` なら Claude Desktop・Claude Code・Cursor・VS Code の MCP の設定のファイルです。`--pick <鍵>`（何度でも書ける）か `--all` で選ぶと `POST /v2/mcp-servers/import` で取り込みます。同じ名前のサーバーを置き換えるときは確かめの1行を出します。`--file -` で標準入力から読んだときは確かめに答えられないので、置き換えるなら `--yes` を付けます。足す・直す（値を書く）口は、値がシェルの履歴に残らないよう画面に残しています。どれも利用者の操作なので、bot の道具には出しません。

## 表示の速さ（perf）

```sh
deck-cli perf [--days 7]  # 日数は既定 7、上限 30
```

`GET /v2/perf` を読み、Web の画面の操作ごとの p50・p95・最大を、p95 の目標を超えたものから並べます。20 回に満たない操作は「回数が少ない」とだけ出します。目標の値は `crates/deck-api/src/perf.rs` の1か所にあり、Web の画面と週に1回の見張りも同じ値を読みます（`--json` には目標は入りません）。

## 検索の記録（search-stats）

```sh
deck-cli search-stats [--surface find|vault|palette|terminal] [--days 30]  # 日数は既定 30、上限 90
```

`GET /v2/search-stats` を読み、検索の場所ごとの回数・0 件の割合・結果を開いた割合・開いた順位の中央値と、0 件だった語・開かれなかった語を出します。`find` は「探す」画面、`vault` は書類の全文検索、`palette` はコマンドパレット、`terminal` は `deck-cli search` です。

## レビューの採点（review-scores）

```sh
deck-cli review-scores [--project <企画のID>] [--days 30]  # 日数は既定 30、上限 365
```

`GET /v2/review-scores` を読み、レビュー担当（モデル・指示の版・足した AI の構成）ごとの的中率と見落とし率を出します。PR を書いた側（実行役とモデル）が分かる判断があれば、その内訳も担当の下に並べます。数え方は [GitHub との連携](github.md#レビュー担当ごとの採点表servicemerge_queuereview_scoresrs) にあります。このコマンドには `--json` はありません。

## 書き出し（export）

```sh
deck-cli export [--project <企画のID>] [--out <ファイル>]  # 既定は今のフォルダの deck-export-<時刻>.json
deck-cli export --json                                    # ファイルに書かず標準出力へ（--out とは一緒に使えない）
```

`GET /v2/export` の本文をそのままファイルに書き、種類ごとの件数を出します。あるファイルは上書きしません。中身と外の正本との対応は [判断の記録の書き出し](export.md) にあります。

## 報告と投稿（report、thread）

動画や画像を添えて進捗を残すためのコマンドです。主に bot や作業の手順から呼びます。ファイルは `.mp4`・`.png`・`.jpg` のどれか1つです。

```sh
# 節目の報告。Issue・PR は何個でも付けられる
deck-cli report post --project <企画のID> --title "ログイン画面を直した" --summary "…" \
    --issue owner/repo#12 --pr owner/repo#34 画面.mp4

# スレッドを立てる・続けて投稿する
deck-cli thread new --project <企画のID> --title "看板の色" [--body "…"] 画面.png
deck-cli thread post --thread <スレッドID> [--body "…"] 画面.png

# 投稿に報告文の下書きを付ける
deck-cli thread draft --post <投稿のID> --text "…"   # か --file <ファイル>
```

- `report post` は `POST /v2/projects/{project}/reports` に送り、`thread` は投稿の API に送ります。`--author` で名乗りを付けられます。
- 報告は1つのスレッドとして残ります。投稿できると、`report post`・`thread new` は作ったスレッドの題と ID を、`thread post` は何番目の投稿かとその ID を、`thread draft` は下書きを保存した投稿の ID を出します。

## 看板のずれ（board）

GitHub の看板のほうが正しいときに、管理者がずれを見て、選んだ Track だけを Deck に取り込みます。手順と、何をずれとして出すかは [GitHub との連携の「復旧」](github.md#復旧github-から手で取り込む) にあります。

```sh
deck-cli board drift [--project <企画のID>]                  # ずれの一覧（GET /v2/board/drift）
deck-cli board take --track <Track の ID> [--column <列>]     # 取り込む。--track は何度でも
```

`--column`（idea todo in_progress preview done）を省けるのは、その Track のずれが1つのときだけです。

## `--json` で出る形

どれも API の型そのままです（`crates/deck-api/`）。欄は足されることがあるので、読む側は知らない欄を飛ばします（[データの互換](data-compat.md)）。

| コマンド | 出す型 | 中身のおもな欄 |
|---|---|---|
| `attention list` | `AttentionItem` の配列（`schema/api/AttentionItem.schema.json`） | `id`・`kind`・`status`・`ask`・`options`・`recommended`・`created_at`・`deadline`・`risk`。中身の版を確かめて答える確認だけ、CLI が `seen`（`--seen` に渡す印）を足す |
| `attention answer` | 答えたあとの `AttentionItem` | 同上（`answer`・`resolved_at` が入る） |
| `attention stats` | `AttentionStats`（`schema/api/AttentionStats.schema.json`） | `budget`・`tiers`・`kinds`・`packets`・`material`・`closed_counted`・`generated_at` |
| `attention limits`・`attention limits set` | `AttentionLimits` | `default_hold_limit`・`limits`（`project`・`hold_limit`・`daily_target`・`updated_at`）・`held`（`project`・`open`・`limit`・`since`） |
| `track list` | `TrackCard` の配列 | `track`・`open_attention`・`pr`・`lane_lock`・`sessions`・`display` |
| `track show` | `TrackCard` 1つ | 同上 |
| `track provenance --id` | `TrackProvenanceDetail` | `track`・`created_by`・`created_at`・`adoptions`（`at`・`by`・`approval`）・`sessions`（`session`・`started_at`・`last_model`・`launches`。`launches` が空なら記録なし） |
| `track provenance --repo --pr` | `PrProvenance` | `pr`・`tracks`（上の `TrackProvenanceDetail` の配列） |
| `track places` | `TrackPlacesList` | `generated_at`・`items`（`track`・`project`・`title`・`worktrees`（`host`・`host_name`・`path`・`state`・`repo`・`branch`・`main`・`sessions`）・`branches`（`repo`・`name`・`push`・`url`）・`prs`（`repo`・`number`・`url`・`state`・`branch`・`from_fork`）） |
| `track model-suggestion` | `ModelSuggestion` | `kind`・`project`・`recording`・`pick`・`explore`（`executor`・`model`・`effort`・`runs`・`adopted`・`adoption_permille`・`low_permille`・`high_permille`・`median_cost_micro_usd`・`evidence`）・`note` |
| `idea add`・`idea show` | `Idea`（`schema/api/Idea.schema.json`） | `id`・`text`・`state`・`target`・`issue`・`draft` |
| `idea list` | `Idea` の配列 | 同上 |
| `search` | `{ "tracks": [TrackCard], "ideas": [Idea], "attention": [AttentionItem] }` | 見つかったものだけ |
| `weekly` | `WeeklyReview` | `since`・`until`・`decisions`・`pending`・`tracks_done`・`tracks_stalled`・`incidents`・`cost`・`time_use` |
| `cost` | `CostLedger`（`--project` で絞らない） | `since`・`until`・`total`・`by_project`・`by_track`・`by_executor` |
| `run-tally` | `RunTallyTable` | `recording`・`rows`（`kind`・`executor`・`model`・`effort`・`runs`・`adopted`・`reverted`・`abandoned`・`failed`・`median_cost_micro_usd`・`median_active_ms`・`thin`） |
| `harness` | `HarnessesResponse`（`--project` では `selected` をその企画に絞る） | `choices`（`harness`・`commit`・`description`）・`selected`（`project`・`harness`・`updated_at`） |
| `time-use` | `TimeUseReport` | `since`・`until`・`project`・`rows`（`track`・`project`・`title`・`todo_secs`・`in_progress_secs`・`preview_secs`・`blocked_secs`・`waiting_secs`・`attention_opened`）・`decisions`（`attention`・`project`・`track`・`ask`・`first_seen_at`・`answered_at`・`human_secs`）・`decisions_unknown` |
| `measurement list` | `MeasurementContractList` | `items`（`target`・`contract`・`fixed_at`） |
| `measurement set` | 付けた `AttachedMeasurement` | `target`・`contract`・`fixed_at` |
| `measurement record` | 残した `MeasurementResult` | `target`・`candidate`・`samples`・`value`（平均）・`measured_at`・`measured_by`・`recorded_at`・`contract`（そのときの `AttachedMeasurement`）・`verdict`（`accept`・`reject`・`exception`）・`reasons`・`ask`（`results` だけ。`exception` を聞いた判断待ちの `attention`・`status` と、答えの `decided`・`resolved_at`） |
| `measurement results` | `MeasurementResultList` | `items`（同上）・`unreadable` |
| `queue list` | `MergeQueueEntry` の配列（並べた順） | `id`・`project`・`pr`・`title`・`base`・`state`・`position`・`updated_at`・`message` |
| `queue move`・`queue remove` | 動かした・外した `MergeQueueEntry` | 同上 |
| `mcp-calls` | `McpCallPage`（`calls` は期間と企画で絞ったもの、`next_before` は持たない） | `calls`（`at`・`server`・`caller`・`tool`・`arguments`・`failed`・`error`・`duration_ms`）・`has_more`・`kept_since` |
| `overnight`・`overnight on`・`overnight off` | `OvernightMode` | `active`・`last`（どちらも `since`・`until`） |
| `overnight summary` | `OvernightSummary` | `night`・`waiting`・`decided`・`undo`・`declined`・`timed_out`・`notices` |
| `bot` の全部 | `BotControlStatus`（書いたときは、そのあとの状態） | `phase`・`revision`・`generation`・`note`・`origin`・`actor`・`since`・`unresolved`・`exclusions`・`conditions`・`withdrawn`・`late_auto_merge`・`not_withdrawn`・`checked_at` |
| `hosts` | `HostCapacityList` | `generated_at`・`hosts`（`host`・`name`・`service`・`reachable`・`cpu`・`disk`・`work_sessions`・`runner`・`error`）・`projects` |
| `hosts status` | `HostStatus`（`--jobs` で切らない） | `cpu`・`memory`・`gpus`・`disks`・`jobs`・`live_processes`・`max_live_processes`・`claude_usage` |
| `notify`・`notify on`/`off`/`set`/`reset` | `NotificationSettings` | `enabled`・`server`・`topic`・`uses_token`・`detail`・`click`・`delay_secs`・`renotify_after_minutes`・`renotify_max`・`changed_on_screen`・`last` |
| `notify test` | `NotificationAttempt` | `at`・`test`・`ok`・`error` |
| `notify log` | `RenotifyLog`（`--limit` で切らない） | `entries`（`attention`・`round`・`at`・`sent`・`title`・`status`・`resolved_at`） |
| `mcp-servers`・`mcp-servers remove`・`mcp-servers import --pick`/`--all` | `McpServerList` | `servers`（`name`・`transport`・`command`・`args`・`url`・`env`・`headers`・`last_test`。値は入らない） |
| `mcp-servers test` | `McpServerTest` | `ok`・`duration_ms`・`server_name`・`server_version`・`protocol_version`・`tools`・`tool_count`・`error` |
| `mcp-servers import --preview` | `McpImportPreview` | `candidates`（`key`・`name`・`origin`・`transport`・`target`・`env`・`headers`・`exists`・`problem`） |
| `perf` | `PerfReport` | `generated_at`・`days`・`ops`（目標は入らない） |
| `export` | サービスの本文そのもの（`DeckExport`） | `format`・`exported_at`・`ideas`・`decisions`・`tracks`・`review_scores`（[中身](export.md#中身)） |

`search-stats`・`review-scores`・`board`・`report`・`thread`・`completion` には `--json` はありません。
