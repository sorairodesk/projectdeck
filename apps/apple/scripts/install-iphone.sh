#!/usr/bin/env bash
# iPhone のアプリをビルドし、Wi-Fi 越しに入れ直す（ケーブルなし）。
#
# Personal Team の署名は7日で切れるので、切れる前にこれを流す。
# launchd で自動で流すには scripts/schedule-iphone-reinstall.sh を一度流す。
#
#   apps/apple/scripts/install-iphone.sh            # つながっている iPhone が1台ならそれに入れる
#   IPHONE_UDID=<UDID> apps/apple/scripts/install-iphone.sh
#
# 前提：iPhone を一度ケーブルでつないでペアリングしてある。Mac と iPhone が同じ Wi-Fi にいて、
# iPhone のロックが外れている（ロック中は入れられないので、その回は失敗で終わる）。
# Team ID は apps/apple/Local.xcconfig に `DEVELOPMENT_TEAM = …` と書いておく。
#
# --if-due を付けると、前回入れ直してから5日たっていないときは何もしない（launchd から流す用）。
set -euo pipefail

cd "$(dirname "$0")/.."

log() { echo "[$(date '+%Y-%m-%d %H:%M:%S')] $*"; }

state="$HOME/Library/Application Support/ProjectDeck"
stamp="$state/iphone-installed-at"
if [[ "${1:-}" == "--if-due" && -f "$stamp" ]]; then
    last="$(cat "$stamp")"
    if (( $(date +%s) - last < 5 * 24 * 3600 )); then
        exit 0
    fi
fi

if [[ -z "${DEVELOPER_DIR:-}" ]]; then
    DEVELOPER_DIR="$(xcode-select -p)"
fi
export DEVELOPER_DIR
if [[ "$DEVELOPER_DIR" == */CommandLineTools ]]; then
    log "Xcode が選ばれていない（${DEVELOPER_DIR}）。DEVELOPER_DIR に <Xcode.app>/Contents/Developer を入れて流す。"
    exit 1
fi

team="$(awk -F'= *' '/^DEVELOPMENT_TEAM/ {print $2}' Local.xcconfig 2>/dev/null | tr -d ' ;')"
if [[ -z "$team" ]]; then
    log "Local.xcconfig に DEVELOPMENT_TEAM が無い（README の「Mac で最初にすること」の 5）。"
    exit 1
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

udid="${IPHONE_UDID:-}"
if [[ -z "$udid" ]]; then
    xcrun devicectl list devices --json-output "$work/devices.json" >/dev/null
    udid="$(python3 - "$work/devices.json" <<'PY'
import json, sys
devices = json.load(open(sys.argv[1]))["result"]["devices"]
# シミュレータも platform が iOS で、tunnelState が connected や disconnected になるので、
# 実機（reality が physical）だけに絞る。
ready = [
    d["hardwareProperties"]["udid"]
    for d in devices
    if d.get("hardwareProperties", {}).get("platform") == "iOS"
    and d.get("hardwareProperties", {}).get("reality") == "physical"
    and d.get("connectionProperties", {}).get("tunnelState") != "unavailable"
]
print(ready[0] if len(ready) == 1 else "")
PY
)"
fi
if [[ -z "$udid" ]]; then
    log "入れる先の iPhone が決まらない。同じ Wi-Fi にいてロックが外れているか、IPHONE_UDID を確かめる（xcrun devicectl list devices）。"
    exit 1
fi

if command -v xcodegen >/dev/null; then
    xcodegen generate --quiet
fi

log "ビルドする（iPhone ${udid}）"
xcodebuild \
    -project ProjectDeck.xcodeproj \
    -scheme ProjectDeck \
    -configuration Debug \
    -destination "platform=iOS,id=$udid" \
    -derivedDataPath "$work/derived" \
    -allowProvisioningUpdates \
    DEVELOPMENT_TEAM="$team" \
    CODE_SIGN_STYLE=Automatic \
    CODE_SIGN_IDENTITY="Apple Development" \
    CONFIGURATION_BUILD_DIR="$work/build" \
    -quiet \
    build

log "入れる"
xcrun devicectl device install app --device "$udid" "$work/build/ProjectDeck.app"
mkdir -p "$state"
date +%s >"$stamp"
log "入れ直した。署名はここから7日もつ。"
