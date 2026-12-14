# 判断待ち

## 判断待ちの期限と失効

判断待ちは、開くときに答えの期限（`deadline`）と、期限までに答えがなかったときにすること（`on_timeout`）を必ず持ちます。

- `hold`：閉じずに待ち続けます。期限を過ぎたものは「期限切れで待っている」になります。期限切れは API の欄（判断待ちの `deadline`、クラウドの `get_answers` では `overdue` も）で分かります。画面（deck-web）にはまだ出しません。
- `proceed`：推す選択肢（`recommended`）で答えたことにして進めます。推す選択肢のある選択肢の問いにだけ使えます。
- `cancel`：答えずに取り下げ、頼んだエージェントにその手順をやめるよう伝えます。権限の確認なら断ります。

エージェント（統括 dot とクラウドのエージェント）は、MCP の `ask_user` で `deadline_minutes`（1分から30日）と `on_timeout` を指定できます。省いたときの既定は、利用者の代わりに決めない側に寄せています。

| 判断待ち | 期限 | 既定 |
|---|---|---|
| 作業セッションの権限の確認 | 10分 | `cancel`（断る） |
| bot の書き込みの承認 | なし | `hold` |
| `ask_user`・`request_go_ahead` | 24時間 | `hold` |
| CI の直しを止めた知らせ（[設定](settings.md#ci-の直しの止めどころ)の「CI の直しの止めどころ」） | なし | `hold` |

権限の確認と bot の書き込みの承認は、期限で許可しません。作業セッションの権限の確認は、入っている期限と `on_timeout` にかかわらず、開いてから10分（それより早い期限があればその期限）でいつも断ります。期限はサービスの定期整理（約10秒ごと）で当て、利用者の答えと同じ道で閉じるので、先に閉じたほうが勝ちます。期限で閉じた判断待ちは `resolution` が `expired` になり、答えの要約に「期限切れで既定」と出ます。

期限の近い判断待ちは、期限の2時間前に携帯の通知（ntfy）で1回だけ知らせます。開いてから期限まで6時間以上あったものだけで、権限の確認は対象外です。期限を過ぎると何が起きるか（待ち続ける・推す案で進める・取り下げる）も書きます。おやすみモードの夜は送らず、夜のあとも期限の前ならそのとき送ります。送った印は bot の記憶のフォルダの `attention_reminders.json` に残すので、版を切り替えても2回は送りません。

問いが前提にしているもの（コミットの SHA や書類の版）は `premise` に入れられます。`key=value` の形（例 `pr/123=abc123`）にすると、key ごとにまとめて失効させられます。問いを失効させる（`resolution` が `superseded`）のは、エージェントが明示したときだけです。

- `ask_user` の `replaces`：前の問い（自分が `ask_user` で出したものだけ）を失効させて出し直します。
- dot の `supersede_asks`：`attention` に渡した ID の問いを失効させます。`premise` には `key=value` を渡し、同じ key で value が違う開いた問いを失効させます。`premise` のない問い、key が違う問い、`key=value` の形でない `premise` の問いには触りません。自分の `ask_user` の問いでない ID（ほかのエージェントの問い、bot の書き込みの承認、権限の確認など）にも触りません。

同じ文・選択肢の問いでも `premise` が違えば、別の問いとして新しく開きます（前の問いは残ります。2つの PR に同じ文で聞くことがあるため）。同じ問い・同じ `premise` を、違う `deadline_minutes` か `on_timeout` で出し直したときは、前の問いを失効させて今の設定で出し直します（`hold` で出し直したのに前の `proceed` のまま進む、といったことを防ぎます）。どの場合も、失効させた問いの ID は `ask_user` の応答の `superseded`（`supersede_asks` も `superseded`）に返します。

## 修正して承認と、選択肢ごとの影響

却下して出し直してもらう往復を減らすため、直してから承認できます（#153）。

- bot とクラウドのエージェントが `ask_user` で出した選択肢の問いは、「修正して承認する」で案を選び、直してほしいことを添えて答えられます（答えは `choice` の `edits`）。bot には答えの知らせで、クラウドのエージェントには `get_answers` の `answer.edits` で届き、出し直さずにそのとおり直して進めます。そのまま選ぶのは今までどおり1タップで、直した答えは確かめてから送ります
- 作業セッションの権限の確認は「修正して許可」で入力（JSON）を直して許可できます（答えは `allow` の `edited_input`）。Claude Code には直した入力を `updatedInput` で返して実行させます。直した入力は「以後も許可」にしません。直せるのは見せた入力の値だけで、欄を足す・消す・型を変える修正は受けません。直した入力は Deck が段階分けし直し、設定（`risk_policy`）で断る段階や、見せた入力より上の段階になる修正は受けません（拒否して出し直してもらいます）。段階が下がったときは、実際に行った段階を答えの `edited_risk` に残します
- bot の書き込みの承認は、文の欄（Track の題、動かす理由、作業の指示、送る本文、Issue の題と本文）だけ直して許可できます。企画・Track・送り先などほかの欄は変えられません。直した内容で行い、結果の知らせにもその内容を載せます
- 「使っていいよ」の頼みと、前の版の main へ進めるかの問いは直せません。直せる判断待ちは表示の `can_edit` が `true` です

開いている権限の確認には、許可すると起きること（表示の `impact`：触るファイル、実行するコマンド、外への送り先、`Edit`・`Write` などの変更の見本）を入力から読み取って添えます。コマンドの送り先（URL のホスト、`git push`、`gh`、`ssh`・`scp`・`rsync` のホスト、`npm publish`・`cargo publish`）は字面から読み取れた分だけです。変更の見本は片側40行・2000文字、3件までで切り、残りの件数は `more_diffs` に入れます。`ask_user` には `impacts` で案ごとの影響（触るファイル・外への送り先・費用・所要時間）を添えられ、問いの下に「選択肢ごとの影響」として一覧で出ます（問いの文に足すので、前の版の画面とアプリにも同じ文が出ます。一覧全体で2000文字まで）。

答えの種類（`choice`・`allow`）と保存の形は変えず、修正の中身は足した欄に入れます。前の版は修正のない答えとして読みます。

## 判断待ちのリスクの段階

権限の確認（作業セッションの `can_use_tool` と bot の書き込みの承認）は、操作のリスクの段階（`risk`）を持ちます。分け方は慎重にし、読むだけ・元に戻せると言い切れる操作だけを下の段階にします。分からない操作はいつも `irreversible` です。

| 段階 | 入る操作 |
|---|---|
| `read`（読み取り） | 作業フォルダの中の `Read`・`Glob`・`Grep`・`LS`・`NotebookRead`、`BashOutput`、ごく狭い読み取りだけの Bash（`pwd`、作業フォルダの中の `ls`、決まった引数の `git status`・`git diff`・`git log`・`git show`・`git branch`） |
| `reversible_write`（元に戻せる書き込み） | 作業フォルダの中の `Edit`・`MultiEdit`・`Write`・`NotebookEdit`（下の守る名前を除く）、`TodoWrite`、セッションの自分のブランチだけを origin へ送る決まった形の `git push`（下の「自分のブランチの push」）。bot の書き込みでは Track を作る・動かす |
| `irreversible`（元に戻せない・外へ出る操作） | ほかのすべて。上にない Bash（`;` `&&` `|` `>` `$(` `` ` `` 引用符などシェルが特別に読む文字を1つでも含むものを含む）、上にない `git push`（引数のない `git push`、force、削除、ほかのブランチ・統合ブランチへの push など）・`gh` の書き込み、`WebFetch`・`WebSearch`（URL や検索語に中身を載せて外へ送れる）、MCP の道具、`ExitPlanMode`、作業フォルダの外のパス、絶対パスでないパス（`~` で始まるもの・相対パス）、`/`・`~` で始まるか `..` を含む `Glob` の `pattern`・`Grep` の `glob`、作業フォルダより下に ASCII でない文字・`~`・`:`・`\` を含む名前か `.`・空白で終わる名前があるパス、守る名前への書き込み、別の端末で動くセッションのパスを持つ操作（リンクの先を確かめられないため）。bot の書き込みでは作業を始める・送る・Issue を作る・マージキューに入れる |

作業フォルダは他人の PR のブランチから作ることもあるので、中のファイルとシンボリックリンクは悪意のある人が置いたものとして扱います。

- パスを持つ道具（`Read`・`Write`・`Edit`・`MultiEdit`・`NotebookEdit`・`NotebookRead`・`LS`、`Glob`・`Grep` の `path`）は、絶対パスのときだけ下の段階にします
- 作業フォルダの中かは、`..` を含まないパスで、シンボリックリンクをたどった実際の場所も作業フォルダの中にあるときだけ認めます。先のないリンクや、たどれないリンクを途中に含むパスは外とみなします
- 書き込みは、字面のパスと、リンクをたどった実際の場所の両方を作業フォルダからの相対パスにし、どちらかに守る名前があれば `irreversible` にします（`g -> .git` のようなリンクで `.git` に書かせない）。作業フォルダより上の名前は見ません（作業フォルダ自身が `.claude` の下にあっても、中の普通のファイルは書けます）
- 守る名前（大文字と小文字を区別せず、パスのどこにあっても）：`.git`・`.claude`・`.mcp.json`・`.envrc`・`.vscode`・`.github`・`.husky`・`.githooks`・`lefthook.yml`・`lefthook.yaml`・`.pre-commit-config.yaml`・`.cargo`・`build.rs`・`rust-toolchain`・`rust-toolchain.toml`・`package.json`・`Makefile`・`GNUmakefile`・`justfile`・`.devcontainer`・`.idea`・`.zed`・`CLAUDE.md`・`CLAUDE.local.md`・`.gitattributes`・`.gitmodules`・`.env` と `.env.*`・`.npmrc`・`.yarnrc*`・`pyproject.toml`・`setup.py`・`Dockerfile` と `Dockerfile.*`・`docker-compose*.yml`（`.yaml` も）。どの深さでも、`HEAD`・`config` という名前のファイルへの書き込みも守ります（git のフォルダに見えるものを作らせないため）
- `ls` のパスは作業フォルダから読んで確かめ、外を指すリンクなら `irreversible` にします。Bash の今のフォルダが作業フォルダの下のフォルダに移っていると、確かめた場所とずれることがあります（見えるのは名前と属性だけ）
- `Grep`・`Glob` は作業フォルダの中のリンクをたどって下りることがあるので、`read` を `auto` にすると、リンクの先にあるファイルの名前（`Grep` では中身も）が聞かずに見えることがあります
- 確かめてから Claude Code が実際にファイルに触るまでの間にリンクを差し替えられること（TOCTOU）は防げません

段階ごとに、作業用のセッションの権限の確認をどう扱うかを設定の `risk_policy` で決めます。

```json
"work_permission_mode": "default",
"risk_policy": { "read": "auto", "reversible_write": "ask", "irreversible": "ask" }
```

- `ask`：判断待ちを出して利用者に聞きます。**既定はすべての段階で `ask`** で、書かなければ今までと何も変わりません
- `auto`：利用者に聞かずに許可します。`irreversible` には書けません（書くと起動のときに断ります）。**`work_permission_mode` が `default` か `acceptEdits` のときだけ効きます**。省いたとき（`auto`）や `bypassPermissions` などほかのモードでは `ask` として扱い、起動のときと `deck-service --check` で注意を出します。Claude Code が今は別のモードだと言えば（起動の `init`）、そちらに従います
- `deny`：利用者に聞かずに断ります。どのモードでも効きます

`reversible_write` を `auto` にすると、次に承認したビルド・テスト・commit・push でエージェントが書いたコードが動きます。書いたものは git で戻せますが、`.gitignore` で外したファイルは git では戻せません。

`irreversible` を `deny` にすると、計画のモードを抜ける `ExitPlanMode` も断るので、計画のモードから出られなくなります（Deck は計画のモードで起動しません）。

`auto` と `deny` で Deck が答えたものも、判断待ちとして開いてその場で閉じた記録を残します（`by_policy` が `true`、答えの要約は「許可（自動・読み取り）」など）。全体の流れには「自動で許可した: Read（読み取り、risk_policy）」のように段階と道具を1行で書き、開いた行は出しません。スマホへの知らせも送りません。「以後も許可」の規則は返しません。この記録を保存できなかったときは、`deck-service: [!!! risk_policy 監査]` で始まる行を標準エラーに出します（答えは CLI に送り済みです）。

`work_permission_mode` との関係：先に Claude Code が `work_permission_mode` と許可の規則（「以後も許可」で覚えたものを含む）で聞くかを決め、Deck に聞いてきた確認にだけ `risk_policy` が効きます。`bypassPermissions` では何も聞いてこず、`auto`（既定）では Claude Code が危ないと見たものだけが届くので、どちらでも `auto` は効かせません。毎回聞く `default` と組み合わせると、読み取りを `auto` にして確認の数を減らせます。会話用のセッションと統括 dot の確認は今までどおりすべて断ります。

bot の書き込みの承認（企画の承認の設定が「手動」のもの）は利用者が決めるもので、段階を添えるだけにし、`risk_policy` にかかわらず自動では答えません。

### 自分のブランチの push

作業用のセッションは、利用者がいなくても自分の feature ブランチを push して PR へ進めます。自分のブランチは、Deck が作業フォルダ（worktree）を用意したときに作るか選んで記録したブランチです（新しく作る `feature/<slug>`、開いている PR の続きならその PR のブランチ）。記録は worktree の git のフォルダ（clone の `.git/worktrees/<名前>/deck-push-branch`。作業フォルダの外）に置き、セッションを起動・再開・fork するたびに読みます。今 checkout されているブランチからは決めないので、セッションが `git checkout -b` で作ったブランチは自分のブランチになりません。起動・再開のときに記録のブランチを checkout していなければ（別のブランチに移ったまま再開したときなど）、そのセッションには自分のブランチがありません。記録を始める前に作った worktree と、別の端末に作った worktree には記録がなく、push はいつも確認します。

次の名前は記録せず、自分のブランチにもしません：`develop`・`main`・`master`・`trunk`・`HEAD`（大文字と小文字は区別しない）、そのリポジトリの設定の merge 先（`base`）と origin の既定のブランチ（develop から main への PR のように、PR のブランチがこれらのときも）、最初の `/` までが `refs`・`heads`・`tags`・`remotes` の名前（git は push の `heads/develop`・`refs/heads/main` を origin の develop・main と読むため）、ASCII の英数字と `-` `_` `.` `/` 以外を含む名前など。

- サービスの PC で動く作業用のセッションには、起動のときに `git push origin <自分のブランチ>`・`git push -u origin <自分のブランチ>`・`git push --set-upstream origin <自分のブランチ>` を完全一致の許可の規則（`--allowedTools`）として足します。どの `work_permission_mode` でも聞かずに通ります（Deck の判断待ちにはならず、`risk_policy` も効かず、判断待ちの記録も残りません）。元のブランチを名前で書く形だけなので、途中で `git checkout` で別のブランチに移っていても、送るのは自分のブランチだけです
- Deck に届いた `git push` の確認は、自分のブランチだけを origin の同じ名前へ送る形（`-u`・`--set-upstream` はあってもなくてもよい `git push origin <自分のブランチ>`、今 checkout しているのが自分のブランチのときの `git push origin HEAD`）を `reversible_write` にします。`HEAD` の形は確認のたびに作業フォルダの今のブランチを読み直します
- 次はいつも `irreversible`（利用者が決める）です：引数のない `git push`（送り先が `push.default` と上流の設定しだい）、`<送るもの>:<送り先>` の形（`HEAD:heads/develop` は origin の develop になるなど、送り先の名前は git が補って読む）、`-f`・`--force`・`--force-with-lease`・`+` で始まる refspec、`--delete`・`-d`・`:` で始まる refspec、`--all`・`--mirror`・`--tags`、ほかの旗（`--no-verify`・`-o` など）、origin 以外の送り先、統合ブランチやほかのブランチ、複数の refspec、`&&`・`;`・`|`・`$(`・`` ` `` などでつないだコマンド
- 別の端末で動くセッションには規則を足さず、`git push` はいつも `irreversible` です
- 「origin の同じ名前のブランチにだけ送る」は、git の設定が origin の push の送り先を変えていないあいだだけ成り立ちます。起動のときに `remote.origin.push`・`remote.origin.pushurl`・`url.<base>.pushInsteadOf` のどれかがあるか、`push.default` が `upstream`・`tracking`（`git push origin <ブランチ>` をブランチの上流へ送り、上流は `git branch -u` で確認なしに変えられる）なら（`git config --get-regexp` で、リポジトリ・利用者・システムの設定を見る）、記録があっても自分のブランチを渡さず、push はいつも確認します。設定を読めないときも同じです。`remote.origin.url` と pre-push フックは git の設定に従います。`git config`・`git remote` は確認なしで使えるコマンドに入れておらず、Deck に届けば `irreversible` ですが、起動のあとで設定が変わっても、そのセッションの許可の規則は変わりません

## 判断待ちの答え方の集計（`GET /v2/attention-stats`）

承認が形骸化していないかを見るために、保存した判断待ち（開いているものと、閉じたのが新しいものから、Deck が `risk_policy` で答えたものとそれ以外をそれぞれ2000件）を、リスクの段階ごと（`tiers`）と種類ごと（`kinds`）に数えます（#152）。自動の答えを分けて読むので、自動の答えが多くても利用者の判断が数える範囲から押し出されません。新しい表は作らず、読むたびに数えます。

- `approved`・`denied`：利用者が許可したか答えたもの、断ったか取り下げたもの。2つを足したものが `decisions`（利用者の判断）で、`approval_percent` はそのうち許可した割合（%、切り捨て）です
- `expired`・`superseded`・`withdrawn`：期限切れで Deck が閉じたもの、前提が変わって失効させたもの、セッションが終わったなどで答えずに閉じたもの。判断には数えません
- `auto_approved`・`auto_denied`：`risk_policy` で Deck が答えたもの。判断には数えません
- `median_secs`・`p90_secs`：開いてから利用者が判断するまでの秒数の中央値と90パーセンタイル
- `suggest_auto`：判断が20件以上で、許可が95%以上の段階で `true` になります（承認率95%超は形骸化の合図）。`irreversible` ではいつも `false` です。設定は変えないので、`risk_policy` を変えるかは自分で決めます
- `tiers` は `risk_policy` が効く判断待ち（作業用のセッションの権限の確認）だけを数えます。段階を持たない判断待ち（権限の確認でないものと、前の版で開いたもの）と、bot の書き込みの承認（段階は持つが `risk_policy` が効かない）は `kinds` にだけ入ります
- `packets`：判断パケットの機械チェック（#226）。bot とクラウドのエージェントが `ask_user` で出した判断待ちを、選択肢が2つ以上あるか（選ぶ判断のとき）・推しがあるか・前提があるか・やり直せない判断なら期限があるかで調べ、どれかが欠けていた割合を `incomplete_percent`、欠けごとの数を `gaps` に出します。開いている判断待ちには画面で「材料不足：推しなし・前提なし」の札が付きます。今はまだ頼んだ側へ差し戻さず、印を付けるだけです
- `budget`：注意の予算（#272）。いま開いている数（`open`）、いちばん古い待ち（`oldest_open_at`・`oldest_wait_secs`）、今日利用者が答えた数（`answered_today`）。「今日」は `?utc_offset_secs=32400` のように時間帯を渡すとその0時から、省くと UTC の0時からです（`day_start` に出ます）。Web の Deck の看板の上にも1行で出します
- 読み取りだけで、ほかの `/v2/…` と同じく Host・API のトークン・`Origin` の確かめを通ります。画面は注意の予算の「今日答えた数」だけを読みます

```bash
curl -s http://127.0.0.1:18765/v2/attention-stats | jq '.tiers[] | {tier, suggest_auto, decisions: .counts.decisions, approval_percent: .counts.approval_percent, median_secs: .counts.median_secs, auto_approved: .counts.auto_approved}'
```
