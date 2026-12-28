#!/usr/bin/env bash
# deckctl switch・rollback が、プレビューの入口（config.json の preview、#102）のポートを枠ごとに割り当てる
# ことの試験。systemctl と deck-service は偽物。使う道具は python3・flock・curl。
#
#   bash deploy/tests/preview-ports.sh
#
# crates/deck-service/tests/deploy.rs が cargo test から呼ぶ。
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
deckctl="$here/../deckctl"
work="$(mktemp -d)"
cleanup() {
    for pid in "$work"/*.pid; do
        if [ -f "$pid" ]; then kill "$(cat "$pid")" 2>/dev/null || true; fi
    done
    rm -rf -- "${work:?}"
}
trap cleanup EXIT

fail() { printf 'preview-ports の試験: %s\n' "$*" >&2; exit 1; }

export DECK_HOME="$work/home"
mkdir -p "$DECK_HOME/releases" "$work/data"
read -r a1 b1 < <(python3 -I - <<'PY'
import socket
# それぞれの続きの2つ（クラウド、プレビュー）も空いている所を選ぶ。
found = []
while len(found) < 2:
    held = [socket.socket()]
    try:
        held[0].bind(("127.0.0.1", 0))
        port = held[0].getsockname()[1]
        for extra in (1, 2):
            held.append(socket.socket())
            held[-1].bind(("127.0.0.1", port + extra))
        if all(abs(port - other) > 2 for other in found):
            found.append(port)
    except (OSError, OverflowError):
        pass
    finally:
        for one in held:
            one.close()
print(*found)
PY
)
export DECK_SLOT_A="$a1,$((a1 + 1))" DECK_SLOT_B="$b1,$((b1 + 1))" DECK_HEALTH_SECS=20

# 偽の systemctl: start と stop だけを受け、版の deck-service を裏で動かす。
export FAKE_WORK="$work"
cat >"$work/systemctl" <<'SH'
#!/usr/bin/env bash
version="${2#deck-service@}"
version="${version%.service}"
case "$1" in
    start)
        "$DECK_HOME/releases/$version/bin/deck-service" "$DECK_HOME/releases/$version/config.json" >/dev/null 2>&1 &
        echo $! >"$FAKE_WORK/$version.pid"
        ;;
    stop)
        kill "$(cat "$FAKE_WORK/$version.pid")"
        rm "$FAKE_WORK/$version.pid"
        ;;
esac
SH
chmod +x "$work/systemctl"
export DECK_SYSTEMCTL="$work/systemctl"

release() { # <版> <--features の答え>
    mkdir -p "$DECK_HOME/releases/$1/bin" "$DECK_HOME/releases/$1/site"
    cat >"$DECK_HOME/releases/$1/bin/deck-service" <<SH
#!/usr/bin/env bash
if [ "\$1" = --features ]; then printf '%s\n' $2; exit 0; fi
exec python3 -I "$work/server.py" "\${!#}"
SH
    chmod +x "$DECK_HOME/releases/$1/bin/deck-service"
}
cat >"$work/server.py" <<'PY'
import http.server, json, sys
host, port = json.load(open(sys.argv[1]))["bind"][0].split(":")
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b"{}")
    def log_message(self, *args):
        pass
http.server.HTTPServer((host, int(port)), Handler).serve_forever()
PY

config() { # <preview の JSON か null>
    python3 -I - "$DECK_HOME/config.json" "$work/data" "$1" <<'PY'
import json, sys
config = {"bind": ["127.0.0.1:18765"], "data_dir": sys.argv[2]}
preview = json.loads(sys.argv[3])
if preview:
    config["preview"] = preview
json.dump(config, open(sys.argv[1], "w"))
PY
}
expect() { # <説明> <ファイル> <欄> <JSON の値>
    python3 -I - "$2" "$3" "$4" <<'PY' || fail "$1"
import json, sys
found = json.load(open(sys.argv[1])).get(sys.argv[2])
want = json.loads(sys.argv[3])
if found != want:
    sys.exit(f"{sys.argv[2]}: {found} != {want}")
PY
}
settings() { printf '%s' "$DECK_HOME/releases/$1/config.json"; }
active="$DECK_HOME/active.json"
switch() { "$deckctl" "$@" >"$work/log" 2>&1 || { cat "$work/log" >&2; fail "$*"; }; }

release old "proxy-v1"
release one "proxy-v1 preview-v1"
release two "proxy-v1 preview-v1"

# 使わなければ、設定にも中継先にも何も足さない。
config null
switch switch --no-drain old
expect "使わないときの設定" "$(settings old)" preview null
expect "使わないときの中継先" "$active" targets "{\"api\": \"127.0.0.1:$a1\", \"cloud\": \"127.0.0.1:$((a1 + 1))\"}"

# 使うと、枠のポートで待ち受け、ブラウザから見えるポートに元のポートを書き足す。
config '{"bind": "100.64.0.1:28767"}'
switch switch --no-drain one
expect "枠 b の設定" "$(settings one)" preview "{\"bind\": \"127.0.0.1:$((b1 + 2))\", \"public_port\": 28767}"
expect "枠 b の中継先" "$active" targets \
    "{\"api\": \"127.0.0.1:$b1\", \"cloud\": \"127.0.0.1:$((b1 + 1))\", \"preview\": \"127.0.0.1:$((b1 + 2))\"}"

# 枠が替わればポートも替わる。書いてある見え方は変えない。
config '{"bind": "127.0.0.1:28767", "public_origin": "https://preview.example"}'
switch switch --no-drain two
expect "枠 a の設定" "$(settings two)" preview "{\"bind\": \"127.0.0.1:$((a1 + 2))\", \"public_origin\": \"https://preview.example\"}"

# 戻すときは、その版が前に使った設定から作る。見えるポートは、前の枠のポートにしない。
switch rollback
expect "戻した版の設定" "$(settings one)" preview "{\"bind\": \"127.0.0.1:$((b1 + 2))\", \"public_port\": 28767}"

# 入口を知らない版へ進めると、欄を外して知らせる。
switch switch --no-drain old
grep -q 'preview' "$work/log" || fail "外したことを知らせない"
expect "知らない版の設定" "$(settings old)" preview null
expect "知らない版の中継先" "$active" targets "{\"api\": \"127.0.0.1:$a1\", \"cloud\": \"127.0.0.1:$((a1 + 1))\"}"

# 3つ目を書けば、そのポートにする。ほかと重なるものは、今の版を止める前に断る。
config '{"bind": "127.0.0.1:28767"}'
DECK_SLOT_B="$b1,$((b1 + 2)),$((b1 + 1))" switch switch --no-drain two
expect "3つ目のポート" "$(settings two)" preview "{\"bind\": \"127.0.0.1:$((b1 + 1))\", \"public_port\": 28767}"
if DECK_SLOT_A="$((a1 + 1)),$a1" "$deckctl" switch --no-drain one >"$work/log" 2>&1; then
    fail "重なるポートを断らない"
fi
grep -q '重なる' "$work/log" || fail "重なったわけを出さない: $(cat "$work/log")"
[ -f "$work/two.pid" ] || fail "断ったのに、今の版を止めた"

# 切り替えの前の確かめ（preflight）。断るときは、本番の写しを作る前に断る。
export DECK_CHECK="$a1,$((a1 + 1))"
switch preflight one
left="$(ls "$DECK_HOME/preflight")"
if DECK_CHECK="$((a1 + 1)),$a1" "$deckctl" preflight one >"$work/log" 2>&1; then
    fail "重なるポートを preflight が断らない"
fi
[ "$(ls "$DECK_HOME/preflight")" = "$left" ] || fail "断ったのに、本番の写しを作った"

echo "preview-ports の試験: 通った"
