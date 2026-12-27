#!/usr/bin/env bash
# deckctl が、設定の隣のファイル（claude-accounts.json など）を版へ写す試験（docs/release-switch.md の
# 「設定の隣のファイル」、#866）。
#
#   bash deploy/tests/switch-side-files.sh
#
# crates/deck-service/tests/deploy.rs が cargo test から呼ぶ。
set -euo pipefail
# shellcheck source=deploy/tests/switch-lib.sh
. "$(dirname "$0")/switch-lib.sh"

put() { printf '%s\n' "$2" >"$DECK_HOME/$1"; }
used() { # <版> <ファイル> <中身>
    [ "$(cat "$DECK_HOME/releases/$1/$2" 2>/dev/null)" = "$3" ] || fail "$1 の $2 が「$3」でない"
}
unused() { [ ! -e "$DECK_HOME/releases/$1/$2" ] || fail "$1 に $2 がある"; }
mode() { [ "$(stat -c %a "$DECK_HOME/releases/new/$1")" = "$2" ] || fail "$1 の権限が $(stat -c %a "$DECK_HOME/releases/new/$1")"; }
all="agent-traces-off claude-accounts.json claude-prices.json codex.json github-identities.json second-review.json work-autonomy.json"

# 1つもなければ、何も写さず、何も言わない。
scene none
! grep -q "^隣" "$FAKE/log" || fail "隣のファイルがある"
run rollback || fail "戻せない"
hasnt "設定の隣"

# 進めるときと preflight で、決まった名前だけを、持ち主だけが読める形で写す。
scene copied
run rollback || fail "戻せない"
for name in $all; do put "$name" "1"; done
name=copied
: >"$DECK_HOME/agent-traces-off"
put unknown-side.json "1"
chmod 644 "$DECK_HOME/claude-accounts.json"
chmod 400 "$DECK_HOME/claude-prices.json"
mv "$DECK_HOME/second-review.json" "$DECK_HOME/data/elsewhere"
ln -s "$DECK_HOME/data/elsewhere" "$DECK_HOME/second-review.json"
mkdir -p "$DECK_HOME/data/codex-home/default"
echo secret >"$DECK_HOME/data/codex-home/default/auth.json"
mkdir -p "$DECK_HOME/data/codex-results/s-1"
: >"$FAKE/log"
run preflight new || fail "preflight が通らない"
! grep -q "^写し codex-home" "$FAKE/log" || fail "Codex の認証を写した"
! grep -q "^写し codex-results" "$FAKE/log" || fail "Codex の写しの控えを写した"
grep -qx "隣 new 待機: $all" "$FAKE/log" || fail "preflight で読めない"
unused new claude-accounts.json
run switch new || fail "切り替えられない"
grep -qx "隣 new: $all" "$FAKE/log" || fail "切り替えた版で読めない"
mode claude-accounts.json 600
mode claude-prices.json 400
mode agent-traces-off 600
used new second-review.json 1
[ ! -L "$DECK_HOME/releases/new/second-review.json" ] || fail "symlink のまま写した"
if ls "$DECK_HOME/releases/new" | grep -q '\.tmp$'; then fail "書きかけが残った"; fi

# 戻すときは、その版が前に使ったファイルのまま（old は1つも使っていない）。違うものの名前だけを知らせる。
put claude-accounts.json "secret-2"
run rollback || fail "戻せない"
runs old
unused old claude-accounts.json
has "今の $DECK_HOME と違うもの: claude-accounts.json claude-prices.json"
hasnt "secret-2"
run rollback || fail "new へ戻せない"
used new claude-accounts.json 1
has "違うもの: claude-accounts.json"
hasnt "claude-prices.json"

# 進めるときは、元の今の中身にし、元から消したものは版からも消す。
run rollback || fail "戻せない"
rm "$DECK_HOME/claude-prices.json" "$DECK_HOME/agent-traces-off"
run switch new || fail "切り替えられない"
used new claude-accounts.json secret-2
unused new claude-prices.json
unused new agent-traces-off
used new github-identities.json 1

# 読めないものがあれば、何も変えずに止める。前の版は動いたまま。
for broken in link folder; do
    scene "unreadable_$broken"
    run rollback || fail "戻せない"
    put claude-accounts.json 1
    if [ "$broken" = link ]; then
        ln -s "$DECK_HOME/nowhere" "$DECK_HOME/work-autonomy.json"
    else
        mkdir "$DECK_HOME/work-autonomy.json"
    fi
    # 版の設定にも、まだ手を付けていない。
    sed -i 's/^{/{"host_id": "changed", /' "$DECK_HOME/config.json"
    : >"$FAKE/log"
    before="$(state)"
    run preflight new && fail "preflight が通った"
    ! find "$DECK_HOME/preflight" -name 'deck*.sqlite3' | grep -q . || fail "先に保存先を写した"
    run switch new && fail "切り替えた"
    has "work-autonomy.json を読めない"
    has "設定の隣のファイルを写せない"
    unchanged
    unused new claude-accounts.json
    [ ! -s "$FAKE/log" ] || fail "何かを動かした"
done

# 本番の設定が symlink でも、読むのは DECK_HOME の中（リンク先の隣ではない）。
scene linked
run rollback || fail "戻せない"
mv "$DECK_HOME/config.json" "$DECK_HOME/data/config.json"
ln -s "$DECK_HOME/data/config.json" "$DECK_HOME/config.json"
put claude-accounts.json here
echo there >"$DECK_HOME/data/claude-accounts.json"
run switch new || fail "切り替えられない"
used new claude-accounts.json here

# auto が切り戻したときは、違うものの名前を記録と知らせに書く。
auto_scene auto_note
put work-autonomy.json 1
run auto && fail "失敗を伝えない"
runs new
grep -q "と違うもの: work-autonomy.json" "$DECK_HOME/auto/auto.json" || fail "違うものを書いていない"

echo "通った"
