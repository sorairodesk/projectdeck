#!/usr/bin/env bash
# deckctl install・switch・rollback・auto の試験（docs/release-switch.md の「前の版が保存先を読めないとき」、#773）。
#
#   bash deploy/tests/switch.sh
#
# crates/deck-service/tests/deploy.rs が cargo test から呼ぶ。
set -euo pipefail
# shellcheck source=deploy/tests/switch-lib.sh
. "$(dirname "$0")/switch-lib.sh"

# 版を置くときに、読める保存先の版を書く。
name=install
export DECK_HOME="$work/install"
mkdir -p "$work/source/crates/deck-web" "$work/tools" "$work/target/release"
cp "$FAKE"/bin/* "$work/target/release/"
cp "$FAKE/entry" "$work/target/release/deck-entry"
printf '#!/bin/sh\nmkdir -p "$1"\n' >"$work/source/crates/deck-web/build.sh"
printf '#!/bin/sh\n' >"$work/tools/cargo"
chmod +x "$work/source/crates/deck-web/build.sh" "$work/tools/cargo"
out="$(PATH="$work/tools:$PATH" CARGO_TARGET_DIR="$work/target" "$deckctl" install v1 "$work/source" 2>&1)" ||
    fail "版を置けない"
grep -q '"reads_store": 45' "$DECK_HOME/releases/v1/release.json" || fail "読める版を書いていない"

# 読めれば、今まで通り戻せる。
scene readable
run rollback || fail "戻せない"
runs old
enabled old
[ "$(active)" = old ] || fail "入口が old を向いていない"

# 読めなければ、今の版を止める前に断り、何も変えない。
scene refused
floor 45
before="$(state)"
run rollback && fail "断らない"
[ "$code" = 3 ] || fail "終わり方が $code"
has "v45 以降の版でしか読めないが、old が読めるのは v41 まで"
has "何も変えていない"
hasnt "本番が答えていません"
unchanged
[ ! -s "$FAKE/log" ] || fail "何かを動かした"
run status
has "今は old へ戻せない"
# 理由がなくなれば戻せる。
floor 43
run rollback && fail "記録のない版を 41 より新しいとみなした"
floor 41
run rollback || fail "理由がなくなっても戻せない"
runs old

# 印の表がない保存先は、その形を知っている版でしか読めない。確かめられない保存先でも戻さない。
scene unknown
python3 -I -c 'import sqlite3,sys; sqlite3.connect(sys.argv[1]).execute("DROP TABLE deck_compat")' "$DECK_HOME/data/deck.sqlite3"
run rollback && fail "印のない保存先で戻した"
has "v45 以降"
cp "$DECK_HOME/config.json" "$DECK_HOME/data/deck.sqlite3"
rm -f "$DECK_HOME"/data/deck.sqlite3-*
run rollback && fail "読めない保存先で戻した"
has "確かめられない"
never_started old

# 今の版が初めから答えなければ、読めない版を起こさず、知らせる。
scene already_down
floor 45
"$FAKE/systemctl" stop deck-service@new.service
: >"$FAKE/log"
run rollback && fail "断らない"
[ "$code" = 3 ] || fail "終わり方が $code"
has "本番が答えていません"
never_started old

# 確かめたあと、止めるまでの間に値が上がれば、止めた版をそのまま起こし直す。
scene raised_while_stopping
echo 45 >"$FAKE/how/new/raise-on-stop"
run rollback && fail "断らない"
[ "$code" = 3 ] || fail "終わり方が $code"
has "new をそのまま起こし直した"
runs new
enabled new
never_started old
[ "$(active)" = new ] || fail "入口を向け直した"
grep -q "停止 new" "$FAKE/log" || fail "止める前に断った"

# 起こし直した版が答えなければ、読めない版は起こさずに知らせる。
scene raised_and_stuck
echo 45 >"$FAKE/how/new/raise-on-stop"
touch "$FAKE/how/new/dead-later"
run rollback && fail "断らない"
has "本番が答えていません"
hasnt "そのまま起こし直した"
never_started old
[ "$(active)" = new ] || fail "入口を向け直した"

# 新しい版が起きなければ、今まで通り前の版に戻る。前の版に読める版の記録がなくても、動いていた形なら読める。
scene recover_to_the_stopped
release next 46
rm "$DECK_HOME/releases/new/release.json"
floor 45
touch "$FAKE/how/next/dead"
run switch next && fail "失敗を伝えない"
has "new に戻った"
runs new
enabled new
[ "$(active)" = new ] || fail "入口を向け直した"

# 切り替えの途中で失敗し、前の版が保存先を読めなくなっていれば、新しい版で復旧する。
scene recover_with_new
release next 46
echo 46 >"$FAKE/how/next/raise-on-start"
touch "$FAKE/how/next/no-active"
run switch next && fail "失敗を伝えない"
has "新しい版 next で復旧した"
hasnt "本番が答えていません"
runs next
enabled next
[ ! -f "$FAKE/units/new.enabled" ] || fail "new も次に起動する"
[ "$(active)" = next ] || fail "入口が next を向いていない"
[ "$(cat "$DECK_HOME/previous")" = new ] || fail "前の版の記録が違う"
never_started new

# 起動確認を通っても、入口から答えなければ復旧したと言わない。
scene recover_without_an_answer
release next 46
echo 46 >"$FAKE/how/next/raise-on-start"
touch "$FAKE/how/next/no-active" "$FAKE/how/next/no-entry"
run switch next && fail "失敗を伝えない"
hasnt "復旧した"
has "本番が答えていません"
never_started new

# 新しい版も起きなければ、どちらでも復旧したと言わない。
scene recover_with_neither
release next 46
echo 46 >"$FAKE/how/next/raise-on-start"
touch "$FAKE/how/next/no-active" "$FAKE/how/next/dead-later"
run switch next && fail "失敗を伝えない"
hasnt "復旧した"
has "本番が答えていません"
never_started new
[ "$(active)" = new ] || fail "入口を向け直した"

# 自動の切り替えも同じ。切り替えたあとに入口が答えなくても、前の版が読めなければ戻さずに知らせる。
auto_scene auto_rolls_back
run auto && fail "失敗を伝えない"
has "new に戻した"
runs new
[ "$(active)" = new ] || fail "入口が new を向いていない"

auto_scene auto_stays
echo 46 >"$FAKE/how/next/raise-on-start"
run auto && fail "失敗を伝えない"
has "前の版に戻せません"
runs next
never_started new
[ "$(active)" = next ] || fail "入口を向け直した"

echo "通った"
