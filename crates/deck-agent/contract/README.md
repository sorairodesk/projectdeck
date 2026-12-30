# 主力の実行役（Claude Code）の版の固定と契約試験

`claude-code.json` は、契約試験で使う Claude Code の版と、配布物（npm の linux-x64 の本体）のハッシュです。
CI はこの版だけを取り込み、`tests/contract_claude.rs` で、Deck の起動と読み方が本物の CLI に合うかを確かめます。
ログイン・API の鍵・モデルの呼び出しは使いません。道具の呼び出しと usage は、試験が `127.0.0.1` に立てる偽の API
（`tests/contract_support`）から返します。

本番の PC で動く CLI の版は、ここでは変えません（固定するのは契約試験の版だけです）。

## 版を上げる

版は自動では上がりません。上げるときは、`claude-code.json` を直す PR を出します。

1. `npm view @anthropic-ai/claude-code-linux-x64@<版> dist.integrity` でハッシュを見る。
2. `version` と `integrity` の2つを書き換えて、PR を出す。CI の `contract` の job が、新しい版で試験を回す。
3. 落ちたら、CLI の変わった所に Deck を合わせてから上げる。

## 手元で流す

```sh
claude="$(python3 .github/scripts/fetch_claude.py /tmp/claude-contract)"
DECK_CONTRACT_CLAUDE="$claude" cargo test -p deck-agent --test contract_claude -- --ignored --test-threads=1
```

試験は CLI を空の環境で起こすので、手元のログインや設定は使いません。

## 確かめるもの

| 項目 | 試験 |
|---|---|
| 版が固定どおり、`initialize` に答える | `pinned_version_answers_initialize` |
| 起動の引数が通り、未ログインのエラーが成功扱いにならない | `not_logged_in_ends_the_turn_as_an_error` |
| 中断がエラーにならず、中断として終わる | `interrupt_ends_the_turn_as_interrupted` |
| 再開と fork が前の会話を引き継ぐ | `resume_and_fork_keep_the_history` |
| 続けられない会話はエラーで終わる | `resuming_a_missing_session_is_an_error` |
| 許可すると道具が動き、結果が成功で入る | `allowing_a_permission_runs_the_tool` |
| 断ると道具が動かず、結果がエラーで入って理由がモデルに届く | `denying_a_permission_does_not_run_the_tool` |
| 答える前の中断で確認が取り下げになり、後から答えられない | `interrupting_before_the_answer_dismisses_the_permission` |
| 入力・出力・キャッシュの数、費用、コンテキストの大きさ | `usage_is_counted_per_turn_and_in_total` |
| 権限のモードが起動のときと、ターンの途中で変わったときに申告される | `the_permission_mode_is_declared_at_start_and_when_it_changes` |

承認の試験で CLI が動かすコマンドは、試験の作業フォルダに空のファイルを作る `touch` だけです。
