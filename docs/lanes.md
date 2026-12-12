# 区画の表

同じファイルを触る作業を同時に走らせないための、区画（`lanes`）の名前とファイルの範囲です。Deck の区画のロック（`crates/deck-service/src/service/lane_lock.rs`）は、Track に書いた区画の名前だけを見ます。どのファイルがどの区画かは、この表で決めます。

- 統括の dot は、作業を始める前にこの表を読み、作業で触るファイルの区画を `create_track` か `start_track_session` の `lanes` に書きます。区画の名前は表のとおりに書きます（英小文字・数字と `_` `.` `-`、40 文字まで）。
- 区画の分け方は、構成の計画（deck-service を責任ごとの区画に分ける案）にそろえています。リファクタでファイルを動かしたり分けたりしたときは、同じ PR でこの表も直します。

## 読み方

- 1つのファイルは1つの区画に入ります。範囲が重なるときは、**より細かい範囲**の区画に入ります（例：`crates/deck-agent/src/dot.rs` は `agent` ではなく `dot`）。
- `deck-service` の範囲は `crates/deck-service/` からの道のりで書きます。
- `x.rs` と書いたときは、同じ名前のフォルダ `x/` の中も含みます（例：`src/service/merge_queue.rs` は `src/service/merge_queue/` も含む）。
- `crates/deck-service/tests/api/<名前>.rs` は、deck-service の `src` の中の同じ名前のファイルの区画に入ります。表に別に書いたものは、表のとおりです。
- deck-service の中で、表にないファイルは `core` に入ります。
- 作業が複数の区画を触るときは、触る区画をすべて書きます。分からないときは多めに書きます。
- 表にないファイルを触るときは、いちばん近いフォルダの区画を書きます。新しいファイルを足したら、この表にも足します。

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
| `ci` | `.github/**`、`Cargo.toml`（リポジトリの直下の）、`Cargo.lock`、`rustfmt.toml`、`.editorconfig`、`.gitignore` | CI と、依存の追加・更新（`Cargo.lock` が変わる作業） |

この表（`docs/lanes.md`）は `docs` に入ります。ただし自分の区画の行を直すだけなら、上の「区画を持たなくてよい変更」のとおりです。

## deck-service の区画

| 区画 | 責任 | 範囲（`crates/deck-service/` から） |
|---|---|---|
| `core` | 土台：起動、設定、エラー、時刻、ロック、出来事の記録と配信、API トークン、上限、版の切り替えのドレイン | `src/lib.rs`、`src/bin/**`、`src/service.rs`、`src/base.rs`、`src/auth.rs`、`src/limits.rs`、`src/client_addr.rs`、`src/media.rs`、`src/activity.rs`、`src/progress.rs`、`src/config.rs`、`src/doctor.rs`、`src/service/activity.rs`、`src/service/drain.rs`、`examples/**`、`Cargo.toml`（deck-service の）、`tests/api/main.rs`、`tests/api/common/**`、`tests/api/limits.rs`、`tests/api/auth.rs`、`tests/api/drain.rs` |
| `projects` | 企画と作業：企画・Issue・PR の取得と保持、Idea から Issue、GitHub Projects との同期 | `src/service/projects.rs`、`src/service/ideas.rs`、`src/service/board_sync.rs`、`src/service/work_prs.rs`、`src/service/state.rs`、`src/service/settings.rs`、`src/http/projects.rs`、`src/http/ideas.rs`、`src/http/state.rs`、`src/http/settings.rs` |
| `tracks` | Track と順番：Track の作成・移動、前後関係、区画のロック、自動で始める判断 | `src/service/tracks.rs`、`src/service/track_order.rs`、`src/service/lane_lock.rs`、`src/service/moved.rs`、`src/http/tracks.rs` |
| `sessions` | エージェントのセッション：作業と会話の起動・送信・再開・添付 | `src/service/sessions.rs`、`src/service/send_queue.rs`、`src/service/revive.rs`、`src/service/said.rs`、`src/service/attachments.rs`、`src/agents.rs`、`src/http/sessions.rs`、`tests/api/risk.rs` |
| `workspace` | 作業場所：worktree の用意、守りを置いた git、変更の表示、チェックポイント | `src/workspace.rs`、`src/worktree_diff.rs`、`src/worktree_checkpoint.rs`、`src/service/diff.rs`、`src/service/checkpoints.rs` |
| `attention` | 判断待ち：開く・答える・期限、使っていいよの印、集計 | `src/attention.rs`、`src/service/attention.rs`、`src/service/attention_timeout.rs`、`src/service/attention_stats.rs`、`src/service/dot_go_ahead.rs`、`src/service/dot_questions.rs`、`src/http/attention.rs` |
| `merge` | マージキューと CI：キューの順番、レビュー、CI の直しの繰り返し、PR の知らせ | `src/service/merge_queue.rs`、`src/service/fix_loop.rs`、`src/http/merge_queue.rs` |
| `records` | 書類と報告：Vault、書類の読み書き、進捗の報告、スレッドの投稿 | `src/service/vault.rs`、`src/service/doc_files.rs`、`src/service/reports.rs`、`src/service/threads.rs`、`src/service/thread_chat.rs`、`src/http/vault.rs`、`src/http/reports.rs`、`src/http/threads.rs` |
| `hosts` | 端末：端末の登録、SSH、置き場所の判断、ホストの空き | `src/devices.rs`、`src/service/devices.rs`、`src/host_status.rs`、`src/tunnel.rs`、`src/http/devices.rs` |
| `dot` | 統括の bot：dot の起動と引き継ぎ、書き込みと承認、worker の見張り、Slack の読み取り、dot への指示 | `src/coordinator.rs`、`src/service/dot_workers.rs`、`src/service/dot_writes.rs`、`src/service/dot_slack.rs`、`src/http/dot.rs`、`crates/deck-agent/src/dot.rs` |
| `front` | 外への口：HTTP のつなぎ、MCP（dot・Duet・クラウド）、OAuth、画面の配信。プロトコルを区画の呼び出しに直すだけ | `src/http/mod.rs`、`src/http/auth.rs`、`src/mcp.rs`、`src/mcp_usage.rs`、`src/cloud.rs`、`src/service/cloud.rs`、`src/duet.rs`、`src/web.rs`、`src/view.rs`、`tests/api/gateway.rs` |
| `pick` | UI pick：指示メモ、貼った画像、企画ごとの mod の設定、画面の要素を選ぶ道具 | `src/service/ui_pick.rs`、`src/http/ui_pick.rs`、`crates/deck-pick/**` |

## そのほかの区画

| 区画 | 範囲 |
|---|---|
| `agent` | `crates/deck-agent/**`（`dot` に入れたものを除く） |
| `sources` | `crates/deck-sources/**`（GitHub・Slack・Claude Code の会話の取得、Orca の引き継ぎの道具） |
| `store` | `crates/deck-store/**`（`store.schema` に入れたものを除く） |
| `web` | `crates/deck-web/**` |
| `ui` | `crates/deck-ui/**` |
| `cli` | `crates/deck-cli/**` |
| `entry` | `crates/deck-entry/**` |
| `apple` | `apps/apple/**`（`api` に入れた2つの生成物を除く。デザインの値の生成物 `DesignTokens.swift` はここ） |
| `deploy` | `deploy/**`、`config.example.json` |
