#!/usr/bin/env bash
# Mac のアプリを Release でビルドし、アプリケーションのフォルダに入れて開く。
#
# 自分の Mac で動かすだけなので「Sign to Run Locally」（ad-hoc）で署名する。
# Personal Team の署名と違って7日で切れないので、入れ直さずに使い続けられる。
# 新しい develop を入れたいときは、もう一度これを流す。
#
#   apps/apple/scripts/install-mac.sh
#
# Xcode が /Applications に無いときは DEVELOPER_DIR に <Xcode.app>/Contents/Developer を入れて流す。
set -euo pipefail

cd "$(dirname "$0")/.."

if [[ -z "${DEVELOPER_DIR:-}" ]]; then
    DEVELOPER_DIR="$(xcode-select -p)"
fi
export DEVELOPER_DIR
if [[ "$DEVELOPER_DIR" == */CommandLineTools ]]; then
    echo "Xcode が選ばれていない（${DEVELOPER_DIR}）。DEVELOPER_DIR に <Xcode.app>/Contents/Developer を入れて流す。" >&2
    exit 1
fi

if command -v xcodegen >/dev/null; then
    xcodegen generate --quiet
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

xcodebuild \
    -project ProjectDeck.xcodeproj \
    -scheme ProjectDeck \
    -configuration Release \
    -destination 'platform=macOS' \
    -derivedDataPath "$work/derived" \
    CODE_SIGN_IDENTITY=- \
    CODE_SIGN_STYLE=Manual \
    DEVELOPMENT_TEAM= \
    PROVISIONING_PROFILE_SPECIFIER= \
    CONFIGURATION_BUILD_DIR="$work/build" \
    -quiet \
    build

app="$work/build/ProjectDeck.app"
if [[ ! -d "$app" ]]; then
    echo "ビルドしたアプリが見つからない: $app" >&2
    exit 1
fi

# /Applications に書けなければ、自分のアプリケーションのフォルダに入れる。
apps=/Applications
if [[ ! -w "$apps" ]]; then
    apps="$HOME/Applications"
    mkdir -p "$apps"
fi
dest="$apps/ProjectDeck.app"

# 開いていれば閉じてから入れ替える。
prefix="$(awk -F'= *' '/^DECK_BUNDLE_PREFIX/ {print $2}' Local.xcconfig 2>/dev/null | tr -d ' ;')"
osascript -e "tell application id \"${prefix:-dev.example}.projectdeck.preview\" to quit" >/dev/null 2>&1 || true
sleep 1
rm -rf "$dest"
ditto "$app" "$dest"
echo "入れた: $dest"
open "$dest"
