#!/usr/bin/env bash
# deckctl auto が、設定や版のために、割り込まない・一時停止を使わないときの試験（docs/release-switch.md の「ターンの切れ目で切り替える」、#1237）。
#
#   bash deploy/tests/switch-pause-off.sh
#
# crates/deck-service/tests/deploy.rs が cargo test から呼ぶ。
set -euo pipefail
# shellcheck source=deploy/tests/switch-lib.sh
. "$(dirname "$0")/switch-lib.sh"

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
waited_since $((6 * 3600))
run auto || fail "失敗にした"
[ "$(active)" = next ] || fail "6時間を過ぎても割り込まない"
has "止めた作業は、bot を再開すると次の版が続ける"
hasnt "次の版が同じ会話を続ける"

echo "通った"
