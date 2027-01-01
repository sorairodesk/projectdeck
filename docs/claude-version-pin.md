# 本番の Claude Code の版を固定する

本番の deck-service が起こす `claude` を、契約試験で確かめた版に固定する手順です（#206）。上から順に実行します。設定を変えるのは利用者で、Deck や CI はこの設定を変えません。

この手順は書いた時点では本番で試していません。想定と違う出力が出たら、そこで止めて原因を確かめてから進んでください。④で設定を置くまでは、本番の動きは変わりません。

## 仕組みと前提

- deck-service は `claude` を名前だけで起こし、自分の `PATH` から探します。版を固定するには、固定した版の本体を専用のフォルダに置き、ユニットの `PATH` の先頭に足します。
- 契約試験が取り込むのは Linux の x86_64 向けの本体（npm の `@anthropic-ai/claude-code-linux-x64`）です。この手順が対象にするのは、その環境で[版の切り替え](release-switch.md) の systemd のユーザーユニット `deck-service@<版>.service` を使う本番です。`uname -m` が `x86_64` で、musl でなく glibc の Linux であることを確かめます。
- 以下の `<版>` は Deck の版の名前で、Claude Code の版とは別です。

コマンドは同じシェルで続けて実行します。途中で開き直したら、①の変数を入れ直してください。

## ① 今の版と自動更新を確かめる

```bash
deck_home="${DECK_HOME:-$HOME/.local/share/projectdeck-deploy}"
"$deck_home/bin/deckctl" status                      # 「今の版」を読む
release=<版>
unit="deck-service@$release.service"
systemctl --user cat "$unit"                         # 今の本番のユニットと drop-in
systemctl --user show -p Environment --value "$unit" # PATH を読む
unit_path='<上の出力の PATH= の値>'
env -i HOME="$HOME" PATH="$unit_path" sh -c 'command -v claude; readlink -f "$(command -v claude)"; claude --version'
env -i HOME="$HOME" PATH="$unit_path" claude doctor
```

- `deckctl` が `$deck_home/bin/` になければ、リポジトリの `deploy/deckctl status` を使います。
- `command -v claude` と `claude --version` が、次に Deck が起こす本体と版です。
- ユニットの `Environment=` に `DISABLE_AUTOUPDATER` か `DISABLE_UPDATES` がすでにあれば、`claude doctor` の行の `env -i` にも同じ値を足します。
- 動いている作業がどの本体を使っているかは、`systemd-cgls --user-unit "$unit"` で `claude` の PID を調べ、`readlink -f /proc/<PID>/exe` で見ます。画面では、セッションの上の「CLI」の表示が版です（[agent-config.md](agent-config.md)）。
- `claude doctor` の `Auto-updates` の行が `enabled` なら自動更新が有効で、`disabled` なら止まっています。この行が出ない版や入れ方では、公式の[更新の説明](https://code.claude.com/docs/en/setup#update-claude-code)で入れ方ごとの確かめ方を調べてから進みます。

出力した版と本体の道のりは、⑥で元に戻ったかを確かめるために控えておきます。

## ② 固定する版を決める

固定する版は契約試験の版（[`contract/claude-code.json`](../crates/deck-agent/contract/claude-code.json)）と同じにします。リポジトリを取り出したフォルダで読みます。

```bash
git fetch origin
git switch --detach origin/develop   # 普段の作業に使っていないフォルダで行う
cat crates/deck-agent/contract/claude-code.json
```

- **契約試験の版が①の版より古いとき：** 固定を進めず、先に契約試験の版を上げる PR を出します（[手順](../crates/deck-agent/contract/README.md#版を上げる)）。CI の `contract` の job が通って develop に入ってから、②をやり直します。
- **契約試験の版が①の版と同じか新しいとき：** その版に固定します。新しいときは、固定で本番の版が上がります。
- 本番の Deck の commit（`$deck_home/releases/$release/release.json` の `commit`）にも同じファイルがあれば、版が同じかを見ます。ないか違うときは、本番の Deck とその版の組み合わせを契約試験が確かめていないので、④の `--agent-check` の結果で判断します。

## ③ 固定した版を取り込む

②のフォルダで実行します。[`fetch_claude.py`](../.github/scripts/fetch_claude.py) は npm の配布物を取り込み、`claude-code.json` のハッシュと違えば何も展開せずに失敗します。

```bash
pin_version="$(python3 -c 'import json; print(json.load(open("crates/deck-agent/contract/claude-code.json"))["version"])')"
pin_dir="$HOME/.local/share/claude-pinned/$pin_version"
test ! -e "$pin_dir" && python3 .github/scripts/fetch_claude.py "$pin_dir"
"$pin_dir/claude" --version   # pin_version と同じであること
ls -ld "$pin_dir" "$pin_dir/claude"   # ほかの利用者が書けないこと
```

`pin_dir` がすでにあると、取り込みは実行しません。動いている作業が使う本体を上書きしないためです。途中で失敗して残ったフォルダは、使っているプロセスがないことを確かめて消してから、やり直します。

## ④ サービスにその版を使わせ、自動更新を止める

### 置く前に確かめる

固定する版で、本番の Deck が小さなエージェントを1ターン動かせるかを見ます（[エージェントで確かめる](release-switch.md#エージェントで確かめる)）。モデルを1回呼びます。

```bash
env -i HOME="$HOME" USER="$USER" LANG="${LANG:-C.UTF-8}" XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" \
    PATH="$pin_dir:$unit_path" DISABLE_AUTOUPDATER=1 DISABLE_UPDATES=1 \
    "$deck_home/releases/$release/bin/deck-service" --agent-check "$deck_home/config.json"
echo "exit $?"
```

0 でなければ、設定を置かずに終えます。ユニットの `Environment=` に `PATH` のほかの値があれば、この行にも足します。

### drop-in を置く

ユニットの本体は書き換えず、drop-in を足します。後から読む `Environment=` が、同じ名前の前の値を置き換えます。

```bash
dropin="$HOME/.config/systemd/user/deck-service@.service.d"
mkdir -p "$dropin"
cat > "$dropin/pin-claude.conf" <<EOF
[Service]
Environment=PATH=$pin_dir:$unit_path
Environment=DISABLE_AUTOUPDATER=1
Environment=DISABLE_UPDATES=1
EOF
cat "$dropin/pin-claude.conf"   # PATH の先頭が pin_dir で、空白を含まないこと
systemctl --user daemon-reload
```

- `DISABLE_AUTOUPDATER=1` は裏の自動更新を止め、`DISABLE_UPDATES=1` は `claude update` と `claude install` も止めます（[環境変数](https://code.claude.com/docs/en/env-vars)）。Deck の作業の中から、端末で使っているほうの `claude` が更新されないようにするためです。
- `daemon-reload` のあとは、次に起こす版のユニットにこの drop-in が効きます。`deckctl auto` が動いていれば、次の切り替えで反映されます。切り替えの前後の `--agent-check` も、ユニットの `Environment=` で動きます。

## ⑤ 反映して確かめる

すぐ反映するには、今の版を起動し直します。動いている作業は割り込まれ、起動のあとに続きを頼みます。まだ始まっていない会話の最初の指示は消えるので、作業のないときに実行します（[設定の隣のファイル](release-switch.md#設定の隣のファイル) の「すぐ効かせる」）。

```bash
systemctl --user restart "$unit"
systemctl --user is-active "$unit"
pid="$(systemctl --user show -p MainPID --value "$unit")"
tr '\0' '\n' < "/proc/$pid/environ" | grep -E '^(PATH|DISABLE_AUTOUPDATER|DISABLE_UPDATES)='
env -i HOME="$HOME" PATH="$pin_dir:$unit_path" DISABLE_AUTOUPDATER=1 DISABLE_UPDATES=1 claude doctor
```

- 動いているプロセスの `PATH` の先頭が `pin_dir` で、`DISABLE_` の2つが `1` であること。
- `claude doctor` の `Auto-updates` の行が環境変数で止まった表示（`disabled`）であること。
- 画面で作業を1つ送り、`systemd-cgls --user-unit "$unit"` と `readlink -f /proc/<PID>/exe` で、本体が `$pin_dir/claude` であること。セッションの「CLI」の表示が固定した版であること。
- `journalctl --user -u "$unit" -n 50` に、`claude` の起動の失敗がないこと。

Claude のアカウントのフォルダの `settings.json` の `env` に同じ名前の値があると、そちらが効くことがあります。表示が合わなければ確かめます。

## ⑥ 元に戻す

```bash
rm "$HOME/.config/systemd/user/deck-service@.service.d/pin-claude.conf"
systemctl --user daemon-reload
systemctl --user restart "$unit"    # ⑤と同じく、動いている作業は割り込まれる
```

①をもう一度実行し、本体の道のりと自動更新が控えた状態に戻ったことを確かめます。①の `unit_path` は、drop-in を外したあとの値を入れ直します。端末の `claude` が自動更新していれば、戻したあとの版は控えた版より新しくなります。

固定した本体のフォルダは、使っているプロセスがなくなってから消します。

Deck の切り替えが `--agent-check` で止まり続けるときも、この手順で drop-in を外してから `deckctl auto --retry` を実行します。

## ⑦ あとで版を上げる

固定した版は Deck を切り替えても変わりません。

1. 契約試験の版を上げる PR を出し、CI の `contract` の job を通して develop に入れます（[手順](../crates/deck-agent/contract/README.md#版を上げる)）。
2. ①で `release`・`unit` を入れ直し、`unit_path` には、今の `PATH` から固定のフォルダ（`claude-pinned` の下）を除いた値を入れます。
3. ②と③で、新しい版を別のフォルダに取り込みます。前の版のフォルダは残します。
4. ④と⑤をやり直します。drop-in は新しい内容で上書きします。

上げた版を戻すときは、drop-in の `PATH` の先頭を前の版のフォルダに書き換え、`daemon-reload` して、⑤で確かめます。

## ⑧ この手順の対象外

- **Duet の窓口（`duet_gateway`）：** deck-service が起こすので、`program` を書いていなければ、同じ `PATH` から固定した版を使います。固定から外すには、本番の設定の `duet_gateway.program` に、端末で使う `claude` の道のりを書きます。次に版を切り替えたときから効きます。自動更新を止める環境変数は、窓口にも引き継がれます。
- **別の端末の `claude`：** 端末の一覧の `claude` に書いた本体を使います。版も自動更新もその端末で決めます。
- **利用者が自分の端末で開く `claude`：** 版も自動更新も今までどおりです。
- **ほかの使い方：** AI の構成の検査（`deck-agent-sync`）、Codex、CI の契約試験の設定は変えません。
