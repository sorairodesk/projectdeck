# ProjectDeck

[![CI](https://github.com/sorairodesk/projectdeck/actions/workflows/ci.yml/badge.svg?branch=develop)](https://github.com/sorairodesk/projectdeck/actions/workflows/ci.yml)
[![Apple](https://github.com/sorairodesk/projectdeck/actions/workflows/apple.yml/badge.svg?branch=develop)](https://github.com/sorairodesk/projectdeck/actions/workflows/apple.yml)
![Rust](https://img.shields.io/badge/Rust-axum%20%C2%B7%20SQLite-b7410e?logo=rust)
![Web](https://img.shields.io/badge/Web-Leptos%20(WASM)-7a4fb5)
![Apple](https://img.shields.io/badge/iPhone%20%C2%B7%20Mac-SwiftUI-f05138?logo=swift&logoColor=white)

**コーディングエージェントに任せた開発で、「今どれが動いていて、どれが自分の判断を待っているか」を1つの画面で見て、その場で答えるためのダッシュボードです。**

> **開発段階です。** 作者の環境で本番として毎日使いながら作っています。ライセンスは未設定（全権利留保）で、成熟した段階で付ける予定です。サポートはベストエフォートです。

![企画の看板。Todo・WIP・Review の列に作業のカードが並び、PR と CI の状態、優先度、エージェントの様子が出ている](docs/images/board-dark.png)

<p>
<img src="docs/images/mobile-dark.png" width="260" alt="スマホの幅の看板。列を切り替えるタブと、作業のカード、下のタブバー">
<img src="docs/images/reading-dark.png" width="520" alt="Issue と PR のタブ。企画ごとに作業が並び、行の右に列の名前が出ている">
</p>

画面は、作りもののデータで動かした見本のサーバーのものです（撮り方は「[画面のスクリーンショット](#画面のスクリーンショット)」）。

## 何ができるか

- **企画で束ねる**：企画ごとに複数のリポジトリの Issue・PR・CI を集め、列（カンバン）で進み具合を見ます。GitHub Projects の看板とは同期し、採用（Idea から Todo）を決めるのは利用者だけです（[docs/github.md](docs/github.md)）。
- **エージェントを動かす**：Claude Code の作業セッションを Issue ごとに起こし、送る・止める・再開する・分岐することができます。企画ごとに、エージェントの道具立て（[docs/agent-config.md](docs/agent-config.md)）と進め方（[docs/harness.md](docs/harness.md)）を選べます。
- **判断待ちに答える**：権限の確認とエージェントからの質問は、期限・既定・リスクの段階つきの「判断待ち」になり、Web とスマホで答えます。直してから承認することもできます。
- **統括 bot に任せる**：企画ごとの bot（dot）が状態を見回り、作業セッションを起こし、PR をマージキューに入れます。bot が指示として扱うものは決めてあります（[docs/trust-model.md](docs/trust-model.md)、[docs/bot-gateway.md](docs/bot-gateway.md)）。
- **CI の失敗を早く直す**：作業セッションが書いている PR の CI が落ちると、そのセッションにすぐ知らせて直させ、直しが回り続けるときは止めて利用者に聞きます。
- **止めずに入れ替える**：本番は新しい版を別のポートで立てて確かめてから入口を向け直し、だめならすぐ前の版へ戻します（[docs/release-switch.md](docs/release-switch.md)）。

## 現在地

- サービス・Web の画面・統括 bot・本番の版の切り替えは、作者の環境の本番で使っています。
- iPhone・Mac のアプリ（`apps/apple`）は、CI でビルドとテストまで確かめています。実機での確認はこれからです。
- egui の閲覧窓口（`deck-ui`）と画面の要素を選ぶ部品（`deck-pick`）は、テストと WASM のビルドまでで、実際の画面での確認はこれからです。
- 画面のスクリーンショットは、作りもののデータの見本のサーバーで CI が撮ったものです。本番のデータではありません。

crate ごとの詳しい範囲は、下の「[確認済みの範囲](#確認済みの範囲)」にあります。

## 仕組み

書き込みはサービス（`deck-service`）だけに寄せ、画面と bot は API を呼ぶだけにしています。エージェントのセッションはサービスが起こし、権限の確認や質問はサービスを通って判断待ちになります。

```mermaid
flowchart LR
  subgraph clients[画面と道具]
    web["Web<br/>deck-web（Leptos）"]
    apple["iPhone・Mac<br/>apps/apple（SwiftUI）"]
    cli[deck-cli]
    ext["ほかのエージェント<br/>（MCP の窓口）"]
  end
  entry["deck-entry<br/>決まったポートの入口"]
  service["deck-service<br/>HTTP API・書き込みはここだけ"]
  store[("deck-store<br/>SQLite")]
  sources["deck-sources<br/>GitHub・Slack・会話の記録"]
  agent["deck-agent<br/>セッションと統括 bot"]
  claude["Claude Code<br/>作業セッション・bot"]
  github[(GitHub)]

  web & apple & cli & ext --> entry --> service
  service --> store
  service --> sources --> github
  service --> agent --> claude
  claude -- "権限の確認・質問" --> service
```

### crate の依存

Cargo workspace で、crate ごとに役割を分けています。型は `deck-api` だけに置き、サービスと画面（Web・egui・Swift）が同じものを使います。

```mermaid
flowchart TD
  service[deck-service] --> store[deck-store]
  service --> sources[deck-sources]
  service --> agent[deck-agent]
  web[deck-web] --> pick[deck-pick]
  store & sources & agent & web & pick & ui[deck-ui] & cli[deck-cli] --> api[deck-api]
  entry[deck-entry]
  eval[deck-eval] --> service
  eval --> agent
```

| crate | 役割 |
|---|---|
| `deck-api` | サービスと画面が共有する API の型。I/O を持たない |
| `deck-service` | HTTP API の本体。書き込みはここだけ |
| `deck-store` | SQLite への保存、バックアップと復元 |
| `deck-sources` | 外（GitHub、Slack、コーディングエージェントの会話の記録）からの取得 |
| `deck-agent` | コーディングエージェントのセッションと統括 bot の管理 |
| `deck-web` | Web の画面（Leptos、CSR） |
| `deck-ui` | egui の閲覧窓口（Web と native の窓） |
| `deck-cli` | サービスの API を呼ぶ CLI |
| `deck-pick` | 画面の要素を選んで修正の指示を出す部品 |
| `deck-entry` | 決まったポートで待ち受け、今の版の deck-service へ中継する入口。ほかの crate に頼らない |
| `deck-eval` | ハーネスやモデルを変えたときに、同じ課題を回して前回と比べる（[docs/evals.md](docs/evals.md)） |

iPhone・Mac のアプリは `apps/apple` にあります（[apps/apple/README.md](apps/apple/README.md)）。Swift の API の型は deck-api の型から生成します。生成物（JSON Schema は `schema/api/`、見本 JSON は `tests/fixtures/api/`）は `DECK_API_BLESS=1 cargo test -p deck-api --test conformance` で作り直します。

## 詳しい説明

- [設定](#設定)：採用の判断、判断待ちの期限と失効、CI の直しの止めどころ、修正して承認、判断待ちのリスクの段階
- [判断待ちの答え方の集計](#判断待ちの答え方の集計get-v2attention-stats)、[MCP が文脈に入れる量の計測](#mcp-が文脈に入れる量の計測get-v2mcp-usage)
- [セキュリティの前提と API のトークン](#セキュリティの前提と-api-のトークン)
- [スマホのホーム画面から Idea を残す](#スマホのホーム画面から-idea-を残す)
- [確認済みの範囲](#確認済みの範囲)、[本番の版の切り替え](#本番の版の切り替え)、[開発の進め方](#開発の進め方)
- docs：[GitHub との分担](docs/github.md)、[データの形の互換](docs/data-compat.md)、[作業の区画](docs/lanes.md)、[ハーネスの回帰の比べ](docs/evals.md)、[見張りと記録](docs/observability.md)

## 設定

起動時の設定は JSON ファイルで渡します。雛形は [config.example.json](config.example.json) で、コピーして `config.json` を作り、自分の環境に合わせて書き換えます。必須は `bind`、`data_dir`、`host_id`、`worktree_root`、`projects` で、ほかは省けます（雛形には任意の項目も含めています）。知らない項目は書き間違いとして断ります。`config.json` と運用データはリポジトリに含めません。

GitHub の読み書きはサービスの PC の `gh` で行います。owner（利用者か組織）ごとに別のアカウントを使うときは、`github_accounts` に owner と `gh` の設定のフォルダ（`GH_CONFIG_DIR` に渡す絶対パス）を書きます。その owner のリポジトリと GitHub Projects の読み書き、その owner の Issue の作業用のセッション（サービスの PC で動くもの）がそのアカウントを使います。企画と Track のセッションと dot は、企画のリポジトリと GitHub Projects の owner で決めます。書いていない owner は、サービスの環境の `gh` のままです。フォルダには、`GH_CONFIG_DIR=<フォルダ> gh auth login` でログインしておきます（ないフォルダは起動のときにログで知らせます）。フォルダがないか、ログインが切れていると、そのアカウントを使う企画の作業は取れません（ほかの企画の作業は取れて、失敗は取得元の状態に出ます）。GitHub Projects との同期は、企画が使うアカウントの1つでも利用枠を調べられないか残りが少ないと、丸ごと止まります。雛形の `example-org` は、組織 `example-org` のリポジトリをそのフォルダのアカウントで読み書きする例です。

`gh` は `GH_TOKEN`・`GITHUB_TOKEN` があるとフォルダのログインより先にそれを使うため、フォルダを渡すコマンドとセッションでは、サービスの環境のこの2つを外します（フォルダを渡さない owner には、そのまま渡ります）。紐づけ先の owner のアカウントが分かれるセッション（複数の owner の作業や企画に紐づくもの）には、どのフォルダも渡さず、サービスの環境の `gh` のままにします（どの owner がそうなったかはログに出します）。

看板（GitHub Projects）の Status は、英語の名前（Idea、Todo、In progress・WIP・Review、Preview、Done）と日本語の名前（候補、採用・未着手か未着手、作業中、レビュー待ち、完了）を列として読みます。Deck に列のない「見送り」は、候補と同じ Idea にします。Deck から Idea に動かすときは「候補」を書きます。Issue を閉じたときは、ほかの列と同じく「完了」を書きます。1つの企画の看板やリポジトリ、Issue が読めなくても、ほかの取り込みは続きます。読めなかった分は前の値のまま残り、取得元の状態に失敗として出ます。

このため、フォルダを渡したサービスの PC のセッションの中では `GH_TOKEN`・`GITHUB_TOKEN` が見えません。そのセッションで動く MCP サーバーのうち、設定で `${GITHUB_TOKEN}` などを読むものには、トークンが渡らないことに気をつけてください（フォルダを渡さないセッションと、別の端末のセッションは今までどおりです）。

GitHub の Issue・PR・CI の全件の取得は `works_interval_secs`（秒。省くと1800、60以上）ごとに行います。これとは別に、Deck が起こした作業セッション（終わっていないもの）が書いている開いた PR だけは、`work_pr_interval_secs`（秒。省くと60）ごとに `gh pr view` で1件ずつ読み直し、CI の失敗を次の全件の取得を待たずにそのセッションへ知らせます。そういう PR がなければ `gh` を呼ばず、検査が全部終わった head は（push の直後は GitHub が古い head を返すことがあるので、続けて2回そう読めてから）、head が変わるか書いているセッションが動くまで読みません。検査の途中のまま30回続いた head は、5回に1回だけ読みます。merge か close を見つけたときは、全件の取得で取り込みます。1件の読み直しは GraphQL の利用枠を約1点使います。`0` にすると読み直さず（今までどおり全件の取得と GitHub の変化の調べだけ）、0 以外は15以上にします。

見せたくない作業フォルダは `exclude_dirs`（場所）と `exclude_names`（フォルダの名前）で除きます。`exclude_names` は次の場所に効きますが、名前の比べ方は場所ごとに違います。

- Vault の書類（画面の一覧・検索・読み書きと、クラウドの MCP の書類の一覧・`deck_state`・読み書き）：パスの要素のどれかが、その名前か `-<名前>` で終わる名前なら除きます。大文字と小文字は区別しません。フォルダだけでなくファイルの名前にも効き、ファイルは拡張子まで含めた名前で比べます（`company` を書くと、拡張子のないファイル `x-company` は除き、`company.md` は除きません）。
- 外のセッションの一覧：パスの要素のどれかがその名前と同じなら除きます（大文字と小文字は区別しません）。ほかに、`~/<名前>` の下と、remote の URL にその名前を含むリポジトリも除きます。さらに、パスの要素がその名前か `-<名前>` で終わる名前でも除きます。こちらの `-<名前>` の比べ方は大文字と小文字を区別します。

`exclude_bots`（bot の名前）を書くと、その bot のフォルダ（`~/.orca/bots/<名前>` など）を作業フォルダにした外のセッションも除きます。古い設定の `orca` の `exclude` と `exclude_bots` も読みますが、新しく書くなら `exclude_dirs` と `exclude_bots` へ書いてください（`orca` の `program` と `allow` はもう使いません）。

Orca の窓（`/v2/orca/*` と、Web・iPhone・Mac の Orca の画面）はなくなりました。Orca から Deck へ引き継ぐときだけ、読み取りだけの道具 `deck-orca-export` を使います。普段のビルドには入りません。

```sh
cargo run -p deck-sources --features orca-import --bin deck-orca-export -- --out /tmp/orca-export
```

bot と agent の一覧（`inventory.json`）、答えを待っている質問（`questions.json`）、会話（`conversations/<id>.json`）を書き出します。除く範囲は `--allow`・`--exclude`・`--exclude-name`・`--exclude-bot` で渡します。

書かなければ除かれないので、業務のフォルダなどは必ず書いてください。コードの中に除く名前の決め打ちはありません。

### 採用の判断（Idea から Todo）

候補（Idea）を採用・未着手（Todo）に上げるかは、利用者が決めます。bot（統括 dot）の `move_track` は Idea から Todo への移動を断り、Issue の「採用」ラベルで列が動くこともありません。

看板にない開いた Issue は、Deck が利用者に聞かずに看板に足します。Track につないでいれば Track の列、「見送り」ラベルがあれば足さず、ほかは候補です。看板にある項目の列は変えません。列を書く待ちが残っている項目にも触りません。GitHub Projects の取得が成功したあとにだけ動き、`github_projects_write` が `false` なら動きません。

### 判断待ちの期限と失効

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
| CI の直しを止めた知らせ（下の「CI の直しの止めどころ」） | なし | `hold` |

権限の確認と bot の書き込みの承認は、期限で許可しません。作業セッションの権限の確認は、入っている期限と `on_timeout` にかかわらず、開いてから10分（それより早い期限があればその期限）でいつも断ります。期限はサービスの定期整理（約10秒ごと）で当て、利用者の答えと同じ道で閉じるので、先に閉じたほうが勝ちます。期限で閉じた判断待ちは `resolution` が `expired` になり、答えの要約に「期限切れで既定」と出ます。

期限の近い判断待ちは、期限の2時間前に携帯の通知（ntfy）で1回だけ知らせます。開いてから期限まで6時間以上あったものだけで、権限の確認は対象外です。期限を過ぎると何が起きるか（待ち続ける・推す案で進める・取り下げる）も書きます。おやすみモードの夜は送らず、夜のあとも期限の前ならそのとき送ります。送った印は bot の記憶のフォルダの `attention_reminders.json` に残すので、版を切り替えても2回は送りません。

問いが前提にしているもの（コミットの SHA や書類の版）は `premise` に入れられます。`key=value` の形（例 `pr/123=abc123`）にすると、key ごとにまとめて失効させられます。問いを失効させる（`resolution` が `superseded`）のは、エージェントが明示したときだけです。

- `ask_user` の `replaces`：前の問い（自分が `ask_user` で出したものだけ）を失効させて出し直します。
- dot の `supersede_asks`：`attention` に渡した ID の問いを失効させます。`premise` には `key=value` を渡し、同じ key で value が違う開いた問いを失効させます。`premise` のない問い、key が違う問い、`key=value` の形でない `premise` の問いには触りません。自分の `ask_user` の問いでない ID（ほかのエージェントの問い、bot の書き込みの承認、権限の確認など）にも触りません。

同じ文・選択肢の問いでも `premise` が違えば、別の問いとして新しく開きます（前の問いは残ります。2つの PR に同じ文で聞くことがあるため）。同じ問い・同じ `premise` を、違う `deadline_minutes` か `on_timeout` で出し直したときは、前の問いを失効させて今の設定で出し直します（`hold` で出し直したのに前の `proceed` のまま進む、といったことを防ぎます）。どの場合も、失効させた問いの ID は `ask_user` の応答の `superseded`（`supersede_asks` も `superseded`）に返します。

### CI の直しの止めどころ

作業セッションの PR の CI が落ちると、Deck は書いているセッションに head ごとに1回知らせ、直して push し直してもらいます（知らせには、push の前に手元でフォーマット・lint・テストを通すよう添えます）。直しても落ち続ける PR で回り続けないよう、PR ごとに知らせた回数を数え、次のどれかに当たったら、セッションへの直しの知らせをやめて判断待ち（期限なし、`hold`）を開きます。判断待ちには、当たった条件、PR、落ちた検査を出します。

- 知らせた回数が `fix_loop_max_rounds`（省くと5、1〜50）に達したあとに、また新しい head が落ちた
- 続けて2つの head で同じ検査（落ちた検査の名前の集まり）が落ちた。検査の名前は `gh api` で head の check run と commit status から読みます（100件を超えても次のページまで読みます）。読めないとき、またはその head の検査がまだ出そろっていない（終わっていない check run か `pending` の commit status がある）ときは、その head ではこの条件を見ません。CI の失敗はほかの検査が動いているうちに分かることが多いので、出そろわないまま知らせた head は、そのあとの回（head が同じで CI が落ちたままのあいだ、1分おき）に検査を読み直し、出そろったところで1つ前の head と比べて、同じならそのときに止めます
- 最初の失敗の知らせから `fix_loop_max_minutes`（省くと120、5〜10080）分を過ぎてから、また新しい head が落ちた

検査は名前でしか比べません。1つの job で lint とテストをまとめて走らせるリポジトリ（このリポジトリの `test` job など）では、1回目は lint、2回目はテストと別の理由で落ちても同じ検査に見えるので、2回目の直しのあとで止まることがあります。そのときは判断待ちで「直しを続けさせる」を選んでください。

止めたあとは、head が変わってもセッションを再開しても、その PR の直しは知らせません。その PR のマージキューの失敗の知らせも送りません。判断待ちで「止めたままにする」を選ぶか、判断待ちを閉じた（dismiss）ときも、CI が通るか PR が閉じるまで止めたままです。数え直すのは、CI が通ったとき（新しく通った head なら、前に失敗を知らせていたセッションに「CI が通りました」を1回知らせます。同じ head の再実行で通ったときは知らせずに数え直します。どちらも判断待ちを失効させます）、PR が merge されたか閉じたとき（判断待ちを失効させます）、判断待ちで「直しを続けさせる」を選んだとき（今の失敗をもう一度知らせます）だけです。判断待ちの ID は `fix-loop:{owner}:{repo}:{番号}:{head の先頭12文字}` で、開けなかったときは次の回に開き直します。

知らせ済みの節目と数えた記録は `data_dir` の `pr-notices.json` に残します（保存先の SQLite には入れません）。再起動したあとの最初の回は、このファイルと比べて、前に知らせたものは送らず、再起動のあいだに現れた失敗は送ります。ファイルがないか読めないとき、またはファイルを書いた時刻（`saved_at`。動いているあいだは10分ごとに書き直します）が1時間より前のときは、前と同じく、その回に今ある節目を知らせ済みとして覚えるだけにします（古いときは数えた記録も捨て、開いている止めの判断待ちを失効させます）。

前の版に戻すときの注意：前の版は設定の知らない欄を受け付けない（`deny_unknown_fields`）ので、`fix_loop_max_rounds`・`fix_loop_max_minutes` を書いた設定では起動しません。戻す前にこの2つの欄を消してください。`pr-notices.json` は前の版では読まれず、残っていてもかまいません。

### 修正して承認と、選択肢ごとの影響

却下して出し直してもらう往復を減らすため、直してから承認できます（#153）。

- bot とクラウドのエージェントが `ask_user` で出した選択肢の問いは、「修正して承認する」で案を選び、直してほしいことを添えて答えられます（答えは `choice` の `edits`）。bot には答えの知らせで、クラウドのエージェントには `get_answers` の `answer.edits` で届き、出し直さずにそのとおり直して進めます。そのまま選ぶのは今までどおり1タップで、直した答えは確かめてから送ります
- 作業セッションの権限の確認は「修正して許可」で入力（JSON）を直して許可できます（答えは `allow` の `edited_input`）。Claude Code には直した入力を `updatedInput` で返して実行させます。直した入力は「以後も許可」にしません。直せるのは見せた入力の値だけで、欄を足す・消す・型を変える修正は受けません。直した入力は Deck が段階分けし直し、設定（`risk_policy`）で断る段階や、見せた入力より上の段階になる修正は受けません（拒否して出し直してもらいます）。段階が下がったときは、実際に行った段階を答えの `edited_risk` に残します
- bot の書き込みの承認は、文の欄（Track の題、動かす理由、作業の指示、送る本文、Issue の題と本文）だけ直して許可できます。企画・Track・送り先などほかの欄は変えられません。直した内容で行い、結果の知らせにもその内容を載せます
- 「使っていいよ」の頼みと、前の版の main へ進めるかの問いは直せません。直せる判断待ちは表示の `can_edit` が `true` です

開いている権限の確認には、許可すると起きること（表示の `impact`：触るファイル、実行するコマンド、外への送り先、`Edit`・`Write` などの変更の見本）を入力から読み取って添えます。コマンドの送り先（URL のホスト、`git push`、`gh`、`ssh`・`scp`・`rsync` のホスト、`npm publish`・`cargo publish`）は字面から読み取れた分だけです。変更の見本は片側40行・2000文字、3件までで切り、残りの件数は `more_diffs` に入れます。`ask_user` には `impacts` で案ごとの影響（触るファイル・外への送り先・費用・所要時間）を添えられ、問いの下に「選択肢ごとの影響」として一覧で出ます（問いの文に足すので、前の版の画面とアプリにも同じ文が出ます。一覧全体で2000文字まで）。

答えの種類（`choice`・`allow`）と保存の形は変えず、修正の中身は足した欄に入れます。前の版は修正のない答えとして読みます。

### 判断待ちのリスクの段階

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

#### 自分のブランチの push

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

クラウドのエージェント向けの MCP（`cloud_mcp`）は、これとは別のトークン（画面の「クラウド接続」で発行）で守っています。

Duet・Muse など利用者が許可したエージェントが bot と話す窓口も `/mcp-cloud` にあり、送り手ごとのトークンで入ります。bot が指示として扱うものと拾う Issue の決まりも含めて、[docs/bot-gateway.md](docs/bot-gateway.md) にあります。GitHub とどちらが何を決めるかと、何が実装の許可になるかは [docs/trust-model.md](docs/trust-model.md) にあります。

掲示板（`cloud_mcp.board`）の対象は `repo`（`owner/name`）の1リポジトリだけで、コードに決め打ちのリポジトリはありません。クラウドのエージェントが Issue を作るときに付けてよいラベルは `labels` の許可リストだけ（省くと付けられない）で、見直しと利用者だけが付けるラベルの名前は `confirmed_label`・`adopted_label`（省くと `確認済み`・`採用`）、見直しで外す候補のラベルは `candidate_label`（省くと `候補`）で変えられます。

掲示板（`cloud_mcp.board`）の Issue の題と本文は、クラウドのエージェントが書いたものをそのまま GitHub に書きます。仕事先や取引先の名前などを消したり置き換えたりする仕組みはありません（`exclude_names` も掲示板には効きません）。載せてはいけない名前があるなら、クラウドのエージェントへの指示（routine のプロンプトなど）の側で書かせないようにし、掲示板のリポジトリは非公開にしてください。

掲示板の見直しの命令（`cloud_mcp.board.review.command`）は、`timeout_minutes` の分（1以上）を過ぎても終わらなければ打ち切ります。`timeout_minutes` を省くと 30 分で打ち切ります（以前は省くと打ち切りませんでした）。長くかかる見直しを回すなら、`timeout_minutes` を大きく書いてください。打ち切るときは命令をプロセスグループごと止めるので、包みのスクリプトが起こした `claude -p` なども残りません。

## スマホのホーム画面から Idea を残す

Web の画面（`/web/`）の `#/ideas/new` を開くと、Idea の画面が一言の入力欄に焦点を置いた形で開きます（中身は下のタブの「Idea」と同じ画面で、保存の流れも同じです）。音声で残すときは、端末のキーボードのマイク（OS の音声入力）で話します。Deck は文字起こしをしません。入った文は欄の中で直してから「保存」を押します（誤認識をそのまま残さないため）。

- Android（Chrome）：Deck をホーム画面に追加しておくと、アイコンを長押しして出る「Idea を残す」から開けます（Web App Manifest の `shortcuts`）。
- iOS（Safari）：アイコンの長押しのショートカットは出ません。代わりに、Safari で `http://<サービスのアドレス>/web/#/ideas/new` を開き、共有 →「ホーム画面に追加」で、この URL を Deck とは別のアイコンとして置きます。そのアイコンから1タップで入力欄が開きます。iOS の版によって、追加したアイコンが Deck の最初の画面を開くときは、ショートカット App の「URL を開く」でこの URL を開くショートカットを作り、ホーム画面に置きます（こちらは Safari で開きます）。
- iOS は、触れずに置いた焦点ではキーボードを出しません。開いたら、いちばん上の入力欄を1回触ってからマイクを押します。

## 確認済みの範囲

- `deck-api`（API の型、I/O なし）が入っています。型の単体テストと準拠テスト（JSON Schema・見本 JSON・Swift ルートの生成物が型と一致すること、見本が Schema に合うことを検査）がローカルで通ることまで確認しています。CI でも同じテストを回します。生成した Swift の型は、CI で生成し直して食い違いがないことと、DeckKit のテストを確かめています
- `deck-cli`（サービスの API を呼ぶ CLI）が入っています。テストは仮の HTTP サービス相手までで、実サービスとはまだつないでいません。接続先の既定は `http://127.0.0.1:18765` で、`--server` 引数と環境変数 `PROJECT_DECK_URL` で変えられます。TLS は入れていないので HTTP 専用です（LAN や tailnet など信頼できる経路での利用を前提にしています）
- `deck-agent`（コーディングエージェントのセッション管理）が入っています。単体テストと、偽の `claude` / `ssh` スクリプト相手のテストが通ることまで確認しています。本物の claude を呼ぶテスト（`--ignored`）と、SSH での起動を本物の端末で確かめることは未実施です
- `deck-pick`（画面の要素を選んで修正の指示を出す部品）が入っています。単体テストと WASM ビルド（CI でも確認）までで、実際のブラウザでの動作は未確認です。別のオリジンの画面に付ける単体 bundle（`crates/deck-pick/build.sh`）も入っています
- `deck-store`（SQLite への保存、バックアップ・復元・復元の確かめ・古い写しの片付け、旧形式の保存先からの移行、管理コマンド `deck-store-admin`）が入っています。単体テストと、一時フォルダに作った保存先・旧形式の見本相手のテストが通ることまで確認しています。Idea の Markdown 保存、Vault 索引、アイコン・添付・ピック画像のファイル保存も含みます（画像などの SQLite の外のファイルは `deck-store-admin backup-files` で別に写します。定期のバックアップは [docs/release-switch.md](docs/release-switch.md#定期のバックアップ)）。本番でサービス（deck-service）と組み合わせて使っています
- `deck-sources`（GitHub・コーディングエージェント・Slack からの取得と、Issue 作成などの限られた書き込み）が入っています。単体テストと、偽のコマンド・一時ディレクトリ相手のテストが通ることまで確認しています。本物の `gh` / `claude` と本物の会話記録を読むテスト（`--ignored`）は未実施です。見せたくない作業フォルダの除外は既定では空で、設定で場所と名前を渡す形にしています。設定しなければ、そのフォルダの会話も画面に出ます（設定は deck-service が読みます）
- `deck-ui`（egui の閲覧窓口。Web（WASM）と native の窓（`deck-window`、feature `window`）の両方）が入っています。単体テストと WASM 向けのビルド確認までで、実画面での表示や実サービスとの接続は未確認です。Web 版は同じオリジンへ接続し、native の窓は接続先の既定が `http://127.0.0.1:18765` で、引数と環境変数 `PROJECT_DECK_URL` で変えられます。TLS は入れていないので HTTP 専用です
- `deck-web`（Leptos の CSR の Web 画面）が入っています。単体テストと WASM ビルドを CI で確かめ、本番でサービスにつないで使っています。配信物は `crates/deck-web/build.sh` で作ります（書類のエディタ Monaco Editor はビルド時に取得し、取れない場合は簡易の編集欄になります）
- `deck-service`（HTTP API の本体）が入っています。単体テストと、fake の取得元・保存先相手の API テストが通ることまで確認しています。本番で本物の `gh`・`claude` と画面につないで使っています。待ち受けは loopback と `100.64.0.0/10`（Tailscale が使う範囲。CGNAT と共用で、tailnet だけには限りません）のアドレスだけに制限しています。API のトークンは任意で、設定方法は「セキュリティの前提と API のトークン」を見てください
- 本番の版の切り替え（`deck-entry` と `deploy/deckctl`）は、手元の一時フォルダで、偽の systemctl を相手に「待機の起動での確認 → 切り替え → 戻し」と、切り替えの間も入口への要求が失敗しないことまで確認しています。本番でも systemd のもとで切り替えと戻しに使っています

## 画面のスクリーンショット

上の画像は、見本のサーバーを作りもののデータで動かし（`cargo run -p deck-service --example dev_server -- --sample`）、画面の debug のビルドを Chrome で開いて撮ったものです。企画・リポジトリ（`example/…`）・Issue の番号はすべて作りものです。

撮り直すときは、GitHub Actions の「Screenshots」（`.github/workflows/screenshots.yml`）を手で回し、成果物の画像を `docs/images/` に入れ直します。撮る画面は `crates/deck-web/a11y-browser/shots.mjs` で決めています。

## 本番の版の切り替え

本番は、新しい版を別のポートで立てて確かめてから入口だけを向け直す形で、数秒のメンテナンスで入れ替え、だめならすぐ前の版へ戻します。手順は [docs/release-switch.md](docs/release-switch.md)、データの形を変えるときの決まりは [docs/data-compat.md](docs/data-compat.md) です。

## 開発の進め方

- ブランチは `main` / `develop` / 作業ブランチの3層です。作業ブランチは develop から切り、PR で develop へ入れます。develop で動作確認が取れたものを main へ上げます
- フォーマットは rustfmt（設定はリポジトリ直下の `rustfmt.toml`）で統一し、CI でチェックします
- CI（GitHub Actions）ではフォーマットチェック、ドキュメントのビルド確認、Clippy、テスト、依存の脆弱性チェック、カバレッジ計測、deck-api・deck-pick・deck-ui・deck-web の WASM ビルド確認、Swift の型の照合と iPhone・Mac のアプリのビルドが走ります。必須のチェックが通らないと develop / main へは入れません。develop 向けの PR は、必須のチェックが通ると自動で merge されます
- release のビルドは毎日1回、定期の CI で確かめます。Actions は commit の SHA に固定し、版の更新は Dependabot が PR で出します

```bash
cargo fmt --all
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```
