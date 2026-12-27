# switch.sh・switch-pause.sh・switch-pause-by-hand.sh・switch-pause-held.sh・switch-pause-moved.sh・switch-pause-off.sh・switch-side-files.sh が読み込む、偽の deck-service・systemctl と場面の用意。
# 本物の deck-service と systemctl は使わず、偽物を渡す。待ち受けはこのPCの中の空いたポートだけ。

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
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
#   busy            作業中のセッションの数（なければ 0）
#   drain           GET /v2/drain の返事。なければ、ドレインを持たない版になる
#   drain-later     ドレインに入ったあとの GET /v2/drain の返事（なければ drain のまま）
#   drain-looks     ドレインに入ったあと、この回数だけ GET /v2/drain に答えてから、drain-later に替える（なければ 0）
#   drain-fails     ドレインに入るが、POST の返事は誤りにする
cat >"$FAKE/bin/deck-service" <<'PY'
#!/usr/bin/env -S python3 -I
import http.server, json, os, pathlib, signal, sqlite3, sys
fake = pathlib.Path(os.environ["FAKE"])
args = [a for a in sys.argv[1:] if a != "--standby"]
version = pathlib.Path(sys.argv[0]).resolve().parent.parent.name
how = fake / "how" / version
if args == ["--features"]:
    print("proxy-v1\nstore-v45")
    sys.exit()
config = json.load(open(args[0]))
standby = "--standby" in sys.argv
folder = pathlib.Path(args[0]).parent
beside = sorted(p.name for p in [*folder.glob("*-*"), folder / "codex.json"] if p.is_file())
if beside:
    with open(fake / "log", "a") as log:
        log.write(f"隣 {version}{' 待機' if standby else ''}: {' '.join(beside)}\n")
for name in ("codex-home", "codex-results"):
    if standby and (pathlib.Path(config["data_dir"]) / name).exists():
        with open(fake / "log", "a") as log:
            log.write(f"写し {name}\n")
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
draining = False
looks = 0
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        global looks
        if self.path == "/v2/state":
            busy = int((how / "busy").read_text()) if (how / "busy").exists() else 0
            working = {"state": "working", "ownership": {"kind": "owned"}, "freshness": "fresh"}
            self.answer(json.dumps({"version": version, "sessions": [working] * busy}).encode())
        elif self.path == "/v2/drain" and (how / "drain").exists():
            later, wait = how / "drain-later", how / "drain-looks"
            looks += draining
            ready = draining and later.exists() and looks > (int(wait.read_text()) if wait.exists() else 0)
            self.answer((later if ready else how / "drain").read_bytes())
        else:
            self.answer(None)
    def do_POST(self):
        global draining, looks
        draining, looks = True, 0
        body = self.rfile.read(int(self.headers["Content-Length"])).decode()
        with open(fake / "log", "a") as log:
            log.write(f"ドレイン {body}\n")
        self.answer(None if (how / "drain-fails").exists() else b"{}")
    def do_DELETE(self):
        global draining
        draining = False
        with open(fake / "log", "a") as log:
            log.write("ドレインを解く\n")
        self.answer(b"{}")
    def answer(self, body):
        self.send_response(404 if body is None else 200)
        body = body or b""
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
    drill) if [ -f "$FAKE/drill-hook" ]; then . "$FAKE/drill-hook"; fi ;;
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
        # 終わったのに親がまだ回収していないものは、待たない。
        while kill -0 "$(cat "$pid")" 2>/dev/null &&
            ! grep -qs '^State:.*Z' "/proc/$(cat "$pid")/status"; do sleep 0.05; done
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
        PRAGMA user_version = 45;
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
    release new 45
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


# 自動の切り替えの場面。次の版 next は、切り替えたあとに入口が答えない。
auto_scene() { # <名前>
    scene "$1"
    export GIT_CONFIG_GLOBAL="$work/gitconfig" GIT_CONFIG_NOSYSTEM=1
    git config --global user.name test
    git config --global user.email test@example.invalid
    git config --global init.defaultBranch main
    local upstream="$DECK_HOME/upstream" commit
    git init -q "$upstream"
    git -C "$upstream" commit -q --allow-empty -m one
    release next 46
    commit="$(git -C "$upstream" rev-parse HEAD)"
    printf '{"version": "next", "commit": "%s", "reads_store": 46}\n' "$commit" >"$DECK_HOME/releases/next/release.json"
    export DECK_AUTO_REMOTE="$upstream" DECK_AUTO_SETTLE=0 DECK_AGENT_CHECK=0
    touch "$FAKE/how/next/no-entry"
}

# 作業を一時停止して切り替える場面（#1237）。上限の1分を1秒に縮める。
drains() { # <版の drain の中身を変える欄…>
    drain_file drain "$@"
}
drains_later() { # <欄…>  ドレインに入ったあとの中身
    drain_file drain-later "$@"
}
drain_file() { # <名前> <欄…>
    python3 -I - "$FAKE/how/new/$1" "${@:2}" <<'PY'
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
    rm -f "$FAKE/how/new/drain-later" "$FAKE/how/new/drain-fails"
    drains
    export DECK_DRAIN_MINUTE_SECS=1 DECK_AUTO_DRAIN_POLL=1 DECK_AUTO_PAUSE_MINUTES=1
    export DECK_AUTO_DRAIN_COOLDOWN_MINUTES=0
    unset DECK_AUTO_PAUSE_TRIES DECK_AUTO_DRAIN_ON_TIMEOUT DECK_AUTO_DRAIN_MINUTES
}
next_commit() { # main が進み、next がその commit の版になる
    git -C "$DECK_AUTO_REMOTE" commit -q --allow-empty -m two
    printf '{"version": "next", "commit": "%s", "reads_store": 46}\n' "$(git -C "$DECK_AUTO_REMOTE" rev-parse HEAD)" \
        >"$DECK_HOME/releases/next/release.json"
}
waited_since() { # <秒>  待ち始めを、その秒だけ前にする
    python3 -I - "$DECK_HOME/auto/auto.json" "$1" <<'PY'
import json, sys
state = json.load(open(sys.argv[1]))
state["busy_since"] -= int(sys.argv[2])
json.dump(state, open(sys.argv[1], "w"))
PY
}
begins() { # <行> <待つ文>  裏で動かした auto・switch の出力か、偽物の記録に文が出るまで待つ
    until grep -q "$2" "$FAKE/log" "$work/later"; do
        kill -0 "$1" 2>/dev/null || fail "「$2」の前に終わった: $(cat "$work/later")"
        sleep 0.1
    done
}
row() { # <式>  記録の最後の行を見る
    tail -1 "$DECK_HOME/auto/drain.jsonl" | python3 -I -c "import json,sys; r=json.load(sys.stdin); assert $1, r" ||
        fail "記録が違う（$1）"
}
field() { python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1])).get(sys.argv[2], ""))' "$DECK_HOME/auto/auto.json" "$1"; }
timeouts() { python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1])).get("pause_timeouts", 0))' "$DECK_HOME/auto/auto.json"; }
