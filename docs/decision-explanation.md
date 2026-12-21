# 判断の説明パック（#246）

判断待ちを閉じた時点で、利用者に見せた内容と確定した操作を、1つの固定したパックとして保存先（SQLite）に残す機能です。あとから「何を見て、何を選んだか」を、画面の今の表示ではなく保存した内容から確かめられます。

既定のビルドでは何も変わりません。有効にできるのは、有効化に対応したビルドで、利用者が区分を明示して ON にしたときだけです。

## 何を残すか

- 提示版：利用者に見せた問い、選択肢、推奨、期限、材料の抜粋を、見せた時点の形で固定したもの。ハッシュを付けて保存します。
- 正式パック：人の回答と見送りを確定した操作です。答え、選んだ選択肢の鍵、理由、閉じた出来事の rev、提示版との対応を、閉鎖と同じトランザクションで保存します。
- 訂正：パックの内容は書き換えず、後日の訂正を別の行で足します。
- 閉鎖の原因：人の回答・見送りに加えて、夜間の決定、期限切れ、前提の失効、置き換え、整合性の監査の修復を、原因（`user_answer`、`user_dismiss`、`overnight`、`judgment_timeout`、`stale_premise`、`superseded`、`repair`）として残します。人の回答と見送りにだけパックが付きます。
- 答えの知らせの未配信印：頼んだ dot への答えの知らせを、確定と同じトランザクションで記録し、配信できたら済みにします。

保存先に足す表は次の8つです（移行 V42）。

- `decision_presentations`
- `decision_explanation_packs`
- `decision_explanation_corrections`
- `decision_explanation_scopes`
- `decision_scope_enrollments`
- `decision_explanation_receipts`
- `decision_closure_causes`
- `decision_answer_deliveries`

既存の判断待ちと旧控え（`decision-packs.jsonl`）は移しません。

## 有効にする条件と手順

1. 有効化に対応したビルドを使います。`deck-service` を `decision_explanation_ordinary_enrollment` の feature つきでビルドします。feature は `deck-store` の同名の feature へ転送されます。片方だけ有効な構成は、コンパイルで断ります。
2. 企画ごとに区分を ON にします。許可しているのは `ordinary_answer_attention`（通常の質問と選ぶ判断）だけです。

   ```
   PUT /v2/projects/{project}/decision-explanation
   {"changes": [{"scope": "ordinary_answer_attention", "enabled": true, "expected_revision": 0}]}
   ```

   `expected_revision` は直前に読んだ設定の revision です。食い違うと 409 になり、何も変わりません。
3. ON にしたあとに統括 dot が新しく出した質問だけが、正式パックの対象（登録済み）になります。ON の前から開いている質問は対象にしません。OFF のあいだに出した質問も対象外です。ON にし直すたびに世代が進み、前の世代の登録は対象外になります。
4. 画面（deck-web）は、対象の質問に印（`display.explained`）が付いて届くので、提示版を取って見せ、その版の ID をつけて答えます。対象外の質問は従来の表示と回答のままです。

## ON にした後の戻し方

区分を初めて ON にした取引で、保存先の `min_reader` をこの移行の版に上げます。OFF にしても下げません。そのため、前の版のサービスは、ON にした保存先を開けません。

前の版へ戻すときは、ON にする前に取った写し（`backups/deck-v<n>-*.sqlite3`）から保存先を復元します。写しのあとの書き込みは失われます。一度も ON にしていない保存先は、前の版でも開けて書けます。`docs/data-compat.md` も参照してください。

## 409 と 422 の意味

- 422 `decision_scope_not_supported`：許可リストにない区分、またはこのビルドが有効化に対応していないときに、設定を断ります。設定は変わりません。
- 409 `decision_presentation_required`：登録済みの質問に、提示版なしの従来の回答が来ました。提示版を見せて `explained-answer` で答えます。
- 409 `decision_presentation_stale`：見せた提示版が今の版ではない（古い、未知、版 ID なし）。提示し直して見せ直します。
- 409 `decision_scope_route_conflict`：登録済みの質問が、専用の回答経路（昇格、dot の書き込みの承認など）に入ろうとしました。正式パックの対象にならない経路です。
- 409 `decision_not_enrolled`：登録されていない質問に提示版を求めました。画面は従来の回答欄を出します。
- そのほかの 409：設定の revision の食い違い、すでに閉じた質問への回答、保存条件の競合です。

## ON のときに答えられない画面

対象の質問に答えられるのは、提示版を見せて答える deck-web だけです。iPhone・Mac のアプリ、CLI、egui（deck-ui）は従来の回答の道を使うので、対象の質問には 409 `decision_presentation_required` になり答えられません。ON にする前に、答える画面が deck-web で足りるかを確かめてください。

## 提示版のハッシュが壊れた判断

保存した提示版やパックのハッシュが合わない判断は、内容を照合できないため、パックを読み出せず、答えるための提示もできません。その区分を OFF にするまで、その判断には答えられません。OFF にすると従来の道で答えられます。
