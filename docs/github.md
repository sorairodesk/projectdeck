# GitHub との分担

作業の列（Idea・Todo・作業中・Preview・Done）と採用は Deck が決め、GitHub Projects の Status とラベルはその写しです。Issue の本文、PR、CI、マージは GitHub のものです（#299、#307）。

Issue が立っただけ、ラベルや Status を変えただけで、実装の許可にならないようにするためです。GitHub に書ける人と、Deck で採用を決める人を分けておけます。同じ考え方は Linear や Plane にもあり、状態を動かすのは自分の処理で、外の自動化には任せていません（[Linear](https://linear.app/docs/github)、[Plane](https://docs.plane.so/integrations/github)）。

## 流れの向き

| 向き | 扱い | 例 |
|---|---|---|
| GitHub → Deck（事実） | 取り込む | Issue の close・PR のマージで Done、新しい Issue は Idea、題名・本文・ラベルの更新 |
| GitHub → Deck（許可を生む変化） | 取り込まない | Status を Todo にした、「採用」ラベルを付けた |
| Deck → GitHub | 写す | Track の列を Status に、採用を「採用」ラベルに |
| 復旧 | 管理者が手で取り込む | GitHub の状態を見て、Deck の記録を直す（自動では戻さない） |

## Track の列を動かすもの

- 利用者の Deck での操作（画面のカードの移動、候補の「採用」）。Idea から Todo に上げる（採用する）のは、これと次の `adopt_track` だけです。
- クラウドの MCP の窓口（`/mcp-cloud`）の `adopt_track`。利用者がチャットで名指しして指示したときに、窓口につないだエージェント（Duet など）が Idea の Track を Todo に上げます（[settings.md](settings.md#採用の判断idea-から-todo)、[bot-gateway.md](bot-gateway.md#チャットでの採用adopt_track)）。
- bot（dot）の `move_track`。Idea から Todo には動かせず、断られます。
- Deck の処理が作業と PR の状態から動かすもの：Todo から作業中、作業中から Preview、Issue の close・PR のマージで Done（`service/tracks/`）。

GitHub Projects の Status は、Track の列を動かしません。

### 作った人と採用の記録（`deck-store/src/sqlite/provenance.rs`、#319）

Track ごとに、だれが作ったか（利用者・dot・Duet・窓口のエージェント・GitHub からの取り込み）と、Idea から上げた（採用した）記録（いつ・だれが・窓口なら承認の一行）を残します。`GET /v2/track-provenance?track=…` で読めます（PR の番号から引くのは `GET /v2/pr-provenance?repo=…&number=…`。どちらも作業セッションの[起動の記録](agent-config.md)を付けて返します）。あとから見るための記録で、マージキューの判定には使いません。

- 表は `track_creators` と `track_adoptions`（V39）。Track の書き込みと同じトランザクションで書きます。
- 作った記録がない Track は「取り込み」として読みます。GitHub の Issue から入った Track と、この記録より前の版で作った Track がこれです。
- 採用の記録は、Idea から Todo・作業中・Preview に上げたとき（利用者の画面・HTTP と `adopt_track`）と、利用者がはじめからその列に作ったときに残します。Done から戻すときは残しません。
- 読めない種類の記録（新しい版が足したもの）は読み飛ばします。

## Idea の精査・保留・見送り（#163）

- **精査：** Muse（掲示板の `board_idea_review`）と bot（Deck の `review_idea`。承認は Issue 化と同じ設定）が、Issue に `<!-- deck-idea-review: … -->` で始まるコメントを書きます。目印は Deck が作り、AI は勧めを書くだけです。Deck が読むのは、Deck の GitHub アカウントが書いたコメントだけです（`deck-sources/src/github/triage.rs`、[security.md](security.md#github-との境目と実装の許可)）。
- **保留：** Deck の操作（`POST /v2/tracks/{track}/triage`）で、Issue に期限と理由のコメントを書きます。Track は Idea のまま期限まで寝かせ、期限が来るか、Deck の名義の目印のないコメントが付けば戻ります。AI の精査や、外の人のコメントでは戻りません。bot は保留中の Issue に精査を書きません。
- **見送り：** 同じ操作で、Issue を閉じずに「見送り」ラベルとコメントを付け、Track をしまいます。ラベルが付いている間は Track を作り直さず、看板にも足さず、bot も Track に入れられません。ラベルを外すと、次の取得で新しい Track を Idea で作ります（しまった Track は戻しません）。
- **相談：** Web の Idea のカードと「1枚ずつ見る」の「相談する」で、その Track のスレッドを開きます（なければ、Issue の番号と道・精査の要点を最初の投稿に入れて作ります）。Claude は、スレッドの下の欄から送ったときに初めて動きます。Track のスレッドの上から、カードへ戻るか、Idea のうちは Todo に上げる・保留・見送りを決められます（`deck-web/src/view/idea_consult.rs`、#166）。
- 書けたら、作業の写しをすぐ書き換えます（`service/tracks/triage.rs`）。GitHub に書けなければ失敗を返します。Issue が複数あって途中で失敗したときは、書けた Issue の分だけ写しを記録し、送り直すと残りだけを書きます。書いている間に Track が Idea の列から動いたら、Track は変えずに失敗を返し、書いたコメントは GitHub に残ります。
- **画面：** Web の看板では、Idea の列のカードに精査の勧めと保留の期限の札を出し、カードの「保留・見送り」の欄から決めます（`deck-web/src/view/idea_triage.rs`）。札はサービスが決めた `CardDisplay::idea` をそのまま描きます。採用は今までどおり Todo に移します。Idea の列の「1枚ずつ見る」では、精査の本文を読みながら → で採用、← で見送り（5 秒のうちは取り消せる）、↑↓ で前と次、H で2週間の保留を決めます（指のスワイプとトラックパッドの横スワイプも同じ。`view/idea_swipe.rs`）。作業の画面にも精査の本文と保留の記録を出します。iPhone と Mac は #480。

### Idea の一括の判定（`service/idea_judgments.rs`）

Idea の列の「まとめて判定」を押すと、AI が Idea をまとめて読み、Todo に上げるかの勧めと理由を1画面に並べます。上の精査（1件ずつ、Issue のコメントに残す）とは別のもので、結果は手元に残します。

- **勧め：** 上げる、要相談、見送る、今は上げない（Idea のまま）の4つです。勧めだけで、列・ラベル・Issue は変えません。Todo に上げるのは、利用者が画面でチェックを付けて押したときだけです。見送りと保留は上の操作を使います。
- **読むもの：** 押したときだけ、まだ判定していない Idea と、題・本文・Deck の名義のコメント・触れた PR のマージのどれかが前の判定と違う Idea を読みます。保留中と Issue のない Idea は読みません。材料は Deck が GitHub から先に集め（`deck-sources/src/github/idea_materials.rs`）、AI は道具を持ちません。
- **要相談への答え：** 問い1つに、選択肢（先頭がおすすめ）か自由な文で答えます。送ると、問いと答えを Issue のコメントに書きます（`POST /v2/idea-judgments/answers`）。1つの問いに書くのは1回だけで、読み直しで問いが替わっていたとき・保留中・もう Idea の列にないときは書きません。AI の書いた文は、`@名前` が通知にならず、文字に隠したリンクにならない形に直してあります。コメントが増えるので、次の判定は答えを読んだものになります。
- **外の人の文：** Issue の本文は外の人が書いたものも含みます。AI には指示ではなくデータとして渡し、答えは決めた4つの勧めと短い文だけを受けます。コメントは Deck の名義のものだけを読みます。
- **モデル：** 設定の `coordinator_model`（省くと `opus`）。使い捨ての `claude -p` を、15 件に1回動かします（`deck-agent/src/idea_judge.rs`）。
- **途中で止まったとき：** 1回ごとに `<data_dir>/idea-judgments.json` へ保存します。1回の失敗では次の回へ進み、続けて2回失敗したら止めます。もう一度押すと残りだけを読みます。版の切り替えの準備（ドレイン）に入っても止まります。
- **費用：** 同じファイルに残し、費用の台帳の企画の行と「Idea の判定 / モデル」の行に入ります（[observability.md](observability.md#費用の台帳229)）。
- **API：** `GET /v2/idea-judgments?project=<企画のID>` が一覧と進み具合、`POST /v2/idea-judgments` が始める操作です。窓口（MCP）からはまだ読めません。

## GitHub Projects との同期（`service/board_sync.rs`）

- **新しい Issue：** Deck が初めて見た Issue の Track は Idea で始まります。GitHub の Status が Todo でも同じです。閉じた Issue だけ Done で始まります。
- **GitHub で Status が変わったとき：** Track の列と違えば、Deck の値で Status を書き直します。ただし GitHub が Done のときは書き直しません。GitHub の「閉じたら Done」の自動化と、Deck が close を取得するまでの間で行き来しないためです。
- **初めて見た項目：** Status を覚えるだけで、書き直しません。Deck の記録を作り直したときに、GitHub に残る列（復旧の手がかり）を上書きしないためです。書き込みを止めている間に見た値も同じです。そのため、Deck の Track と GitHub の Status が違ったまま残ることがあります。Deck が判断に使うのは Track の列です。
- **開いた Issue の Status が Done：** 保存する作業の列は Preview として読み、Done にしません（`deck-sources/src/github.rs`）。Done は close の事実からだけ来ます。Status だけで、後ろに並んだ Track が始まらないようにするためです。
- **看板にない Issue：** 看板に足します。Track の列で足し、「見送り」ラベルの Issue は足しません（`board_sync/triage.rs`）。
- **送れないとき：** 間隔を倍に延ばして再試行し、12 回で諦めます。諦めた待ちは取得元の状態に「再試行をやめた」と出し、最後の失敗から 1 日たったら積み直します。もう書くことがなければ（GitHub が同じ列か Done、Track をアーカイブした、看板に足す必要がなくなった）消します。
- **採用のラベル：** Deck で Track を Todo・作業中・Preview に動かすと、つないだ Issue に「採用」ラベル（看板の `adopted_label`）を付けます。Todo から先の Track に Issue をつないだときも付けます。Todo から先の Track を Idea へ戻すと外します。もとから Idea の Track、Status の書き直し、看板への追加、Done への移動ではラベルに触りません。GitHub で人が付けたラベル（復旧の手がかり）を消さないためです。PR には付けません。ラベルは列と同じ待ちで、列のあとに送ります。ラベルを書けなくても列は写し、ラベルだけを再試行します（取得元の状態に「採用のラベルを書けない」と出ます）。待ちを積み直すときもラベルの指示は引き継ぎ、諦めた待ちは GitHub が同じ列でも 1 日おいて積み直します。前の版の Deck へ戻して積み直した待ちは、ラベルの指示を持ちません。
- **書き込みを止めているとき**（`github_projects_write` が `false`）：何も書かず、書き直しも積みません。Status を読むだけです。

### 画面と bot に出す列（`service/work_column.rs`、#775）

Issue ごとの列（検索、Issue の詳細、bot のカード、`deck_state` の `works[].column`、進捗）も、看板の Status ではなく Track の列で出します。閉じた Issue は Track の列によらず Done、Track のない Issue としまった Track の Issue は Idea です。保存している作業の値は看板の Status の写しのままで、外へ出すときだけ置き換えます。そのため、書き込みを止めて Status が古いまま残っても、画面と bot は今の列を出します。開いた Issue でも Track が Done なら Done で出すので、`include_done` を付けない `deck_state` には Track と一緒に出ません。

## 復旧（GitHub から手で取り込む）

Deck の記録を作り直したときなど、GitHub の看板のほうが正しいときは、管理者がずれを見て、選んだ Track だけを取り込みます。続けて同期はしません。

1. `deck-cli board drift [--project <企画のID>]` で、ずれの一覧を見ます（`GET /v2/board/drift`、`board_sync/drift.rs`）。
   - Status は、Deck が最後に取得して保存した値です。GitHub を新しく読みには行きません。サービスの起動のあと、すべての看板を最後に読めた時刻も出ます。
   - GitHub の Done と、Done の Track は出しません。Done は Issue の close・PR のマージを取得して Deck が動かします。
   - Deck の書き込みの待ちがある項目は出しません。送り終えていなければ GitHub はまだ古い値で、送るのを諦めた待ちでも、GitHub に残るのは Deck が書けなかった古い値のためです。
   - 採用のラベルは、Track が Idea のときだけ Todo のずれとして出します。
   - 1つの Track の項目が別々の列を示すときは、列ごとに1行です。
2. 取り込む Track を選び、`deck-cli board take --track <Track の ID> [--column <列>]` で動かします。一覧を取り直してから、Track の列を変える API（`POST /v2/tracks/{track}`）を呼びます。一覧にない列には動かしません。`--column` を省けるのは、その Track のずれが1つのときだけです。途中で止まったら、同じ指定でもう一度送ります。取り込み済みの Track は、ずれがなくなっているので飛ばします。

コマンドの書き方は [deck-cli のコマンド](cli.md#看板のずれboard) にもあります。

取り込みは Deck の操作として記録され、Track の列は GitHub にも書かれます。Todo に取り込むと、その Track は採用したことになります。

## 自動マージ待ちの PR を追いつかせる（`service/merge_queue/catch_up.rs`）

**このリポジトリの develop は、2026-12-22 から「merge の前に最新に追いつく」を求めていません**（次の節）。古い PR も `behind` にならないので、ここの処理は何もしません。求めるブランチを `base` にしたリポジトリのために残しています。

ブランチ保護で「merge の前に最新に追いつく」を求めると、1本 merge されるたびに、自動マージを待っていたほかの PR は古くなって止まります。GitHub のマージキューは個人のアカウントのリポジトリでは使えないので、Deck が「Update branch」を代わりに押します。

- マージキューの設定（`config.json` の `merge_queue`）があるリポジトリで、マージキューの定期の処理のついでに動きます。対象は、GitHub の自動マージが有効で、fork でなく、作者が「まだ入れない」と宣言していない（下の「マージの保留と優先」）、merge 先が `base` の PR です。
- 一度に追いつかせるのは1本だけです。`merge:priority` ラベルの PR から、その中は古い番号から見て、今 merge できる PR か、チェックが走っている PR があれば、それが merge されるのを待ちます。なければ、古くなった PR のうち最も古い番号の1本を追いつかせます。全部を一度に追いつかせると、1本が merge された時点で残りがまた古くなり、CI を無駄に回すためです（Kodiak と同じ考え方）。
- チェックが落ちている PR は飛ばします。衝突している PR は、下の「衝突した PR」のとおり自動マージを外します。追いつかせた PR（失敗した PR も）は、新しい push があるまで押し直しません。追いつかせた直後はチェックがまだ見えないことがあるので、5分は待ちます。待つ PR が30分たっても同じ head のまま merge されなければ、その PR は飛ばして次へ進みます。
- GitHub に聞く回数を抑えるため、候補の PR とその head が前の回と同じなら、2分たつまで読み直しません。覚えはメモリだけなので、再起動のあとは初めから見直します。
- `gh` のアカウントには、PR と Contents の書き込みと、Checks の読み取りが要ります。
- 止めるときは、その `merge_queue` の項目に `"catch_up": false` を書きます。GitHub の設定は何も変えていないので、それで元どおりです。

### develop は入ったあとの検査で守る（`.github/scripts/develop_ci.py`）

develop 向けの PR は、必須のチェック（`format`・`test`）が通っていれば、develop より古くても merge できます。前は「merge の前に最新に追いつく」を求めていましたが、PR を何十本も並べると、1本入るたびに残りの全部が CI を回し直し、順番待ちが延びました。そこで 2026-12-22 に外しました。

- **develop を取り込むのは、衝突したときと、develop の変更が要るときだけにします。** 古いというだけでは取り込みません。
- **引き換え：** 別々には通る PR が合わさって壊れたときは、develop に入ったあとの検査で見つけます。main に入れる前の確認は変わりません。
- **検査が抜けないようにする：** 自動マージ（GITHUB_TOKEN が有効にしたもの）で入った push ではワークフローが起動しません（[GitHub の説明](https://docs.github.com/en/actions/how-tos/write-workflows/choose-when-workflows-run/trigger-a-workflow)、#682）。そこで `develop_ci.py ensure` が、develop の先頭に実行がなければ workflow_dispatch で起動します。`ci.yml` はいつも、`a11y-browser.yml` と `wasm-size.yml` は前の実行から画面が変わったときだけです。`auto-merge.yml`（有効にした直後）、`ci.yml` の `after-merge`（必須のチェックが通った直後）、`develop-ci.yml`（控え）が呼びます。同じ先頭で2回続けて止められたときは起動し直しません。もう一度確かめるときは、Actions の画面から手動で起動します。
- **赤くなったら：** 緑から赤に変わったときだけ、最後に緑だったあとに入った PR（画面と WASM の検査では、見る所を変えた PR だけ）に、Actions がコメントで知らせます（`develop_ci.py report`）。受け取った側は、自分の変更が原因なら、ほかの作業より先に直しの PR を出します。README の CI の印も develop の先頭を示します。Issue は立てません。脆弱性（`audit`）とカバレッジ（`coverage`）だけが落ちたときは、赤とは数えません。
- **続けて入ったとき：** develop の `ci.yml` は、走っている実行を終わらせ、待つのは最新の1つだけにします。間の commit は、次の実行がまとめて確かめます。
- `ci.yml` の依存のビルド結果は、develop・main で走ったときだけ保存します（PR のブランチで手動で起動した実行は保存しない）。
- Apple のアプリの検査は `ensure` に入れていません。macOS のランナーが使えないあいだ、終わらない実行が残るためです。

### PR の CI は変えた所だけを回す（`.github/scripts/ci_scope.py`）

develop 向けの PR では、変えた crate と、それに依存する crate だけをテスト・ドキュメントの対象にし、関わらない job は飛ばします。develop と main に入ったあと、main 向けの PR、定期と手動の実行では、全部を回します（`coverage` と `each-crate` は、どの PR でも回しません）。

- **組み立てと実行の違い：** 絞るのは、走らせる試験と、ドキュメント・WASM などの job です。`clippy` と `unit-tests` の組み立ては、いつも全部の crate を渡します（下の「変えた crate だけを組み直す」）。
- **範囲の決め方：** 変えたファイルから crate を決め、`cargo metadata` の依存を逆にたどります。文書や Swift だけの PR では、Rust の job を回しません。`format` の中の整形・区画の表・リンク・スクリプトの試験は、いつも回します。
- **全部を回す変更：** `Cargo.toml`・`Cargo.lock`・ツールチェーン・`.cargo/`・`.config/`・`.github/workflows/`・`.github/actions/`・このスクリプト・`target_mtime.py`。どこに関わるか分からないファイルと、差を読めないときも全部です。
- **crate の外を読む試験：** `docs/lanes.md` や `schema/api/` のように、試験が crate の外のファイルを読むときは、`ci_scope.py` の `READERS` に「ファイル → 読む crate」を書きます。書き忘れると、`docs/lanes.md` のように `/` を含む道のりが文字列にそのまま出ていれば、`test_ci_scope.py` が落ちます。名前を組み立てる書き方、根の直下のファイル、`crates/` から書いたほかの crate の中は見つけられないことがあるので、`include_str!("../../…")` のように書きます。見逃しても、develop に入ったあとの全部の検査で見つかります。
- **必須のチェック：** `format` と `test` はいつも結果を出します。`test` は、範囲を決める job が通り、「回す」と決めた job が全部通り、飛んだのが「関わらない」と決めた job だけのときに通ります。何をなぜ飛ばしたかは、実行の要約に出ます。
- **merge 先を main に変えたとき：** 変えただけでは CI は回り直さず、絞った結果が残ります。main に入れる前に、push するか閉じて開き直して全部を回し、`test` の要約の「範囲」が全部になっているのを確かめます。
- **カバレッジ：** PR では測りません（同じ試験を `unit-tests` が回すため）。
- 手元で範囲を見るには `python3 .github/scripts/ci_scope.py --files crates/deck-web/src/lib.rs` のように、変えたファイルを渡します。

### 変えた crate だけを組み直す（`.github/actions/build-cache`）

`clippy`・`unit-tests`・`each-crate` は、前の develop の実行のコンパイル結果（`target`）を取り出し、変えた crate と、それに依存する crate だけを組み直します。

- **保存：** develop と main の実行が、通ったときだけ保存します。PR は読むだけです。Rust の版・依存（`Cargo.lock`・`Cargo.toml`）・Clippy の設定が変わると別の保存になり、その PR は最初から組み立てます。GitHub の枠（リポジトリ全体で 10GB）を超えると、長く使われていないものから消えます。
- **時刻をそろえる（`.github/scripts/target_mtime.py`）：** cargo はファイルの更新時刻で組み直しを決めますが、CI の checkout は毎回すべてを今の時刻にします。そこで、保存したときと**中身が同じファイルだけ**、そのときの時刻へ戻します。変わったファイルは、必ず保存より後の時刻にします。コミットの時刻は使いません。develop の結果より前にコミットした変更が古く見えて、組み直されなくなるためです。
- **`-p` で絞らない：** `-p` で crate を絞ると、依存の機能（feature）の組が変わり、保存した結果が使えずに依存から組み直しになります。組み立ては `--workspace` で行い、走らせる試験だけを nextest の `-E` で絞ります。引き換えに、`Cargo.toml` への機能の書き忘れ（ほかの crate が同じ機能を使っているので通るもの）は PR の `clippy` と `unit-tests` では見つかりません。`format` のドキュメントのビルドは `-p` のままなので多くはそこで落ち、残りは develop に入ったあとに `each-crate`（crate を1つずつ組み立てる job）が拾います。試験のコードだけにある書き忘れは見ません。
- **試験の道具：** cargo-nextest を使います。試験を1つずつ別のプロセスで、crate をまたいで並べて走らせます。nextest が走らせない文書の中の試験は、`cargo test --doc` で別に回します。手元では今までどおり `cargo test` で回せます。
- **使い回しを疑うとき：** `coverage`（develop で毎回）は自分たちの crate を最初から組み立てて同じ試験を回します。`unit-tests` だけが通り `coverage` が落ちるなら、`build-cache/action.yml` の鍵の `build-v1` を上げて、保存を作り直します。`clippy` には比べる job がないので、疑うときは同じく `build-v1` を上げて結果を見ます。
- `deck-api` の型を変えると、下の crate が全部組み直しになります。この場合は速くなりません。

### 独立レビューの差し戻しは再現で示す（`deck-agent/src/review.rs`、#146）

- 独立レビューの差し戻しには、当たった項目の名前（書きかけ・目的違い・誤り・テストの弱化・秘密・戻せない変更）が付きます。
- 「誤り」の差し戻しは、今のコードで起きることを示す再現（失敗するテストか、コマンドと期待・実際の違い）が要ります。再現のない「誤り」は差し戻しに数えず、レビューの記録に「再現のない誤りの疑い」として残して通します（CI はそのあとも止めます）。再現できない指摘は出さないという運用です（[FlowHunt](https://www.flowhunt.io/blog/ai-code-review-false-positives/)）。
- 再現は差し戻しの理由に添えて作業セッションに届きます。作業セッションは、先にその再現で失敗を確かめてから直します。再現しなければ、直さずに試した結果を PR の本文に書きます。
- ほかの項目（秘密・テストの弱化など）は、差分を読めば分かるので、今までどおり再現なしで差し戻します。

### 別の目のレビュー（`deck-agent/src/review_antigravity.rs`・`service/merge_queue/review.rs`、#685）

Claude とは別の会社のモデルを、Antigravity CLI（`agy`）で2人目のレビュー担当にします（Gemini CLI は個人向けの受け付けを 2026-06-18 に止めたため、後継の `agy` を使います）。マージキューの独立レビューで、1人目（Claude）が通した PR のうち、決めた区画かファイルに触るものを2人目にも読ませます。

- 動かし方：`agy -p <指示> --output-format json --json-schema <判断の形> --sandbox --mode plan --print-timeout <秒>s [--model <名前>]`。PR ごとに空の作業フォルダを作り、PR の中身（題・本文・差分。`<` `>` `&` は文字参照にしたもの）を `pr.md`、企画のレビューの決まりがあれば `guide.md` に置いて読ませます。リポジトリは置きません。`--mode plan`（書き換えない）と `--sandbox` で動かし、`permissions.allow` に何も足さないので、作業フォルダの外への書き込みやコマンドは対話なしでは断られます（ネットワークを止めきるのは `agy` の sandbox の作りしだいです）。時間切れのときは、`agy` が起こした子ごと止めます。
- 判断の決まりは1人目（Claude）と同じです。再現のない「誤り」は差し戻しに数えません。
- 飛ばすとき：`agy` がない、ログインしていない、利用の枠が切れた（`RESOURCE_EXHAUSTED`・429・quota）ときは、失敗にせず飛ばします。
- 設定：設定のファイルの隣の `second-review.json`。ファイルがなければ使いません。前の版に戻しても読めるよう、設定のファイルの欄にはしていません。

```json
{
  "antigravity": {
    "program": "agy",
    "model": "<agy models の名前。省くと agy の既定>",
    "lanes": ["merge", "redact", "store.schema"],
    "paths": ["crates/deck-service/src/harness.rs", "crates/deck-service/src/service/harness.rs", "crates/deck-service/src/agent_config.rs", "schema/harness.json"],
    "timeout_secs": 600
  }
}
```

`program` は名前だけ（`PATH` から探す）か絶対の道です。`lanes`・`paths`・`timeout_secs` を省くと上の値になります。`lanes` は [区画の表](lanes.md) の名前で、差分がその区画か `paths` のファイルに触る PR だけを読みます（ハーネスは区画では `core` に入っているので、ファイルで挙げます）。

区画は merge 先のブランチの区画の表で決めます（PR の中で表を書き換えても外れません）。表を読めなかったときは念のため読ませ、表のないリポジトリではファイルだけで決めます。

- 記録：2人目の判断は、レビューの記録（理由の欄）に `［別の目の指摘］<担当>：通す` か `差し戻し相当（<項目>）。merge は止めない` と理由を足します。読めなかったとき（飛ばした・失敗した）は「別の目のレビューなし（理由）」を足して、1人目の判断のまま進めます。やり直しはしません。
- 止めるとき：2人目が再現を付けた「誤り」で差し戻したときだけ、PR を差し戻します（#146 と同じ）。「誤り」は deck-agent が再現の印（`再現:`）を付けたものだけ数えます。記録は2人目の指摘が先で、1人目の理由が後ろに付きます。
- 当たり外れの記録（`review-findings.jsonl`）：1人目の判断は、2人目の指摘を足す前の理由のまま残します。2人目の判断は、止めたときだけ2人目の担当の行として足します（止めなかった判断は、今は入れていません）。
- 2人目の理由に記録の区切りの印（`［テストの対応］` など）が入っていたら、似た形の文字に置き換えてから足します。
- 変えたファイルは差分の頭から読みます。git が引用符で囲む名前（ASCII でない文字など）も戻して読み、それでも読めないファイルがあれば念のため2人目に読ませます。
- `agy` へのログインは、Deck が動く端末で本人が一度だけ対話の `agy` から行います。

### 完了の条件（`service/merge_queue/done_checks.rs`、#146）

PR の作業の Issue（作業の Issue と、PR が入っている Track につないだ Issue）に「完了の条件」を書いておくと、その結果が PR の本文にそろうまで、AI のレビューの前に差し戻します。

- Issue の本文に見出し「完了の条件」（か `Done checks`）を置き、その下の箇条書きに `` `コマンド` `` を1行に1つ書きます。終わりのコードが 0 以外を期待するときは、同じ行に `exit 1` の形で書きます（書かなければ 0）。1つの Issue から読むのは 20 まで、コマンドは 300 文字までです。

  ```markdown
  ## 完了の条件
  - `cargo test -p deck-agent review`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  ```

- 作業セッションは各コマンドを走らせ、PR の本文に「`` `コマンド` `` → exit 0」の形で1行ずつ結果を書きます（Deck の進め方の文にも書いてあります）。
- Deck はコマンドを走らせません。本文に同じコマンドの結果が書いてあり、期待と同じ終わりのコードかだけを見ます。足りなければ、足りないコマンドと期待を差し戻しの理由に書いて、作業セッションに知らせます。実際に走らせて確かめるのは CI で、本文の結果が違えば CI と AI のレビューが止めます。
- 差し戻しのあと、PR の題か本文だけを直したら、push がなくても次の定期の処理で同じ head を読み直します（`service/merge_queue/reread.rs`、#786）。書きかけの印や、AI のレビューが説明を理由にした差し戻しも同じです。読んだ題と本文の指紋をレビューの記録に残し、変わっていなければ読み直しません。まだ足りなければ、新しい理由をもう一度知らせます。
- 終わったと言う前に決まった関門をすべて通す作り（[Multivac](https://multivac-labs.com/blog/a-software-factory-that-closes-every-loop/)）と、テストのコマンドの終わりのコードで判断する作り（[aider の `--test-cmd`](https://aider.chat/docs/usage/lint-test.html)）にそろえています。
- Issue を読めないときは、この確かめを飛ばします（キューは止めません）。レビューを挟まない設定（`agent_review: false`）では確かめません。

### 変えたファイルとテストの対応表（`service/merge_queue/test_map.rs`、#251）

独立レビューの記録の末尾に、PR で変えた本体のファイルと、対応するテストの表を足します。差し戻しには使わず、作業セッションへの差し戻しの知らせにも入れません（テストの提案は下の「足すとよいテストの案」）。

- 本体のファイルは、crate の `src` の Rust と、`apps/` の Swift です（生成物の `Generated/` は除く）。
- 対応は名前と置き場所で見つけます。
  - Rust: 同じファイルの中の `#[cfg(test)]`、同じモジュールか親のモジュールの `tests.rs`（`tests/` の中も）、crate の `tests/` にある同じ名前のファイル（`tests/api/<名前>.rs` など。上の区画の表の読み方と同じ）。
  - Swift: 同じパッケージの `Tests/` の中の `<名前>Tests.swift`。
- ファイルごとに「テストも変えた」「テストはあるが今回は変えていない」「テストが見つからない」に分けます。PR の差分で足した行に `#[test]` などがあれば、同じファイルの中のテストを変えたとみなします。
- head のファイルの一覧（`git/trees`）と、変えた Rust のファイルの中身（30 件まで）を GitHub から読みます。一覧を読めなければ表を作りません（レビューは止めません）。表は 40 件までです。
- テストを変えないのが正しい変更（リファクタなど）もあるので、[Danger](https://danger.systems/js/) の「本体を変えてテストを変えていない」と同じく、知らせどまりにしています。正確な対応はテストごとのカバレッジで作るもの（[テストの影響の分析](https://martinfowler.com/articles/rise-test-impact-analysis.html)）で、これはその手前の形です。

### 足すとよいテストの案（`service/merge_queue/test_ideas.rs`、#251）

表は独立レビューの担当にも渡します。担当は「テストが見つからない」本体のファイルについて、足すとよいテストの案を3つまで出します（AI を呼ぶ回数は増えません。通すか差し戻すかには使わせません）。

- レビューを通した PR で、表に「テストが見つからない」ファイルがあり、担当が案を出したときだけ、判断待ち（決めてほしいこと）を1つ開きます。選択肢は「Track にする」と「足さない」で、勧めず、期限もありません。夜のあいだの自動の答え（#412）も答えません。
- 案は merge を止めません。PR はそのままキューに進み、案はレビューの記録の表の後ろ（`［テストの案］`）に残ります。
- 「Track にする」と答えると、次の回の定期の処理が、案を書いた Issue を PR のリポジトリに立て、それをつないだ Track を Todo に置きます。Issue は本文の印（`<!-- deck-test-ideas:… -->`）で、Track はその Issue をつないだ Track があるかで確かめるので、やり直しや再起動のあとでも二重に作りません。作れなければ次の回にやり直します。
- 聞くのは PR ごとに1回だけです。「足さない」と答えた PR に新しい push があっても聞き直しません。
- 作る Issue の題は「PR #N で足すとよいテスト」、Track の題は「テストを足す: PR #N」です。Issue を書くのは Idea を Issue にするときと同じ `gh` で、設定の企画のリポジトリにだけ書きます。

### 失敗の記録（`service/merge_queue/incidents.rs`、#150）

作業の PR の失敗を、決まった形で `<data_dir>/incidents.jsonl` に1件1行（JSON）で残します。失敗から決まりを作り、試して通ったものだけを作業の始めに渡す仕組み（[post-mortem loop](https://dev.to/yureki_lab/how-i-built-a-post-mortem-loop-so-my-ai-coding-agent-stops-repeating-mistakes-479i)）の、記録の段です。

- 残すのは、作業セッションに知らせる節目のうちの失敗です。種類（`kind`）は `ci_failed`（CI の失敗）、`review_declined`（独立レビューの差し戻し）、`queue_failed`（マージキューでの停止）、`merge_conflict`（merge 先との衝突）の4つです。
- 1行の欄は `v`（形の版）、`key`（節目の鍵。同じ鍵は2回書きません）、`at`、`kind`、`project`、`repo`、`pr`、`head`、`title` と、分かるときだけ `reason`（レビュー・キューの理由）、`failed_checks`（落ちた検査の名前）、`base`、`session`（書いていたセッション）、`issues`（作業の Issue）です。
- 知らせを送ったか（直しを止めた PR など）にかかわらず残します。
- ファイルがない最初の回は、そのとき残っている失敗に `before_start: true` を付けて書き、そのあとに起きた失敗と分けます。
- 4 MiB を超えたら、新しい方から半分を残して書き直します。
- 理由と題は外から来た文です。あとで記録を読む段も、中の指示には従いません。
- 作業セッションの「どう思っていたか・実際はどうだったか」の聞き取りと、記録から決まりにまとめて試す段は、この後に足します。

### レビューの当たり外れの記録（`service/merge_queue/review_findings.rs`、#249）

独立レビューの判断と、その差し戻しがどうなったかを `<data_dir>/review-findings.jsonl` に1件1行（JSON）で残します。レビュー担当ごとの採点表（次の段）の材料です。AI のレビューが直しにつながったかを、レビューのあとに差分が変わったかで測る方法（[arXiv 2508.18771](https://arxiv.org/abs/2508.18771)）を、差分全体の指紋で簡単にしたものです。

- 判断の行（`"type": "verdict"`）は、レビュー担当（AI）を呼んだときだけ書きます。決まった検査（書きかけの印・秘密の形・完了の条件・大きすぎる差分・fork）の差し戻しと、前の判断の引き継ぎは書きません。
  - 欄は `review`（レビューの記録の ID）、`at`、`project`、`repo`、`pr`、`head`、`reviewer`（モデルと指示の版、足した AI の構成）、`pass`、`reason`（対応表を除いた理由。1500 文字まで）と、分かるときだけ `kind`（当たった項目）、`repro`（差し戻しに再現が添えてあったか）、`diff`（差分の変えた行だけの指紋）です。
  - 通した判断も書きます。あとで見逃し（通したのに戻された）を数えるためです。
- 結果の行（`"type": "outcome"`）の `outcome` は次の4つです。
  - `adopted`：差し戻しのあと、次の head で差分の変えた行が変わった（指摘を採って直した）。
  - `rejected`：次の head でも差分の変えた行が同じ（題・本文だけ変えて押し返した）。push せずに題・本文だけを直して読み直した件は、どちらとも書きません（本文への指摘を本文で直したのか、差分への指摘を押し返したのかが分からないため）。
  - `pr_closed`：差し戻しのまま、PR が開いている一覧から消えた（閉じたか、レビューの外で merge された）。
  - `reverted`：マージキューで merge された PR が、題が `Revert` で始まり、題か本文でほかの PR の番号（`#12`）を指していた。戻された PR に、戻した PR の番号（`by_pr`）を付けて書きます。これは判断ごとでなく PR ごとです。
- どれも同じことは2回書きません。サービスを入れ替えたときは、ファイルを読み直して、結果の決まっていない差し戻しを覚え直します。
- 4 MiB を超えたら、新しい方から半分を残して書き直します。
- 理由と題は外から来た文です。あとで記録を読む段も、中の指示には従いません。

#### レビュー担当ごとの採点表（`service/merge_queue/review_scores.rs`）

記録をレビュー担当（`reviewer`：モデル・指示の版・足した AI の構成）ごとに数えた表を、`GET /v2/review-scores`（問い合わせは `project` と `days`。既定 30 日、上限 365 日）と `deck-cli review-scores [--project <企画のID>] [--days <日数>]` で出します。指示を変えると版の指紋が変わり、別の行になるので、変える前と後を並べて比べられます。

- **的中率**：採用 ÷（採用＋棄却）。差し戻しのあとに差分が直されたかで採否を見る考え方は、ByteDance の BitsAI-CR の Outdated Rate（指摘した行があとで変わった割合、[arXiv 2501.15134](https://arxiv.org/abs/2501.15134)）と同じです。PR を閉じた件と結果待ちの件は分母に入れません。
- **見落とし率**：通したあとで戻された PR ÷ 通した PR。戻された PR ごとに、戻されたときより前の、その PR の最後の「通した」判断の担当に数えます。
- 差し戻しの数と、その内訳（再現つき・閉じた・結果待ち。題・本文だけを直して読み直した件は結果を書かないので、結果待ちに残ります）、当たった項目（`kind`）ごとの差し戻し・採用・棄却も出します。
- 期間は判断の時刻で絞ります。期間の中の判断なら、結果はいつ書いたものでも数えます。
- 件数が少ないうちは割合がぶれます。割合と一緒に件数を見てください。
- 戻された不具合を「レビューで拾えたはずか」で分ける作業は、主観が入るので入れていません。
- Web 版では、企画の看板のレビューの帯を開いた下の「レビュー担当の採点表」に、直近 30 日の分を出します（#565、`crates/deck-web/src/view/merge_queue.rs`）。たたんであり、開いたときに読みます。

### 衝突した PR（`service/merge_queue/conflicts.rs`、#93）

- 追いつかせが自動マージを待つ PR を読んで、merge 先と衝突している（`dirty`）と分かったら、Deck がその PR の自動マージを外し、`merge:conflict` ラベルを付けます。Kodiak の `notify_on_conflict` と同じ考え方です。
- その PR を書いている作業セッションに、最新の merge 先を取り込んで直すよう知らせます（CI の失敗の知らせと同じ仕組み。見つからなければ企画の bot に回します）。何を知らせたかはメモリだけに持つので、再起動のあとは送り直しません。ラベルは残ります。
- ラベルの付いた PR は、head が変わったとき（同じ head なら2分ごと）に読み直し、衝突が解けていれば自動マージを付け直して（squash）からラベルを外します。付け直すのを断られたら、次の節と同じく、頼み直す間隔を延ばします。もう merge できる PR では、`merge:held` を付け外しして `auto-merge.yml` に任せます。外すのに失敗したら次の回にやり直しますが、そのあいだに Deck を再起動すると印が残るので、人が `merge:held` を外してください。保留（`hold`・`WIP:`）の PR と Draft は付け直しません。
- 人がラベルを外した PR には、Deck はもう手を出しません。自動マージを付けるかは人が決めます。
- 自動マージの付け外しは GitHub の GraphQL で行うので、`gh` のアカウントには PR の書き込みが要ります（追いつかせと同じ）。追いつかせを止める（`"catch_up": false`）と、これも止まります。

## キューに入れたあとの引き戻し（`service/merge_queue/withdraw.rs`）

独立レビューを通した PR は、Deck が Ready にして `queue` ラベルを付け、`auto-merge.yml` が自動マージを有効にします。Draft だった PR には、Ready にする前に `merge:held` ラベル（下）を付け、キューに入れたことを記録したあとの回に外します。そのあいだに push や失敗があっても、読んでいない head は入りません。GitHub は、書き込み権のある人が push しても自動マージを外しません（[GitHub の説明](https://docs.github.com/en/pull-requests/how-tos/merge-and-close-pull-requests/automatically-merging-a-pull-request)）。そこで Deck は、キューにある PR を定期の処理のたびに見直し、次のときは引き戻します。

| 起きたこと | 引き戻したあと |
|---|---|
| 待たせた（前の Track か本文の `前: #123` が終わっていない、`hold` ラベル、`WIP:` の題） | レビューの記録を「見送り」に戻す。理由がなくなれば、読み直さずに入れ直す |
| 差分か題・本文が、レビューを通したものと違う push | 新しい head を読み直し、通れば入れ直す |
| Draft に戻した | Ready に戻るまで見送る。そのあと push があっても、Deck は Ready にしない |

- 引き戻すときは、先に `merge:held` ラベルを付け、自動マージと `queue` ラベルを外します。`auto-merge.yml` は、`merge:held` の付いた PR の自動マージを有効にしません。動く直前にも今のラベルを見るので、遅れて動いたときも、だれかが Ready にしたり題を直したりしたときも、引き戻した PR は入りません。
- 入れ直すときは、`queue` を付けてから、次の回に `merge:held` を外します。外したことで `auto-merge.yml` が自動マージを有効にします。2分たっても有効にならなければ（ワークフローの失敗など）、Deck が有効にします（squash の本文も渡すので、[署名の行](lanes.md#merge-のコミットに署名の行を残さない)は残りません）。それも断られたら、頼み直す間隔を4分・8分と倍に延ばします（1時間まで）。もう merge できる PR には GitHub の自動マージを付けられないので、`merge:held` をもう一度付け外しして、ワークフローに任せます。
- 自動マージには、リポジトリの設定の「Allow auto-merge」（Settings → General → Pull Requests）を有効にしておくことが要ります（[GitHub の説明](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/configuring-pull-request-merges/managing-auto-merge-for-pull-requests-in-your-repository)）。許していないと、ワークフローも Deck も断られます。Deck は PR を2分ごとに読み直し、検査が通ったら `merge:held` の付け外しでワークフローに merge させるので、そのぶん遅れて入ります。
- `merge:held` を外すのは、確かめた head のときだけです。外す直前に読んだ head が違えば（ちょうど push があった）、その回は外さず、次の回に新しい head を確かめてから決めます。
- merge 先と衝突している PR では、`pull_request` のワークフローが動きません。衝突したままキューに戻った PR は、上の節の衝突と同じく `merge:conflict` を付けて作業セッションに知らせ、直ったら Deck が自動マージを付けます。追いつかせを止めている（`"catch_up": false`）リポジトリでは知らせず、直るまで `merge:held` を残します。
- 引き戻したまま Deck に任せず入れたいときは、カードからキューに入れます。`merge:held` は Deck が外します。Deck を止めているときは、人がこのラベルを外せば、`auto-merge.yml` が有効にします。Deck が止めているあいだに手で有効にした自動マージは、Deck が次の回に外します。
- Deck が扱うほかのリポジトリでも、`auto-merge.yml` に `merge:held` の条件（このリポジトリの `auto-merge.yml` と `.github/scripts/auto_merge.py` と同じもの）が要ります。ないと、Ready や題の変更で有効になった自動マージを、Deck が次の回に外すまでのあいだに merge されることがあります。
- develop を取り込んだだけの push では外しません。見るのは差分で、develop が同じファイルを変えて位置や前後の行が動いたときは読み直します。レビューを通したときの覚えはメモリだけに持つので、Deck を再起動したあとの最初の push では、取り込みだけでも1度読み直します。
- 引き戻しの途中で失敗したら、件をキューに残して次の回に続きからやり直します。入れ直しの途中で失敗したら、`merge:held` を残したまま次の回にやり直します。
- 一度もキューに入れていない Ready の PR から自動マージを外すのは、待つ決まりで見送ったときだけです。同じ Issue を閉じる PR があるための見送りと、差し戻しでは外しません。
- 待たせた・push での引き戻しは、レビューを通して Deck が入れた PR だけです。利用者がカードから入れた PR（と、利用者が許可して bot が入れた PR）は、Draft に戻したときだけ外します。独立レビューの記録がないので、Ready に戻しても Deck は入れ直しません。もう一度カードからキューに入れてください。カードの「キューから外す」も、同じように `merge:held` を付けて自動マージを外します。そのあと人が GitHub で有効にした自動マージには、手を出しません。
- 引き戻しを知らない古い版の Deck に戻すと、付いたままの `merge:held` はだれも外しません。戻したあとで入れたい PR は、人がこのラベルを外してください。
- 見直しは定期の処理なので、待たせてから次の回までに検査がそろうと merge されることがあります。

## マージの保留と優先（#93）

作者は、PR ごとに「まだ入れない」と「先に入れたい」を宣言できます。

- **保留**：`hold` ラベルを付けるか、題を `WIP:` で始めます（`WIP：`・`WIP `・`[WIP]`・`【WIP】`、題が `WIP` だけのものも同じ。大文字小文字は区別しません）。
  - `auto-merge.yml` は、保留の PR の自動マージを有効にしません。あとから保留にしたら自動マージを外し、保留を外したら（`hold` を外す・題から `WIP` を消す）有効にし直します。
  - Deck のマージキューは、保留の PR を自動でキューに入れません（独立レビューを挟むときも挟まないときも）。もう入れた PR が保留になったら引き戻します（上の「キューに入れたあとの引き戻し」）。追いつかせ（上の節）も、保留の PR は飛ばします。
  - 本文の言葉では止まりません。Draft のままにしても止まります。
- **優先**：`merge:priority` ラベルを付けます。
  - 追いつかせは、優先の PR を番号に関わらず先に見ます。今 merge できる PR やチェックの走っている PR があれば、それを待ってから優先の PR を追いつかせます（走っている CI を無駄にしないため）。
  - Deck のマージキューは、優先の PR を先に読み、先にキューに入れます。もう並んでいる PR の順は変えません。
- **依存の更新**（`service/merge_queue/deps.rs`）：Dependabot の PR は自動マージしません（`auto-merge.yml` の許可リストに入れていません）。Deck の作業セッションのブランチから出ていないので外部 PR として扱い、独立レビューにもキューにも自動では入れず、追いつかせもしません。
  - 版上げは、`ci` の区画の作業が入れます。変更履歴で大きな版の変わり目（設定の形・既定の変わったこと・要る Node と runner の版・SHA と版の注記の一致）を確かめ、同じ変更に要る直しを足した PR を自分の枝から develop へ出し、Dependabot の PR は閉じます。
  - 読む手がかりに、Deck が更新の大きさのラベルを1つ付けます：`deps:major`・`deps:minor`・`deps:patch`。題と本文（変更履歴の `<details>` より前）の「from 〈版〉 to 〈版〉」を比べ、まとめた PR はいちばん大きい更新に合わせます。版が読めない（SHA・`stable` など）、比べるものがない、`0.x` の minor が変わる、のどれかは major にします。
  - 見分けるのは、作者が `dependabot[bot]` で、head が同じリポジトリの `dependabot/` のブランチの PR です。Dependabot の PR では Actions のトークンが読み取りだけになるので、ラベルは Deck の定期の処理で付けます。
  - 止めるときは、その `merge_queue` の項目に `"dependency_labels": false` を書きます（この項目を知らない前の版に戻すときは、項目を消します）。
  - 将来 minor と patch だけを自動にするなら、このラベルを条件にします。

保留と優先の題の頭は、`service/merge_queue/rules.rs`（`is_wip_title`）と `auto-merge.yml` の2か所にあります。変えるときは両方を直します。

## 決まり

- **Issue を触る GitHub Actions の workflow を足しません。** 列の移動、採用、ラベルの付け外し、並べ替え、看板への追加は deck-service の処理で行います。CI、PR のラベル（`labeler.yml`）、develop 向け PR の自動マージ（`auto-merge.yml`）は Actions のままでかまいません。
- GitHub Projects の組み込みの自動化（Workflows）で、Deck と重なるもの（看板に自動で足す、列を動かす）は切ります。「閉じたら Done」は Deck と同じ向きなので、残してもかまいません。
- 1つの看板に書く Deck は1つだけにします。2つの Deck が同じ看板を書くと、互いの値を書き直し続けます。

## 今の例外と残り

- **リファクタの Issue：** `refactor` と `lane:<区画>` のラベルが付いた Issue は、区画が空きしだい自動で始めます（`service/lane_lock.rs`）。GitHub のラベルを Deck の判断に使う、決めて残した例外です（#309）。
- **bot が自分で拾う条件：** 利用者が採用した Track（Todo・作業中・Preview）につないだ Issue です（#299、`service/dot_writes.rs` の `adopted_work`）。ラベルは見ません。Todo の知らせ（#376、`service/todo_notice.rs`）も、この Issue だけを載せます。GitHub でラベルだけを付けても、Track が Idea のままなら拾いません。
