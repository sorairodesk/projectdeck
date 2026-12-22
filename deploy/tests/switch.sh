#!/usr/bin/env bash
# deckctl install・switch・rollback・auto の試験（docs/release-switch.md の「前の版が保存先を読めないとき」、#773）。
# 本物の deck-service と systemctl は使わず、偽物を渡す。待ち受けはこのPCの中の空いたポートだけ。
#
#   bash deploy/tests/switch.sh
#
# crates/deck-service/tests/deploy.rs が cargo test から呼ぶ。
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
deckctl="$here/../deckctl"
work="$(mktemp -d)"
export FAKE="$work/fake"
mkdir -p "$FAKE/bin" "$FAKE/units" "$FAKE/how"
kill_all() {
    local pid
    for pid in "$FAKE"/units/*.pid; do
        if [ -f "$pid" ]; then kill -9 "$(cat "$pid")" 2>/dev/null || true; fi
    done
}
finish() {
    kill_all
    rm -rf -- "${work:?}"
}
trap finish EXIT

fail() {
    printf 'switch の試験（%s）: %s\n' "${name:-準備}" "$*" >&2
    printf '%s\n' "--- deckctl の出力" "${out:-}" "--- 偽物の記録" >&2
    cat "$FAKE/log" >&2 || true
    exit 1
}
has() { [[ "$out" == *"$1"* ]] || fail "出力に「$1」がない"; }
hasnt() { [[ "$out" != *"$1"* ]] || fail "出力に「$1」がある"; }

# ---- 偽物 ----
# 版の deck-service。状態を JSON で返すだけ。$FAKE/how/<版>/ に置いた名前で、動きを変える:
#   dead            いつも起動に失敗する
#   dead-later      1度目の起動だけ成功する
#   raise-on-start  起動したときに、保存先の min_reader をファイルの中の値にする
#   raise-on-stop   止められたときに、同じことをする
#   no-active       1度目の起動の間だけ、deckctl が active.json を書けないようにする
cat >"$FAKE/bin/deck-service" <<'PY'
#!/usr/bin/env -S python3 -I
import http.server, json, os, pathlib, signal, sqlite3, sys
fake = pathlib.Path(os.environ["FAKE"])
args = [a for a in sys.argv[1:] if a != "--standby"]
version = pathlib.Path(sys.argv[0]).resolve().parent.parent.name
how = fake / "how" / version
if args == ["--features"]:
    print("proxy-v1\nstore-v44")
    sys.exit()
config = json.load(open(args[0]))
standby = "--standby" in sys.argv
starts = how / "starts"
first = not starts.exists()
if not standby:
    with open(fake / "log", "a") as log:
        log.write(f"起動 {version}\n")
    how.mkdir(exist_ok=True)
    starts.touch()
if (how / "dead").exists() or ((how / "dead-later").exists() and not first):
    sys.exit(1)
db = sqlite3.connect(pathlib.Path(config["data_dir"]) / "deck.sqlite3")
db.execute("PRAGMA journal_mode = WAL")
def raise_floor(name):
    if not standby and (how / name).exists():
        db.execute("UPDATE deck_compat SET min_reader = ?", [int((how / name).read_text())])
        db.commit()
raise_floor("raise-on-start")
block = pathlib.Path(os.environ["DECK_HOME"]) / "active.json.tmp"
blocks = first and not standby and (how / "no-active").exists()
if blocks:
    block.mkdir()
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        found = self.path == "/v2/state"
        body = json.dumps({"version": version, "sessions": []}).encode() if found else b""
        self.send_response(200 if found else 404)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *_):
        pass
def stop(*_):
    raise_floor("raise-on-stop")
    db.close()
    if blocks:
        block.rmdir()
    os._exit(0)
signal.signal(signal.SIGTERM, stop)
host, port = config["bind"][0].rsplit(":", 1)
http.server.HTTPServer.allow_reuse_address = True
http.server.HTTPServer((host, int(port)), Handler).serve_forever()
PY

# 入口。active.json の今の版へ中継する。$FAKE/how/<版>/no-entry があれば、その版へは中継しない。
cat >"$FAKE/entry" <<'PY'
#!/usr/bin/env -S python3 -I
import http.server, json, os, pathlib, sys, urllib.request
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        try:
            active = json.load(open(pathlib.Path(os.environ["DECK_HOME"]) / "active.json"))
            if (pathlib.Path(os.environ["FAKE"]) / "how" / active["version"] / "no-entry").exists():
                raise OSError
            body = urllib.request.urlopen(f"http://{active['targets']['api']}{self.path}", timeout=3).read()
        except Exception:
            self.send_error(502)
            return
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *_):
        pass
http.server.HTTPServer(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
PY

cat >"$FAKE/bin/deck-store-admin" <<'SH'
#!/usr/bin/env bash
case "$1" in
    backup) mkdir -p "$3"; cp "$2" "$3/deck-copy.sqlite3"; echo "バックアップした: $3/deck-copy.sqlite3" ;;
    restore) cp "$2" "$3" ;;
    drill) ;;
    *) exit 64 ;;
esac
SH

# systemctl。ユニットの名前の版を起こし、止めるときは終わるまで待つ。
cat >"$FAKE/systemctl" <<'SH'
#!/usr/bin/env bash
unit="$2" version="${2#deck-service@}"
version="${version%.service}"
pid="$FAKE/units/$version.pid"
case "$1" in
    start)
        "$DECK_HOME/releases/$version/bin/deck-service" "$DECK_HOME/releases/$version/config.json" >/dev/null 2>&1 &
        echo $! >"$pid"
        ;;
    stop)
        [ -f "$pid" ] || exit 0
        kill "$(cat "$pid")" 2>/dev/null
        while kill -0 "$(cat "$pid")" 2>/dev/null; do sleep 0.05; done
        rm "$pid"
        echo "停止 $version" >>"$FAKE/log"
        ;;
    enable) touch "$FAKE/units/$version.enabled" ;;
    disable) rm -f "$FAKE/units/$version.enabled" ;;
    is-active) if [ -f "$pid" ] && kill -0 "$(cat "$pid")"; then echo active; else echo inactive; fi ;;
esac
SH
chmod +x "$FAKE"/bin/* "$FAKE/entry" "$FAKE/systemctl"

read -r -a ports <<<"$(python3 -I - <<'PY'
import socket
held = [socket.socket() for _ in range(7)]
for s in held:
    s.bind(("127.0.0.1", 0))
print(*(s.getsockname()[1] for s in held))
PY
)"
export DECK_SLOT_A="${ports[0]},${ports[1]}" DECK_SLOT_B="${ports[2]},${ports[3]}"
export DECK_CHECK="${ports[4]},${ports[5]}"
export DECK_SYSTEMCTL="$FAKE/systemctl" DECK_HEALTH_SECS=5
unset DECK_TOKEN_FILE DECK_DETACHED

# ---- 場面の用意 ----
release() { # <版> [<読める保存先の版>]
    local dir="$DECK_HOME/releases/$1"
    mkdir -p "$dir/bin" "$dir/site" "$FAKE/how/$1"
    cp "$FAKE"/bin/* "$dir/bin/"
    printf '{"version": "%s", "commit": null%s}\n' "$1" "${2:+, \"reads_store\": $2}" >"$dir/release.json"
}
floor() { # [<値>]  保存先の min_reader を読む・書く
    python3 -I - "$DECK_HOME/data/deck.sqlite3" "$@" <<'PY'
import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
if len(sys.argv) > 2:
    db.executescript(f"""
        PRAGMA journal_mode = WAL;
        PRAGMA user_version = 44;
        CREATE TABLE IF NOT EXISTS deck_compat(id INTEGER PRIMARY KEY, min_reader INTEGER NOT NULL);
        INSERT OR REPLACE INTO deck_compat VALUES (1, {int(sys.argv[2])});""")
else:
    print(db.execute("SELECT min_reader FROM deck_compat").fetchone()[0])
PY
}
# old から new へ切り替えて、new が動いている場面。old は読める版の記録がない。
scene() { # <名前>
    kill_all
    rm -rf "$FAKE/units" "$FAKE/how"
    mkdir -p "$FAKE/units" "$FAKE/how"
    name="$1" out=""
    export DECK_HOME="$work/$1"
    mkdir -p "$DECK_HOME/data" "$DECK_HOME/backups"
    printf '{"data_dir": "%s", "bind": ["127.0.0.1:1"]}\n' "$DECK_HOME/data" >"$DECK_HOME/config.json"
    printf '{"listen": [{"bind": "127.0.0.1:%s", "target": "api"}]}\n' "${ports[6]}" >"$DECK_HOME/entry.json"
    "$FAKE/entry" "${ports[6]}" &
    echo $! >"$FAKE/units/entry.pid"
    disown
    : >"$FAKE/log"
    floor 22
    release old
    release new 44
    run switch old || fail "最初の版を入れられない"
    run switch new || fail "new へ切り替えられない"
    has "戻すとき: deckctl rollback（old へ）"
    : >"$FAKE/log"
    before="$(state)"
}
code=0
run() { code=0; out="$("$deckctl" "$@" 2>&1)" || code=$?; return "$code"; }
# 切り替えで変わるもの全部（動いているプロセス、入口、次に起動するユニット、版の設定）。
state() {
    (cd "$FAKE/units" && ls && cat -- *.pid)
    cat "$DECK_HOME/active.json" "$DECK_HOME/previous" "$DECK_HOME"/releases/*/config.json
}
active() { python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["version"])' "$DECK_HOME/active.json"; }
runs() { [ "$("$FAKE/systemctl" is-active "deck-service@$1.service")" = active ] || fail "$1 が動いていない"; }
never_started() { ! grep -q "起動 $1" "$FAKE/log" || fail "$1 を起こした"; }
enabled() { [ -f "$FAKE/units/$1.enabled" ] || fail "$1 が次に起動するユニットでない"; }
unchanged() { [ "$(state)" = "$before" ] || fail "何かを変えた: $(diff <(printf '%s' "$before") <(state))"; }

# ---- 試験 ----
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
grep -q '"reads_store": 44' "$DECK_HOME/releases/v1/release.json" || fail "読める版を書いていない"

# 読めれば、今まで通り戻せる。
scene readable
run rollback || fail "戻せない"
runs old
enabled old
[ "$(active)" = old ] || fail "入口が old を向いていない"

# 読めなければ、今の版を止める前に断り、何も変えない。
scene refused
floor 44
before="$(state)"
run rollback && fail "断らない"
[ "$code" = 3 ] || fail "終わり方が $code"
has "v44 以降の版でしか読めないが、old が読めるのは v41 まで"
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
has "v44 以降"
cp "$DECK_HOME/config.json" "$DECK_HOME/data/deck.sqlite3"
rm -f "$DECK_HOME"/data/deck.sqlite3-*
run rollback && fail "読めない保存先で戻した"
has "確かめられない"
never_started old

# 今の版が初めから答えなければ、読めない版を起こさず、知らせる。
scene already_down
floor 44
"$FAKE/systemctl" stop deck-service@new.service
: >"$FAKE/log"
run rollback && fail "断らない"
[ "$code" = 3 ] || fail "終わり方が $code"
has "本番が答えていません"
never_started old

# 確かめたあと、止めるまでの間に値が上がれば、止めた版をそのまま起こし直す。
scene raised_while_stopping
echo 44 >"$FAKE/how/new/raise-on-stop"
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
echo 44 >"$FAKE/how/new/raise-on-stop"
touch "$FAKE/how/new/dead-later"
run rollback && fail "断らない"
has "本番が答えていません"
hasnt "そのまま起こし直した"
never_started old
[ "$(active)" = new ] || fail "入口を向け直した"

# 新しい版が起きなければ、今まで通り前の版に戻る。前の版に読める版の記録がなくても、動いていた形なら読める。
scene recover_to_the_stopped
release next 45
rm "$DECK_HOME/releases/new/release.json"
floor 44
touch "$FAKE/how/next/dead"
run switch next && fail "失敗を伝えない"
has "new に戻った"
runs new
enabled new
[ "$(active)" = new ] || fail "入口を向け直した"

# 切り替えの途中で失敗し、前の版が保存先を読めなくなっていれば、新しい版で復旧する。
scene recover_with_new
release next 45
echo 45 >"$FAKE/how/next/raise-on-start"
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
release next 45
echo 45 >"$FAKE/how/next/raise-on-start"
touch "$FAKE/how/next/no-active" "$FAKE/how/next/no-entry"
run switch next && fail "失敗を伝えない"
hasnt "復旧した"
has "本番が答えていません"
never_started new

# 新しい版も起きなければ、どちらでも復旧したと言わない。
scene recover_with_neither
release next 45
echo 45 >"$FAKE/how/next/raise-on-start"
touch "$FAKE/how/next/no-active" "$FAKE/how/next/dead-later"
run switch next && fail "失敗を伝えない"
hasnt "復旧した"
has "本番が答えていません"
never_started new
[ "$(active)" = new ] || fail "入口を向け直した"

# 自動の切り替えも同じ。切り替えたあとに入口が答えなくても、前の版が読めなければ戻さずに知らせる。
auto_scene() { # <名前>
    scene "$1"
    export GIT_CONFIG_GLOBAL="$work/gitconfig" GIT_CONFIG_NOSYSTEM=1
    git config --global user.name test
    git config --global user.email test@example.invalid
    git config --global init.defaultBranch main
    local upstream="$DECK_HOME/upstream" commit
    git init -q "$upstream"
    git -C "$upstream" commit -q --allow-empty -m one
    release next 45
    commit="$(git -C "$upstream" rev-parse HEAD)"
    printf '{"version": "next", "commit": "%s", "reads_store": 45}\n' "$commit" >"$DECK_HOME/releases/next/release.json"
    export DECK_AUTO_REMOTE="$upstream" DECK_AUTO_SETTLE=0 DECK_AGENT_CHECK=0
    touch "$FAKE/how/next/no-entry"
}
auto_scene auto_rolls_back
run auto && fail "失敗を伝えない"
has "new に戻した"
runs new
[ "$(active)" = new ] || fail "入口が new を向いていない"

auto_scene auto_stays
echo 45 >"$FAKE/how/next/raise-on-start"
run auto && fail "失敗を伝えない"
has "前の版に戻せません"
runs next
never_started new
[ "$(active)" = next ] || fail "入口を向け直した"

echo "通った"
