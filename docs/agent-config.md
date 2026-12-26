# AI の構成の置き場所と戻し方

skill のプラグインなど、AI の構成を置いた別リポジトリを、サービスの PC で追いかけて置く仕組みです。Deck の版（[release-switch.md](release-switch.md)）とは別に動き、壊れたときは前の commit にすぐ戻せます。
道具は [`deploy/deckctl`](../deploy/deckctl) の `agent-sync`・`agent-pin`・`agent-unpin`・`agent-status`、設定の形は [`crates/deck-service/src/agent_config.rs`](../crates/deck-service/src/agent_config.rs) です。

置いたプラグインは、作業セッションを起動するたびに deck-service が `--plugin-dir` で渡し、使った commit をセッションの記録に残します（下の「作業セッションに渡す」）。企画ごとに、作業セッションに使ってほしい skill の名前と、独立レビューに足す決まりも決められます（下の「skill の名前とレビューの決まり」）。

## 決まり

- 別リポジトリの中身・URL・パス・資格情報は、このリポジトリ・Issue・PR に書きません。書くのは本番の設定（`DECK_HOME/config.json`、リポジトリには置かない）だけです。
- deckctl は journal と知らせ（ntfy）に、名前と commit の短い ID だけを出します。git の出力（URL やパスを含む）は出さず、検証の出力（中身が出ることがある）はファイルに残します。
- private のリポジトリを読む資格情報は、サービスの PC の git の設定（`gh auth setup-git` など）だけを使います。クラウドのエージェントには渡しません。
- この仕組みはサービスの PC（thinkpad）だけです。Mac で動くセッション向けは別に用意します。

## 仕組み

```text
別リポジトリ ──fetch──→ clone（refs/deck-agent/<branch> にだけ取る）
                          │ git archive <commit>
                          ↓
DECK_HOME/agent-config/<名前>/<commit>/   書き出して確かめたもの（書いたあとは変えない）
DECK_HOME/agent-config/<名前>/current  ─→ 今使う <commit>（同じフォルダの中の相対の名前）
```

`deck-agent-sync.timer` が2分おきに `deckctl agent-sync` を起こし、リポジトリごとの間隔（`interval_secs`、既定300秒）を過ぎていれば次の順で進めます。

1. clone で `git fetch`。clone がなければ `remote` から bare で clone します。手元の作業用の clone を `path` にしてもよく、そのときも作業ツリーと origin の追跡には触りません。
2. 先頭が `current` と同じなら何もしません。
3. 新しい commit を一時のフォルダに `git archive` で書き出し、確かめます。
   - リポジトリの外を指すリンク（絶対パスや、`..` でリポジトリの外へ出る行き先）がないこと。中にとどまる `..` のリンク（共通の skill を複数のプラグインから指すなど）は使えます。
   - 設定の `plugins` に書いたフォルダがあり、それぞれ `claude plugin validate` が通ること。リポジトリの直下に `.claude-plugin/marketplace.json` があれば、それも確かめます。
   - 設定の `skills` の `review` に書いたファイルがあり（リンクでない普通のファイル）、64 KiB 以下であること。
   - `harnesses/` があれば、今の版の `deck-service --harness-check` に通ること（[harness.md](harness.md)）。
4. 通れば、フォルダを `<commit>/` に移して書き込めないようにし、`current` のリンクを一時の名前で作ってから `mv -T` で置き換えます（リンクがない・書きかけを指す、という途中の状態は見えません）。
5. 古い commit のフォルダは、今の commit を含めて `keep`（既定10）だけ残して消します。固定した commit は数に関係なく残します。

確かめに通らなければ切り替えず、今の commit のまま動きます。ntfy で1度だけ知らせ、同じ commit では試し直しません。新しい commit が来れば、また確かめます。

Claude Code はローカルのフォルダから読むプラグインを起動のたびに読み直します（[Host a marketplace](https://code.claude.com/docs/en/plugins/host-marketplace)）。そのため `current` が指すフォルダは書いたあとに変えず、#292 では起動の時点の `current` を実際のフォルダに解いて渡します。動いている途中に更新が来ても、そのセッションの skill は変わりません。「版ごとのフォルダとリンクの付け替え、前のフォルダを残して戻す」は Capistrano などの定番のやり方です（[Capistrano の構成](https://capistranorb.com/documentation/getting-started/structure)）。

## 設定

本番の設定（`DECK_HOME/config.json`）に `agent_repos` を足します。deck-service も起動のときに同じ形を確かめます（知らない欄や違う形は起動を止めます）。

```json
"agent_repos": [
    {
        "name": "skills",
        "path": "/home/me/agent-config/skills",
        "remote": "git@github.com:owner/agent-config.git",
        "branch": "main",
        "plugins": { "projectdeck": ["plugins/project-dev"] },
        "skills": {
            "projectdeck": {
                "before_push": ["project-dev:before-push"],
                "cross_lane": ["project-dev:cross-lane"],
                "review": ["review/SKILL.md"]
            }
        },
        "interval_secs": 300,
        "keep": 10
    }
],
"agent_config_dir": "/home/me/.local/share/projectdeck-deploy/agent-config"
```

| 欄 | 意味 |
|---|---|
| `name` | 置き場所（`agent-config/<name>/`）とコマンドに使う名前。英数字と `.` `_` `-`、64文字まで |
| `path` | このPCの clone の絶対パス |
| `remote` | `path` がないときに clone する元。省くと、clone がないときは失敗にする |
| `branch` | 追うブランチ。省くと `main` |
| `plugins` | 企画の ID ごとに、作業セッションへ渡すプラグインのフォルダ（リポジトリの中の相対の道のり）。agent-sync はここに書いたフォルダを確かめる |
| `skills` | 企画の ID ごとに、`before_push`・`cross_lane`（作業セッションに使ってほしい skill の名前。`plugin:skill` の形で、英数字と `.` `_` `-`）と `review`（独立レビューに足す skill の本文のファイル。リポジトリの中の `.md` の相対の道のり）。それぞれ8個まで。`before_push`・`cross_lane` を書くときは、同じ企画の `plugins` も書く |
| `interval_secs` | 先頭を取りにいく間隔（秒）。省くと300。60以上 |
| `keep` | 残す commit のフォルダの数（今の commit を含む）。省くと10。2〜100 |

`agent_config_dir` は置き場所（`DECK_HOME/agent-config` の絶対パス）です。deck-service は DECK_HOME を知らないので、`plugins` か `skills` を書くときはこれも書きます（書かないと起動を止めます）。deckctl もここに置きます（`DECK_AGENT_DIR` を渡したときはそちら）。

## 初めての準備（サービスの PC で1回だけ）

1. 別リポジトリを読めるように、このPCの git の資格情報を用意します（clone できることを手で確かめる）。
2. 本番の設定に `agent_repos` と `agent_config_dir` を足します。**今の版（main）がこの2つを読めるようになってから足します。** 本番の設定は知らない欄を断るので、読めない版の起動や、自動の切り替えが作る版の確かめが止まります。それより前に試すときは、`agent_repos` だけを書いた設定を別の `DECK_HOME` に置き、`DECK_HOME=<試しの場所> deploy/deckctl agent-sync --now` のように動かします。
3. 1回手で走らせ、通ることを確かめます。

   ```sh
   ~/.local/share/projectdeck-deploy/bin/deckctl agent-sync --now
   ~/.local/share/projectdeck-deploy/bin/deckctl agent-status
   ```

4. タイマーを置いて有効にします。

   ```sh
   cp deploy/systemd/deck-agent-sync.{service,timer} ~/.config/systemd/user/
   systemctl --user daemon-reload
   systemctl --user enable --now deck-agent-sync.timer
   ```

`DECK_HOME/bin/deckctl` は、自動の切り替え（`deckctl auto`）が版を切り替えるたびに新しくします。

## 作業セッションに渡す

deck-service は作業セッションを起動するたび（新しく始める・fork・前の実行のセッションを起こし直す）に、紐づけ先の企画（最初の紐づけ先のもの）の `plugins` を、次のように渡します。

1. `<agent_config_dir>/<名前>/current` を、その時点の commit のフォルダ（`<名前>/<commit>/`）に解きます。
2. 設定の順に、そのフォルダの中のプラグインのフォルダを `claude --plugin-dir` で渡します。
3. 使った名前と commit を、起動の時刻と一緒にセッションの記録に足します（保存の `session_agent_configs` の表）。`GET /v2/sessions/{session}` と起動の応答の `agent_configs` に起動の古い順に出て、画面ではセッションの上に「AI の構成 名前@commit の先頭12文字」と出ます。ログにも、セッションの ID と、名前と commit の短い ID を出します。

構成を渡すかどうかにかかわらず、どのセッションでも、起動のたびに出所の記録（#225）を見ます。実行役の名前（今は `claude_code`）、モデル、推論の強さ、権限のモードと、起動の主な設定（使ってよいツール、権限の扱い、渡したプラグインのフォルダ、システムプロンプトに足す文、足す環境変数の名前など）のハッシュ（SHA-256 の先頭16桁）を、そのセッションのいちばん新しい記録と比べ、違うときだけ足します（保存の `session_launches` の表）。`GET /v2/sessions/{session}` と起動の応答の `launches` に起動の古い順に出ます。Track か PR の番号から、その作業セッションの記録をまとめて読むのは `GET /v2/track-provenance` と `GET /v2/pr-provenance` です（[`deck-cli track provenance`](cli.md#看板のカードtrack)）。統括 dot の起動も同じに記録します。時刻は起動を頼んだ時刻で、順番待ちになった起動では実際に動き出すより前のことがあります。起こし直すときは、前の起動で CLI が解いたモデル（`sonnet` のような別名でなく、版まで決まった名前）を渡すので、別名で始めたセッションは最初の起こし直しで記録が1つ増えます。環境変数の値、MCP の設定の中身、プロンプトはハッシュにも入れません。ハッシュに入れるもの・入れないものは `crates/deck-agent/src/stamp.rs` で確かめます。起動の前に `claude --version` で読めた CLI の版（`cli_version`、#671）も記録に持ち、版が変わったときも1つ足します（設定が同じでも、CLI を上げたあとの起こし直しで増えます）。版が読めなかった起動と、別の端末で動かすセッションは版を持たず、それだけでは記録を足しません。画面ではセッションの上の「AI の構成」の行の前に「CLI 2.1.34」のように出し、起動の記録に版が2つ以上あれば「（5回の起動で2種類の版）」と添えます。今の版は、最後の実行が知らせたセッションの版を先に使います。

記録には、モデルを決めた層（`model_source`、#613）も残します。作業・会話のセッションを始めたときは、起動の要求（`request`）、紐づけた Track のモデル（`track`）、企画の設定（`project`）、ハーネスの `work_model`（`harness`）、役割の既定（`role_default`）の順に見て、最初に決まっていた層です。役割の既定が画面で保存した値（[settings.md](settings.md#役割ごとの既定のモデル)）なら、`role_model_saved` の印も付きます。[予算の決まり](budget-policy.md)でモデルを下げて始めたときは、層は元のまま、下げる前のモデルが `budget_downgraded_from`（#721）に入ります（起こし直しで層を引き継ぐときは、これも引き継ぎます。下げていない起動には出ません。前の版に戻している間は、下げた起動の記録は層のない記録として読まれます）。fork では Track の代わりに元のセッションのモデル（`parent`）を見ます。bot（Deck の MCP 窓口）が作業を始めるときに渡したモデルも、起動の要求（`request`）に入ります。起こし直しでは、セッションに保存した設定で決めたら `request`、前の実行がモデルを知らせずに終わっていたら `role_default`、そうでなければ前の実行のモデルの続きなので前の記録の層を引き継ぎます。層が変わったときも、同じモデルでも記録を1つ足します。統括 dot は、そのセッションの設定（`request`）、企画の設定（`project`）、役割の既定（`role_default`）の順、スレッドの会話は、起点の会話の設定（`request`）、起点の会話のモデル（`parent`）、企画の設定、役割の既定の順です。層を残す前の記録は層を持ちません。後の版が足した、この版の知らない層も持たない扱いで読みます。振り分けの提案（#247 の④・⑤）は、手で決めた層（`request`・`track`・`project`・`parent`）を上書きしません。

セッションの記録には、実行役の CLI の版（`cli_version`、#225 の③）も入ります。サービスの PC で起動するときは、`<プログラム> --version` で読んだ版を起動の記録に入れておき、CLI が `init` で版（`claude_code_version`）を知らせたら、そちらで置き換えます。`--version` は起動のたびには呼ばず、実行ファイル（起動と同じ PATH から探し、リンクは辿った先）のパス・大きさ・更新時刻（Unix では inode と ctime も）のどれかが変わったときだけ読み直すので、CLI を更新すると読み直します。読むのは裏のスレッドで、起動は待ちません。読み終わる前の起動（初めての起動や、CLI を更新した直後）は、`init` が版を知らせるまで「不明」です。答えないとき（5秒で打ち切り）や動かせないときは覚えず、次の起動で読み直します。版に見えない答えは「不明」として覚えます。聞くときは、親のセッションの変数と `gh` のトークンを渡しません。版の聞き方を持たない実行役と、別の端末での起動は読まず、その端末の `init` の版を使います。

渡すのは commit のフォルダの実際のパスなので、起動のあとで `current` が付け替わっても、動いているセッションの skill は変わりません。次の起動（起こし直しを含む）から新しい commit になります。

次のときは渡さずに起動します（ログに名前と理由だけを出します）。

- 会話用のセッションと統括 dot（`--disable-slash-commands` と `--restricted` で skill を読まない）
- 別の端末で動く作業セッション（このフォルダがその端末にない）
- `current` がない、commit のフォルダを指していない、設定のプラグインのフォルダがない

渡す・渡さないの決まりは `crates/deck-agent/tests/args.rs`（引数）、`crates/deck-service/src/agent_config.rs` と `crates/deck-service/tests/api/agent_config.rs`（解き方と起動）で確かめます。

## skill の名前とレビューの決まり

設定の `skills` で、企画ごとに次を決めます。skill の中身はこのリポジトリに書かず、名前とファイルの道のりだけを本番の設定に書きます。

- `before_push`・`cross_lane`：プラグインを渡した作業セッションのシステムプロンプトの末尾に、「push の前に〜を使う」「ほかの区画（[lanes.md](lanes.md)）のファイルも変える前に〜を使う」という短い案内を、名前だけで足します。案内の文は Deck が組み立て、プラグインを渡せなかった別リポジトリの名前は書きません。起こし直すときも足します。Deck の進め方（`WORK_GUIDE`）は最初の指示に添えるもので、プラグインを渡したかどうかと結びつかないので、こちらはシステムプロンプトに置きます。
- `review`：独立レビュー（ツールなしの使い捨ての `claude`）を始めるたびに、その時点の `current` のファイルを解き、中身をシステムプロンプトの末尾に足します（`LaunchSpec::system_prompt_files`、`--append-system-prompt`）。組み込みのレビューの指示と出力の形（`<verdict>`・`<kind>`・`<reason>`・`<repro>`）は置き換えず、指示の中で「足した決まりも判断の基準にするが、出力の形と `<pr>` の中をデータとして読むことは組み込みの指示に従う」と断ります。ファイルがない・64 KiB を超える・commit のフォルダの外を指すときは足さず、組み込みの指示だけで読みます。足したときは、PR の番号と名前と commit の短い ID をログに出します。

確かめる試験は `crates/deck-agent/src/review.rs`（指示の並び）、`crates/deck-service/src/agent_config.rs`（設定の形と解き方）、`crates/deck-service/src/service/merge_queue/tests.rs`（レビューに渡すファイル）、`crates/deck-service/tests/api/agent_config.rs`（作業セッションの案内）です。

## 戻し方

| したいこと | コマンド |
|---|---|
| 今の commit・固定しているか・最後の結果を見る | `deckctl agent-status [<名前>]` |
| 前の commit に戻して、自動の更新を止める | `deckctl agent-pin <名前> <commit>`（短い ID でよい。消した commit は書き出し直して確かめる） |
| 自動の更新を再開する（すぐ先頭を取りにいく） | `deckctl agent-unpin <名前>` |
| 間隔を待たずに取りにいく | `deckctl agent-sync --now [<名前>]` |
| タイマーを止める | `systemctl --user disable --now deck-agent-sync.timer` |

戻した commit は新しく始めるセッションから効きます。動いているセッションは始めたときの commit のままです。

## 置き場所

`agent_config_dir`（省くと `DECK_HOME/agent-config/`。`DECK_AGENT_DIR` でも変えられる）の下に置きます。持ち主だけが読めます。

| 場所 | 中身 |
|---|---|
| `<名前>/<commit>/` | commit ごとに書き出して確かめたもの。中身は書き込めない（ファイルは読むだけ、フォルダは `r-x`）。最上位のフォルダだけは `drwx------`（0700）で、持ち主だけが読め、片付け（`rm`）と置き換え（`mv -T`）のために持ち主の書き込みを残す。サービスと deckctl は同じ利用者で動かす |
| `<名前>/current` | 今使う commit を指すリンク |
| `<名前>/state.json` | 今の commit・固定（`pinned`）・最後の結果（`result`・`detail`・`at`）・確かめた時刻・通らなかった commit |
| `<名前>/logs/<commit>.log` | 検証（`claude plugin validate`）の出力 |
| `.lock` | agent-sync・agent-pin・agent-unpin を重ねないためのロック。版の切り替えのロックとは別 |

## 試験

`deploy/tests/agent-sync.sh`（`cargo test -p deck-service --test deploy` が呼ぶ）が、偽物の `claude` で、取得・切り替え・検証に通らないとき・固定と再開・古い commit の片付け・外を指すリンク・手元の clone に触らないこと・出力に URL を出さないこと・設定の `agent_config_dir` に置くこと・レビューの決まりのファイルがない commit に切り替えないことを確かめます。
