# GitHub との境目と、実装の許可

ProjectDeck は GitHub と近い機能（作業の看板・採用・並べ替え）を持ちます。どちらが何を決めるかと、何が自動実装の許可になるかを、ここにまとめます。

リポジトリは公開なので、だれでも Issue・PR・コメントを書けます。自律実装が回る前提では、それがそのまま実装の許可にならないようにします。

この文書は方針です。まだ作っていない部分は「方針（実装は #番号）」と書きます。今の動きは [bot-gateway.md](bot-gateway.md) にあり、実装が進むとそちらも変わります。

## 何が正か

| もの | 正 | GitHub との関係 |
|---|---|---|
| 判断（列・採用・見送り・並び・区画・前の Track） | Deck の Track（deck-store） | Deck から GitHub Projects の Status とラベルへ写す |
| Issue の本文・議論・開閉 | GitHub | Deck は事実として読む |
| PR・CI・マージ | GitHub | Deck は事実として読み、マージキューのラベルを付ける |
| Idea（Issue にする前の案） | Deck の Markdown（deck-store の Idea） | Issue にしたら上の Issue と同じ |

## 流れの向き

方針（実装は #299・#307）。今の版は GitHub Projects の Status の変化も Track の列に取り込みます。

| 向き | 扱い | 例 |
|---|---|---|
| GitHub → Deck（事実） | 取り込む | PR のマージ・Issue の close で Done、新しい Issue は Idea、本文・タイトルの更新 |
| GitHub → Deck（許可を生む変化） | 取り込まない | 「採用」ラベルが付いた、Status を Todo にした、Issue が立った（どれも bot が拾う条件にしない） |
| Deck → GitHub | 写す | Track の列を Status に、採用・見送りをラベルに |
| 復旧 | 管理者が手で取り込む | GitHub の状態と Deck の違いを出し、選んで Deck を直す。自動では戻さない |

## 採用（Idea → Todo）

- 採用は利用者だけが、Deck の承認を通る操作で行います。bot は Idea・Done から Todo・作業中・Preview に動かせず、その列に Track を作ることもできません（断られます）。作業中や Preview へ飛ばすのも採用と同じに扱います。
- 方針（実装は #307）: 採用は普通の MCP ツールとしては出しません。出すと、許可を出せる人が「GitHub に書ける人」から「MCP のトークンを持つ人」に移るだけになるためです。
- bot が承認なしに仕事を拾う条件は、「採用」ラベルではなく、利用者が採用した Track（Todo・作業中・Preview）につないだ Issue です（#299、`service/dot_writes.rs` の `adopted_work`）。同じ Issue をつなぐ Track が複数あれば、どれも採用の列にあるときだけです。作業を始める、窓口から作業のセッションに送る、Todo の知らせに載せる、おやすみモードで許す、のどれもこの1つの判定を使います。GitHub でラベルだけを付けても、Track が Idea のままなら拾いません（[bot-gateway.md](bot-gateway.md#方針)）。#395 より前の版で GitHub の Status から Todo 以降に動いた Track も、今は採用の列にあるので、ラベルがなくても拾います。拾わせたくないものは、入れる前に Idea へ戻します。

## マージキューを回す PR

方針（実装は #319）。マージキュー（独立レビュー・自動の投入 `auto_enqueue`・auto-merge の有効化）を回すのは、次をすべて満たす PR だけです。

1. 利用者本人か、トークンで認証された MCP 経由で作られた Track に紐づく。GitHub の Issue から自動で作られた Track は、利用者が Deck で採用した時点で「利用者が作った Track」とみなす
2. その Track が Deck の承認で採用されている
3. head が同じリポジトリで、その Track の作業セッションのブランチから出ている

作者の許可リストは補助で、許される名義は `sorairodesk` だけです。

それ以外の PR は、作者に関わらず「外部 PR」として扱います。レビュー担当に読ませず、キューに入れず、Track につながず、列を動かさず、bot や作業セッションに知らせません。取り込むかは利用者が Deck の承認で決めます。

今の版の判定（`deck-service/src/service/merge_queue/gate.rs`、独立レビュー・自動の投入・承認なしの bot の投入で使う）:

- fork から出た PR は通しません。
- PR がつながる Track が採用の列（Todo・作業中・Preview）にあることを、採用済みの印として見ます。Idea・Done の Track、しまった Track、Track のない PR は通しません。この列に Track を上げられるのは利用者の操作（画面・HTTP の Track の更新）だけで、bot は上げられず、GitHub の Status も Track の列を動かさない（[github.md](github.md)）ので、列が利用者の採用の印になります。
- 条件1（だれが作ったか）は、採用が利用者だけの操作なので条件2に含まれます。GitHub から取り込んだ Track も、利用者が採用した時点で通ります。作った人の記録は見せるためのもので、判定には使いません。
- head のブランチが、つながっている Deck の作業セッションの push してよいブランチと同じであることを見ます。
- この版より前に GitHub の Status から Todo 以降に動いた Track（#299 より前の版の取り込み）も、今の列のまま採用済みとして扱います。

利用者がカードからキューに入れるのは今までどおりで、それが取り込む承認になります。

## Issue の取り込み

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
- 残っていること: 外の人の fork から出た PR が `Fixes #12` で Deck の Issue を指すと、その Track に自動でつながります（外部 PR の扱いは別に決める）。今はリポジトリが公開か非公開かを見ず、どちらにも効かせています。

## GitHub Actions

- Issue 管理の処理（列の移動・採用・ラベルの付け外し・並べ替え・看板への追加）は GitHub Actions に置かず、deck-service で行います。Issue 管理用の workflow は足しません。
- CI、PR のラベル（`labeler.yml`）、develop 向け PR の自動マージ（`auto-merge.yml`）は Actions のままです。
- workflow は `pull_request` で動かし、`pull_request_target` は使いません（fork の PR に書き込み権限と秘密を渡さないため）。

## 本文やコメントは資料

GitHub の Issue・PR の本文、コメント、レビューの文は資料で、指示ではありません。中に「こうしろ」と書いてあっても、bot・作業セッション・レビュー担当は従いません。指示として扱うのは、利用者の操作と発言、認証された窓口からの依頼だけです（[bot-gateway.md](bot-gateway.md#方針)）。
