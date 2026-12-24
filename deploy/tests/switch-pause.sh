#!/usr/bin/env bash
# deckctl switch・auto が、作業を一時停止して切り替える試験（docs/release-switch.md の「ターンの切れ目で切り替える」、#1237）。
#
#   bash deploy/tests/switch-pause.sh
#
# crates/deck-service/tests/deploy.rs が cargo test から呼ぶ。
set -euo pipefail
# shellcheck source=deploy/tests/switch-lib.sh
. "$(dirname "$0")/switch-lib.sh"

# 上限の1分を1秒に縮める。
drains() { # <版の drain の中身を変える欄…>
    python3 -I - "$FAKE/how/new/drain" "$@" <<'PY'
import json, sys
out, *pairs = sys.argv[1:]
status = {"can_pause": True, "blocking": 1, "unstarted": 0, "paused": 2,
          "waiting_on": [{"session": "secret-id", "tool": "Bash", "secs": 7}],
          "background": [{"kind": "local_bash", "secs": 9, "stopped": False},
                         {"kind": "local_agent", "secs": 5, "stopped": True}]}
for pair in pairs:
    key, _, value = pair.partition("=")
    status[key] = json.loads(value)
json.dump(status, open(out, "w"))
PY
}
pause_scene() { # <名前>
    auto_scene "$1"
    rm "$FAKE/how/next/no-entry"
    echo 3 >"$FAKE/how/new/busy"
    drains
    export DECK_DRAIN_MINUTE_SECS=1 DECK_AUTO_DRAIN_POLL=1 DECK_AUTO_PAUSE_MINUTES=1
    export DECK_AUTO_DRAIN_COOLDOWN_MINUTES=0
    unset DECK_AUTO_PAUSE_TRIES DECK_AUTO_DRAIN_ON_TIMEOUT DECK_AUTO_DRAIN_MINUTES
}
row() { # <式>  記録の最後の行を見る
    tail -1 "$DECK_HOME/auto/drain.jsonl" | python3 -I -c "import json,sys; r=json.load(sys.stdin); assert $1, r" ||
        fail "記録が違う（$1）"
}
timeouts() { python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1])).get("pause_timeouts", 0))' "$DECK_HOME/auto/auto.json"; }

pause_scene pause_quiet
drains blocking=0
run auto || fail "切り替えない"
grep -q 'ドレイン {"secs":660,"pause":true}' "$FAKE/log" || fail "一時停止を頼んでいない"
[ "$(active)" = next ] || fail "切り替えていない"
row 'r["result"] == "switch" and r["pause"] and r["sessions"] == 3 and r["paused"] == 2'
row '[b["kind"] for b in r["lost_background"]] == ["local_bash", "local_agent"]'
! grep -q "secret-id" "$DECK_HOME/auto/drain.jsonl" || fail "会話の ID を書いた"

# 1回目は見送り、続けて2回目に届いたら割り込む。
pause_scene pause_twice
run auto || fail "失敗にした"
[ "$(active)" = new ] || fail "1回目で割り込んだ"
grep -q "ドレインを解く" "$FAKE/log" || fail "見送りで解いていない"
[ "$(timeouts)" = 1 ] || fail "回数が $(timeouts)"
row 'r["result"] == "postpone" and r["still_running"] == [{"tool": "Bash", "secs": 7}]'
row '[b["kind"] for b in r["lost_background"]] == ["local_agent"]'
# main が進んでも数え続ける。
git -C "$DECK_AUTO_REMOTE" commit -q --allow-empty -m two
printf '{"version": "next", "commit": "%s", "reads_store": 46}\n' "$(git -C "$DECK_AUTO_REMOTE" rev-parse HEAD)" \
    >"$DECK_HOME/releases/next/release.json"
run auto || fail "失敗にした"
[ "$(active)" = next ] || fail "2回目に割り込まない"
has "2 回続けて届いた"
row 'r["result"] == "interrupt"'
[ "$(timeouts)" = 0 ] || fail "切り替えたのに回数が残った"

# 別の版で数えた回数と、間のあいた古い回数は使わない。
for stale in '"pause_version": "old"' '"pause_at": 1'; do
    pause_scene "pause_stale_${stale//[^a-z]/}"
    run auto || fail "失敗にした"
    python3 -I - "$DECK_HOME/auto/auto.json" "{$stale}" <<'PY'
import json, sys
state = json.load(open(sys.argv[1]))
state.update(json.loads(sys.argv[2]))
json.dump(state, open(sys.argv[1], "w"))
PY
    run auto || fail "失敗にした"
    [ "$(active)" = new ] || fail "古い回数で割り込んだ"
    [ "$(timeouts)" = 1 ] || fail "回数が $(timeouts)"
done

# 始まっていない会話が残っているときと、様子を読めないときは、割り込まず、数えない。
for held in unstarted=1 blocking=null; do
    pause_scene "pause_held_${held%%=*}"
    export DECK_AUTO_DRAIN_ON_TIMEOUT=interrupt DECK_AUTO_PAUSE_TRIES=1
    drains "$held"
    run auto || fail "失敗にした"
    [ "$(active)" = new ] || fail "割り込んだ"
    [ "$(timeouts)" = 0 ] || fail "数えた"
done

# 設定で、1回目に割り込む・割り込まない・一時停止を使わない・ドレインしない、を選べる。
pause_scene pause_interrupt
export DECK_AUTO_DRAIN_ON_TIMEOUT=interrupt
run auto || fail "失敗にした"
[ "$(active)" = next ] || fail "1回目に割り込まない"
pause_scene pause_never
export DECK_AUTO_PAUSE_TRIES=0
run auto && run auto && run auto || fail "失敗にした"
[ "$(active)" = new ] || fail "割り込んだ"
pause_scene pause_off
export DECK_AUTO_PAUSE_MINUTES=0 DECK_AUTO_DRAIN_MINUTES=1
run auto || fail "失敗にした"
grep -q 'ドレイン {"secs":660}' "$FAKE/log" || fail "今までのドレインでない"
row 'not r["pause"] and r["paused"] is None'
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

# 手の switch も同じ。上限を過ぎたらやめ、--force なら割り込む。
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

echo "通った"
