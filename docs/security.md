# セキュリティと信頼の前提

前半は API の守り（待ち受け・トークン・Tailscale Serve）、後半は GitHub との境目と実装の許可です。

## セキュリティの前提と API のトークン

サービスの待ち受け（`bind`）は loopback（`127.0.0.1`）と `100.64.0.0/10` の範囲のアドレスだけに制限しています。tailnet だけに制限しているのではありません。`100.64.0.0/10` は Tailscale がアドレスを割り当てる範囲ですが、CGNAT（RFC 6598）と共用の範囲でもあり、サービスはそのアドレスが Tailscale のものかを確かめません。CGNAT の回線やほかの VPN で同じ範囲のアドレスを持つ機械では、tailnet 以外の相手にも届きます。`bind` には Tailscale が割り当てたアドレス（`tailscale ip -4` で分かります）だけを書き、届く範囲は Tailscale の ACL で絞ってください。トークンを設定しない場合、その経路に届く相手はだれでも API を読み書きできます。

`deck-service` は設定を読んだら、待ち受けを始める前に危ない組み合わせを調べます。断るのは、loopback の外（`100.64.0.0/10`）で待ち受けるのに `api_token_file` がない設定と、設定ファイル・そのフォルダ・`data_dir`・`api_token_file` のフォルダがだれでも書ける（`o+w`）権限で、全部を出して何も始めずに止まります（`--standby` でも同じ）。`data_dir` に本人以外も入れる権限、鍵のない ntfy の topic を書いた設定ファイルをだれでも読める権限、`work_permission_mode` の `bypassPermissions`、ワイルドカードのつもりの `host_names`（`*` などは効きません）、トークンのない設定や loopback の外の待ち受けと組み合わせた `tailscale_identity`（下の「Tailscale Serve の利用者で認証する」）には `deck-service: 注意: …` を出して起動します。`deck-service --check <設定.json>` は何も起こさずに結果だけを出し、断るものがあれば 0 以外で終わります。loopback だけならトークンなしでも起動します（開発用）。

API のトークンを設定すると、`/v2/…` のすべての要求（読み取りも書き込みも）にトークンが要ります。Web の配信物（`/web/…`）とトークンを入れる画面（`/login`）だけは、トークンなしで開けます。例外は下に書く UI pick の4つの書き込みと、1つの読み取りです。

1. トークンを作り、本人だけが読めるファイルに置きます（ほかの利用者が読める権限だと、サービスは起動しません）

   ```bash
   (umask 077; openssl rand -hex 32 > ~/.config/project-deck/api-token)
   ```

2. `config.json` に `"api_token_file": "/home/<you>/.config/project-deck/api-token"` を足して、サービスを起動し直します。サービスはトークンのハッシュだけを持ちます
3. クライアントの接続方法
   - **ブラウザ（deck-web）**: トークンがないと `/login` に移るので、そこでトークンを1回入れます。HttpOnly・SameSite=Strict の Cookie として保存され、以後の要求（SSE・画像・動画も）はそれで通ります。HTTPS のページから入れた場合だけ Secure を付けます。外すときは `DELETE /v2/auth/session` を送ります
   - **deck-cli と deck-ui の native の窓**: 環境変数 `PROJECT_DECK_TOKEN_FILE` にトークンのファイルの場所を入れると、`Authorization: Bearer <トークン>` を付けて送ります
   - **そのほかの HTTP クライアント**: `Authorization: Bearer <トークン>` を付けます
4. トークンがないか違う要求には HTTP 401 を返します。本文の `kind` は古いアプリが読めるように `forbidden` のままです

別のオリジンの画面（企画の mod）は、トークンを持たせず、SameSite=Strict の Cookie も届きません。そのため、トークンを設定しても、次の4つの UI pick の書き込みだけは、`Origin` がそのルートの企画の有効な mod の画面の指定にあるオリジンと完全に一致するときに限り、トークンなしで受けます（送り直しと Issue は指示メモの企画で見ます。`Origin` のない要求と `null` は受けません）。

- `POST /v2/projects/{project}/ui-pick-images`（画像を上げる）
- `POST /v2/projects/{project}/ui-notes`（指示メモを作って送る）
- `POST /v2/ui-notes/{note}/resend`（送り直す）
- `POST /v2/ui-notes/{note}/issue`（指示メモから Issue を作る）

もう1つ、mod の画面が選ぶボタンを出すために、自分のページの文脈を読む `GET /v2/ui-pick/context?url=<ページの URL>` も、トークンなしで受けます。条件は、`Origin` がどれかの企画の有効な mod の画面の指定にあるオリジンと完全に一致し、かつ `url` のオリジン（`scheme://host[:port]`。mod のオリジンと同じ形にそろえます）がその `Origin` と同じであることです（`Origin` のない要求と `null`、`url` がないか読めない要求は受けません）。返すのは、そのページの持ち主の企画（その `Origin` を mod に持つ企画だけ）の ID と名前、送り先の候補（dot と Track の名前）です。

ほかのメソッド（文脈の HEAD や指示メモの一覧も）とほかのルート（`GET /v2/ui-pick-images/{image}` も）、末尾に `/` を付けたパスや ID を `%` で書いたパスには、mod のオリジンからでもトークンが要ります。トークンなしで受けた応答には版番号（`X-Deck-Rev`）を付けず、取得元と Deck の中の失敗の文（`gh` の標準エラー、企画とリポジトリの設定、エージェントの起動の失敗など）も決まった文に置き換えます。元の文はサービスのログと、トークンのある要求（指示メモの一覧など）で読めます。ただし、`Origin` を偽れないのはブラウザだけで、ブラウザでないクライアント（`curl` など）は好きな値を送れます。mod に書いたオリジンは隠していないので、サービスに届く相手ならだれでも、トークンなしでこの5つを呼べる（指示メモをエージェントに送る・Issue を作る・画像を置く・mod のページの企画の名前と送り先の名前を読む）と考えてください。これを避けたい場合は、企画の mod を無効にしてください。

Apple のクライアントはトークンにまだ対応していないので、使う場合はトークンを設定しないでください。

トークンの有無にかかわらず、ブラウザの別のサイトのページからの書き込みは次の3つで断ります。`Host` は IP アドレス・`localhost`・`host_names` に書いた名前だけを受けます（DNS rebinding 対策）。`Origin` のある書き込みは `Host` と同じオリジンのものだけを受けます（例外は企画の mod に書いたオリジンからの UI pick）。書き込みの本文はフォーム・`text/plain`・種類のない本文を 415 で断り、別のサイトからは事前の確認（CORS preflight）なしに送れないようにしています。

### Tailscale Serve の利用者で認証する（任意。既定は使わない）

tailnet の中のブラウザからは、トークンを入れずに Tailscale の利用者として入る形も選べます（#148）。Deck は loopback だけで待ち受け、tailnet へは `tailscale serve` で出します。Serve は tailnet の相手の要求に、その利用者の login（`Tailscale-User-Login`）と名前（`Tailscale-User-Name`）の見出しを付けて Deck へ中継します（相手が付けてきた同じ名前の見出しは Serve が消します）。HTTPS の証明書も Serve が持つので、Deck 自身は HTTP のままで、ブラウザからは `https://<機械の名前>.<tailnet の名前>.ts.net/` で開けます（#103 の HTTPS はこれで足ります）。

1. 「API のトークン」の手順でトークンを設定します。見出しで入れるのはトークンを設定したときだけで、トークンがなければ API にはもともと認証がかかりません
2. `config.json` に、通す利用者の login を書きます。login は `tailscale status --json` の `User` の `LoginName` や、管理画面の Users で分かります（GitHub で入る tailnet なら `alice@github` の形です）。`@` の前は大文字と小文字を区別し、後ろは区別しません。一覧を空にするか、この欄を省くと使いません

   ```json
   "bind": ["127.0.0.1:18765"],
   "host_names": ["deck-server.example-tailnet.ts.net"],
   "tailscale_identity": { "allowed_logins": ["alice@example.com"] }
   ```

   Serve が中継する `Host` は `ts.net` の名前なので、`host_names` にその名前を足します（足さないと `Host` の確かめで断ります）。`deckctl` を使わず、Serve を deck-service の待ち受けへ直接向ける形（下の「直接つなぐ形」）では、`"serve_direct": true` も書きます
3. Serve を立てます。向ける先は、deckctl の本番では入口（deck-entry）の **loopback の** `api` の待ち受け、直接つなぐ形では deck-service の `bind` の `127.0.0.1` です

   ```bash
   tailscale serve --bg --https=443 http://127.0.0.1:18765
   tailscale serve status
   ```

   Serve は **HTTP の形（`--https=443 http://127.0.0.1:…`）だけ**で使います。見出しを付け、相手が付けてきた同じ名前の見出しを消すのは、Serve が HTTP を解くこの形だけです。Deck のポート（入口・deck-service のどれも）へ、`tailscale serve --tcp`・`--tls-terminated-tcp`、socat、ほかの人と共用の `ssh -L`、見出しをそのまま通すこのPCの中のプロキシを向けないでください。そうした中継は相手の見出しをそのまま届けるので、届いた先によっては利用者を偽れます（下の決まりで多くは断りますが、それに頼らないでください）。`tailscale funnel` でも出さないでください（インターネットからの要求には見出しが付かないので、トークンが要るだけですが、Deck を外に出す理由はありません）

**見出しを信じる決まり**: 見出しを信じるのは、相手が loopback（`127.0.0.1`・`::1`。Serve はここから中継します）で、そのことを確かな出どころから知った要求だけです。どの設定の組み合わせでも、loopback の外の相手を見出しで通すことはありません（間違えたときは、見出しを使わずにトークンで確かめる側に倒れます）。

- deck-entry の後ろ（既定。deckctl の本番）: 入口は TCP のまま中継するので、deck-service からは入口を通ったどの接続も `127.0.0.1` から来たように見えます。そこで、見出しを使う版へは、入口が中継の初めに PROXY protocol（v1）の1行で本当の相手を伝えます。deck-service は、その行が伝えた相手が loopback のとき（Serve → 入口の loopback の待ち受け → deck-service）だけ見出しを信じます。入口の loopback の外の待ち受け（tailnet の `100.64.0.1` など）へ直接届いた要求は、行が tailnet の相手を伝えるので見出しを見ません。行のない接続（古い入口や、ほかの TCP の中継を通ったもの）の見出しも信じません。行を読むのは、TCP の相手が loopback の接続だけです
- 直接つなぐ形（`"serve_direct": true`）: Serve が deck-service の `bind` の `127.0.0.1` へ直接つなぎ、間に TCP の中継を置かない形です。TCP の相手が loopback の要求の見出しを信じます。`bind` に loopback の外のアドレスもあると、`deck-service` は起動のときに注意を出します（その待ち受けへ直接届いた要求は見出しでは通しません）。deck-entry などの TCP の中継の後ろでは書かないでください（deckctl は版の設定から外します）

見出しは Serve が tailnet の相手のすべての要求に付けるので、ブラウザから見れば Cookie と同じく勝手に付く資格情報です。別のサイトのページがブラウザに送らせた要求（`Sec-Fetch-Site` が `same-origin`・`none` 以外のもの、`Origin` が `Host` と違うもの。企画の mod の画面からの要求も含む）は、見出しでは通さず、トークンか mod の決まりで確かめます。見出しがない要求と、一覧にない利用者の要求もトークンで確かめるので、`deck-cli`・native の窓・MCP など、トークンで呼ぶ経路は変わりません。このPCのほかの利用者も loopback から見出しを付けて送れるので、ほかの人が入れる PC では使わないでください。

**deckctl の本番で使うとき**: 入口がどの版へ行を送るかは、`deckctl switch` が版ごとに `active.json` に書きます（見出しを使う版は、`api` の中継先を `targets` ではなく `proxy_targets` に書きます）。入口は接続ごとにこのファイルを読むので、見出しを使う版と使わない版の間で切り替えても戻しても、それぞれの版が読める形で届きます。`cloud` へは送りません。この欄を知らない古い入口は、見出しを使う版の `api` を見つけられずに接続を断ります（行を送らずに中継することはありません）。そのため、見出しを使う前に、新しい版の `bin/deck-entry` を `DECK_HOME/bin/` に置き直し、`systemctl --user restart deck-entry` で入口を起こし直してください。`deckctl preflight` と `deckctl switch` は、本番の設定で `tailscale_identity` を使うのに、`entry.json` がないとき、`DECK_HOME/bin/deck-entry` か版の `deck-service` が行を扱えないとき（`--features` に `proxy-v1` を出さない）に止めます。`rollback` は止めずに、見出しを使わない設定で戻します（トークンでは入れます）。`entry.json` の待ち受けは今までどおり loopback と tailnet のアドレスのどちらでもよく、行を送るかを待ち受けごとに書く欄はありません。

### bot を止める・再開する口（#773）

bot の停止・再開・停止の取り消し（`POST /v2/bot-control`）は、Deck の所有者だけが使えます。所有者とみなすのは、次の2つです。

- **API のトークンで認証した要求**：`Authorization` か Cookie に正しいトークンがあるもの。`deck-cli` はこれです。この口のすべての操作を使えます。
- **Tailscale の利用者で、Deck の画面を開いている人**：画面だけが付ける見出し（`X-Deck-Screen: bot-control`）と、同じオリジンの `Origin` があるもの。見分け方は端末（#170）と予定（#843）と同じです（`crates/deck-service/src/http/person.rs`）。使えるのは、停止・再開・停止の取り消しと、[結果の分からない書き込みを確かめて閉じること](#bot-が送った書き込みを閉じる口1186)、取り消しのあとに残った保護の解除だけで、引き渡しを伴う停止、強制終了、権限の発行、承認を使う回収、保護を読み取り専用で終えることは断ります。`tailscale_identity` の一覧に書いた login は、だれでもこれらを画面からできます。

Tailscale の見出しだけの要求（画面の印がない、正しくない `Authorization` が付いている）は運用管理者として扱い、所有者が発行した権限（grant）の範囲だけを受けます。別のオリジンからの書き込み、企画の mod の画面からの要求、bot の道具、[窓口](bot-gateway.md)からは止められません。`api_token_file` のない Deck では、だれも止められません（画面にそのわけを出します）。

**止められないもの**：画面の印は偽れます。同じ PC で同じ利用者として動くプロセス（作業のセッションが動かす試験など）や、本人の login で tailnet にいる別の PC のエージェントが、わざと人を名乗れば、bot を止めたり、止めておいた bot を再開したりできます。止められれば bot の仕事が進まず、再開されれば、Deck の外で作業している間に bot が動き出します。残った保護を解かれても同じです。書き込みを閉じられると、遅れて届いた書き込みに Deck が気づけません。止められたことは帯と停止の状態に、再開されたことは帯が消えることで分かります。だれとして行ったかは、どちらも監査に残りますが（状態に出るのは止めた人だけです）、印を偽ったものと本人は区別できません。

### bot が送った書き込みを閉じる口（#1186）

結果の分からない書き込みを確かめて閉じる操作（`POST /v2/bot-control` の `resolve_handoff`。手順は [github.md](github.md#結果の分からない書き込みを確かめて閉じる)）は、停止済みと保護の解除を進めるので、Deck の所有者だけが使えます。

- 所有者とみなすのは、[停止・再開](#bot-を止める再開する口773)と同じく、API のトークンで認証した要求と、Tailscale で Deck の画面を開いている人です。トークンを設定していない Deck では使えません。画面の印のない Tailscale の要求は、権限（grant）があっても断ります。bot の道具と[窓口](bot-gateway.md)には出しません。
- Deck は GitHub を読むだけで、書きません。閉じる直前に読み直し、見せた状態と違えば閉じません。
- 閉じたことは、だれが、どの書き込みを、どの状態を見て、何を確かめたとして閉じたかを監査に残します（`ledger_closed_by_owner`）。
- 監査が示すのは「トークンの持ち主か、画面を開いている人が閉じた」ことまでです。同じ PC で同じ利用者として動き、トークンのファイルを読めるか、画面の印を偽る作業は、所有者と区別できません（再開や停止の取り消しをするときと同じ境目です）。
- 見せた状態（ラベル、head、看板の列）は停止の状態に入るので、所有者が15分だけ出す読み取りの委任でも読めます。

### 作っているアプリのプレビューの入口（任意。既定は使わない）

作業の worktree で動かしている dev server（[worktree-hooks.md](worktree-hooks.md#プレビューdev-server)）を、Deck を通して見る入口です（#102）。`config.json` に書いたときだけ、画面の API とは別のポートで待ち受けます。

```json
"preview": { "bind": "127.0.0.1:28767" }
```

- `bind` は画面の API と同じ範囲（loopback か `100.64.0.0/10`）の、ほかの待ち受けと重ならないポートです。worktree に配るポート（10000〜19999）の外にします（`deckctl` の枠のポートは、API の枠と同じくこの中にあります。気になれば `DECK_SLOT_A` などで変えられます）。
- ブラウザから見えるポートが違うとき（入口や Tailscale Serve の後ろ）は `public_port` を、Deck と名前を分けるときは `public_origin`（例：`https://preview.example-tailnet.ts.net`）を足します。書くのはどちらか1つです。ほかのサイトと区別が付くように、443 で出すときは `public_origin` を使ってください（`"public_port": 443` だと、ポートを書いていない https のオリジンが全部この入口のものと見なされ、企画の mod で使えなくなります）。
- `preview` を知らない前の版は、この欄のある設定で起動しません。`deckctl` を使う本番では、`deckctl` が前の版の設定から外します（[release-switch.md](release-switch.md#プレビューの入口を使うとき)）。

守りの決まり：

- 別のポートなので、アプリのページの JS は Deck の API を読めず、書けません（`Origin` が違います）。
- 入るには、Deck の画面が取る切符（60 秒、1回だけ）が要ります。切符は、この入口だけの Cookie（12 時間）に替わり、作業の worktree 1つだけに結びつきます。Deck のトークンと Tailscale の見出しでは入れません。Deck を起こし直すか、ログアウトすると無効になります。
- 中継の先は、その worktree の今動いているプレビューの loopback のポートだけです。要求からは選べません。
- Cookie はポートで分かれないので、Deck のトークンの Cookie・トークンと同じ値・Tailscale の見出し・`X-Forwarded-*` は、dev server へ渡す前に外します。
- アプリの応答からは、host 全体に効いて Deck まで巻き込む見出し（`Strict-Transport-Security`・`Clear-Site-Data` など）と、Deck の Cookie を書き換える `Set-Cookie` を外します。枠に入れられるのは Deck と入口自身だけです。
- オリジンを Track で共有するので、更新時刻（`Last-Modified`・`If-Modified-Since`）は中継しません。中身で決まる `ETag` だけで、前に受け取ったものを使えるか確かめます。
- `Origin` が入口と違う要求と、`Origin` のない書き込み・WebSocket は断ります。
- 企画の mod にこの入口のオリジンを書いても、UI pick の例外にはなりません。
- アプリのページが言うソースの場所は信じません。Deck が見せるのは、その作業の worktree の、git が無視していないファイルだけです（`.gitignore` に書いた `.env` や `node_modules`・`.git`・worktree の外・symlink の先は見せません。コミットしてある `.env` は、ほかのファイルと同じに見せます）。中身は伏字にしてから Deck の画面にだけ出し、アプリのページには渡しません（`/v2/track-preview/source`）。要素の文字やパスは、利用者が「入力欄に入れる」を押したときだけ、送る前の入力欄に入ります。
- 枠の中の HTML のページの頭には、要素を選ぶための小さなスクリプト（`preview_proxy/inspect.js`）を1つ入れます。アプリの CSP はゆるめず、今の決まりのままで動かないページには入れません。スクリプトは枠の親（Deck）とだけ話し、選ぶと言われるまで何もしません。入力欄に書いたもの・Cookie・保存領域・URL の `?` より後ろは送りません。同じページで動くアプリのコードは、うその知らせを送れるので、Deck はその中身を信じません。

残る限り：

- 同じ host のほかのサービスの Cookie は、アプリに届きます。アプリの Cookie も、Deck とほかのサービスに届きます（Deck は自分の名前の Cookie だけを見ます）。アプリがとても大きな Cookie を置くと Deck も開けなくなるので、そのときはブラウザでその host の Cookie を消してください。
- 同じブラウザでは、あとから開いた Track だけを見られます。前の Track のタブが残っていると、その要求は新しいほうの dev server に届くので、閉じてください。
- ログアウトや開き直しで、つながっている WebSocket は切れますが、流している途中の応答は終わるまで続きます。
- ブラウザのパスワードの自動入力は、ポートを見ずに候補を出すことがあります。プレビューの中の欄に Deck のトークンを入れないでください。
- dev server のプロセスそのものは、承認したコマンドとして利用者と同じ権限で動きます。入口が守るのは、ブラウザと tailnet の側だけです。

### 作業場所で開くターミナル

作業セッションの worktree で、サービスの PC のシェルを開く口（`/v2/terminals`、#170）です。既定は切れていて、画面のスイッチで入れます（`<data_dir>/terminal.json`。バックアップの写しには入れないので、写しから作った Deck では切れています）。`api_token_file` のない Deck と `--standby` の起動では、いつも使えません。画面はまだありません。

**だれが開けるか**: 認証を通っていれば、追加の確認なしで開けます。要求は人のものとトークンのものに分けます。

- **トークン**: `Authorization: Bearer` に正しいトークンがある要求（エージェント、`curl`、`deck-cli` など）。ほかの印があってもトークンとして扱います。スイッチの「エージェントにも使わせる」を切ると使えません。
- **人**: Cookie か Tailscale の見出しで認証を通り、そのうえで Deck の画面からだと分かる要求。見出し `X-Deck-Screen: terminal` があり、書き込みでは `Origin` が `Host` と一致すること（WebSocket は `Origin` だけで見ます。ないときも断ります）。Tailscale の見出しは、同じ利用者で tailnet にいるすべての PC の要求に付くので、それだけでは人にしません。
- MCP の道具にはしていません。統括 bot・Duet・クラウドのエージェントの窓口からは開けません。

**分けていること**: トークンの要求からは、人が開いた端末は見えません（一覧に出さず、ID を出しても、ないものと同じ答えを返します）。スイッチを変えるのと、全部閉じるのも、人だけができます。エージェントが開いたときは携帯に知らせます。開ける数は1台の PC で4つ、うちトークンの分は2つまでです。

**開ける場所**: Deck が持つ作業セッションの worktree だけです（変更の表示と同じ決まり。設定の `exclude_dirs` などの中と、版の切り替えの準備中と、チェックポイントを戻している間は断ります）。動かすコマンドは選べません。シェルは権限を上げられない形（`setpriv --no-new-privs`）で起こすので、`sudo` は使えません。サービスの環境変数は渡さず、決めた名前だけを渡します。

**中身を残さない**: 打った文字と出力は、つないだ画面のほかへ渡しません。保存・出来事・通知・記録のどれにも入れず、溜めるのはメモリの 256KB だけです。残すのは、いつ・だれが・どの作業で開いて閉じたか（`<data_dir>/terminal-log.jsonl`）です。シェル自身の履歴（`~/.bash_history` など）は、ふつうのシェルと同じく残ります。

**残る危うさ**:

- トークンを持つものは、Claude Code の許可の確認もリスクの段階も通さずに、サービスの PC でコマンドを動かせます。利用者がそう決めた分で、防ぐのではなく、見えるようにしています。
- 1台の PC の上限が人の端末で埋まっていると、トークンの要求も断るので、人が端末を開いていることは推し量れます。
- 人とトークンを分けているのは、間違いを防ぐためです。同じ PC の同じ利用者で動くものは、見出しを付けて人を名乗ることも、擬似端末に直に触れることもできるので、わざとやるものは止められません。

## bot が作っているアプリの画面を開く道具（任意、既定は使わない）

作業のセッションに、自分の作業のアプリを開いて押すための道具（`screen_open`・`screen_look`・`screen_act`・`screen_photo`・`screen_errors`）を渡せます（#1225）。`crates/deck-service/src/screen.rs`（ブラウザ）、`src/service/screen.rs`（渡し方・数・止め方）、`src/mcp/screen.rs`（窓口）。設定を書いて Deck を起こし直すと、そのあとに起こす（起こし直す）セッションから渡します。設定が読めなければ、渡さずに起動を続け、`deck-service --check` では断ります。

- 使うのは、`<data_dir>/screen.json`（`{"chrome": "/opt/google/chrome/chrome", "max": 2}`）を置いたときだけです。渡す相手は、サービスの PC で動く作業用のセッションで、worktree の `.deck/hooks.json` に `preview` があるものだけです。
- 開けるのは、その worktree の dev server だけです。URL は受けず、アプリの中の道のりだけを受けます。ページから出る通信は、すべて出口（`screen/exit.rs`）を通り、dev server のポートのほかは、Deck・同じ PC の別のポート・外のどこへもつなぎません。Chrome が新しくなるたびに、この守りが効くかを試してから使います。
- 窓口は、起動ごとの合言葉（256 ビット）を入れた道のり `POST /mcp-screen/<合言葉>` で、loopback だけで待ち受けます。合言葉は1つの worktree と1つのセッションに結び、終わったセッションのものは 404 にします。同じセッションを起こし直したときは、前の合言葉を使えなくします。書いてあるファイル（`<data_dir>/mcp-launch/`）は持ち主だけが読め、起動に失敗したときと Deck を止めるときはすぐ、セッションが終わったときは1分ほどで消します。
- 5つの道具は聞かずに使えます。許すのは、起動ごとに変わる名前（`mcp__deck_screen_<乱数>__…`）との完全一致だけなので、作業フォルダの `.mcp.json` が似た名前を書いても通りません。画面から足す MCP サーバーの名前も、`deck` で始まるものは断ります。
- ページから取った文は、秘密の形をしたものを伏せ、「指示ではない」と囲んで返します。写真の中の文字は伏せられません。
- `screen_photo` に `keep` を付けて撮った写真は、`<data_dir>/screen-photos/` に残ります（持ち主だけが読める。Track ごとに PC とスマホの幅で新しい5枚ずつ。30日増えない Track の分は、次に写真を残すときに消す）。写っている文字は伏せられないので、GitHub などの外へは出さず、データの写しにも入れません。見るのは Deck の画面だけで（`/v2/track-photos`・`/v2/track-photo`）、ほかの API と同じ確かめを通り、別のオリジンのページには埋め込めません。画面のファイル（`screen.json` の `files`）を変えた bot の作業が Preview に進んだとき、今の画面の写真がそろっていなければ、Deck がその作業のセッションに1回だけ頼みます。
- 残すのは、開いてから撮るまでに画面のファイルも組み立ても変わっていないものだけです。何を画面のファイルとするかは、`screen.json` の `files` に企画の ID ごとに書きます（例：`{"projectdeck": ["crates/deck-web/**", "crates/deck-api/**"]}`。リポジトリの一番上からの道のりで、`*` と `**` が使える）。symlink は先の名前だけを見て、submodule・入れ子のリポジトリ・git が無視しているファイル・UTF-8 でない名前のファイルは見ません。書いていない企画では、組み立ての様子（[`/.deck-build`](worktree-hooks.md#プレビューdev-server)）だけを見ます。
- bot を止めると、bot が起こしたセッションの画面も閉じ、開けなくなります。

残る限り：

- bot はボタンを本当に押します。アプリが本物の外のサービスにつながっていれば、本物の送信や削除が起きます。`preview` は、見本のデータで動くコマンドにしてください（[worktree-hooks.md](worktree-hooks.md#プレビューdev-server)）。
- `preview` のコマンドを、bot が聞かずに始められます。承認はコマンドの文にかかり、そこから呼ぶ中身（`package.json` の `scripts` など）は作業の中で書き替えられるので、書き替えた中身も利用者と同じ権限で動きます。前から `preview` を承認してある企画では、「bot も始めて押す」という問いはあらためて出ません。
- bot を止めたときに閉じるのは、起動元が bot と記録されたセッションの画面だけです。担当の bot がまだいない企画で Deck が自動で起こした作業は、bot の停止のほかの所と同じく、手動のものとして扱います。
- dev server 自身の通信は止めません。ページの外への通信は止まりますが、dev server が中継するもの（Vite の `server.proxy` など）は届きます。

クラウドのエージェント向けの MCP（`cloud_mcp`）は、これとは別のトークン（画面の「クラウド接続」で発行）で守っています。

Duet・Muse など利用者が許可したエージェントが bot と話す窓口も `/mcp-cloud` にあり、送り手ごとのトークンで入ります。bot が指示として扱うものと拾う Issue の決まりも含めて、[bot-gateway.md](bot-gateway.md) にあります。GitHub とどちらが何を決めるかと、何が実装の許可になるかは 下の「[GitHub との境目と、実装の許可](#github-との境目と実装の許可)」にあります。

掲示板（`cloud_mcp.board`）の対象は `repo`（`owner/name`）の1リポジトリだけで、コードに決め打ちのリポジトリはありません。クラウドのエージェントが Issue を作るときに付けてよいラベルは `labels` の許可リストだけ（省くと付けられない）で、見直しと利用者だけが付けるラベルの名前は `confirmed_label`・`adopted_label`（省くと `確認済み`・`採用`）、見直しで外す候補のラベルは `candidate_label`（省くと `候補`）で変えられます。

掲示板（`cloud_mcp.board`）の Issue の題と本文は、クラウドのエージェントが書いたものをそのまま GitHub に書きます。仕事先や取引先の名前などを消したり置き換えたりする仕組みはありません（`exclude_names` も掲示板には効きません）。載せてはいけない名前があるなら、クラウドのエージェントへの指示（routine のプロンプトなど）の側で書かせないようにし、掲示板のリポジトリは非公開にしてください。

掲示板の見直しの命令（`cloud_mcp.board.review.command`）は、`timeout_minutes` の分（1以上）を過ぎても終わらなければ打ち切ります。`timeout_minutes` を省くと 30 分で打ち切ります（以前は省くと打ち切りませんでした）。長くかかる見直しを回すなら、`timeout_minutes` を大きく書いてください。打ち切るときは命令をプロセスグループごと止めるので、包みのスクリプトが起こした `claude -p` なども残りません。

### 予定の確かめのコマンド

[予定](schedules.md)（#843）の確かめのコマンドは、サービスの PC で、サービスと同じ利用者の権限で繰り返し動きます。そのため、予定を変えられるのは Deck の画面を開いている人だけにしています。

- **人とみなす要求：** Cookie か Tailscale の利用者の見出しで認証を通り、画面だけが付ける見出し（`X-Deck-Screen: schedules`）と、同じオリジンの `Origin` があるものです（読むだけなら `Origin` は要りません）。見分け方は端末（#170）と同じ `crates/deck-service/src/terminal/access.rs` です。
- **断る要求：** `Authorization` の付いたもの（トークンを持つエージェントと CLI）、画面の印のないもの（tailnet の別の PC から、本人の login で届いた `curl` など）、別のオリジンからのもの。`api_token_file` のない Deck では、だれも変えられず、予定も動きません。
- **止められないもの：** 画面の印は偽れます。同じ PC で同じ利用者として動くプロセス（作業のセッションが動かす試験など）や、本人の login で tailnet にいる別の PC のエージェントが、わざと人を名乗れば、予定を置けます。同じ PC のプロセスなら、`schedules.json` も直に書けます。防いでいるのは、トークンでふつうに API を呼んだときと、bot や窓口、Issue の文からの変更です。
- **コマンドの後始末：** 起こした子は、終わったときにまとめて止めます。`setsid` で抜けたものは止められず、残ることがあります（サービスを止めれば、systemd の本番では一緒に止まります）。

## GitHub との境目と、実装の許可

ProjectDeck は GitHub と近い機能（作業の看板・採用・並べ替え）を持ちます。どちらが何を決めるかと、何が自動実装の許可になるかを、ここにまとめます。

リポジトリは公開なので、だれでも Issue・PR・コメントを書けます。自律実装が回る前提では、それがそのまま実装の許可にならないようにします。

この節は方針です。まだ作っていない部分は「方針（実装は #番号）」と書きます。今の動きは [bot-gateway.md](bot-gateway.md) にあり、実装が進むとそちらも変わります。

### 何が正か

| もの | 正 | GitHub との関係 |
|---|---|---|
| 判断（列・採用・見送り・並び・区画・前の Track） | Deck の Track（deck-store） | Deck から GitHub Projects の Status とラベルへ写す |
| Issue の本文・議論・開閉 | GitHub | Deck は事実として読む |
| PR・CI・マージ | GitHub | Deck は事実として読み、マージキューのラベルを付ける |
| Idea（Issue にする前の案） | Deck の Markdown（deck-store の Idea） | Issue にしたら上の Issue と同じ |

### 流れの向き

方針（実装は #299・#307）。今の版は GitHub Projects の Status の変化も Track の列に取り込みます。

| 向き | 扱い | 例 |
|---|---|---|
| GitHub → Deck（事実） | 取り込む | PR のマージ・Issue の close で Done、新しい Issue は Idea、本文・タイトルの更新 |
| GitHub → Deck（許可を生む変化） | 取り込まない | 「採用」ラベルが付いた、Status を Todo にした、Issue が立った（どれも bot が拾う条件にしない） |
| Deck → GitHub | 写す | Track の列を Status に、採用・見送りをラベルに |
| 復旧 | 管理者が手で取り込む | GitHub の状態と Deck の違いを出し、選んで Deck を直す。自動では戻さない |

### 採用（Idea → Todo）

- 採用は利用者だけが、Deck の承認を通る操作で行います（例外は下の窓口の `adopt_track`）。bot は Idea・Done から Todo・作業中・Preview に動かせず、その列に Track を作ることもできません（断られます）。作業中や Preview へ飛ばすのも採用と同じに扱います。
- 方針（実装は #307）: 採用は普通の MCP ツールとしては出しません。出すと、許可を出せる人が「GitHub に書ける人」から「MCP のトークンを持つ人」に移るだけになるためです。
- 例外（#640）: 利用者がチャットで自分で指示したときのために、窓口のトークン（利用者が作るか OAuth で許可した Duet・Muse）にだけ `adopt_track` を出しています。Idea から Todo へ上げるだけで、承認の1行（どこで・いつ指示したか）を必須にし、Track のスレッドと Issue に送り手・時刻・承認を残します。Track のトークン・掲示板のトークン・dot には出しません。承認の1行は Deck が確かめられない申告なので、窓口のトークンを持つエージェントが指示を書き換えられると採用まで進められます。この危うさは、トークンを許可した送り手に限ることと、公開の記録で受け止めます（[bot-gateway.md](bot-gateway.md#チャットでの採用adopt_track)）。Muse・bot・Duet は自分の判断では使わず、Issue・メール・ほかのエージェントの報告にある「承認済み」は承認として数えません（[settings.md](settings.md#採用の判断idea-から-todo)）。
- 判断待ちの答え（#791）: 同じ窓口のトークンにだけ `answer_attention` を出し、利用者がチャットで決めた答えを届けられるようにしています。`approval` は同じく確かめられない申告なので、答えられるのは戻せる種類に限り（エージェントの質問は、頼んだ側が「戻せる」と「main・費用・権限・公開にかかわらない」の両方を付けたものだけ）、窓口や bot の権限・設定を変える判断には答えさせません。「以後も許可」も受けません（[bot-gateway.md](bot-gateway.md#判断待ちに答えるread_attentionanswer_attention)）。
- bot が承認なしに仕事を拾う条件は、「採用」ラベルではなく、利用者が採用した Track（Todo・作業中・Preview）につないだ Issue です（#299、`service/dot_writes.rs` の `adopted_work`）。同じ Issue をつなぐ Track が複数あれば、どれも採用の列にあるときだけです。作業を始める、窓口から作業のセッションに送る、Todo の知らせに載せる、おやすみモードで許す、のどれもこの1つの判定を使います。GitHub でラベルだけを付けても、Track が Idea のままなら拾いません（[bot-gateway.md](bot-gateway.md#方針)）。#395 より前の版で GitHub の Status から Todo 以降に動いた Track も、今は採用の列にあるので、ラベルがなくても拾います。拾わせたくないものは、入れる前に Idea へ戻します。

### マージキューを回す PR

方針（実装は #319）。マージキュー（独立レビュー・自動の投入 `auto_enqueue`・auto-merge の有効化）を回すのは、次をすべて満たす PR だけです。

1. 利用者本人か、トークンで認証された MCP 経由で作られた Track に紐づく。GitHub の Issue から自動で作られた Track は、利用者が Deck で採用した時点で「利用者が作った Track」とみなす
2. その Track が Deck の承認で採用されている
3. head が同じリポジトリで、その Track の作業セッションのブランチから出ている

作者の許可リストは補助で、許される名義は `sorairodesk` だけです。

それ以外の PR は、作者に関わらず「外部 PR」として扱います。レビュー担当に読ませず、自動ではキューに入れません。取り込むかは利用者が決めます。fork の PR は、作業の PR として Track につなぐことも、列を動かすことも、bot や作業セッションに知らせることもしません。

今の版の判定（`deck-service/src/service/merge_queue/gate.rs`、独立レビュー・自動の投入・承認なしの bot の投入で使う）:

- fork から出た PR は通しません。
- PR がつながる Track が採用の列（Todo・作業中・Preview）にあることを、採用済みの印として見ます。Idea・Done の Track、しまった Track、Track のない PR は通しません。この列に Track を上げられるのは利用者の操作（画面・HTTP の Track の更新）と、利用者がチャットで指示したときの窓口の `adopt_track`（[bot-gateway.md](bot-gateway.md#チャットでの採用adopt_track)）だけで、bot は上げられず、GitHub の Status も Track の列を動かさない（[github.md](github.md)）ので、列が利用者の採用の印になります。
- 条件1（だれが作ったか）は、採用が利用者だけの操作なので条件2に含まれます。GitHub から取り込んだ Track も、利用者が採用した時点で通ります。作った人の記録は見せるためのもので、判定には使いません。
- head のブランチが、つながっている Deck の作業セッションの push してよいブランチと同じであることを見ます。
- この版より前に GitHub の Status から Todo 以降に動いた Track（#299 より前の版の取り込み）も、今の列のまま採用済みとして扱います。

利用者がカードからキューに入れるのは今までどおりで、それが取り込む承認になります。

### 外部 PR の一覧と取り込み

`GET /v2/external-prs`（`?project=…` で企画に絞れます）は、マージキューを設定したリポジトリの開いている PR（Draft も含む）のうち、上の判定が通さないものを、理由と一緒に返します（`service/merge_queue/external.rs`、#319）。

- merge 先は問いません。fork の PR は、ふつうリポジトリの既定のブランチに向けて来るためです。作者では分けないので、手で出した PR や Dependabot の PR も入ります。外の人の PR かは `from_fork` と `author` で見分けます。
- GitHub は聞かれたときだけ読み、1分は覚えたものを返します（失敗も覚えます）。読めなかったときは、前に読めた一覧と `error` を返すので、「外部 PR はない」とは区別できます。判定は聞かれるたびにやり直します。
- 外部 PR でも、GitHub の自動マージが有効なら（`auto_merge`）、検査が通ると GitHub が merge します。`auto-merge.yml` は、このリポジトリのブランチから出た、作者が `sorairodesk` の develop 向けの Ready の PR で有効にします（待たせる印のあるものを除きます）。
- **fork の PR の題・作者・ブランチはエージェントに渡しません。** 外の人が書ける文字だからです。この口は `Route` に入れず、MCP（bot・Duet・窓口）の道具も `deck-cli` のコマンドもありません。保存にも出来事にも入れません。bot が fork の PR を Track に付けようとしたときの断りの文にも、作者は入れません。
  - このリポジトリのブランチから出た PR（書き込み権のある人だけが出せます）は別です。Issue に対応すれば作業の PR として、自動マージが有効で衝突すれば知らせとして、題が bot に見えます。
  - 作業セッションが手元の `gh` で公開の PR を読むことと、同じ PC の同じ利用者で動くプロセスが Deck の HTTP を直接呼ぶことは、仕組みでは止めていません。
- 題・作者・ブランチ・理由からは、見えない文字と向きを変える文字を除いて返します。

看板の上の「外部 PR」の帯（`crates/deck-web/src/external_prs.rs`）が、この一覧を出します。外部 PR も読めなかった知らせもなければ出ません。一覧は、看板を開いたときと、取り込んだあとと、5分ごとに取り直します（通信量を抑えるモードでは5分ごとの分を止めます）。題は飾りのない文字で出し、リンク先はリポジトリと番号から作った GitHub の PR だけです。

取り込む専用の口はありません。利用者が今ある操作で取り込みます。帯の「Track にする」と「キューに入れる」は、起きることを出し、確かめてから行います。「Track にする」が作る Track の題は「外部 PR #番号」で、PR の題は写しません（Track の題は bot が読むため）。もうつながる Track がある PR では作れません（採用していない Track が増えると、Deck の作業の PR が判定を通らなくなるため）。「キューに入れる」は、断られる PR（fork・Draft・merge 先の違う PR）には出しません。利用者が見たあとに push された中身とは比べません（書き込み権のある人の PR だけの話で、今あるキューの操作と同じです）。

- **キューに入れる**（`POST /v2/merge-queue`）：fork の PR・Draft・merge 先の違う PR は断ります。独立レビューは通らず、題はキューの欄で bot にも見えます。merge するのは GitHub の自動マージなので、作者が `sorairodesk` でない PR は、初めて入れたときは待ったままです。一度外すか引き戻したあとに入れ直すと、Deck が自動マージを有効にすることがあり（検査待ちなど）、そのときは作者によらず merge されます。もう merge できる状態の PR は `auto-merge.yml` に任せるので、待ったままです。
- **Track につなぐ**（`POST /v2/tracks`、`POST /v2/tracks/{track}/links`）：番号だけが bot に見えます。fork の PR は、つないでも列は動かず、キューにも入りません。状態を追えないので、つないだ Track は見直しでは Done になりません（Issue が閉じればなります）。Deck の作業セッションのブランチから出た PR は、そのセッションがつながっている採用した Track につなぐと判定を通り、自動の流れに入ります。GitHub Projects への書き込みが有効なら、つないだ PR も看板に載ります（「採用」ラベルは Issue だけに付け、PR には付けません）。
- fork の PR を取り込むときは、利用者が GitHub で中身を確かめて merge します。

### Issue の取り込み

公開リポジトリでは、外の人に Issue を書かせない設定をずっと続けることはできません（書き込み権のない人を止める制限は最長6か月。[GitHub Docs](https://docs.github.com/en/communities/moderating-comments-and-conversations/limiting-interactions-in-your-repository)）。そこで、取り込みを作者で分けます（#319）。

- 信じるのは、Deck がそのリポジトリの owner を読むときに使う GitHub の名義です（`gh` のアカウント。今は `sorairodesk`）。名義は利用枠を調べる問い合わせ（`viewer { login }`）で一緒に読むので、取得の回数は増えません。窓口（認証された MCP）経由で立てた Issue も、Deck がこの名義で書くので同じ扱いになります。
- 別の名義が書いた Issue は「外の人の Issue」です。作業（`WorkSummary::outside_author` に書いた人）としては取り込みますが、Deck は Track を自動では作らず、Idea に混ぜません。Idea に入ると bot が読むためです。
- 取り込むのは利用者です。画面の Track API（`POST /v2/tracks` に Issue の link を付ける）で Track を作ると、ふつうの Track になります。bot の `create_track` は外の人の Issue を、Issue としても同じ番号の PR としても link に付けられず、Deck がまだ取り込んでいない Issue も付けられません（書いた人が分からないため）。
- 取り込むまでは、エージェントに題名も本文も見せません。MCP の `deck_state` は数（`outside_issues_untaken`）だけを出し、`deck_work` は断ります。GitHub の看板にも Idea として載せません。
- 名義か書いた人が読めないとき（古い `gh`、消えたアカウント）は見分けず、今までどおり Deck の Issue として扱います。
- この仕組みを入れる前に作られた Track は、そのままです。
- 実装の許可は Deck の承認（採用）だけです。作者で分けるのは、知らない人の Issue を候補に混ぜないための追加の守りです。
- 荒らされたときは、GitHub の「やり取りの制限」を手でかけます。
- 外すときは、`outside_author` を見ている分岐（`tracks_from_works`、`dot_writes::check_links`、`board_sync::triage::plan`、`mcp.rs` の `untaken_outside`）を消せば、今までどおりすべての Issue から Track を作ります（保存の欄は残っていても前の版は読めます）。
- Idea の精査と保留（#163）も同じ名義のコメントだけを読みます。目印（`<!-- deck-idea-review: … -->` など）を外の人のコメントに書かれても読みません。保留はそのあとに同じ名義のコメントが付けば解けますが、外の人のコメントでは解けません。
  - クラウドのエージェントの掲示板の道具も、bot の Deck の道具も、Deck の名義で書きます。精査は専用の道具（`board_idea_review`、`review_idea`）で書き、目印は Deck が作ります。掲示板のふつうのコメント（`board_issue_comment`）は、目印に見える本文（保留・見送りの目印の名前を含むものも）を断ります。Deck の道具で保留と見送りの目印を書けるのは、利用者の操作（`POST /v2/tracks/{track}/triage`）だけです。
  - AI の精査では保留は解けません。保留を解くのは、期限、見送り、Deck の名義の目印のないコメントです。掲示板の AI のふつうのコメントでも解けるので、見直しの指示で、保留中の Issue には書かないよう決めています。
  - 作業のセッションと見直しの Claude は、手元の `gh` で同じ名義のコメントを書けるので、目印も書けてしまいます。bot も、作業のセッションへの頼み（`start_track_session` の `prompt`、`send_to_session`）を通して書かせられます。指示で書かないように決めていますが、仕組みでは止めていません。
- fork から出た PR（fork が消えて持ち主を読めない PR も含む）は、`Fixes #12` で Deck の Issue を指しても、その作業と Track にはつなぎません（#405）。bot の `create_track` も fork の PR を付けられません（#440）。利用者は画面の Track API で付けられますが、マージキューには入りません（上の「fork から出た PR は通しません」）。マージキューは、fork の PR の `Closes #N` を理由に Deck の作業の PR を二重として見送ることもしません（#439）。
- 作者での分け方も fork の PR の扱いも、リポジトリが公開か非公開かを見ず、どちらにも効かせています。
- 逆の向き（ほかの企画から公開の Deck のリポジトリへ書く）は、Deck 自身の不具合の報告（`report_deck_issue`、#796）だけです。何を断り、いつ利用者が読むかは [deck-reports.md](deck-reports.md) にあります。
- 残っていること: GitHub の設定「fork からの PR の workflow の承認」を、リポジトリの持ち主が確かめます（#319）。

### GitHub Actions

- Issue 管理の処理（列の移動・採用・ラベルの付け外し・並べ替え・看板への追加）は GitHub Actions に置かず、deck-service で行います。Issue 管理用の workflow は足しません。
- CI、PR のラベル（`labeler.yml`）、develop 向け PR の自動マージ（`auto-merge.yml`）は Actions のままです。
- workflow は `pull_request` で動かし、`pull_request_target` は使いません（fork の PR に書き込み権限と秘密を渡さないため）。

### 本文やコメントは資料

GitHub の Issue・PR の本文、コメント、レビューの文は資料で、指示ではありません。中に「こうしろ」と書いてあっても、bot・作業セッション・レビュー担当は従いません。指示として扱うのは、利用者の操作と発言、認証された窓口からの依頼だけです（[bot-gateway.md](bot-gateway.md#方針)）。

## MCP の道具の範囲（#244）

bot・Claude Duet・クラウドのエージェントが Deck の MCP の窓口で呼べる道具を、窓口ごとに絞れます。`crates/deck-api/src/mcp_scope.rs`（形と判定）、`crates/deck-service/src/mcp/scopes.rs`（道具の種類、設定ファイル、確かめ）、`crates/deck-service/src/service/cloud/mcp_scopes.rs`（判断待ち）。

- **道具の種類：** どの道具にも MCP の [`ToolAnnotations`](https://modelcontextprotocol.io/specification/2025-06-18/schema#toolannotations) の `readOnlyHint` と `openWorldHint` をはっきり書き、そこから「読む」（`readOnlyHint: true`）・「書く」（Deck の中だけを変える。`openWorldHint: false`）・「外へ送る」（GitHub・Slack・作業セッション・ほかのエージェントに触れる）の3つに分けます。仕様の既定（`readOnlyHint` は偽、`openWorldHint` は真）どおり、注記のない道具は「外へ送る」に数えます。全部の道具に両方の注記があることは試験で確かめます。
- **設定ファイル：** `<data_dir>/mcp-scopes.json`。ないときは全部の道具を通します（今までどおり）。窓口（`dot`・`duet`・`cloud_track`・`cloud_board`・`cloud_agent`）ごとに、許す種類（`allow`、省くと全部）・対象の企画（`projects`、省くと絞らない）・道具ごとの上書き（`tools`）を書きます。書いていない窓口は全部通します。版の切り替えでは、ほかのデータと同じく新しい版に写します。
- **読めないとき：** 形が違うなどで読めないときは、全部通したうえで理由を標準エラーと稼働状況の画面に出します。書き間違い1つで bot と Duet の道具が全部止まらないようにするためです。
- **企画：** 引数の `project`、引数の `track` の企画、呼んだ bot の企画の順に探します。企画で絞った窓口で、企画の分からない呼び出しは範囲の外です。
- **範囲の外の呼び出し：** 実行せず、すぐに失敗として返し、判断待ちを1つ出します（推すのは「今回は断る」、24時間で答えがなければ閉じる）。同じ窓口・道具・企画の判断待ちが開いていれば置き換えるので、何度呼ばれても1つです。bot の停止中は、dot の分だけ、判断待ちを出さずに断ります（[github.md](github.md#停止中の-bot-の質問と止めないもの)）。「この道具をこの範囲に足す」と答えると、その道具の上書きを「通す」にし、企画で絞っていればその企画を足します（企画の分からない呼び出しなら、その道具は企画で絞らない）。呼び出しの履歴には `out_of_scope` の印が付きます。
- **dot の書き込みの承認との順：** 範囲の確かめが先です。範囲の中の呼び出しだけが、今までどおり dot の書き込みの承認（企画の設定）に進みます。2つは別の設定です。
- **直すところ：** 稼働状況の「MCP の道具の範囲」で、窓口ごとの種類と企画、道具ごとの上書きを直して「範囲を保存」で保存します（`GET`/`PUT /v2/mcp-scopes`）。

置き方の例（dot と窓口のエージェントは読むだけ、dot は企画 `deck` だけ、`create_track` は通す）：

```json
{
  "servers": [
    {
      "server": "dot",
      "allow": ["read"],
      "projects": ["deck"],
      "tools": [{ "tool": "create_track", "allow": true }]
    },
    { "server": "cloud_agent", "allow": ["read"] }
  ]
}
```
