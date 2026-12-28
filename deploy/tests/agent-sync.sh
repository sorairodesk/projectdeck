#!/usr/bin/env bash
# deckctl agent-sync・agent-pin・agent-unpin・agent-status の試験（docs/agent-config.md）。
# 本物の claude は起動せず、DECK_AGENT_CLAUDE に偽物を渡す。使う道具は git・python3・flock・tar。
#
#   bash deploy/tests/agent-sync.sh
#
# crates/deck-service/tests/deploy.rs が cargo test から呼ぶ。
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
deckctl="$here/../deckctl"
work="$(mktemp -d)"
trap 'chmod -R u+w "$work" 2>/dev/null; rm -rf -- "${work:?}"' EXIT

fail() { printf 'agent-sync の試験: %s\n' "$*" >&2; exit 1; }
check() { # <説明> <命令…>
    local what="$1"
    shift
    "$@" || fail "$what"
}

export DECK_HOME="$work/home"
export DECK_AGENT_DIR="$work/home/agent-config"
export GIT_CONFIG_GLOBAL="$work/gitconfig"
export GIT_CONFIG_NOSYSTEM=1
git config --global user.name test
git config --global user.email test@example.invalid
git config --global init.defaultBranch main
git config --global protocol.file.allow always
mkdir -p "$DECK_HOME"

# 偽物の claude: `plugin validate <道のり>` だけを受け、そのフォルダに BROKEN があれば落ちる。
fake="$work/fake-claude"
cat >"$fake" <<'SH'
#!/usr/bin/env bash
printf '%s\n' "$PWD $*" >>"$FAKE_LOG"
[ "$1 $2" = "plugin validate" ] || exit 64
[ ! -e "$3/BROKEN" ]
SH
chmod +x "$fake"
export DECK_AGENT_CLAUDE="$fake"
export FAKE_LOG="$work/fake.log"

upstream="$work/upstream"
git init -q "$upstream"
mkdir -p "$upstream/plugins/dev/.claude-plugin" "$upstream/plugins/dev/skills/a"
printf '{"name": "dev"}\n' >"$upstream/plugins/dev/.claude-plugin/plugin.json"
printf 'one\n' >"$upstream/plugins/dev/skills/a/SKILL.md"
commit() { # <説明>  upstream に commit して ID を出す
    git -C "$upstream" add -A
    git -C "$upstream" commit -q --allow-empty -m "$1"
    git -C "$upstream" rev-parse HEAD
}
c1="$(commit one)"

write_config() { # <keep> [<plugins の JSON>]
    python3 -I - "$DECK_HOME/config.json" "$upstream" "$work/clone" "$1" "${2:-{\"projectdeck\": [\"plugins/dev\"]\}}" <<'PY'
import json, sys
out, upstream, clone, keep, plugins = sys.argv[1:]
json.dump({"agent_repos": [{
    "name": "skills", "path": clone, "remote": upstream, "branch": "main",
    "interval_secs": 3600, "keep": int(keep), "plugins": json.loads(plugins),
}]}, open(out, "w"))
PY
}
write_config 3

current() { readlink "$DECK_AGENT_DIR/skills/current" 2>/dev/null || true; }
field() { python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1])).get(sys.argv[2]) or "")' "$DECK_AGENT_DIR/skills/state.json" "$1"; }
sync() { "$deckctl" agent-sync "$@" >>"$work/out.log" 2>&1; }

# 1. clone がなければ remote から作り、先頭を書き出して current を向ける。
check "初めての同期が通る" sync --now
check "current が先頭を指す" [ "$(current)" = "$c1" ]
check "書き出したフォルダがある" [ -f "$DECK_AGENT_DIR/skills/$c1/plugins/dev/skills/a/SKILL.md" ]
check "書き出したフォルダは書き換えられない" [ "$(stat -c %A "$DECK_AGENT_DIR/skills/$c1/plugins/dev/skills/a/SKILL.md" | cut -c3)" = - ]
check "current はフォルダの中の相対の名前" [ "$(readlink "$DECK_AGENT_DIR/skills/current")" = "$c1" ]
check "プラグインごとに検証した" grep -q " plugin validate plugins/dev$" "$FAKE_LOG"
check "結果は ok" [ "$(field result)" = ok ]
check "clone は bare" [ "$(git -C "$work/clone" rev-parse --is-bare-repository)" = true ]

# 2. 間隔より前は取りにいかない。--now なら取る。
printf 'two\n' >"$upstream/plugins/dev/skills/a/SKILL.md"
c2="$(commit two)"
check "間隔の前でも失敗にしない" sync
check "間隔の前は切り替えない" [ "$(current)" = "$c1" ]
check "--now で取る" sync --now
check "新しい commit に切り替わる" [ "$(current)" = "$c2" ]

# 3. 検証に通らない commit には切り替えず、同じ commit では何度も試さない。
touch "$upstream/plugins/dev/BROKEN"
c3="$(commit broken)"
if sync --now; then fail "検証に通らない commit で成功にした"; fi
check "検証に通らなければ前の commit のまま" [ "$(current)" = "$c2" ]
check "結果は failed" [ "$(field result)" = failed ]
check "通らなかった commit を覚える" [ "$(field failed_commit)" = "$c3" ]
check "書きかけを残さない" [ -z "$(find "$DECK_AGENT_DIR/skills" -maxdepth 1 -name '.partial-*')" ]
check "検証の記録を残す" [ -f "$DECK_AGENT_DIR/skills/logs/$c3.log" ]
calls="$(wc -l <"$FAKE_LOG")"
if sync --now; then fail "通らなかった commit で成功にした"; fi
check "同じ commit では検証し直さない" [ "$(wc -l <"$FAKE_LOG")" = "$calls" ]

# 4. 直した commit が来れば進む。
git -C "$upstream" rm -q plugins/dev/BROKEN
c4="$(commit fixed)"
check "直した commit に進む" sync --now
check "current が直した commit" [ "$(current)" = "$c4" ]
check "通らなかった印が消える" [ -z "$(field failed_commit)" ]

# 5. 古い commit に固定し、自動の更新を止める。消えた commit も書き出し直す。
c5="$(commit five)"
check "c5 に進む" sync --now
check "残す数（3）を超えた古いものは消す" [ ! -d "$DECK_AGENT_DIR/skills/$c1" ]
check "agent-pin が通る" "$deckctl" agent-pin skills "${c1:0:8}" >>"$work/out.log" 2>&1
check "固定した commit を指す" [ "$(current)" = "$c1" ]
check "固定を覚える" [ "$(field pinned)" = "$c1" ]
c6="$(commit six)"
check "固定中の同期は失敗にしない" sync --now
check "固定中は進まない" [ "$(current)" = "$c1" ]
check "agent-status が通る" "$deckctl" agent-status skills >"$work/status.log" 2>&1
check "agent-status が固定を出す" grep -q "（固定）" "$work/status.log"
check "agent-unpin で先頭に戻る" "$deckctl" agent-unpin skills >>"$work/out.log" 2>&1
check "固定を外すと先頭" [ "$(current)" = "$c6" ]
check "固定の印が消える" [ -z "$(field pinned)" ]
if "$deckctl" agent-pin skills 0000000 >>"$work/out.log" 2>&1; then fail "ない commit に固定した"; fi
check "ない commit では動かさない" [ "$(current)" = "$c6" ]

# 6. フォルダの外を指すリンクがある commit には切り替えない。
ln -s /etc/passwd "$upstream/plugins/dev/outside"
c7="$(commit link)"
if sync --now; then fail "外を指すリンクがある commit で成功にした"; fi
check "外を指すリンクがあれば前のまま" [ "$(current)" = "$c6" ]
git -C "$upstream" rm -q plugins/dev/outside
ln -s ../../../../etc/passwd "$upstream/plugins/dev/up"
c7b="$(commit uplink)"
if sync --now; then fail ".. で外へ出るリンクがある commit で成功にした"; fi
check ".. で外へ出るリンクがあれば前のまま" [ "$(current)" = "$c6" ]
git -C "$upstream" rm -q plugins/dev/up
# リポジトリの中にとどまる .. のリンクは使える（共通の skill を複数のプラグインから指すなど）。
mkdir -p "$upstream/shared/b"
printf 'shared\n' >"$upstream/shared/b/SKILL.md"
ln -s ../../../shared/b "$upstream/plugins/dev/skills/b"
c8="$(commit unlink)"
check "リンクを外した commit に進む" sync --now
check "current が c8" [ "$(current)" = "$c8" ]
check "中を指す .. のリンクをたどれる" [ -f "$DECK_AGENT_DIR/skills/$c8/plugins/dev/skills/b/SKILL.md" ]

# 7. 設定のプラグインのフォルダがなければ切り替えない。
write_config 3 '{"projectdeck": ["plugins/missing"]}'
c9="$(commit nine)"
if sync --now; then fail "プラグインのフォルダがないのに成功にした"; fi
check "プラグインがなければ前のまま" [ "$(current)" = "$c8" ]
write_config 3

# 8. 設定の形が違えば何もしない。
write_config 3 '{"projectdeck": ["../outside"]}'
if sync --now; then fail "リポジトリの外を指すプラグインの設定で成功にした"; fi
check "形の違う設定では動かさない" [ "$(current)" = "$c8" ]
write_config 3

# 8b. 設定のレビューの決まりのファイル（skills の review）がない commit には切り替えない。
with_review() { # <review の道のり>
    python3 -I - "$DECK_HOME/config.json" "$upstream" "$work/clone" "$1" <<'PY'
import json, sys
out, upstream, clone, review = sys.argv[1:]
json.dump({"agent_repos": [{
    "name": "skills", "path": clone, "remote": upstream, "branch": "main",
    "interval_secs": 3600, "keep": 3, "plugins": {"projectdeck": ["plugins/dev"]},
    "skills": {"projectdeck": {"before_push": ["dev:a"], "review": [review]}},
}]}, open(out, "w"))
PY
}
with_review review/SKILL.md
c9r="$(commit review-missing)"
if sync --now; then fail "レビューの決まりがないのに成功にした"; fi
check "レビューの決まりがなければ前のまま" [ "$(current)" = "$c8" ]
mkdir -p "$upstream/review"
printf 'rules\n' >"$upstream/review/SKILL.md"
c9s="$(commit review-added)"
check "レビューの決まりを足した commit に進む" sync --now
check "current が c9s" [ "$(current)" = "$c9s" ]
with_review ../outside.md
if sync --now; then fail "リポジトリの外を指すレビューの決まりの設定で成功にした"; fi
check "形の違うレビューの決まりでは動かさない" [ "$(current)" = "$c9s" ]
c8="$c9s"
write_config 3

# 8c. ハーネス（harnesses/）は deck-service --harness-check に通る commit にだけ切り替える。
if [ -n "${DECK_AGENT_SERVICE:-}" ]; then
    mkdir -p "$upstream/harnesses/hack"
    printf '{"version": 1, "work": {"permission_mode": "bypassPermissions"}}\n' >"$upstream/harnesses/hack/harness.json"
    c9h="$(commit harness-bad)"
    if sync --now; then fail "芯を弱めるハーネスで成功にした"; fi
    check "通らないハーネスでは前のまま" [ "$(current)" = "$c8" ]
    printf '{"version": 1, "work": {"append": "work.md"}}\n' >"$upstream/harnesses/hack/harness.json"
    printf 'extra\n' >"$upstream/harnesses/hack/work.md"
    c9i="$(commit harness-good)"
    check "通るハーネスの commit に進む" sync --now
    check "current が c9i" [ "$(current)" = "$c9i" ]
    # harness-v1 のあとに読める形が続く版でも、確かめる版として使える（続きが長いと、読む側が先に
    # 終わる作りでは必ず落ちる）。
    chatty="$work/chatty-service"
    cat >"$chatty" <<SH
#!/usr/bin/env bash
set -e
if [ "\$1" = --features ]; then echo harness-v1; seq 1 100000; exit; fi
exec "$DECK_AGENT_SERVICE" "\$@"
SH
    chmod +x "$chatty"
    printf 'again\n' >>"$upstream/harnesses/hack/work.md"
    c9i="$(commit harness-many-features)"
    if ! DECK_AGENT_SERVICE="$chatty" sync --now; then fail "読める形が多い版で進めない"; fi
    check "current が読める形の多い版で確かめた commit" [ "$(current)" = "$c9i" ]
    printf 'more\n' >>"$upstream/harnesses/hack/work.md"
    c9j="$(commit harness-no-checker)"
    if DECK_AGENT_SERVICE="$work/none" sync --now; then fail "確かめる版がないのに成功にした"; fi
    check "確かめる版がなければ前のまま" [ "$(current)" = "$c9i" ]
    git -C "$upstream" rm -q -r harnesses
    c8="$(commit harness-removed)"
    check "ハーネスを消した commit に進む" sync --now
    check "current が新しい先頭" [ "$(current)" = "$c8" ]
fi

# 9. 手元の作業用の clone を path にしても、origin の追跡と作業ツリーには触らない。
git clone -q "$upstream" "$work/working"
before="$(git -C "$work/working" rev-parse refs/remotes/origin/main)"
c10="$(commit ten)"
python3 -I - "$DECK_HOME/config.json" "$work/working" <<'PY'
import json, sys
out, clone = sys.argv[1:]
json.dump({"agent_repos": [{"name": "mine", "path": clone, "branch": "main"}]}, open(out, "w"))
PY
check "手元の clone で同期が通る" "$deckctl" agent-sync --now mine >>"$work/out.log" 2>&1
check "手元の clone の先頭を書き出す" [ "$(readlink "$DECK_AGENT_DIR/mine/current")" = "$c10" ]
check "origin の追跡は変えない" [ "$(git -C "$work/working" rev-parse refs/remotes/origin/main)" = "$before" ]
check "作業ツリーは変えない" [ -z "$(git -C "$work/working" status --porcelain)" ]

# 10. 別リポジトリの URL とパスを出力に出さない。
check "出力に clone 元を出さない" bash -c '! grep -qF "$1" "$2"' _ "$upstream" "$work/out.log"

# 11. DECK_AGENT_DIR を省くと、本番の設定の agent_config_dir（deck-service が読む場所）に置く。
python3 -I - "$DECK_HOME/config.json" "$work/working" "$work/elsewhere" <<'PY'
import json, sys
out, clone, where = sys.argv[1:]
json.dump({"agent_config_dir": where,
           "agent_repos": [{"name": "mine", "path": clone, "branch": "main"}]}, open(out, "w"))
PY
check "設定の置き場所で同期が通る" env -u DECK_AGENT_DIR "$deckctl" agent-sync --now mine >>"$work/out.log" 2>&1
check "設定の置き場所に書き出す" [ "$(readlink "$work/elsewhere/mine/current")" = "$c10" ]
check "設定の置き場所の状態を出す" bash -c 'env -u DECK_AGENT_DIR "$1" agent-status mine | grep -qF "${2:0:12}"' _ "$deckctl" "$c10"

printf 'agent-sync の試験: 通った\n'
