# 区画の表

同じファイルを触る作業を同時に走らせないための、区画（`lanes`）の名前とファイルの範囲です。Deck の区画のロック（`crates/deck-service/src/service/lane_lock.rs`）は、Track に書いた区画の名前だけを見ます。どのファイルがどの区画かは、この表で決めます。

- 統括の dot は、作業を始める前にこの表を読み、作業で触るファイルの区画を `create_track` か `start_track_session` の `lanes` に書きます。区画の名前は表のとおりに書きます（英小文字・数字と `_` `.` `-`、40 文字まで）。
- 区画の分け方は、構成の計画（deck-service を責任ごとの区画に分ける案）にそろえています。リファクタでファイルを動かしたり分けたりしたときは、同じ PR でこの表も直します。

## 見込みと確定（#309）

区画は2段階で付けます。

- **見込み:** Idea を見直すときに、Issue に `area:<区画>` ラベルを付けます（区画の名前は下の表のとおり）。Deck はつないだ Issue のラベルを読み、Track のカードに見込みの区画と、区画が重なる採用済み（Todo・作業中・Preview）の Track を出します（`crates/deck-service/src/service/lane_plan.rs`）。ラベルがないときは、Issue の本文に出てくるファイルの道のり（`crates/…`・`apps/…`・`docs/…` など、拡張子のあるもの）をこの表で区画に直して見込みにします（#309）。表は merge 先のブランチのもの、本文は15分おきに、更新された Issue だけを1回に10件まで読みます（merge の順番待ちに入れたリポジトリだけ。しまった・Done・確定の区画のある Track は読みません）。GitHub のファイルへのリンクは道のりの部分を数え、ほかの URL と `/` のない直下のファイルは数えません。表に載っていない deck-service のファイルは `core`、deck-web のファイルは `web.shell` として数えます（区画の外の見張りと同じ）。この見込みもロックには使わず、GitHub にラベルも書きません。重なりがなければ、採用しても並列に走れる見込みです。
- **確定:** 作業を始めるときに、触るファイルを見て `create_track` か `start_track_session` の `lanes` に書きます。リファクタの Issue（`refactor` と `lane:<区画>` ラベル）は、取り込みのときに `lane:` ラベルから確定します。区画のロックは、この確定した区画だけで行います。
- `area:` ラベルは見込みを見せるためだけに読み、ロック・採用・作業の開始には使いません。ラベルを付け外ししても、Deck の動きは変わりません。表にない名前（`area:deck-service` のような crate の名前）も見込みとしては出ます。見込み同士では重なりますが、確定の区画（表の名前）とは重なりません。`area:` ラベルは、今は利用者か Issue の整理（Muse など）が GitHub で付けます（dot に付けるツールはありません）。bot は `deck_state` の Track の `planned_lanes`・`lane_overlaps` で見込みと重なりを読めます。`区画:推定` ラベルは、タイトルから推し量って付けた見込みの印です。

## 読み方

- 1つのファイルは1つの区画に入ります。範囲が重なるときは、**より細かい範囲**の区画に入ります（例：`crates/deck-agent/src/dot.rs` は `agent` ではなく `dot`）。
- `deck-service` の範囲は `crates/deck-service/` からの道のりで書きます。
- `x.rs` と書いたときは、同じ名前のフォルダ `x/` の中も含みます（例：`src/service/merge_queue.rs` は `src/service/merge_queue/` も含む）。ただし `x/` の中のほかのファイルを表に書いているときは含みません（例：`src/service.rs` は `src/service/` を含まない）。
- `crates/deck-service/tests/api/<名前>.rs` は、deck-service の `src` の中の同じ名前のファイルの区画に入ります。表に別に書いたものは、表のとおりです。
- deck-service の中で、表にないファイルは `core` に入ります。
- 作業が複数の区画を触るときは、触る区画をすべて書きます。分からないときは多めに書きます。
- 表にないファイルを触るときは、いちばん近いフォルダの区画を書きます。新しいファイルを足したら、この表にも足します。表に載っていないファイルが新しく増えると、CI の `format` の job が落ちます（`.github/scripts/lanes_unlisted.py`、#568）。

## 自動マージを入れたあとは、develop を取り込み直さない

develop 向けの PR は、必須のチェックが通っていれば、develop より古くても入ります。develop を取り込むのは、衝突したときと、develop の変更が要るときだけにします（[develop は入ったあとの検査で守る](github.md#develop-は入ったあとの検査で守るgithubscriptsdevelop_cipy)）。`auto-update` ラベルは使わなくなりました。

## merge のコミットに署名の行を残さない

squash merge で本文を渡さないと、GitHub が PR のコミットの作者を `Co-authored-by:` として足します。クラウドのセッションのコミットは作者が Claude なので、そのまま入れると develop のコミットに署名の行が残ります。

- **自動マージ：** `auto-merge.yml` が本文を付けます（`.github/scripts/squash_message.py`。署名の行だけを除き、人の `Co-authored-by:` は残します）。本文なしで有効にされたものも付け直しますが、検査がもう通っている PR は、有効にしたその場で入るので間に合いません。
- **Deck が有効にするとき：** Deck も同じ決まりで作った本文を渡します（`crates/deck-sources/src/squash_body.rs`）。決まりを変えるときは、`squash_message.py` と両方を直します。
- **自分で有効にする・merge するとき：** 本文を渡します。

```sh
python3 .github/scripts/squash_message.py <PR の番号> --repo sorairodesk/projectdeck > /tmp/body.md \
  && gh pr merge <PR の番号> --auto --squash --body-file /tmp/body.md   # 自動マージを有効にする
python3 .github/scripts/squash_message.py <PR の番号> --repo sorairodesk/projectdeck > /tmp/body.md \
  && gh api -X PUT repos/sorairodesk/projectdeck/pulls/<PR の番号>/merge -f merge_method=squash -F commit_message=@/tmp/body.md   # その場で merge する
```

`gh pr merge` が使えないクラウドのセッションでは、自動マージは `gh api -X PUT repos/sorairodesk/projectdeck/pulls/<PR の番号>/ccr/auto_merge -f merge_method=squash -F commit_message=@/tmp/body.md` で有効にします。

もう入ったコミットは書き換えません。

## 区画を持たなくてよい変更

次の変更だけなら、そのファイルの区画を書かなくてかまいません。行を足すだけの変更で、ぶつかっても直しやすいからです。それ以外の変更が1行でもあれば、区画を書きます。

- 自分の区画のファイルを読み込む宣言（`mod`・`pub use` の行）を、`src/lib.rs`・`src/service.rs`・`tests/api/main.rs` などに足す
- 自分の区画のルートを `src/http/mod.rs` に登録する行を足す
- この表（`docs/lanes.md`）の、自分の区画の行を直す

## 共有の区画

どの機能の作業からも触ることがあり、壊れると全体に響く所です。ほかの区画と同じく、同時に1つの Track だけが持てます。

| 区画 | 範囲 | 持つ作業 |
|---|---|---|
| `api` | `crates/deck-api/**`、`schema/api/**`、`tests/fixtures/api/**`、`typeshare.toml`、`apps/apple/DeckKit/Sources/DeckKit/Generated/DeckApi.swift`、`apps/apple/DeckKit/Sources/DeckKit/Generated/DeckRoute.swift` | 画面と外の口が使う型（契約）と、その生成物（JSON Schema・見本・Swift の型）。型を足す・変える作業は、先にこの区画の契約の PR を出す |
| `store.schema` | `crates/deck-store/src/sqlite/schema.rs`、`docs/data-compat.md` | 保存の形と版（DB の版、`MIN_READER`）。読み書きの形を変える作業 |
| `docs` | `docs/**`（ほかの区画に書いたものを除く）、`README.md` | 文書 |
| `ci` | `.github/**`、`docs/release-material.md`、`Cargo.toml`（リポジトリの直下の）、`Cargo.lock`、`rustfmt.toml`、`.editorconfig`、`.gitignore` | CI と、依存の追加・更新（`Cargo.lock` が変わる作業） |

この表（`docs/lanes.md`）は `docs` に入ります。ただし自分の区画の行を直すだけなら、上の「区画を持たなくてよい変更」のとおりです。

## deck-service の区画

| 区画 | 責任 | 範囲（`crates/deck-service/` から） |
|---|---|---|
| `core` | 土台：起動、設定、エラー、時刻、ロック、出来事の記録と配信、API トークン、上限、版の切り替えのドレイン | `src/lib.rs`、`src/bin/**`、`src/service.rs`、`src/base.rs`、`src/hidden.rs`、`src/auth.rs`、`src/limits.rs`、`src/perf.rs`、`src/service/perf_watch.rs`、`src/client_addr.rs`、`src/media.rs`、`src/activity.rs`、`src/progress.rs`、`src/config.rs`、`src/codex_setup.rs`、`src/agent_config.rs`、`src/harness.rs`、`src/service/harness.rs`、`src/doctor.rs`、`src/service/activity.rs`、`src/service/drain.rs`、`src/service/integrity_watch.rs`、`examples/**`、`Cargo.toml`（deck-service の）、`schema/harness.json`（リポジトリの直下の）、`tests/api/main.rs`、`tests/api/common/**`、`tests/api/limits.rs`、`tests/api/auth.rs`、`tests/api/drain.rs`、`tests/api/perf_watch.rs`、`tests/api/large_state.rs` |
| `projects` | 企画と作業：企画・Issue・PR の取得と保持、Idea から Issue、Idea の一括の判定、GitHub Projects との同期 | `src/service/projects.rs`、`src/service/ideas.rs`、`src/service/idea_judgments.rs`、`src/http/idea_judgments.rs`、`tests/api/idea_judgments.rs`、`src/service/icon_suggest.rs`、`tests/api/icon_suggest.rs`、`src/service/board_sync.rs`、`src/service/work_prs.rs`、`src/service/work_column.rs`、`src/project_registry.rs`、`src/service/project_registry.rs`、`src/service/project_clones.rs`、`src/http/project_registry.rs`、`tests/api/project_registry.rs`、`crates/deck-api/src/project_registry.rs`、`src/service/state.rs`、`src/service/settings.rs`、`src/service/role_models.rs`、`src/http/projects.rs`、`src/http/ideas.rs`、`src/http/icon_suggest.rs`、`src/http/state.rs`、`src/http/settings.rs`、`src/http/role_models.rs`、`tests/api/role_models.rs` |
| `tracks` | Track と順番：Track の作成・移動、前後関係、区画のロック、自動で始める判断 | `src/service/tracks.rs`、`src/service/track_order.rs`、`src/service/lane_lock.rs`、`src/service/lane_drift.rs`、`src/service/time_use.rs`、`src/service/moved.rs`、`src/service/start_queue.rs`、`src/service/start_gate.rs`、`src/service/start_round.rs`、`src/service/start_waits.rs`、`src/service/start_log.rs`、`src/http/start_stats.rs`、`src/service/limit_move.rs`、`src/service/limit_resume.rs`、`src/http/limit_resume.rs`、`docs/start-policy.md`（リポジトリの直下の）、`tests/api/start_queue.rs`、`tests/api/start_stats.rs`、`tests/api/start_cap.rs`、`tests/api/limit_move.rs`、`tests/api/limit_resume.rs`、`tests/api/limit_update.rs`、`src/service/track_leftover.rs`、`tests/api/track_leftover.rs`、`src/http/tracks.rs`、`src/service/lane_plan.rs`、`src/http/track_provenance.rs`、`tests/api/track_provenance.rs` |
| `sessions` | エージェントのセッション：作業と会話の起動・送信・再開・添付 | `src/service/sessions.rs`、`src/service/send_queue.rs`、`src/service/withdrawn.rs`、`tests/api/withdrawn.rs`、`src/service/bot_send.rs`、`tests/api/bot_outbox.rs`、`src/service/traces.rs`、`src/service/subagent_watch.rs`、`src/otel.rs`、`src/service/revive.rs`、`src/service/user_run.rs`、`tests/api/start_while_paused.rs`、`src/service/said.rs`、`src/service/steps.rs`、`src/service/waiting.rs`、`tests/api/waiting.rs`、`src/service/attachments.rs`、`src/agents.rs`、`src/http/sessions.rs`、`tests/api/risk.rs`、`tests/api/traces.rs`、`src/service/restart_record.rs`、`src/service/executor_guard.rs`、`tests/api/executor_guards.rs`、`tests/api/codex_messages.rs`、`src/service/codex_messages.rs`、`src/service/codex_undelivered.rs`、`src/service/codex_view.rs`、`tests/api/codex_view.rs`、`tests/api/codex_close.rs`、`tests/api/codex_send.rs`、`tests/api/codex_undelivered.rs`、`src/service/executor_start.rs`、`src/service/codex_tidy.rs`、`src/service/codex_wait.rs`、`src/service/codex_wait/tests.rs`、`src/service/codex_wait/view.rs`、`src/http/codex_import.rs`、`tests/api/codex_import.rs`、`tests/api/codex_wait.rs`、`tests/api/codex_start.rs`、`src/service/approvals.rs`、`tests/api/codex_approvals.rs`、`src/service/update_pause.rs`、`src/service/pause_record.rs`、`tests/api/update_pause.rs`、`src/service/settle.rs`、`src/service/work_slots.rs`、`src/service/claude_account.rs`、`src/service/work_autonomy.rs`、`tests/api/work_autonomy.rs`、`src/gh_gate.rs`、`src/service/gh_gate.rs`、`docs/gh-identity.md`（リポジトリの直下の） |
| `workspace` | 作業場所：worktree の用意、守りを置いた git、変更の表示、チェックポイント、worktree ごとのポートと DB 名、worktree のフック | `src/workspace.rs`、`src/worktree_diff.rs`、`src/worktree_checkpoint.rs`、`src/service/diff.rs`、`src/service/checkpoints.rs`、`src/service/worktree_hooks.rs`、`src/worktree_overlap.rs`、`src/clones.rs`、`src/codex_copy.rs`、`src/codex_workshop.rs`、`src/codex_import.rs`、`src/service/codex_import.rs`、`src/service/overlap_watch.rs`、`src/service/track_places.rs`、`src/http/track_places.rs`、`src/service/preview.rs`、`src/service/preview_source.rs`、`src/screen.rs`、`src/service/screen.rs`、`src/http/preview.rs`、`src/http/screen_photos.rs`、`src/preview_proxy.rs`、`src/preview_proxy/gate.rs`、`src/preview_proxy/headers.rs`、`src/preview_proxy/inject.rs`、`src/preview_proxy/inspect.js`、`tests/inspect/**`、`src/preview_proxy/upstream.rs`、`docs/worktree-hooks.md`（リポジトリの直下の）、`.deck/**`（リポジトリの直下の） |
| `redact` | 秘密と個人情報の伏字：鍵らしい文字列と、電話番号・カード番号・マイナンバー・メールアドレスの形を見つけて、変更（diff）やセッションの出力で伏せる（#228） | `src/redact.rs` |
| `attention` | 判断待ち：開く・答える・期限、使っていいよの印、集計 | `src/attention.rs`、`src/service/attention.rs`、`src/service/attention_timeout.rs`、`src/service/attention_stats.rs`、`src/service/attention_digest.rs`、`tests/api/attention_digest.rs`、`src/service/attention_feedback.rs`、`src/http/attention_feedback.rs`、`tests/api/attention_feedback.rs`、`src/service/attention_seen.rs`、`tests/api/attention_seen.rs`、`src/service/attention_stale.rs`、`tests/api/attention_stale.rs`、`src/service/attention_groups.rs`、`src/http/attention_groups.rs`、`tests/api/attention_groups.rs`、`tests/api/attention_push.rs`、`src/service/calibration.rs`、`src/http/calibration_stats.rs`、`src/service/dot_go_ahead.rs`、`src/service/dot_questions.rs`、`src/service/restart_permission.rs`、`src/service/held_permission.rs`、`tests/api/held_permission.rs`、`src/http/attention.rs`、`src/service/notifications.rs`、`src/service/overnight.rs`、`src/service/overnight_decide.rs`、`src/service/decision_packs.rs`、`tests/api/decision_packs.rs`、`src/service/decision_explanation.rs`、`src/http/decision_explanation.rs`、`tests/api/decision_explanation.rs`、`src/service/pressure.rs`、`src/service/pressure_access.rs`、`src/service/pressure_policy.rs`、`tests/api/pressure.rs`、`tests/api/pressure_starts.rs` |
| `merge` | マージキューと CI：キューの順番、レビュー、CI の直しの繰り返し、PR の知らせ、main へ入れる前の材料と main への PR | `src/service/merge_queue.rs`、`src/service/fix_loop.rs`、`src/http/merge_queue.rs`、`src/http/external_prs.rs`、`tests/api/external_prs.rs`、`src/service/release_candidate.rs`、`src/http/release_candidates.rs`、`tests/api/release_candidates.rs`、`crates/deck-api/src/release_candidate.rs`、`crates/deck-sources/src/release.rs` |
| `records` | 書類と報告：Vault、書類の読み書き、進捗の報告、スレッドの投稿 | `src/service/vault.rs`、`src/service/doc_files.rs`、`src/service/reports.rs`、`src/service/threads.rs`、`src/service/thread_chat.rs`、`src/service/weekly_review.rs`、`src/http/time_use.rs`、`src/service/search_log.rs`、`src/http/vault.rs`、`src/http/reports.rs`、`src/http/threads.rs`、`src/http/search_log.rs`、`src/service/export.rs`、`src/http/export.rs`、`src/service/measurement.rs`、`src/http/measurement.rs` |
| `hosts` | 端末：端末の登録、SSH、置き場所の判断、ホストの空き | `src/devices.rs`、`src/service/devices.rs`、`src/host_status.rs`、`src/tunnel.rs`、`src/http/devices.rs` |
| `terminal` | 作業場所で開くターミナル（#170）：スイッチ、人とエージェントの見分け、同時の数、閉じるまでの決まり、溜める出力、渡す環境変数、擬似端末、記録と、その口（API と WebSocket）。人とエージェントの見分けは、予定（#843）も使う | `src/terminal.rs`、`src/service/terminals.rs`、`src/http/terminals.rs`、`tests/api/terminals.rs`、`examples/support/terminal.rs`、`crates/deck-api/src/terminal.rs`、`crates/deck-web/src/terminal.rs`、`crates/deck-web/src/terminal/**`、`crates/deck-web/src/view/terminal.rs`、`crates/deck-web/src/client/terminals.rs`、`crates/deck-web/style/400-terminal.css`、`crates/deck-web/terminal/**`、`crates/deck-web/a11y-browser/terminal.mjs`、`.github/workflows/terminal.yml` |
| `costs` | 費用と実績の台帳：Deck が動かしたセッションのターンの費用を、企画・Track・実行役ごとに数える（#229）。週に1回の費用の見張りと、その携帯の通知の本文も持つ。予算に届いたときの振る舞い（#223）も持つ。Track の決着ごとに作業セッションの実績を残し、そこから振り分けを提案する（#247） | `src/service/costs.rs`、`src/service/cost_watch.rs`、`src/service/budget_policy.rs`、`tests/api/budget_policy.rs`、`docs/budget-policy.md`（リポジトリの直下の）、`src/service/run_outcomes.rs`、`tests/api/run_outcomes.rs`、`src/http/run_tally.rs`、`tests/api/run_tally.rs`、`src/service/model_suggest.rs`、`tests/api/model_suggestion.rs` |
| `dot` | 統括の bot：dot の起動と引き継ぎ、書き込みと承認、作業の前の確認、worker の見張り、Slack の読み取り、Deck 自身の不具合の報告（#796）、dot への指示 | `src/coordinator.rs`、`src/service/dot_workers.rs`、`src/service/quoted.rs`、`src/service/worker_report.rs`、`tests/api/worker_report.rs`、`src/service/track_attempts.rs`、`tests/api/track_attempts.rs`、`docs/worker-report.md`（リポジトリの直下の）、`src/service/dot_writes.rs`、`src/service/charter.rs`、`src/service/charter/**`、`src/service/delegation.rs`、`src/service/delegated_acts.rs`、`src/service/start_asks.rs`、`src/http/delegation.rs`、`tests/api/delegation.rs`、`tests/api/start_asks.rs`、`crates/deck-api/src/delegation.rs`、`src/service/dot_slack.rs`、`src/service/deck_reports.rs`、`docs/deck-reports.md`（リポジトリの直下の）、`src/service/clarify.rs`、`src/http/dot.rs`、`src/service/todo_notice.rs`、`src/service/stall_watch.rs`、`src/service/bot_control/**`、`src/service_lock.rs`、`tests/api/bot_boots.rs`、`tests/api/bot_tools.rs`、`tests/api/bot_control_screen.rs`、`tests/real_cgroup.rs`、`src/http/bot_control.rs`、`crates/deck-agent/src/dot.rs` |
| `front` | 外への口：HTTP のつなぎ、MCP（dot・Duet・クラウド）、OAuth、画面の配信。プロトコルを区画の呼び出しに直すだけ | `src/http/mod.rs`、`src/http/auth.rs`、`src/mcp.rs`、`src/mcp_usage.rs`、`src/mcp_calls.rs`、`src/mcp_servers.rs`、`src/mcp_servers/**`、`src/service/mcp_servers.rs`、`src/cloud.rs`、`src/service/cloud.rs`、`src/duet.rs`、`src/web.rs`、`src/view.rs`、`src/http/mcp_scopes.rs`、`tests/api/gateway.rs`、`tests/api/gateway_answers.rs`、`tests/api/mcp_scopes.rs` |
| `schedules` | 決めた時刻や出来事で Track を作る予定（#843）と、画面を開いている人の要求かの見分け | `src/service/schedules.rs`、`src/http/schedules.rs`、`crates/deck-sources/src/branch_ci.rs`、`src/http/person.rs`、`tests/api/schedules.rs`、`crates/deck-api/src/schedule.rs`、`docs/schedules.md`（リポジトリの直下の） |
| `pick` | UI pick：指示メモ、貼った画像、企画ごとの mod の設定、画面の要素を選ぶ道具 | `src/service/ui_pick.rs`、`src/http/ui_pick.rs`、`crates/deck-pick/**` |

## 画面（deck-web）の区画

画面は1区画（`web`）だと、画面の直しがすべて1本の列に並びます。画面ごとに次の6つに分けます。`web` という名前はもう使いません。

- 範囲は `crates/deck-web/` からの道のりで書きます。
- `src/x.rs`（決め事）と `src/view/x.rs`（描画）は対になっているので、同じ区画です。表には `src/x.rs` の側だけを書きます。
- 画面ごとの CSS は `style/` のファイルの名前で分けています。
- deck-web の中で、表にないファイルは `web.shell` に入ります。
- 入力欄などの会話の部品は、セッション・dot・スレッドのどの会話でも使いますが、`web.sessions` が持ちます。部品を使うだけで中を変えないなら、その区画は要りません。

| 区画 | 画面 | 範囲（`crates/deck-web/` から） |
|---|---|---|
| `web.shell` | 枠：起動、通信、行き先、上のバー、左の欄、右の欄、共通の部品、省通信、モバイルの並び | `Cargo.toml`、`build.sh`、`examples/**`、`index.html`、`manifest.webmanifest`、`icons/**`、`tokens.css`、`src/lib.rs`、`src/base.rs`、`src/browser.rs`、`src/cache.rs`、`src/cache/**`、`src/deck.rs`、`src/sync.rs`、`src/reconnect.rs`、`src/route.rs`、`src/mode.rs`、`src/markdown.rs`、`src/highlight.rs`、`src/sort.rs`、`src/row_key.rs`、`src/memo_value.rs`、`src/view/small.rs`、`src/search.rs`、`src/search_log.rs`、`src/client/search_log.rs`、`src/overnight.rs`、`src/client/overnight.rs`、`src/bot_control.rs`、`src/client/bot_control.rs`、`src/palette.rs`、`src/pin.rs`、`src/client/mod.rs`、`src/client/state.rs`、`src/view/mod.rs`、`src/view/app.rs`、`src/view/root.rs`、`src/view/top.rs`、`src/view/nav.rs`、`src/view/side_rail.rs`、`src/view/parts.rs`、`src/view/icons.rs`、`src/view/load.rs`、`src/view/lazy_part.rs`、`src/view/minute.rs`、`src/view/poll.rs`、`src/view/time.rs`、`src/view/saver.rs`、`src/view/pins.rs`、`src/view/overnight.rs`、`src/view/bot_control.rs`、`src/view/bot_control/**`、`src/view/palette.rs`、`src/gestures.rs`、`src/view/gestures.rs`、`src/view/pages.rs`、`src/perf.rs`、`src/perf_budget.rs`、`style/390-perf.css`、`style/010-base.css`、`style/020-parts.css`、`style/040-page-head.css`、`style/090-markdown.css`、`style/110-low-data.css`、`style/190-rail.css`、`style/240-responsive.css`、`style/245-three-panes.css`、`style/260-glass.css`、`style/330-search.css`、`style/335-overnight.css`、`style/336-bot-control.css`、`style/350-touch.css`、`a11y-baseline.txt`、`a11y-browser-baseline.txt`、`a11y-keyboard-baseline.txt`、`a11y-speech-baseline.txt`、`a11y-browser/**`、`tests/a11y.rs`、`style/README.md`、`docs/wasm-size.md`（リポジトリの直下の） |
| `web.board` | 企画の看板：企画のプレート、作業の列とカード、Track の前後、マージキュー、Issue と PR | `src/cards.rs`、`src/pulse.rs`、`src/view/reading.rs`、`src/view/works.rs`、`src/view/project_card.rs`、`src/view/track_order.rs`、`src/view/merge_queue.rs`、`src/review_scores.rs`、`src/view/outside_issues.rs`、`src/external_prs.rs`、`src/view/external_prs.rs`、`src/releases.rs`、`src/view/releases.rs`、`src/client/releases.rs`、`src/view/idea_triage.rs`、`src/view/idea_swipe.rs`、`src/view/idea_judge.rs`、`src/idea_judgments.rs`、`src/client/idea_judgments.rs`、`src/idea_consult.rs`、`src/view/idea_consult.rs`、`src/client/tracks.rs`、`src/client/merge_queue.rs`、`src/measurement.rs`、`src/view/measurement.rs`、`src/client/measurement.rs`、`style/050-board-tracks.css`、`style/060-merge_queue.css`、`style/070-work-card-tracks.css`、`style/080-works-tracks.css`、`style/200-board-layout.css`、`style/210-band-merge_queue.css`、`style/220-board-columns-tracks.css` |
| `web.threads` | スレッドと流れ：スレッド、投稿と報告文の下書き、共有、全体の流れ、動き、進捗、書類、添える画像への注釈 | `src/threads.rs`、`src/annotate.rs`、`src/view/annotate.rs`、`src/share.rs`、`src/timeline.rs`、`src/activity.rs`、`src/reports.rs`、`src/vault.rs`、`src/vault/**`、`src/weekly_review.rs`、`src/view/thread_chat.rs`、`src/view/thread_list.rs`、`src/view/thread_page.rs`、`src/view/thread_handoff.rs`、`src/view/start_thread.rs`、`src/view/post.rs`、`src/view/draft.rs`、`src/view/share_panel.rs`、`src/view/timeline_page.rs`、`src/view/activity.rs`、`src/view/reports.rs`、`src/view/vault.rs`、`src/view/weekly_review.rs`、`src/client/threads.rs`、`src/client/reports.rs`、`src/client/vault.rs`、`style/120-threads.css`、`style/160-activity-reports.css`、`style/310-vault.css`、`style/385-annotate-threads.css` |
| `web.sessions` | セッションと判断待ち：セッションの会話、Agent の一覧、判断待ちと回答、あとで見る、変更（diff）とチェックポイント、作っているアプリ、実行の記録とサブエージェントの木、会話の部品 | `src/agent_list.rs`、`src/codex.rs`、`src/view/codex.rs`、`src/codex_import.rs`、`src/view/codex_import.rs`、`src/client/codex.rs`、`style/385-codex-import-sessions.css`、`src/answer.rs`、`src/answer/**`、`src/attention_context.rs`、`src/attention_keys.rs`、`src/attention_merge.rs`、`src/attention_seen.rs`、`src/snooze.rs`、`src/chat.rs`、`src/composer.rs`、`src/attach.rs`、`src/insert_menu.rs`、`src/quick_reply.rs`、`src/quote_reply.rs`、`src/choices.rs`、`src/outbox.rs`、`src/draft_store.rs`、`src/day_break.rs`、`src/unread.rs`、`src/review.rs`、`src/review_head.rs`、`src/view/review_head.rs`、`src/checkpoint.rs`、`src/preview.rs`、`src/preview_inspect.rs`、`src/view/preview_inspect.rs`、`src/client/preview.rs`、`src/view/screen_photos.rs`、`src/client/screen_photos.rs`、`src/trace.rs`、`src/subagents.rs`、`src/steps.rs`、`src/view/session.rs`、`src/view/agents.rs`、`src/view/attention.rs`、`src/view/answer.rs`、`src/explained.rs`、`src/view/send_queue.rs`、`src/view/diff.rs`、`src/view/trace.rs`、`src/client/sessions.rs`、`src/client/attention.rs`、`src/client/send_queue.rs`、`style/100-attention.css`、`style/130-chat-sessions.css`、`style/250-chat-tools-sessions.css`、`style/270-chat-choices-sessions.css`、`style/300-chat-bubbles-sessions.css`、`style/320-composer.css`、`style/340-unread.css`、`style/360-diff-sessions.css`、`style/370-checkpoint-sessions.css`、`style/375-app-preview-sessions.css`、`style/380-trace-sessions.css` |
| `web.projects` | 企画の設定とまわり：Idea、企画の設定、モデルと推論、端末と稼働状況、Claude の利用枠、通知の設定、クラウド接続、アイコン、種類、配色、mod の設定、企画を足す・外す画面 | `src/ideas.rs`、`src/idea_draft.rs`、`src/models.rs`、`src/hosts.rs`、`src/host_load.rs`、`src/claude_usage.rs`、`src/cost_ledger.rs`、`src/mcp_calls.rs`、`src/mcp_scopes.rs`、`src/mcp_servers.rs`、`src/run_tally.rs`、`src/notifications.rs`、`src/view/notifications.rs`、`src/cloud.rs`、`src/kind.rs`、`src/theme.rs`、`src/mods.rs`、`src/view/project_settings.rs`、`src/view/host_panel.rs`、`src/view/devices.rs`、`src/view/mcp_calls.rs`、`src/view/mcp_scopes.rs`、`src/view/mcp_servers.rs`、`src/view/run_tally.rs`、`src/limit_resume.rs`、`src/view/limit_resume.rs`、`src/client/limit_resume.rs`、`src/view/icon_panel.rs`、`src/view/kind_panel.rs`、`src/view/mod_settings.rs`、`src/search_stats.rs`、`src/view/search_stats.rs`、`src/claude_accounts.rs`、`src/schedules.rs`、`src/view/schedules.rs`、`src/client/schedules.rs`、`src/add_project.rs`、`src/view/add_project.rs`、`src/client/project_registry.rs`、`src/client/ideas.rs`、`src/client/projects.rs`、`src/client/settings.rs`、`src/client/devices.rs`、`src/client/cloud.rs`、`style/030-projects.css`、`style/170-ideas.css`、`style/180-host-load-devices.css`、`style/395-search-stats.css`、`style/396-schedules-projects.css`、`style/397-add-project-projects.css` |
| `web.dot` | 企画の bot：dot との会話、右の bot の欄、書き込みのカードと承認、知らせ、UI pick | `src/dot.rs`、`src/dot/**`、`src/bot_cards.rs`、`src/notice.rs`、`src/ui_pick.rs`、`src/view/dot_channel.rs`、`src/view/dot_approval.rs`、`src/view/bot_pane.rs`、`src/view/notice_card.rs`、`src/view/pick.rs`、`src/view/ui_pick.rs`、`src/client/dot.rs`、`src/client/ui_pick.rs`、`tests/bot_overflow.rs`、`style/140-ui_pick.css`、`style/150-dot.css`、`style/230-bot-panel-dot.css`、`style/235-ask-dot.css`、`style/280-notices-dot.css`、`style/290-bot-cards-dot.css` |

## そのほかの区画

| 区画 | 範囲 |
|---|---|
| `agent` | `crates/deck-agent/**`（`dot` に入れたものを除く）、`crates/deck-box/**` |
| `sources` | `crates/deck-sources/**`（GitHub・Slack・Claude Code の会話の取得、Orca の引き継ぎの道具） |
| `store` | `crates/deck-store/**`（`store.schema` に入れたものを除く）、`crates/deck-service/tests/data_files.rs`（data_dir の名前と写しの一覧の突き合わせ） |
| `ui` | `crates/deck-ui/**` |
| `cli` | `crates/deck-cli/**` |
| `entry` | `crates/deck-entry/**` |
| `eval` | `crates/deck-eval/**`、`evals/**`、`docs/evals.md`（ハーネスの回帰の比べ） |
| `apple` | `apps/apple/**`（`api` に入れた2つの生成物を除く。デザインの値の生成物 `DesignTokens.swift` はここ） |
| `deploy` | `deploy/**`、`config.example.json`、`crates/deck-service/tests/deploy.rs`（`deploy/tests/` の試験を呼ぶだけ） |
