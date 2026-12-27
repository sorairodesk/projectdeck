#!/usr/bin/env bash
# 保存先に書きかけの記録（deck.sqlite3-journal）が残ったときの、切り替えと切り戻しの試験（docs/release-switch.md の
# 「新しい版が移行の途中で落ちたとき」、#1895）。
#
#   bash deploy/tests/switch-torn.sh
#
# crates/deck-service/tests/deploy.rs が cargo test から呼ぶ。
set -euo pipefail
# shellcheck source=deploy/tests/switch-lib.sh
. "$(dirname "$0")/switch-lib.sh"

# 保存先への書き込みの途中で落ちる（min_reader を 46 にする移行が、確定する前に終わる）。
cat >"$work/tear" <<'PY'
#!/usr/bin/env -S python3 -I
import json, os, pathlib, signal, sqlite3, sys
db = sqlite3.connect(pathlib.Path(json.load(open(sys.argv[1]))["data_dir"]) / "deck.sqlite3", isolation_level=None)
db.executescript("PRAGMA journal_mode = DELETE; PRAGMA cache_size = 1; BEGIN IMMEDIATE; CREATE TABLE half(x);")
db.execute("UPDATE deck_compat SET min_reader = 46")
for _ in range(500):
    db.execute("INSERT INTO half VALUES (?)", ["x" * 500])
os.kill(os.getpid(), signal.SIGKILL)
PY
chmod +x "$work/tear"
journal() { printf '%s/data/deck.sqlite3-journal' "$DECK_HOME"; }
tear() {
    "$work/tear" "$DECK_HOME/config.json" 2>/dev/null || true
    [ -s "$(journal)" ] || fail "書きかけの記録を作れない"
}
stored() { sha256sum "$DECK_HOME/data/deck.sqlite3" "$(journal)"; }
settled() { # <min_reader>  巻き戻っていて、途中の書き込みがない
    [ ! -s "$(journal)" ] || fail "書きかけの記録が残っている"
    [ "$(floor)" = "$1" ] || fail "min_reader が $(floor)"
    python3 -I -c 'import sqlite3,sys; sys.exit(sqlite3.connect(sys.argv[1]).execute("SELECT 1 FROM sqlite_master WHERE name = '"'half'"'").fetchone() is not None)' \
        "$DECK_HOME/data/deck.sqlite3" || fail "途中の書き込みが残った"
}
stop_new() { "$FAKE/systemctl" stop deck-service@new.service; : >"$FAKE/log"; }

# 新しい版が移行の途中で落ちたら、巻き戻して前の版に戻る。
scene torn_by_the_new
floor 45
release next 46
cp "$work/tear" "$DECK_HOME/releases/next/bin/deck-service"
run switch next && fail "失敗を伝えない"
has "巻き戻した"
has "new に戻った"
hasnt "本番が答えていません"
runs new
settled 45
[ "$(active)" = new ] || fail "入口を向け直した"

# deckctl も一緒に落ちて（電源が切れたなど）どの版も動いていなければ、次の切り替えと切り戻しが続けられる。
scene torn_then_switch
release next 46
stop_new
tear
run switch next || fail "切り替えない"
has "巻き戻した"
runs next
settled 22

scene torn_then_rollback
stop_new
tear
run rollback || fail "戻せない"
runs old
settled 22
[ "$(active)" = old ] || fail "入口が old を向いていない"

# 巻き戻しても、読めない版は起こさない。
scene torn_and_unreadable
floor 45
stop_new
tear
run rollback && fail "断らない"
[ "$code" = 3 ] || fail "終わり方が $code"
has "v45 以降の版でしか読めない"
never_started old
settled 45

# 止める直前の書き込みの途中で落ちたときも、止めたあとに巻き戻して進む。
scene torn_while_stopping
cp "$FAKE/systemctl" "$work/systemctl"
cat >"$FAKE/systemctl" <<SH2
#!/usr/bin/env bash
"$work/systemctl" "\$@"; code=\$?
[ "\$1 \$2" != "stop deck-service@new.service" ] || "$work/tear" "\$DECK_HOME/config.json" 2>/dev/null
exit "\$code"
SH2
run rollback || fail "戻せない"
has "巻き戻した"
runs old
settled 22
cp "$work/systemctl" "$FAKE/systemctl"

# status は読むだけで、保存先を触らない。わけは出す。
scene torn_status
stop_new
tear
kept="$(stored)"
run status || fail "status が落ちた"
has "書きかけの記録"
[ "$(stored)" = "$kept" ] || fail "status が保存先を触った"

# どれかの版が動いている間は触らずに断る（入口の外の版も）。
release next 46
sleep 60 &
echo $! >"$FAKE/units/old.pid"
disown
run switch next && fail "動いている版があるのに切り替えた"
[ "$code" = 3 ] || fail "終わり方が $code"
has "old が動いている"
[ "$(stored)" = "$kept" ] || fail "動いている版があるのに保存先を触った"
kill "$(cat "$FAKE/units/old.pid")"
rm "$FAKE/units/old.pid"

# 起動に失敗して、やり直しを待っている版があるときも（すぐ起きるので、動いているとみなす）。
printf '#!/bin/sh\n[ "$1 $2" != "is-active deck-service@old.service" ] || { echo activating; exit 3; }\nexec "%s" "$@"\n' \
    "$FAKE/systemctl" >"$work/waiting"
chmod +x "$work/waiting"
code=0
out="$(DECK_SYSTEMCTL="$work/waiting" "$deckctl" switch next 2>&1)" || code=$?
[ "$code" = 3 ] || fail "やり直しを待つ版があるのに進んだ（$code）"
has "old が動いている（activating）"
[ "$(stored)" = "$kept" ] || fail "やり直しを待つ版があるのに保存先を触った"

# どの版のユニットでもないプロセスが保存先を開いているときも。
sleep 60 <"$DECK_HOME/data/deck.sqlite3" &
holder=$!
disown
run switch next && fail "開いているプロセスがあるのに切り替えた"
has "保存先を開いているプロセスがある（$holder）"
[ "$(stored)" = "$kept" ] || fail "開いているプロセスがあるのに保存先を触った"
kill "$holder"

# 動いているかを確かめられないとき（systemd が答えない）と、ほかの deckctl が動いているときも。
printf '#!/bin/sh\nexit 1\n' >"$work/mute"
chmod +x "$work/mute"
code=0
out="$(DECK_SYSTEMCTL="$work/mute" "$deckctl" switch next 2>&1)" || code=$?
[ "$code" = 3 ] || fail "確かめられないのに進んだ（$code）"
has "動いているかを確かめられない"
[ "$(stored)" = "$kept" ] || fail "確かめられないのに保存先を触った"
exec 7>"$DECK_HOME/.lock"
flock 7
run switch next && fail "ロックを取られているのに切り替えた"
[ "$(stored)" = "$kept" ] || fail "ロックを取られているのに保存先を触った"
exec 7>&-

# どれもなくなれば、続けられる。
run switch next || fail "切り替えない"
runs next
settled 22

echo "通った"
