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
    case "$held" in
        unstarted=1) why="まだ始まっていない会話がある" ;;
        can_pause=*) why="bot が停止されたか、一時停止できなくなった" ;;
        *) why="ドレインの様子を読めない" ;;
    esac
    has "割り込む回数には数えない（$why）"
    grep -q "割り込む回数には数えない（$why）" "$DECK_HOME/auto/auto.json" || fail "わけを記録していない"
done

# 作業は止まったが、途中で bot が停止されたら、切り替えずに解く（切り替えると、止めた手動の作業が続かない）。止めた
# 作業がなければ、そのまま切り替える。
pause_scene pause_bot_stopped
drains_later can_pause=false blocking=0
run auto || fail "失敗にした"
[ "$(active)" = new ] || fail "切り替えた"
has "作業を止めている間に、切り替えられなくなった。割り込む回数には数えない（bot が停止されたか、"
grep -q "ドレインを解く" "$FAKE/log" || fail "解いていない"
row 'r["result"] == "postpone"'
[ "$(timeouts)" = 0 ] || fail "数えた"
run switch next && fail "手の switch が切り替えた"
has "bot が停止されたか、一時停止できなくなったので、切り替えをやめた"
[ "$(active)" = new ] || fail "切り替えた"
drains_later can_pause=false blocking=0 paused=0
run auto || fail "失敗にした"
[ "$(active)" = next ] || fail "止めた作業がないのに見送った"
# 残りが止まるのを待たずに見送る（待っても結果は同じで、止めた手動の作業が無駄に止まる）。6時間を過ぎていても見送る。
pause_scene pause_bot_stopped_early
drains_later can_pause=false
export DECK_DRAIN_MINUTE_SECS=60
SECONDS=0
run auto || fail "失敗にした"
((SECONDS < 40)) || fail "上限まで待った"
waited_since $((7 * 3600))
SECONDS=0
run auto || fail "失敗にした"
[ "$(active)" = new ] && ((SECONDS < 40)) || fail "6時間を過ぎた回に切り替えた"
run switch --force next || fail "--force でも切り替えない"
has "止めた作業は、bot を再開すると次の版が続ける"
row 'r["result"] == "interrupt"'
# bot が動いていて、まだ始まっていない会話だけが残ったときは、そう言う。
pause_scene pause_only_unstarted
drains_later blocking=0 unstarted=1
run auto || fail "失敗にした"
[ "$(active)" = new ] || fail "切り替えた"
has "割り込む回数には数えない（まだ始まっていない会話がある）"
hasnt "bot が停止"
run switch next && fail "手の switch が切り替えた"
has "まだ始まっていない会話があるので、切り替えをやめた"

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
drains unstarted=2
run auto || fail "失敗にした"
[ "$(active)" = new ] || fail "すぐ割り込んだ"
since="$(field busy_since)"
sleep 1
run auto || fail "失敗にした"
[ "$(field busy_since)" = "$since" ] || fail "待ち始めの時刻が進んだ"
waited_since $((6 * 3600))
run auto || fail "失敗にした"
[ "$(active)" = next ] || fail "6時間を過ぎても割り込まない"
has "6 時間を過ぎても終わらない"
has "まだ始まっていない会話が 2 個ある"

# ドレインに入ったのに返事が誤りなら、解いてやめる（入れたままだと、期限まで作業が止まる）。
pause_scene pause_start_fails
touch "$FAKE/how/new/drain-fails"
run auto || fail "失敗にした"
[ "$(active)" = new ] || fail "切り替えた"
grep -q "ドレインを解く" "$FAKE/log" || fail "解いていない"
# 続けて試すと止めては解くのを繰り返すので、間を置く。
export DECK_AUTO_DRAIN_COOLDOWN_MINUTES=30
: >"$FAKE/log"
run auto || fail "失敗にした"
! grep -q "ドレイン" "$FAKE/log" || fail "間を置かずに入った"
# 6時間を過ぎても割り込まないが、1度だけ知らせる。
export DECK_AUTO_DRAIN_COOLDOWN_MINUTES=0
hasnt "切り替えを待っています"
waited_since $((6 * 3600))
run auto || fail "失敗にした"
[ "$(active)" = new ] || fail "切り替えた"
has "切り替えを待っています: "
has "ドレインに入れられないので 6 時間以上待っている"
run auto || fail "失敗にした"
hasnt "切り替えを待っています"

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
