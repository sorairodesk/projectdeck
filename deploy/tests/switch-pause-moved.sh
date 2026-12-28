#!/usr/bin/env bash
# deckctl switch・auto が待っている間に、手で版が替わったときの試験（docs/release-switch.md の「ターンの切れ目で切り替える」、#1550）。
#
#   bash deploy/tests/switch-pause-moved.sh
#
# crates/deck-service/tests/deploy.rs が cargo test から呼ぶ。
set -euo pipefail
# shellcheck source=deploy/tests/switch-lib.sh
. "$(dirname "$0")/switch-lib.sh"

later() { # <deckctl の引数…>  裏で動かす
    : >"$work/later"
    "$deckctl" "$@" >"$work/later" 2>&1 &
    waiting=$!
}
finishes() {
    code=0
    wait "$waiting" || code=$?
    out="$(cat "$work/later")"
}
switched_by_hand() { # 手で別の版に替えて、また戻した（ロックを取っている間は deckctl を使えないので、記録だけを替える）
    python3 -I - "$DECK_HOME/active.json" <<'PY'
import json, sys
active = json.load(open(sys.argv[1]))
active["switched_at"] = "2000-01-01T00:00:00+00:00"
json.dump(active, open(sys.argv[1], "w"))
PY
}
gave_up() { # 戻した old のまま、同じ commit は --retry まで試さない
    runs old
    [ "$(active)" = old ] || fail "戻した版を上書きした"
    has "自動の切り替えをやめました"
    has "手で new から old に替わった"
    [ "$(field result)" = blocked ] || fail "記録が $(field result)"
    never_started next
    run auto || fail "失敗にした"
    [ "$(active)" = old ] || fail "同じ commit をまた試した"
}

# ドレインで待っている間の rollback。
pause_scene moved_drain
export DECK_DRAIN_MINUTE_SECS=10
later auto
begins "$waiting" "ドレイン {"
run rollback || fail "戻せない"
finishes
[ "$code" = 0 ] || fail "失敗にした"
gave_up
run auto --retry || fail "失敗にした"
[ "$(active)" = next ] || fail "--retry でも切り替えない"

# 版を作って確かめている間の rollback。戻した版の作業も止めない。
pause_scene moved_check
cp "$FAKE/how/new/busy" "$FAKE/how/new/drain" "$FAKE/how/old/"
printf '%s\n' "'$deckctl' rollback" >"$FAKE/drill-hook"
run auto || fail "失敗にした"
rm "$FAKE/drill-hook"
! grep -q "ドレイン {" "$FAKE/log" || fail "戻した版をドレインに入れた"
gave_up

# 見送ったあと、次の回までの rollback。
pause_scene moved_between
run auto || fail "失敗にした"
[ "$(field result)" = busy ] || fail "見送っていない"
run rollback || fail "戻せない"
run auto || fail "失敗にした"
gave_up

# ドレインのあと、切り替えのロックを待っている間。
pause_scene moved_lock
export DECK_DRAIN_MINUTE_SECS=60
later auto
begins "$waiting" "ドレイン {"
exec 7>"$DECK_HOME/.lock"
flock 7
drains blocking=0
begins "$waiting" "作業中のターンが終わったか"
switched_by_hand
exec 7>&-
finishes
[ "$code" = 0 ] || fail "失敗にした"
[ "$(active)" = new ] || fail "替わった版を上書きした"
[ "$(field result)" = blocked ] || fail "記録が $(field result)"
grep -q "ドレインを解く" "$FAKE/log" || fail "解いていない"

# ドレインの前にロックを待っている間。替わった版の作業を止めない。
pause_scene moved_before_drain
# 確かめが終わるところでロックを取り、auto がロックを待つところまで進める。
printf '%s\n' 'echo 確かめ >>"$FAKE/log"; until [ -f "$FAKE/held" ]; do sleep 0.1; done' >"$FAKE/drill-hook"
later auto
begins "$waiting" "確かめ"
exec 7>"$DECK_HOME/.lock"
flock 7
touch "$FAKE/held"
rm "$FAKE/drill-hook"
sleep 2
switched_by_hand
exec 7>&-
finishes
[ "$(field result)" = blocked ] || fail "記録が $(field result)"
has "手で版が替わった（別の版を経て、今は new）"
! grep -q "ドレイン {" "$FAKE/log" || fail "替わった版をドレインに入れた"

# 待っている間に手で同じ版へ切り替えたら、やめたとは知らせない。
pause_scene moved_same
export DECK_DRAIN_MINUTE_SECS=10
later auto
begins "$waiting" "ドレイン {"
run switch --no-drain next || fail "切り替えない"
finishes
[ "$code" = 0 ] || fail "失敗にした"
has "手で next に切り替わった"
hasnt "自動の切り替えをやめました"
[ "$(field result)" = ok ] && [ "$(active)" = next ] || fail "記録が $(field result)"

# 切り替えに失敗して今の版に戻ったのは、手で替えたことにしない。
pause_scene moved_failed
drains blocking=0
touch "$FAKE/how/next/dead"
run auto || fail "失敗にした"
[ "$(field result)" = retry ] && [ "$(active)" = new ] || fail "記録が $(field result)"
run auto || fail "失敗にした"
has "（2 回目）"

# 手の switch が待っている間の rollback。
pause_scene moved_by_hand
export DECK_DRAIN_MINUTE_SECS=10
later switch next
begins "$waiting" "ドレイン {"
run rollback || fail "戻せない"
finishes
[ "$code" = 4 ] || fail "終わり方が $code"
has "ほかの deckctl が版を替えた（今は old）ので、切り替えない"
[ "$(active)" = old ] || fail "戻した版を上書きした"

echo "通った"
