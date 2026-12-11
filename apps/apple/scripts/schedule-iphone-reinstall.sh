#!/usr/bin/env bash
# iPhone のアプリを自動で入れ直す launchd の設定を、この Mac の自分のユーザーに入れる。
#
# 2時間ごとに install-iphone.sh --if-due を流し、前回から5日たっていれば入れ直す。
# iPhone がロック中や家の外で失敗しても、2時間後にまた試すので、7日で切れる前に入る見込みが高い。
# ビルドするのは、このスクリプトがあるチェックアウトの今のブランチ（develop にしておく）。
#
#   apps/apple/scripts/schedule-iphone-reinstall.sh          # 入れる
#   apps/apple/scripts/schedule-iphone-reinstall.sh --remove # 外す
#
# 記録は ~/Library/Logs/ProjectDeck/iphone-reinstall.log に残る。
set -euo pipefail

label=projectdeck.reinstall
plist="$HOME/Library/LaunchAgents/$label.plist"
domain="gui/$(id -u)"

if [[ "${1:-}" == "--remove" ]]; then
    launchctl bootout "$domain/$label" 2>/dev/null || true
    rm -f "$plist"
    echo "外した: $plist"
    exit 0
fi

script="$(cd "$(dirname "$0")" && pwd)/install-iphone.sh"
developer_dir="${DEVELOPER_DIR:-$(xcode-select -p)}"
if [[ "$developer_dir" == */CommandLineTools ]]; then
    echo "Xcode が選ばれていない（${developer_dir}）。DEVELOPER_DIR に <Xcode.app>/Contents/Developer を入れて流す。" >&2
    exit 1
fi
logs="$HOME/Library/Logs/ProjectDeck"
mkdir -p "$logs" "$HOME/Library/LaunchAgents"

cat >"$plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>$label</string>
    <key>ProgramArguments</key>
    <array>
        <string>/bin/bash</string>
        <string>$script</string>
        <string>--if-due</string>
    </array>
    <key>EnvironmentVariables</key>
    <dict>
        <key>DEVELOPER_DIR</key>
        <string>$developer_dir</string>
        <key>PATH</key>
        <string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>
    </dict>
    <key>StartInterval</key>
    <integer>7200</integer>
    <key>RunAtLoad</key>
    <true/>
    <key>StandardOutPath</key>
    <string>$logs/iphone-reinstall.log</string>
    <key>StandardErrorPath</key>
    <string>$logs/iphone-reinstall.log</string>
</dict>
</plist>
PLIST

launchctl bootout "$domain/$label" 2>/dev/null || true
launchctl bootstrap "$domain" "$plist"
echo "入れた: ${plist}（2時間ごとに見て、5日たっていれば入れ直す）"
