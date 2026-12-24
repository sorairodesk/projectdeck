#!/usr/bin/env bash
# 手の deckctl switch が、作業を一時停止して切り替える試験（docs/release-switch.md の「ターンの切れ目で切り替える」、#1237）。
#
#   bash deploy/tests/switch-pause-by-hand.sh
#
# crates/deck-service/tests/deploy.rs が cargo test から呼ぶ。
set -euo pipefail
# shellcheck source=deploy/tests/switch-lib.sh
. "$(dirname "$0")/switch-lib.sh"

# 上限を過ぎたらやめ、--force なら割り込む。
pause_scene pause_by_hand
export DECK_SWITCH_DRAIN_MINUTES=1
run switch next && fail "上限を過ぎても切り替えた"
has "切り替えをやめた"
grep -q "ドレインを解く" "$FAKE/log" || fail "解いていない"
row 'r["result"] == "postpone"'
unset DECK_SWITCH_DRAIN_MINUTES
run switch --force next || fail "切り替えない"
has "上限の 20 分"
grep -q 'ドレイン {"secs":1800,"pause":true}' "$FAKE/log" || fail "一時停止を頼んでいない"
[ "$(active)" = next ] || fail "切り替えていない"
row 'r["result"] == "interrupt"'
hasnt "まだ始まっていない会話"
pause_scene pause_force_unstarted
export DECK_SWITCH_DRAIN_MINUTES=1
drains unstarted=2
run switch --force next || fail "切り替えない"
has "まだ始まっていない会話が 2 個ある"
# 待ち始めたときにもう上限の時刻でも、1度は様子を見てから決める。
pause_scene pause_limit_already_past
export DECK_SWITCH_DRAIN_MINUTES=1 DECK_DRAIN_MINUTE_SECS=0
drains unstarted=2
run switch next && fail "上限を過ぎても切り替えた"
has "作業中のセッションがある（1）"
row 'r["result"] == "postpone" and r["paused"] == 2 and r["still_running"]'
drains blocking=0
run switch next || fail "止まった作業を見ずに、切り替えをやめた"
row 'r["result"] == "switch"'
pause_scene pause_force_unreadable
export DECK_SWITCH_DRAIN_MINUTES=1
drains blocking=null unstarted=null
run switch --force next || fail "切り替えない"
has "まだ始まっていない会話があるかは読めなかった"
# 一時停止を使わないドレインでも、会話の数を見て知らせる。
pause_scene pause_force_plain
export DECK_AUTO_PAUSE_MINUTES=0 DECK_SWITCH_DRAIN_MINUTES=1 DECK_AUTO_DRAIN_MINUTES=1
drains unstarted=2
run switch --force next || fail "切り替えない"
has "まだ始まっていない会話が 2 個ある"
pause_scene pause_plain_unreadable
export DECK_AUTO_PAUSE_MINUTES=0 DECK_SWITCH_DRAIN_MINUTES=1
printf '' >"$FAKE/how/new/drain-later"
run switch --force next || fail "切り替えない"
has "まだ始まっていない会話があるかは読めなかった"

echo "通った"
