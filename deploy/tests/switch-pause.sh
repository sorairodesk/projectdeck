#!/usr/bin/env bash
# deckctl switch・auto が、作業を一時停止して切り替える試験（docs/release-switch.md の「ターンの切れ目で切り替える」、#1237）。
#
#   bash deploy/tests/switch-pause.sh
#
# crates/deck-service/tests/deploy.rs が cargo test から呼ぶ。
set -euo pipefail
# shellcheck source=deploy/tests/switch-lib.sh
. "$(dirname "$0")/switch-lib.sh"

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

# 設定で、1回目から割り込める。
pause_scene pause_interrupt
export DECK_AUTO_DRAIN_ON_TIMEOUT=interrupt
run auto || fail "失敗にした"
[ "$(active)" = next ] || fail "1回目に割り込まない"
# 手で切り替えて戻したら、前に数えた回数は使わない。
pause_scene pause_there_and_back
run auto || fail "失敗にした"
run switch --no-drain next || fail "切り替えない"
run rollback || fail "戻せない"
run auto || fail "失敗にした"
[ "$(active)" = new ] || fail "切り替える前の回数で割り込んだ"
[ "$(timeouts)" = 1 ] || fail "回数が $(timeouts)"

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
hasnt "最初の指示は消える"

echo "通った"
