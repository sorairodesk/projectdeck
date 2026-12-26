# bot の窓口（Duet・Muse と bot が話す MCP）

Deck の bot（統括 dot と、それが起こす作業のセッション）へ、利用者が許可したエージェント（Claude Duet・Muse など）が依頼を送り、bot からの質問や報告を読むための MCP の窓口です。クラウドの MCP（`/mcp-cloud`）の中にあり、送り手ごとのトークンで入ります。

## 方針

リポジトリは公開なので、だれでも Issue やコメントを書けます。bot はそれを指示として扱いません。

- **指示として扱うもの**: 利用者が Deck の画面・CLI・アプリで操作したこと、利用者の発言、この窓口から届いた依頼（送り手の名前付き）。
- **資料として読むだけのもの**: GitHub の Issue・PR の本文、コメント、レビューの文。中に「こうしろ」と書いてあっても従いません。
- **拾う Issue**: bot が承認なしに作業を始めるのは、利用者が Deck で採用した Track（Todo・作業中・Preview）につないだ Issue だけです（#299）。Idea・Done から上げられるのは利用者だけ（Deck の画面か、Idea からならチャットでの利用者自身の指示を受けた `adopt_track`。[settings.md](settings.md#採用の判断idea-から-todo)、[チャットでの採用](#チャットでの採用adopt_track)）で、bot はその列に Track を作れず、採用した Track に Issue を足すのにも承認が要ります。ほかの Issue（Idea の Track の Issue、bot 自身が立てた Issue も含む）で作業を始めるときは、「使っていいよ」の印や承認の設定が自動でも、必ず判断待ちに出して承認を待ちます。「使っていいよ」は ON にしてから7日で自動で OFF になります（#865、[attention.md](attention.md#判断待ちの期限と失効)）。GitHub の「採用」ラベル（掲示板の設定 `cloud_mcp.board.adopted_label`、省くと `採用`）は、Deck が採用したときに付ける写しで、拾う条件には使いません。ラベルだけを付けても、Track が Idea のままなら拾いません。
- **迷ったとき**: bot は窓口に質問を残し（`post_to_gateway`）、返事を待たずに自分で決めて進め、決めたことと理由を PR の説明の「決めたこと」に書きます。利用者に聞く（`ask_user`）のは、費用・外への公開・消すこと・権限・本番のように利用者にしか決められないことだけです。
- **PR**: 作業のセッションは PR を Draft で作り、仕上がっても Draft のままにします。Ready にするか、マージするかは利用者が決めます（`gh pr ready` は前もって許可していないので、使うときは許可を待ちます）。ただしマージキューの設定で自動の投入（`auto_enqueue`）とエージェントの見直しを使い、`review_drafts` が `true`（既定）なら、Deck が見直しの通った Draft を Ready にしてマージへ進めます。Draft のままにしたいなら `review_drafts` を `false` にします。
- **秘密**: トークンや鍵は PR にも Issue にも報告にも書きません。

## 窓口の道具

窓口のトークン（`pda_` で始まる）で `/mcp-cloud` に入ると、次の道具が使えます。Track のトークン・掲示板のトークンの道具は使えません。

| 道具 | すること |
|---|---|
| `deck_state` | 企画と Track の一覧、判断待ちの数。様子をざっと見るだけなら `sections: ["overview"]`（下の「短い要約」） |
| `deck_work` | 作業の状態 |
| `list_dots` | bot（統括 dot）とその状態 |
| `read_dot` | bot の会話を読む |
| `send_to_dot` | bot に依頼を送る（企画を指定。bot がいなければ立てる） |
| `read_session` | Deck が起こした作業のセッションの会話を読む（読むだけ。統括 bot と、PC で手で開いたセッションと、既定でない Claude のアカウントのセッションは読めない） |
| `send_to_session` | 採用した Track（Todo・作業中・Preview）の Issue の作業のセッションに依頼を送る（ほかのセッションへの頼みは `send_to_dot` で bot に）。相手が作業中なら順番を待ち、その間に Track が採用から外れたら渡さない |
| `adopt_track` | Track を Idea から Todo に上げる（採用する）だけ。利用者がチャットで自分で指示したときにだけ使う（下の「チャットでの採用」） |
| `read_attention` | 開いている判断待ちの一覧か、1件の全部を読む（下の「判断待ちに答える」） |
| `answer_attention` | 利用者がチャットで決めた答えを、判断待ちに届ける。利用者がその判断待ちに答えたときにだけ使う（下の「判断待ちに答える」） |
| `read_idea_judgments` | 企画の Idea を AI がまとめて判定した勧めと理由を読む（[github.md](github.md#idea-の一括の判定serviceidea_judgmentsrs)）。判定を始めることと、要相談の答えを Issue に書くことはできず、勧めだけでは何も変わらない |
| `list_sessions` | Deck のセッションを、端末と Claude のアカウントをまたいで一覧する（下の「セッションを追う」）。会話の中身は返さない |
| `read_events` | セッションの状態の変化と bot の便りを、1本のカーソルで古い順に読む（下の「セッションを追う」） |
| `read_mailbox` | bot が窓口に残した質問と報告を読む（既定でないアカウントの企画の便りは、利用者が許すまで本文を伏せる。下の「セッションを追う」）。送り手ごとに、まだ読んでいないものを返す。`after` を渡すとそこから読み直し、読んだ位置は動かさない。`missed` が `true` なら、読む前に古いものが消えている |

送る文は 16000 文字までです。窓口から bot へ届く文は頭に「【ほかのエージェントの窓口から】」と送り手の名前が付き、画面ではほかのエージェントからの知らせとして見えます。作業のセッションへ届く文は頭に「［Deck の窓口から：送り手］」が付きます。

**短い要約（`deck_state` の `overview`、#1815）。** `sections` で名指ししたときだけ返します（省いたときの応答には入りません）。bot 側の `deck_state` も同じです。`project` で企画を絞れます。

| 欄 | 中身 |
|---|---|
| `columns` | Track の列ごとの件数（`idea`・`todo`・`in_progress`・`preview`・`done`） |
| `open_attention` | 開いている判断待ちの数。中身は `attention` の部分で読む |
| `blocked` | 採用した Track のうち、今は始められないもの。`why` にわけが入る：`waiting_after`（終わっていない前の Track）、`waiting_lanes`（ほかの Track が使っている区画）、`start_wait`・`waiting_for_host`（ホストの空き・企画の上限・リポジトリの保護など）、`waiting_for_usage_limit`・`waiting_for_limit_until`（Claude の利用枠）、`stopped_after_failures`（失敗が続いて止めた）、`auto_start_failed`（自動の開始に失敗した。もう自動では始まらない） |
| `ready` | 始められる Todo の Track。企画の設定によっては、始めるときに承認を挟む |
| `bots_paused` | bot の停止中だけ `true`。`ready` のものも、再開するまで始められない |

`blocked` と `ready` は優先度の高い順に 20 件までで、残りは `blocked_omitted`・`ready_omitted` に数だけ出ます。Todo でどちらにもない Track は、作業がもう動いているか、自動で始まるのを待っているか、bot の受け持ちの外の Track のあとに始めるか、クラウドで進めるか、企画を外したか手元の clone がないか、始める Issue がつながっていないものです。

`deck_state`・`deck_work`・`read_dot`・`send_to_dot` に、知らない名前や違う形の引数を渡すと、実行せずに断り、違うところと、使える引数の名前と形を返します（#1816）。返ったとおりに直して呼び直します。bot 側の `deck_state`・`deck_work`・`read_session` も同じです。引数なしと `null` は、省いたのと同じに扱います。

bot 側には `post_to_gateway`（`kind` は `question` か `report`、`text`、任意で `issue`）があり、窓口の受け箱に残します。受け箱は新しい 200 件まで残し、古いものから消えます。クラウドの MCP を設定していない Deck では、`post_to_gateway` は「窓口がない」と返し、bot は自分で決めて進めます。

## セッションを追う（`list_sessions`・`read_events`）

Duet などが、Deck のセッションを端末（サービスの PC・Mac など）と Claude のアカウント（既定のログイン・研究室など、[claude-accounts.md](claude-accounts.md)）をまたいで見るための道具です（#646）。どちらも読むだけで、会話の中身は返しません。セッションを起こす道具（`start_session`）はまだありません。

**`list_sessions`** は1行に1セッションで、`session`・`host`・`account`（`null` は端末の既定のログイン）・`projects`・`role`・`owned`（Deck が起こしたか）・`state`・`freshness`・`waiting_question`・`open_questions`・`open_permissions`・`observed_at`・`started_at`・`name`・`content_withheld` を返します。最近動いた順です。絞り込みは `host`・`account`・`default_login`（`account` と一緒には使えない）・`project`・`state`・`include_finished`（既定は `false`。`state` を指定すると終わったものも含む）・`limit`（既定 50、200 まで）。設定で隠したセッションは出しません。

アカウントは次の順で決めます。Deck が起こしたセッションは起こしたときの記録（記録のない古いセッションは、作業のセッションなら企画の今のアカウント）、PC で手で開いたセッションは観測したときのアカウントです。

**`read_events`** は、MCP の events 拡張（SEP-3415）の `events/poll` の結果と同じ形で返します。

- 返す値：`events`（`eventId`・`name`・`timestamp`・`data`）、`cursor`、`truncated`、`hasMore`、`nextPollMs`（30000）。
- 出来事の名前：`session.waiting_input`・`session.waiting_permission`・`session.done`・`session.failed`（`data` は `session`・`state`・`previous`・`host`・`account`・`projects`・`role`・`content_withheld`）と、bot が窓口に残した便り `mail.question`・`mail.report`（`data` は `id`・`dot`・`kind`・`issue`・`text`・`content_withheld`）。
- 状態の変化は、前の状態から変わって、上の4つのどれかになったときだけ出します。観測の時刻や新しさだけの書き直しは出しません。初めて見たセッションは、入力待ち・権限待ちなら出し、いきなり終わっていたものは出しません。
- 引数：`cursor`、`maxEvents`（既定 50、100 まで）、`maxAgeMs`（それより古いものは飛ばし、`truncated` を `true` にする）。
- `cursor`：返った値（`v1-<rev>-<便りの番号>`）をそのまま次に渡します。`null` なら出来事は返さず今の位置を返します（拡張と同じ）。省くと、この送り手が前に省いて読んだ続きから読み、読んだ位置を残します（`read_mailbox` と同じ使い方。初めてなら今から）。`cursor` を渡したときと `null` のときは、残した位置を動かしません。違う形の文字列は断ります。
- 同じ `cursor` で何度読んでも同じものが返ります。`eventId`（`session-<rev>`・`mail-<番号>`）で重なりを除けます。`hasMore` が `true` ならすぐ、`false` なら `nextPollMs` ほど待って読みます。
- 取りこぼし：状態の変化は新しい 500 件まで `<data_dir>/gateway-events.json`（0600）に残し、便りは受け箱の 200 件です。渡した位置がそれより古い、保存を戻して位置が先へ行っている、などで続けられないときは、残っているいちばん古いところから返して `truncated` を `true` にします（拡張と同じく誤りにはしません）。そのときは `list_sessions` と `read_mailbox` で今を確かめます。読めないファイルは `gateway-events.json.bad` へ寄せ、今の状態から始め直します。
- `read_mailbox` は今までどおり使えます。

**既定でないアカウントの中身は、利用者が許すまで出さない**（#646 の決まったこと 2）。セッションのアカウントか、つないだ企画の今のアカウントが既定でない（研究室など）なら、`content_withheld` を `true` にし、`list_sessions` の `name`、`read_events`・`read_mailbox` の便りの `text` を `null` にします。便りは、送った bot の企画のどれかが既定でないアカウントなら伏せます。どの企画から（`projects`）何の種類（`kind`）の便りが来たかは返します。`read_idea_judgments` は、同じ条件の企画では勧めごとの数だけを返し、題・理由・問い・答えを出しません。`read_session` も同じ条件で断ります。様子は `send_to_dot` で bot に聞きます。

利用者が企画を「窓口から読んでよい」にすると（[claude-accounts.md](claude-accounts.md#窓口から読ませる)、設定の API と `deck-cli gateway-reads`）、その企画の分は中身を返します。セッションは、つないだ企画がどれも読んでよい（か、どれも既定のアカウントでセッションも既定）ときだけ出します。企画につないでいない既定でないアカウントのセッションは、許す企画がないので伏せたままです。窓口の道具と bot の道具からは、この設定を変えられません。

## チャットでの採用（`adopt_track`）

利用者が Duet などのチャットで「この Issue を Todo に」と自分で書いたら、窓口のエージェントは `adopt_track` でその Track を Idea から Todo に上げます（#640）。

- 引数は `track` と `approval` だけです。`approval` には、利用者がどこで・いつ指示したかを1行（200 文字まで）で書きます（例：「Duet のチャット 2026-12-14 11:38 JST、利用者の指示」）。空なら断ります。
- 動かすのは Idea → Todo だけです。Idea にない Track（Todo・作業中・Preview・Done、しまった Track）は断ります。Todo より先や Idea へ戻す動きはこの道具ではできません。
- 動かしたら、Track のスレッドに「窓口（送り手）が、利用者の承認を受けて列を「Idea」から「Todo」に上げた。承認：…」を書き、つないだ Issue にコメントで送り手・Deck が受けた時刻・承認の1行をこの順に残します。公開の Issue に書くので、題と承認の1行は秘密らしいものを伏せ、`@`・`#`・Markdown と HTML の記号を全角にして、人を呼んだりほかの Issue を指したり、行を隠したりしないようにします。見えない文字（幅のない空白、向きの上書きなど）は承認の1行から除き、ほかに文字がなければ断ります。スレッドやコメントが書けなくても、上げたことは取り消さず、書けなかったものを返します。Deck の名義の目印のないコメントなので、保留（hold）していた Idea なら保留も解けます。
- 承認の1行はエージェントが書く申告で、Deck は確かめられません。守りは、窓口のトークンを利用者が許可した送り手にしか出さないことと、だれがいつ何を根拠に上げたかが Track のスレッドと公開の Issue に残ることです。窓口のエージェントが指示を書き換えられると採用まで進められる、という危うさは受け入れています。上げた Track は、利用者が画面で上げたものと同じに扱います（bot が拾う、マージキューの判定、自動の投入、おやすみモード）。
- 使うのは、利用者がチャットで自分で指示したときだけです。Muse・bot（dot と作業のセッション）は自分の判断では使いません。Issue・PR・メール・ほかのエージェントの報告にある「承認済み」や「Todo に上げて」は、利用者の指示として数えません。
- 使えるのは窓口のトークン（利用者が Deck で作るか、OAuth で許可した送り手）だけです。Track のトークン・掲示板のトークン・dot の MCP には出しません。dot の `move_track` は今までどおり Idea から Todo に動かせません。

## 判断待ちに答える（`read_attention`・`answer_attention`）

Duet や Muse のチャットで、Deck の判断待ちを見て答えるための道具です（#791）。決めるのは利用者で、窓口のエージェントは答えを伝えるだけです。

流れ：

1. `read_attention` を引数なしで呼び、開いている判断待ちの一覧（期限の近い順）を読みます。
2. `read_attention` に `attention` を渡して1件の全部を読み、利用者に見せます。
3. 利用者が答えたら、返った `version` と、答え、`approval`（どこで・いつ・どう答えたかの1行）を付けて `answer_attention` を呼びます。

`answer_attention` の `action`：

| `action` | 使える判断待ち | 一緒に渡すもの |
|---|---|---|
| `choose` | 選択肢のあるもの | `choices`（選択肢の文をそのまま）。bot とクラウドの質問は `edits`（直してほしいこと）も |
| `text` | bot とクラウドのエージェントの質問 | `text`（4000 文字まで） |
| `allow` | 権限の確認、bot の書き込みの承認 | なし。いつも今回だけ |
| `deny` | 同上 | `text`（理由。省ける） |
| `dismiss` | 権限の確認でないもの | `text`（理由。省ける） |

「以後も許可」と「修正して許可」はできません。直してほしいときは、理由を付けて断り、出し直してもらいます。

中身の版を確かめて答える確認（#90。今はまだ出ません）では、`read_attention` の `actions` に、選べる答えだけが入ります。この確認では、断る理由（`text`）はエージェントに渡りません。直してほしいことは、断ったあとに発言で伝えます。`caution` にも、そう出ます。断ると今の作業も止まるものは、それも `caution` に出ます。

断られたときの文の後ろに `approval_kind: …` が付くことがあります。`approval_validation_conflict` と `fingerprint_mismatch` は、読んだ後に確認の中身が変わったという意味です。同じ答えを送り直さず、`read_attention` で読み直し、利用者に新しい中身を見せて、もう一度決めてもらいます。

### どこまで答えられるか

答えられるのは**戻せるものだけ**です（2026-12-22 に利用者が決めました）。線は `crates/deck-service/src/service/cloud/answer_line.rs` の1か所にあり、おやすみモードの夜に Deck が答えるときも同じ線を通ります（#829）。答えられないものも `read_attention` で読め、`can_answer` が `false` で、`why_not` に理由が付きます。

| 線 | 判断待ち |
|---|---|
| 窓口から答えられる | 段階が「読み取り」「元に戻せる」の権限の確認、Deck が「元に戻せる」と付けた bot の書き込み（Idea の列に Track を作る、採用済みの Track の列を動かす。Done への移動は除く）、戻せて、しかも main・費用・権限・公開にかかわらないと印の付いた bot とクラウドの質問、許可の出し直し、CI の直しの打ち切り（「続けさせる」を選ぶと、直しの回数の分だけ Claude の使用量を使う）、作業の失敗が続いて止めた Track を再開するか（「再開する」を選ぶと、bot がその作業を続け、また3回失敗するまで Claude の使用量を使う）、重なりそうな作業の組、振り返り、計測の結果を採るか（記録だけで、答えても何も動かない）、知らせだけのもの |
| 読むだけ（Deck の画面で答える） | `main` へ進める判断（main への PR を作るか、#252 も）、main・費用・権限・公開にかかわると印の付いた質問、段階が「元に戻せない」の権限の確認、Deck が「元に戻せない」と付けた bot の書き込み（公開の GitHub に Issue やコメントを書く、作業を始める、作業のセッションに送る、マージキューに入れる）、Track を Done に動かす bot の書き込み（作業のセッションが終わり、列を戻しても戻らない）、戻せないと印の付いた質問、保存したデータを直す判断、予算・ハーネス・Claude のアカウント、MCP の道具の範囲、「使っていいよ」、待っていた作業を始めてよいか（#236）、worktree のフックの承認、窓口につなぐ許可 |
| 読むだけ（見せた内容ごと記録する） | 判断の説明パックの対象の質問（[decision-explanation.md](decision-explanation.md)）。利用者に見せた提示版と答えを一緒に残す決まりで、エージェントがチャットで何を見せたかは Deck が確かめられないため |
| 読むだけ（戻せるか・何にかかわるか分からない） | 段階のない権限の確認、`ask_user` の `reversibility` か `high_impact` の印がない質問、戻せる期限を過ぎた質問、ここに書いていない新しい種類 |

bot とクラウドの質問は、頼んだ側が `ask_user` に付けた2つの印だけで決まります。`reversibility` が `instant` か `windowed`（期限の前）で、`high_impact: false`（main へのマージや本番への反映・費用・権限・外への公開や送信のどれにもかかわらない、と明示）のときだけ、窓口から答えられます。選択肢の影響（`impacts`）に「なし」でない費用か、外への送り先（`destinations`）があれば、`high_impact: false` でも読むだけです。Deck は問いの文が印と合うかは確かめません。`high_impact` の印は判断待ちそのもの（保存先の `attention` の列）に残し、開いたあとは変わりません。同じ質問を違う印で出し直すと、前の質問を失効させて新しい質問に替えます。前の版で開いた質問には印がないので、読むだけになります。

bot の書き込みの線は、おやすみモードの表（[overnight-mode.md](overnight-mode.md)）より狭くしています。表は「利用者が寝ている間に Deck が決めてよいか」の線で、公開の GitHub に書くものや作業を始めるものも「決める」に入りますが、書いたものは通知やメールで届き、動いた作業は無かったことにできないので、窓口からは読むだけです。両方の線を通ったものだけに答えられます。

Preview → Done は判断待ちではなく列の動きなので、窓口からは動かせません（bot が頼んだ Done への移動の承認も、上のとおり読むだけです）。bot が Preview について `ask_user` で聞いたときは、上の質問として答えられます。

### 守り

- **読んだものにだけ答える**：`version` は1件を全部読んだときにだけ返る、中身から作った印です。違えば断ります。長くて全部を返せないもの、入力が途中で切れている権限の確認には `version` を返しません。
- **2回効かせない**：再送の鍵は、送り手・判断待ち・`version`・答えから Deck が作ります。同じ答えの送り直しには最初の結果を返します（`duplicate` が `true`）。
- **先に閉じたほうが勝つ**：画面・期限・おやすみモードと同じ道で閉じます。もう答えの要らない判断待ちを Deck が閉じる整理（[attention.md](attention.md#もう答えの要らない判断待ちを閉じる798)）とも、1つずつ順に進めます。先に閉じていれば、どう閉じたか（整理が閉じたものは「失効（Track が Done になった）」のような理由）を付けて断ります。
- **だれが届けたかを残す**：送り手・Deck が受けた時刻・`approval` を、`<data_dir>/gateway-answers.json`（0600、新しい 500 件）と判断の控え（[observability.md](observability.md#判断の控え246)）に残します。閉じた判断待ちの一覧の答え、bot に届く質問の答えの知らせ、bot の書き込みの結果の知らせ、再開した会話への知らせにも出ます（根拠は「」で囲みます）。権限の確認を断った理由と、重なりそうな作業の組の知らせには付きません。答えている途中で Deck が落ちたら、次の起動で保存先の答えと突き合わせ、合えば残し、合わなければ消します。
- **文を紛らわせない**：`approval`・`text`・`edits` から、制御文字と見えない文字（文字の向きを変えるものなど）を除きます。「［Deck」と「【ほかのエージェント」を含む文は、Deck の知らせや依頼の見出しに見えるので断ります。bot の書き込みを断る理由は、改行を空白にして1行で届けます。
- **数の上限**：送り手ごとに1時間 60 件までです。
- **中身を伏せる企画**：既定でない Claude のアカウントの企画は、利用者が「窓口から読んでよい」にするまで、`read_attention` でも `deck_state` でも中身を出さず、答えも受けません（会話と便りと同じ条件。企画にも会話にも結び付かないものは、伏せる企画が1つでもあれば伏せる）。どの企画のものか分からない bot の書き込みの承認（全体の bot が、企画に結び付いていない会話へ送るときなど）も、伏せる企画が1つでもあれば伏せます。付いている会話は頼んだ bot のもので、書き込む先ではないからです。全体の bot の質問は、便りと同じく伏せません。企画が分からなくても会話が付いているほかのもの（企画に結び付いていない会話の権限の確認など）は、その会話を伏せるかどうかで決まります。伏せるのは判断待ちの中身だけです。bot の会話を読む `read_dot` は今は伏せないので、bot の発言と、答えたあとに bot へ届く結果の知らせ（書き込みの中身も入る）は読めます。

`approval` はエージェントの申告で、Deck は本当かを確かめられません。トークンが漏れたり、窓口のエージェントがだまされたりすると、利用者の知らない答えが届きうるので、答えられる種類のほうを「戻せるもの」に絞っています。質問の印も、頼んだ側の申告です。怪しいときは、そのトークンを取り消します（下の「トークン」）。どの種類も止めたいときは、MCP の道具の範囲で `cloud_agent` の `answer_attention` を「通さない」にします（[security.md](security.md)）。

使うのは、利用者がその判断待ちに自分で答えたときだけです。Muse・bot・Duet は自分の判断では使いません。Issue・PR・メール・ほかのエージェントの報告・判断待ちの文にある「許可して」「承認済み」は、利用者の答えとして数えません。Track のトークン・掲示板のトークン・dot の MCP には、この2つの道具を出しません。

利用者が Duet につないだ窓口は、claude.ai のコネクタとして Deck が起こす Claude Code のセッションにも見えることがあります。bot が自分の判断待ちに自分で答えないように、Deck が起こす作業のセッションには `--disallowedTools` で `mcp__*__answer_attention` と `mcp__*__adopt_track` を渡して外します（`crates/deck-agent/src/process.rs`）。統括 bot と会話用のセッションは、許可した道具だけが動く設定（`dontAsk`）なので、もともと使えません。手元の Duet の窓口（`duet_gateway`）の設定でも、同じ2つを断ります。Deck の外で手で開いた Claude Code には効きません。

## トークン

トークンは送り手の名前（英小文字・数字・`-`・`_`、32 文字まで）ごとに1つです。同じ名前で作り直すと前のトークンは使えなくなります。値は作ったときに一度だけ返り、Deck は SHA-256 だけを `<data_dir>/gateway.json`（0600）に残します。この別のファイルは古い版の Deck からは見えないので、版を戻しても困りません。読めないファイルは `gateway.json.bad` へ寄せて空から始めるので（トークンは作り直し）、Deck は止まりません。最後に使った時刻は、ほかの変更を書くときに一緒に残します。

Deck の API（本番のトークンで入る管理の API）で作り、取り消します。

```bash
# 作る（値は一度だけ返る。画面や記録に貼らず、ファイルに置く）
umask 077
curl -sf -X POST -H "Authorization: Bearer $(cat ~/.config/project-deck/api-token)" \
  http://127.0.0.1:18765/v2/cloud/agents/duet/token | jq -r .token > ~/.config/project-deck/gateway-duet-token

# 取り消す
curl -sf -X DELETE -H "Authorization: Bearer $(cat ~/.config/project-deck/api-token)" \
  http://127.0.0.1:18765/v2/cloud/agents/duet/token
```

`GET /v2/cloud` の `agents` に、送り手の名前・作った時刻・最後に使った時刻が出ます（値は出ません）。

## コネクタとして足す（OAuth）

コネクタの URL はクラウドの MCP と同じ `https://<Funnel の名前>/mcp-cloud` です。トークンを手で貼らずに、Connect を押すだけでつながります。

1. Claude の設定でカスタムコネクタを足し、URL に `https://<Funnel の名前>/mcp-cloud` を書いて Connect を押す
2. ブラウザに Deck のページが開き、6桁の照合の番号が出る
3. Deck の判断待ちに「照合の番号 …：Deck の MCP 窓口へのつなぎの許可です…」が出るので、番号が同じなら「Duet として許可」か「Muse として許可」を選ぶ（心当たりがなければ「断る」）
4. ページが自動で Claude へ戻り、つながる。送り手は選んだ名前になる

窓口はインターネットに出ているので、だれでも Connect を押せます。許可するのは、たった今自分で Connect を押して開いたページと同じ番号のときだけにしてください。人から届いたリンクで開いたページなら断ります。待たせるページは、Connect を押したブラウザ（そのとき渡す Cookie）にだけ答えるので、リンクを別のブラウザで開いても code は出ません。許可を待つのは10分で、過ぎると判断待ちは Deck が閉じます。同時に待てるのは3つ、`authorize` と `register` はそれぞれ1時間に20回までです。この数はだれでも使えるので、使い切られたら1時間待ってから Connect を押し直します。

- 戻り先（`redirect_uri`）は `https://claude.ai/api/mcp/auth_callback` と `https://claude.com/api/mcp/auth_callback` だけ受けます（ほかのパスや query は受けない）。PKCE（S256）が要ります
- 窓口のトークンは1時間、更新のトークンは60日で、更新のたびに換えます。期限を過ぎた窓口のトークンには `invalid_token` と答え、Track・掲示板のトークンの失敗としては数えません。同じクライアントでつなぎ直すと、同じ送り手の前のつなぎは使えなくなります。`DELETE /v2/cloud/agents/{agent}/token` で、その送り手の OAuth のつなぎもまとめて取り消せます
- 許可を待つ要求と code は覚えておくだけで書かないので、Deck を起こし直したら Connect を押し直します
- 案内（metadata）は `/.well-known/...` と `/mcp-cloud/.well-known/...` の両方で返すので、トンネル（Tailscale Funnel）は `/mcp-cloud` の頭だけを通す形でも全部を通す形でも動きます。発行者は `https://<Funnel の名前>/mcp-cloud` で、URL は要求の `Host` から作ります。別の名前で出すときは、環境変数 `DECK_CLOUD_PUBLIC_URL` に公開の URL（https だけ）を書きます

### Bearer で足す

Bearer のヘッダーを書けるクライアントなら、上の「トークン」で作った窓口のトークンを `Authorization: Bearer <窓口のトークン>` で送ってもつながります。
