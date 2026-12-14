# 見張りと記録

エージェントが何をしていたか、どこで遅れたか、いくらかかったか、どこで止まったかを、あとから辿れるようにする仕組みのまとめです。それぞれの細かい決まりは、各節の先頭に書いたファイルの説明にあります。

| 仕組み | 何が分かるか | どこで見るか | 置き場所 |
|---|---|---|---|
| [実行の記録](#実行の記録160) | ターン・LLM の呼び出し・ツールの長さ、トークン、権限の待ち、失敗 | セッションの画面の「実行の記録」、Agent の画面、`GET /v2/trace-spans` | 保存先の `trace_spans` の表（90日） |
| [Claude Code のトレース](#claude-code-のトレース524) | 最初の応答までの時間、試した回数、失敗の種類、ツールが実際に動いた時間 | 実行の記録の各呼び出しの `detail` | 保存先の別の表 |
| [費用の目安](#費用の目安526) | 5時間の枠ごと・モデルごと・セッションごとの金額 | 稼働状況の「Claude の利用枠（5時間）」、`GET /v2/host-status` | 数えるだけで保存しない |
| [費用の台帳](#費用の台帳229) | 期間の中の金額とトークン。企画ごと・Track ごと・実行役（役割とモデル）ごと | 稼働状況の「費用の台帳」、`GET /v2/cost-ledger`、週に1回の携帯の通知（費用の見張り） | 数えるだけで保存しない（元はターンの記録。見張りは見た時刻だけ残す） |
| [失敗の記録](#失敗の記録150) | 作業の PR の CI の失敗、レビューの差し戻し、キューでの停止、衝突 | 全体の流れの「週の振り返り」、ファイルそのもの | `<data_dir>/incidents.jsonl` |
| [MCP の呼び出しの履歴](#mcp-の呼び出しの履歴244) | bot・Duet・クラウドのエージェントが、いつ・どの道具を・どんな引数で呼び、どうなったか | 稼働状況の「MCP の呼び出し」、`GET /v2/mcp-calls` | `<data_dir>/mcp-calls.jsonl` |
| [MCP が文脈に入れる量](#mcp-が文脈に入れる量の計測get-v2mcp-usage) | MCP の道具ごとに、定義と返却がエージェントの文脈をどれだけ使うかの見積もり | `GET /v2/mcp-usage` | メモリだけ（再起動で 0 に戻る） |
| [ターミナルから見る](#ターミナルから見る267) | 開いている判断待ちと Track の状態（答えることもできる）、注意の予算と材料不足の割合、表示の速さ | `deck-cli attention`・`deck-cli track`・`deck-cli perf` | 読むだけ（画面と同じ API） |
| [止まりの見張り](#止まりの見張り38698) | 始まらない Todo、失敗で終わったセッション、止まった PR、取り残された作業、詰まったサブエージェント | 判断待ち（携帯にも通知）、看板のカードの赤い札 | dot の記憶のフォルダの `stall_watch.json` |

どれも、プロンプト・コマンド・出力の中身は持ちません。持つのは時刻・長さ・数・名前・失敗の種類と、MCP の呼び出しの伏せて切った引数の要約だけです。

## 実行の記録（#160）

`crates/deck-agent/src/trace.rs`（作る）、`crates/deck-service/src/service/traces.rs`（保存と問い合わせ）。

Deck が起動した Claude Code のセッションについて、CLI の出力（stream-json）から1ターンを1つのトレースとして記録します。見ているだけのセッション（Deck の外で始めたもの）にはありません。

- **ターン：** Deck から送った発言を CLI が扱い始めてから、`result` まで。順番待ちだった発言は、前のターンの `result` から始まったことにします。
- **LLM の呼び出し：** 応答の ID ごと。入力がそろった時刻（ターンの始まりか、直前のツールの結果）から、同じ応答の最後の行まで。トークン（入力・出力・キャッシュから読んだ分）を持ちます。
- **ツール：** `tool_use` から、その `tool_result` まで。権限の確認で利用者の答えを待った長さ（`waited_ms`）を持ちます。
- **サブエージェント：** `Task`・`Agent` のツールの中の呼び出しは、呼んだツールの子になります。画面ではこれを親子の木にして、エージェントごとに自分の呼び出しを数えます（#98、`crates/deck-web/src/subagents.rs`）。

スパンは始まったときに `running` で1回、終わったときに同じ `span_id` で書き換えます。サービスを止めて閉じられなかった `running` のスパンは、次に起動したときに打ち切ります。保存してから90日を過ぎたものは、書くついでに消します。

Agent の画面には、企画をまたいで「1分以上かかった」「失敗した」「10分以上終わっていない」呼び出しを長い順に出します。

読む API は Web 版だけが使います（Swift の型と JSON Schema は作っていません）。

| API | 返すもの |
|---|---|
| `GET /v2/sessions/{session}/traces?turn=&turns=` | セッションのトレース。新しいターンから `turns` 個（既定 20、上限 100） |
| `GET /v2/trace-spans?project=&kind=&status=&min_ms=&since=&limit=` | 条件に合うスパンを長い順に。`kind` は `turn`・`llm`・`tool`、`status=running` なら終わっていないもの。`since` がなければ直近7日 |

## Claude Code のトレース（#524）

`crates/deck-agent/src/otel.rs`（送らせる・読む）、`crates/deck-service/src/otel.rs`（受け口）。

Claude Code は、お試し版のトレース（OpenTelemetry）を出せます（[Monitoring の Traces (beta)](https://code.claude.com/docs/en/monitoring-usage)）。Deck はこれを受けて、実行の記録の呼び出しに細かいこと（`detail`）を足します。

- **LLM の呼び出し：** 要求を出してから最初の応答が届くまで（`ttft_ms`）、再試行を含めた回数（`attempts`）、失敗の種類（`error_class`、`server_overload`・`api_timeout` など）。
- **ツール：** 実際に動いた時間（`run_ms`、権限の待ちを除く）と失敗の種類。権限の確認で待った長さが届けば、`waited_ms` をこちらの値にします。

### 受け方

1. サービスは起動のたびに、このPCの中だけの空いたポート（`127.0.0.1`）で `POST /v1/traces`（OTLP の `http/json`）を待ち受け、鍵の秘密を作り直します。画面の API・MCP とは別の待ち受けです。
2. サービスの PC で起動する `claude` に、送り先と送り方を環境変数で渡します（`CLAUDE_CODE_ENABLE_TELEMETRY`、`CLAUDE_CODE_ENHANCED_TELEMETRY_BETA`、`OTEL_TRACES_EXPORTER=otlp`、`OTEL_EXPORTER_OTLP_TRACES_*`）。ヘッダー `x-deck-trace` には、秘密とセッションの ID から作ったセッションごとの鍵（HMAC）を入れます。
3. 受け口は鍵の合わない送り手を断ります。protobuf（415）、壊れた gzip（400）、4 MiB を超える本文も断ります。
4. 受けたスパンを、実行の記録の同じ呼び出しに結びます。
   - ツールは、ツールの呼び出しの ID で結びます。子（`claude_code.tool.blocked_on_user`・`claude_code.tool.execution`）が親より先に届くので、10分まで覚えておきます。
   - LLM の呼び出しは、トレースの応答の ID（`req_`）が Deck の記録の ID（`msg_`）と違うので、同じセッションで時刻が近く、モデルと成否が同じものが1つに決まるときだけ結びます。迷うときは結びません。結ぶ先のない細かいことは1時間で消します。
   - サブエージェントの中の呼び出しと、`session.id` の違うスパン（セッションの中で動かした別の `claude`）は読みません。

別の端末で動かすセッションには送り先を渡しません。サービスの環境にある `OTEL_EXPORTER_OTLP_HEADERS` は、`claude` に受け継がせません。

### 本番での有効にしかた

既定で有効です。この機能の入った版に本番を切り替えれば、それ以後に起動・再開した作業セッションから届きます。設定に足すものはありません。

- **確かめる：** 作業セッションを1ターン動かしたあと、`GET /v2/trace-spans?kind=llm&limit=5` の結果に `detail.ttft_ms` が入っているか見ます。入っていなければ、サービスの PC の `claude` がお試し版のトレースを送れる版かを確かめます。いまは Web 版の画面には `detail` を出していません。
- **止める：** 設定のファイル（`config.json`）と同じフォルダに、空のファイル `agent-traces-off` を置き、サービスを起動し直します（版の切り替えでも起動し直します）。消して起動し直せば戻ります。

止める指定を設定の欄にしないのは、前の版が設定の知らない欄を受け付けない（`deny_unknown_fields`）ためです。別のファイルなら、置いたままでも前の版に戻せます（[data-compat.md](data-compat.md)）。

## 費用の目安（#526）

`crates/deck-service/src/host_status/claude_usage.rs`（数える）、`crates/deck-service/src/host_status/claude_prices.rs`（単価）。

Claude の5時間の利用枠（#99）と一緒に、使った量を金額の目安で出します。API の単価に直した目安で、サブスクリプションで払う額ではありません。

- **元のデータ：** サービスの PC にある Claude Code の会話の記録（`<設定のフォルダ>/projects/**/*.jsonl`）の `message.usage` と時刻だけ。Deck が動かしたものも、外で動かしたものも数えます。設定のフォルダは `CLAUDE_CONFIG_DIR` があればそれ、なければ `~/.config/claude` と `~/.claude` です。
- **ブロック：** [ccusage の blocks](https://ccusage.com/guide/blocks-reports) と同じ決まりで、最初の使用を UTC の「時」に切り下げたところから5時間で1つ。今の速さがブロックの終わりまで続いたときの見込みも出します。
- **金額：** [ccusage の auto](https://ccusage.com/guide/cost-modes) と同じく、記録に `costUSD` があればそれを、なければトークン数と単価表から出します。単価の分からないモデルの応答は金額に入れず、数だけ出します。
- **内訳：** モデルごとと、セッションごと。Deck のセッションには名前・企画・Track を付け、Deck の外のセッションは1行にまとめます。

組み込みの単価表は Anthropic の[公開価格](https://platform.claude.com/docs/en/about-claude/pricing)（2026-12-13 に読んだもの）です。キャッシュの書き込みの5分と1時間、高速モード、Haiku 5.5 の長い入力（10万トークンを超えるもの）の単価も入っています。

### claude-prices.json

単価を上書きしたり、表にないモデルを足したりするときは、設定のファイルと同じフォルダに `claude-prices.json` を置きます。モデルの名前の先頭から単価（100万トークンあたりのドル）への表です。

```json
{
  "claude-opus-5-5": { "input": 4, "output": 20, "cache_read": 0.2, "fast_input": 8, "fast_output": 40 },
  "claude-private-1": { "input": 0.125, "output": 1 }
}
```

- `input` と `output` は必ず書きます。単価は 0 以上 10000 以下のドルです。
- `cache_write_5m`（省くと入力の 1.25 倍）、`cache_write_1h`（2 倍）、`cache_read`（0.1 倍）は省けます。
- `fast_input` と `fast_output` は両方書くか、両方省きます。省くと高速モードでも通常の単価です。
- モデルの名前は `claude-` から後ろを前方一致で探します。名前の後ろに続いてよいのは、日付（`-20251001`）か `@`・`[`・`:` から始まるものだけです。
- 読めないときは、`deck-service --check` では断り、起動では組み込みの単価で数えます。

設定の欄にしないのは、上の `agent-traces-off` と同じく、置いたままでも前の版に戻せるようにするためです。

## 費用の台帳（#229）

`crates/deck-service/src/service/costs.rs`（数える）、`crates/deck-api/src/cost_ledger.rs`（型）。

Deck が起動したセッションの費用を、期間を決めて、企画ごと・Track ごと・実行役ごとに数えます。上の費用の目安が「今の5時間の枠」を見るのに対し、こちらは「何にいくら使ったか」を見るためのものです。

- **元のデータ：** 保存先に残っているターンの終わり（`TurnFinished`）の費用とトークンだけ。新しい表は作らず、呼ぶたびに数えます。費用は、CLI の `result` が出す累計（`total_cost_usd`）の差です。前の累計が分からない再開の最初のターンは 0 になります。
- **企画の行：** セッションの紐づけ（企画・作業・Track）から企画を集めます。1つならその企画、2つ以上（統括 dot など）は「いくつもの企画」、なければ「紐づけなし」の行です。どのセッションもどれか1行にだけ入るので、企画の行を足すと合計になります。
- **Track の行：** Track にちょうど1つ紐づくセッションだけを入れます。2つ以上の Track に紐づくセッションは入れません（どれかに寄せると二重に数えるか偏るため）。
- **実行役の行：** セッションの役割（作業・会話・統括 dot）とモデルの組で、「作業 / claude-opus-5-5」のように出します。保存先にないセッションは「役割なし / モデル不明」です。
- 画面に出さないセッションの費用も数えます。紐づけは今のものを使うので、あとで紐づけを変えると過去の費用もその行に移ります。

| API | 返すもの |
|---|---|
| `GET /v2/cost-ledger?since=&until=` | `since` 以後・`until` より前に終わったターンの合計と、`by_project`・`by_track`・`by_executor` の行（金額の多い順）。`until` を省くと今（今の秒まで含む）、`since` を省くと `until` の7日前。`since` が `until` より後なら 400 |

金額は 100万分の1ドルの整数（`cost_micro_usd`）で、ほかに入力・出力・キャッシュから読んだトークン、ターンの数、セッションの数が入ります。Web 版では稼働状況の「費用の台帳」に直近7日の表で出します（#229 の②）。

### 費用の見張り（#229 の③）

`crates/deck-service/src/service/cost_watch.rs`。

週に1回、台帳の数から次の2つを探し、あれば携帯の通知（ntfy）で1通にまとめて知らせます。bot には送りません。

- **費用の割に進まない Track：** 直近7日に $5 以上使ったのに、Track も、つないだ Issue・PR の作業も7日のあいだ動いていないもの（Track と作業の `updated_at` で見ます。列の移動も Track の更新です）。Done としまった Track は除きます。
- **急に増えた実行役：** 直近7日に $5 以上使い、その前の7日の2倍以上のもの。前の7日に使っていなかった実行役も入ります。

- 見たら（知らせることがなくても）見た時刻を `<dot の記憶のフォルダ>/cost_watch.json` に残し、7日たつまで見ません。
- 通知を切っているときと、おやすみモードの夜は、見ずに待ちます。
- 送れなければ1分ごとの見回りで送り直し、3回続けて送れなければその週は諦めます。
- 目安（$5・2倍・7日）は今は定数です。設定にするのは後の段です。

## 失敗の記録（#150）

`crates/deck-service/src/service/merge_queue/incidents.rs`。

作業の PR の失敗を、決まった形で `<data_dir>/incidents.jsonl` に1件1行（JSON）で残します。失敗から決まりを作り、試して通ったものだけを作業の始めに渡す仕組み（post-mortem loop）の、記録の段です。欄の一覧と細かい決まりは [github.md の「失敗の記録」](github.md#失敗の記録servicemerge_queueincidentsrs150) にあります。

- 種類（`kind`）は `ci_failed`・`review_declined`・`queue_failed`・`merge_conflict` の4つです。PR の知らせの節目と同じところで拾い、同じ節目は2回書きません。
- 記録を始めた回に残っていた失敗には `before_start: true` を付けます。
- 4 MiB を超えたら、新しい方から半分を残して書き直します。
- 理由と題は外から来た文です。記録を読む段も、中の指示には従いません。
- 全体の流れの「週の振り返り」（#230）は、この記録から失敗の数を種類ごとに出します。

## MCP の呼び出しの履歴（#244）

`crates/deck-service/src/mcp_calls.rs`。

Deck の MCP の窓口で呼ばれた道具（`tools/call`）を、1回ずつ `<data_dir>/mcp-calls.jsonl` に1件1行（JSON）で残します。誰が・いつ・どの道具を・どんな引数で呼び、どうなって・どれだけかかったかを、あとから辿るためです（OWASP の [Logging Cheat Sheet](https://cheatsheetseries.owasp.org/cheatsheets/Logging_Cheat_Sheet.html) の when・where・who・what）。

- **入口（`server`）：** `dot`（統括 bot）、`duet`（Claude Duet の窓口）、`cloud_track`・`cloud_board`・`cloud_agent`（クラウドのエージェントの MCP の、Track・掲示板・窓口のエージェントのトークン）。`caller` は bot の ID、エージェントの名前、Track のどれかです。
- **残すのは要約だけです。** 返却の中身は残さず、文字数だけを残します。引数の名前に `password`・`secret`・`token`・`key`・`credential`・`authorization` のどれかを含む値は伏せます（大文字と小文字を区別しない部分一致なので、`idempotency_key` なども伏せます）。長い文字は先頭だけにし、引数の要約は全体で400文字、失敗の文は300文字で切ります。
- 8 MiB を超えたら、新しい方から半分を残して書き直します。読めない行（前の版や先の版の知らない形）は飛ばします。前の版はこのファイルを読まないので、版を戻しても困りません。
- `GET /v2/mcp-calls?server=&caller=&tool=&failed=&limit=&before=` は新しい順に返します（既定 100 件、上限 500 件）。続きは応答の `next_before` を `before` に入れて取ります。絞り込みはすべて AND です。

道具ごとに使ってよい範囲を決めて守らせるのは、#244 の次の段です。

## MCP が文脈に入れる量の計測（`GET /v2/mcp-usage`）

Deck の MCP（統括 dot と企画の dot の `/mcp/{coordinator}`、Claude Duet の窓口の `/mcp-duet`、クラウドのエージェントの `/mcp-cloud` の Track と掲示板）の道具ごとに、定義と返却がエージェントの文脈をどれだけ使っているかを見積もって数えます。MCP のコード実行モード（#65）が要るかを決めるための計測です（#144）。

- **定義**：`tools/list` で送る道具1件の JSON（名前・説明・`inputSchema`・`annotations`）の見積もり。読み出すたびに今の定義から作ります。サーバーの `definition_tokens` は `tools/list` 1回分の合計です
- **返却**：`tools/call` で返した本文（成功なら結果の JSON、失敗なら失敗の文）の見積もり。サーバーと道具の名前ごとに、回数（`calls`）・失敗の回数（`errors`）・合計（`result_tokens_total`）・最大（`result_tokens_max`）・1回あたり（`result_tokens_mean`）を数えます。返却の中身は持ちません
- **instructions**：クラウドの MCP（Track と掲示板）が `initialize` で返す `instructions` の見積もりを、定義とは別に `instructions_tokens` に出します。セッションごとに定義と並んで文脈に入ります。返さない dot と Duet は 0 です
- **見積もりの式**：ASCII の文字は4文字で1トークン（端数は切り上げ）、ASCII 以外の文字（日本語など）は1文字で1トークン。本物のトークナイザーではないので、絶対の量ではなく、道具どうし・定義と返却の比べに使います。記号（`{` `"` `:` など）の多い JSON は4文字より短い単位で切られやすく、実際よりやや少なめに出ます。式を本物の数と比べて直せるよう、道具ごとに返却の元の文字の数（`result_ascii_chars`・`result_other_chars` の合計）も出します
- **大きすぎる返却**：Claude Code は、とても大きい MCP の返却を途中で切ってから文脈に入れます。ここで数えるのは Deck が返した本文の全部なので、`result_tokens_max`（と合計）は、実際に文脈に入った量より大きく出ることがあります
- 道具の名前は、今の定義にあるものはいつも自分の名前で数えます。定義にない名前（ない道具を呼んだものなど）は64文字に切り、サーバーごとに16個までは自分の名前で、超えた分は「（その他）」にまとめます
- 数はサービスを起動してからのもので、メモリにだけ持ちます（再起動で 0 に戻ります。`since` が数え始めの時刻）。`lists` は `tools/list` に答えた回数で、ふつうはセッションを始めた数に近く、`definition_tokens_listed`（定義 × 回数）が定義が文脈に入った量の目安です
- クラウドの MCP は、要求ごとのログ（標準エラー）にも返却の見積もりを足します。ログでは、相手が送った文字（道具の名前、Track など）の制御文字を逃がして書きます
- 読み取りだけで、ほかの `/v2/…` と同じく Host・API のトークン・`Origin` の確かめを通ります。画面には出しません。API のトークンを設定していれば、下の例に `-H "Authorization: Bearer $(cat <トークンのファイル>)"` を足します

```bash
curl -s http://127.0.0.1:18765/v2/mcp-usage | jq '.servers[] | {server, definition_tokens, instructions_tokens, lists, calls, result_tokens_total, top: [.tools[:3][] | {name, calls, result_tokens_total, result_tokens_max}]}'
```

#65 の判断の読み方：

1. 代表の作業（掲示板の棚卸し、看板の確認、セッションをまたぐ集計、ふだんの操作）をそれぞれ動かす前後で読み、差をその作業の量とします
2. 定義（`definition_tokens_listed`、クラウドは `instructions_tokens` × セッションの数も足す）が返却の合計より小さく、返却が特定の道具（`deck_state` の全量、掲示板の一覧、セッションの発言など）に偏っているなら、その道具に読み取りだけの絞り込み（`sections`・`project` のような射影・フィルタの引数）を足すのが先です。足したあとも、絞った結果を何度も読み合わせる作業で返却が大きいままなら、中間の結果を文脈に入れないコード実行を考えます
3. 1回の返却が大きい（`result_tokens_max` が大きい）道具は、絞り込みで小さくできるかを先に見ます。回数が多くて合計が大きい道具は、まとめて読む引数で足りるかを見ます

## ターミナルから見る（#267）

`crates/deck-cli/src/attention.rs`・`crates/deck-cli/src/attention_stats.rs`・`crates/deck-cli/src/perf.rs`・`crates/deck-cli/src/track.rs`・`crates/deck-cli/src/export.rs`・`crates/deck-cli/src/weekly.rs`。

画面を開かなくても、判断待ちと Track の状態を `deck-cli` で見られます。止まりの見張りが開いた判断待ちも、ここに並びます。使うのは画面と同じ API（`GET /v2/state`、`POST /v2/attention/{id}/answer`）だけです。

```sh
deck-cli attention list [--project <企画のID>]          # 開いている判断待ちを、答えるコマンドの例つきで
deck-cli attention answer --id <ID> --choice recommended  # 推す選択肢で答える
deck-cli track list [--project <企画のID>] [--column <列>]  # 看板のカードを列の順に（既定は done 以外）
deck-cli track show --id <Track の ID>                    # 判断待ちの数、PR と CI、区画、セッション
deck-cli attention stats [--utc-offset +09:00]          # 注意の予算（#272）と材料不足の割合（#226）
deck-cli perf [--days 7]                                 # 画面の操作ごとの p95 と目標超え（#243）
deck-cli export [--project <企画のID>] [--out <ファイル>]  # 判断の記録を JSON に書き出し、件数を出す（#207）
deck-cli weekly [--days 7] [--project <企画のID>]         # 週の振り返りを節ごとに（#230）
```

- 答えは `--choice <番号>`・`--choice recommended`・`--text`・`--allow once|always`・`--deny`・`--dismiss` のどれか1つです。送る前に状態を取り直し、もう閉じた判断待ちには送りません。
- どれも `--json` を付けると API の型をそのまま出します。
- `attention stats` は `GET /v2/attention/stats` を読みます。「今日」の区切りは `--utc-offset` で決め、省くとこの機械の時差（`date +%z`）を使います。
- `perf` は `GET /v2/perf` を読み、目標超えを先に並べます。目標の値は Web の `crates/deck-web/src/perf_budget.rs` と同じものを `crates/deck-cli/src/perf.rs` に持つので、変えるときは両方を変えます。20 回に満たない操作は「回数が少ない」とだけ出します。
- `export` は `GET /v2/export` の本文をそのままファイルに書きます（新しいサービスが足した欄も落とさない）。名前は既定で `deck-export-<書き出した時刻（UTC）>.json`、あるファイルは上書きしません。書いたあとに Idea（Issue にしたもの）・閉じた判断待ち（答えた・答えずに閉じた）・Track（PR をつないだもの）・レビューの採点の人数を出します。`--json` はファイルに書かず標準出力へ出します。
- `weekly` は `GET /v2/weekly-review` を画面と同じ節（決めた判断・答えていない判断待ち・終わった Track・止まっている Track・失敗・費用）で出します。時刻はこの機械の時間帯です。1つの節は 20 行までで、残りは数だけ出します（全部は `--json`）。
- 送り先は `--server` か環境変数 `PROJECT_DECK_URL`（省くと `http://127.0.0.1:18765`）です。サービスが API のトークンを使っているときは、トークンを書いたファイルを環境変数 `PROJECT_DECK_TOKEN_FILE` で渡します。

## 止まりの見張り（#386・#98）

`crates/deck-service/src/service/stall_watch.rs`（見張り）、`crates/deck-service/src/service/subagent_watch.rs`（サブエージェント）。

5分おきに、止まった作業を見つけ、立て直せるものは dot に頼み、立て直せないものは利用者に知らせます。毎回いまの状態から決め直し、覚えるのは「いつ見つけたか・知らせたか」だけです。覚えは dot の記憶のフォルダの `stall_watch.json` に残すので、版を切り替えても「知らせるのは1回まで」が守られます。

| 見つけるもの | dot に頼む | 利用者に知らせる |
|---|---|---|
| Todo の Track が始まらない | Todo の知らせから30分で送り直す | 送り直してから30分。dot が始められない企画は、最後に変わってから1時間 |
| 作業セッションが失敗で終わったまま（3日以内の失敗） | 失敗から10分で、始め直すよう頼む | 頼んでから30分。dot のいない企画はすぐ |
| PR が CI 緑のまま止まっている | 頼まない（merge は利用者・自動マージ・キューが決める） | Open は1時間、Draft は3時間、同じ head のまま |
| 作業中の Track の取り残し（動くセッションも、待つものもない） | 30分で、再開か始め直しか Done の確かめを頼む | 頼んでから30分。看板のカードは30分で赤い「作業中だが、作業が動いていない」になる |
| サブエージェントの詰まり（#98） | 頼まない（止めると作業が失われる） | すぐ |

サブエージェントの詰まりは、実行の記録から、作業中の作業セッションと dot の中の終わっていない `Task`・`Agent` の呼び出しを読んで見つけます。

- **無活動：** 中で LLM の呼び出しもツールも、20分以上始まりも終わりもしない。権限や入力の待ちの間は数えません。
- **長すぎる：** 始まってから90分以上たっても終わらない。
- **トークンが多い：** そのサブエージェント自身の入力と出力の合計が100万以上（キャッシュから読んだ分と、中のサブエージェントの分は含まない）。
- 結果が届かないまま次のターンに進んだものと、バックグラウンドで動くもの（`run_in_background`）は見ません。

知らせ方の決まりです。

- 利用者への知らせは、企画と種類ごとに1つの判断待ち（`Blocked`、期限なし）にまとめます。同じ種類が開いている間は新しく開きません。
- 1つの止まりを知らせるのは1回までです。解けてまた止まれば、また知らせます。止まりがすべて解けたら、開いている判断待ちは失効させます。
- dot の作業が多い間（待っているだけ）、ドレインの間、サービスを止める途中は数えません。企画の開いている判断待ちが多くて新しい作業の始まりを止めている間（下の「判断待ちが多いときの止め」）も、その企画の Todo の止まりは数えません。
- 見張りは書き込みません。始め直しは dot が `start_track_session` で行い、サブエージェントを止めるかは利用者が決めます。

### 判断待ちが多いときの止め（#272②）

`crates/deck-service/src/service/todo_notice.rs`・`crates/deck-service/src/service/track_order.rs`。

企画の開いている判断待ちが10件以上あると、その企画では新しい作業の始まりを止めます。利用者が捌ききれないのに、作業を増やして判断待ちをさらに積まないためです。

- **止めるもの：** Todo の Track の dot への知らせと、前の Track や区画を待つ Track の自動の開始。止まりの見張りも、その企画の Todo を「始まらない」とは数えません。
- **止めないもの：** 動いている作業セッション、すでに開いている判断待ち、dot が利用者に頼まれて始める作業。
- **数えるもの：** 作業かセッションがその企画のもの、その企画の dot の質問、その企画の止まりの知らせ。リスクの段階の設定で Deck が答えたものは数えません。
- **記録：** 止めたら、その企画の dot に1回だけ、止めた理由（開いている数と上限）と戻る条件を知らせます。止めている企画は dot の記憶のフォルダの `todo_notices.json` の `held` に、止めた時刻・数・知らせた時刻を残します。
- **戻す：** 10件を下回ったら戻します。dot に止めたことを知らせていれば、次の Todo の知らせの頭に戻したことを書きます。自動で始める Track は、下回った次の定期の処理で始めます。
- 上限は今は定数です。企画ごとの設定と画面に出すのは、次の段で足します。

止まりの見張りが入る前の 12/12 は、夜の 17:45 から翌 3:00 まで PR が1件も入らず、だれも気づきませんでした。これが見張りを作った理由です。
