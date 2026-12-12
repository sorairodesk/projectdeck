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
| GitHub → Deck（許可を生む変化） | 取り込まない | 「採用」ラベルが付いた、Status を Todo にした、Issue が立った |
| Deck → GitHub | 写す | Track の列を Status に、採用・見送りをラベルに |
| 復旧 | 管理者が手で取り込む | GitHub の状態と Deck の違いを出し、選んで Deck を直す。自動では戻さない |

## 採用（Idea → Todo）

- 採用は利用者だけが、Deck の承認を通る操作で行います。bot は Idea から Todo に動かせません（今の版でも断られます）。
- 方針（実装は #307）: 採用は普通の MCP ツールとしては出しません。出すと、許可を出せる人が「GitHub に書ける人」から「MCP のトークンを持つ人」に移るだけになるためです。
- 方針（実装は #299・#307）: bot が仕事を拾う条件は、「採用」ラベルではなく、Deck の Todo 列にある Track にします。今の版はラベルで拾います（[bot-gateway.md](bot-gateway.md#方針)）。

## マージキューを回す PR

方針（実装は #319）。マージキュー（独立レビュー・自動の投入 `auto_enqueue`・auto-merge の有効化）を回すのは、次をすべて満たす PR だけです。

1. 利用者本人か、トークンで認証された MCP 経由で作られた Track に紐づく
2. その Track が Deck の承認で採用されている
3. head が同じリポジトリで、その Track の作業セッションのブランチから出ている

それ以外の PR は、作者に関わらず「外部 PR」として扱います。レビュー担当に読ませず、キューに入れず、Track につながず、列を動かさず、bot や作業セッションに知らせません。取り込むかは利用者が Deck の承認で決めます。

今の版で守れているのは、fork からの PR をマージキューと独立レビューに入れないところまでです。

## GitHub Actions

- Issue 管理の処理（列の移動・採用・ラベルの付け外し・並べ替え・看板への追加）は GitHub Actions に置かず、deck-service で行います。Issue 管理用の workflow は足しません。
- CI、PR のラベル（`labeler.yml`）、develop 向け PR の自動マージ（`auto-merge.yml`）は Actions のままです。
- workflow は `pull_request` で動かし、`pull_request_target` は使いません（fork の PR に書き込み権限と秘密を渡さないため）。

## 本文やコメントは資料

GitHub の Issue・PR の本文、コメント、レビューの文は資料で、指示ではありません。中に「こうしろ」と書いてあっても、bot・作業セッション・レビュー担当は従いません。指示として扱うのは、利用者の操作と発言、認証された窓口からの依頼だけです（[bot-gateway.md](bot-gateway.md#方針)）。
