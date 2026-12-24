#!/usr/bin/env bash
# deckctl auto が、一時停止を使わないときと、止まらない作業に割り込まないときの試験（docs/release-switch.md の「ターンの切れ目で切り替える」、#1237）。
#
#   bash deploy/tests/switch-pause-held.sh
#
# crates/deck-service/tests/deploy.rs が cargo test から呼ぶ。
set -euo pipefail
# shellcheck source=deploy/tests/switch-lib.sh
. "$(dirname "$0")/switch-lib.sh"

# 始まっていない会話が残っているとき、途中で bot が停止されたとき、様子を読めないときは、割り込まず、数えない。
for held in unstarted=1 unstarted=null can_pause=false blocking=null; do
    pause_scene "pause_held_${held//=/_}"
    export DECK_AUTO_DRAIN_ON_TIMEOUT=interrupt DECK_AUTO_PAUSE_TRIES=1
    drains_later "$held"
    run auto || fail "失敗にした"
    [ "$(active)" = new ] || fail "割り込んだ"
    [ "$(timeouts)" = 0 ] || fail "数えた"
done

# 返事が空か壊れているときも、0件とは扱わない。
for broken in "" "{" "[]"; do
    pause_scene "pause_broken_${#broken}"
    export DECK_AUTO_PAUSE_TRIES=1
    printf '%s' "$broken" >"$FAKE/how/new/drain-later"
    run auto || fail "失敗にした"
    [ "$(active)" = new ] || fail "読めないのに切り替えた"
    has "（unknown）"
done

# それでも、待ち始めから6時間を過ぎたら割り込む。
pause_scene pause_six_hours
export DECK_AUTO_PAUSE_TRIES=0
run auto || fail "失敗にした"
[ "$(active)" = new ] || fail "すぐ割り込んだ"
python3 -I - "$DECK_HOME/auto/auto.json" <<'PY'
import json, sys
state = json.load(open(sys.argv[1]))
state["busy_since"] -= 6 * 3600
json.dump(state, open(sys.argv[1], "w"))
PY
run auto || fail "失敗にした"
[ "$(active)" = next ] || fail "6時間を過ぎても割り込まない"
has "6 時間を過ぎても終わらない"

# ドレインに入ったのに返事が誤りなら、解いてやめる（入れたままだと、期限まで作業が止まる）。
pause_scene pause_start_fails
touch "$FAKE/how/new/drain-fails"
run auto || fail "失敗にした"
[ "$(active)" = new ] || fail "切り替えた"
grep -q "ドレインを解く" "$FAKE/log" || fail "解いていない"

# 設定で、割り込まない・一時停止を使わない・ドレインしない、を選べる。
pause_scene pause_never
export DECK_AUTO_PAUSE_TRIES=0
run auto && run auto && run auto || fail "失敗にした"
[ "$(active)" = new ] || fail "割り込んだ"
pause_scene pause_off
export DECK_AUTO_PAUSE_MINUTES=0 DECK_AUTO_DRAIN_MINUTES=1
run auto || fail "失敗にした"
grep -q 'ドレイン {"secs":660}' "$FAKE/log" || fail "今までのドレインでない"
row 'not r["pause"] and r["paused"] is None and r["still_running"] is None and r["lost_background"] is None'
[ "$(timeouts)" = 0 ] || fail "一時停止を使わないのに数えた"
pause_scene pause_no_drain
export DECK_AUTO_DRAIN_MINUTES=0
run auto || fail "失敗にした"
! grep -q "ドレイン" "$FAKE/log" || fail "ドレインした"

# 一時停止できない版（この直しの前の版、bot の停止中）は、今までのドレインで待つ。
pause_scene pause_unable
drains can_pause=false
export DECK_AUTO_DRAIN_MINUTES=1
run auto || fail "失敗にした"
grep -q 'ドレイン {"secs":660}' "$FAKE/log" || fail "一時停止を頼んだ"

echo "通った"
