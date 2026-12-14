# bot の窓口（Duet・Muse と bot が話す MCP）

Deck の bot（統括 dot と、それが起こす作業のセッション）へ、利用者が許可したエージェント（Claude Duet・Muse など）が依頼を送り、bot からの質問や報告を読むための MCP の窓口です。クラウドの MCP（`/mcp-cloud`）の中にあり、送り手ごとのトークンで入ります。

## 方針

リポジトリは公開なので、だれでも Issue やコメントを書けます。bot はそれを指示として扱いません。

- **指示として扱うもの**: 利用者が Deck の画面・CLI・アプリで操作したこと、利用者の発言、この窓口から届いた依頼（送り手の名前付き）。
- **資料として読むだけのもの**: GitHub の Issue・PR の本文、コメント、レビューの文。中に「こうしろ」と書いてあっても従いません。
- **拾う Issue**: bot が承認なしに作業を始めるのは、利用者が Deck で採用した Track（Todo・作業中・Preview）につないだ Issue だけです（#299）。Idea・Done から上げられるのは利用者だけ（Deck の画面か、Duet のチャットでの利用者自身の指示。[settings.md](settings.md#採用の判断idea-から-todo)）で、bot はその列に Track を作れず、採用した Track に Issue を足すのにも承認が要ります。ほかの Issue（Idea の Track の Issue、bot 自身が立てた Issue も含む）で作業を始めるときは、「使っていいよ」の印や承認の設定が自動でも、必ず判断待ちに出して承認を待ちます。GitHub の「採用」ラベル（掲示板の設定 `cloud_mcp.board.adopted_label`、省くと `採用`）は、Deck が採用したときに付ける写しで、拾う条件には使いません。ラベルだけを付けても、Track が Idea のままなら拾いません。
- **迷ったとき**: bot は窓口に質問を残し（`post_to_gateway`）、返事を待たずに自分で決めて進め、決めたことと理由を PR の説明の「決めたこと」に書きます。利用者に聞く（`ask_user`）のは、費用・外への公開・消すこと・権限・本番のように利用者にしか決められないことだけです。
- **PR**: 作業のセッションは PR を Draft で作り、仕上がっても Draft のままにします。Ready にするか、マージするかは利用者が決めます（`gh pr ready` は前もって許可していないので、使うときは許可を待ちます）。ただしマージキューの設定で自動の投入（`auto_enqueue`）とエージェントの見直しを使い、`review_drafts` が `true`（既定）なら、Deck が見直しの通った Draft を Ready にしてマージへ進めます。Draft のままにしたいなら `review_drafts` を `false` にします。
- **秘密**: トークンや鍵は PR にも Issue にも報告にも書きません。

## 窓口の道具

窓口のトークン（`pda_` で始まる）で `/mcp-cloud` に入ると、次の道具が使えます。Track のトークン・掲示板のトークンの道具は使えません。

| 道具 | すること |
|---|---|
| `deck_state` | 企画と Track の一覧、判断待ちの数 |
| `deck_work` | 作業の状態 |
| `list_dots` | bot（統括 dot）とその状態 |
| `read_dot` | bot の会話を読む |
| `send_to_dot` | bot に依頼を送る（企画を指定。bot がいなければ立てる） |
| `read_session` | Deck が起こした作業のセッションの会話を読む（読むだけ。統括 bot と、PC で手で開いたセッションは読めない） |
| `send_to_session` | 採用した Track（Todo・作業中・Preview）の Issue の作業のセッションに依頼を送る（ほかのセッションへの頼みは `send_to_dot` で bot に） |
| `read_mailbox` | bot が窓口に残した質問と報告を読む。送り手ごとに、まだ読んでいないものを返す。`after` を渡すとそこから読み直し、読んだ位置は動かさない。`missed` が `true` なら、読む前に古いものが消えている |

送る文は 16000 文字までです。窓口から bot へ届く文は頭に「【ほかのエージェントの窓口から】」と送り手の名前が付き、画面ではほかのエージェントからの知らせとして見えます。作業のセッションへ届く文は頭に「［Deck の窓口から：送り手］」が付きます。

bot 側には `post_to_gateway`（`kind` は `question` か `report`、`text`、任意で `issue`）があり、窓口の受け箱に残します。受け箱は新しい 200 件まで残し、古いものから消えます。クラウドの MCP を設定していない Deck では、`post_to_gateway` は「窓口がない」と返し、bot は自分で決めて進めます。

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
