#!/usr/bin/env bash
# 別のオリジンの画面に付ける UI pick の単体の bundle を作る。
# 使い方: crates/deck-pick/build.sh [出力先]    出力先の既定は target/deck-pick-page
# 出力: loader.js、deck_pick.js、deck_pick_bg.wasm、pick.css。
# crates/deck-web/build.sh が、deck-web の出力先の pick/ に作る（サービスの `/web/pick/`）。
# 要るもの: wasm32-unknown-unknown と、Cargo.lock と同じ版の wasm-bindgen-cli。
set -euo pipefail
cd "$(dirname "$0")/../.."
out="${1:-target/deck-pick-page}"

want="$(awk '$0 == "name = \"wasm-bindgen\"" { getline; gsub(/version = |"/, ""); print; exit }' Cargo.lock)"
have="$(wasm-bindgen --version 2>/dev/null | awk '{print $2}' || true)"
if [ "$have" != "$want" ]; then
    echo "wasm-bindgen-cli $want が要る（cargo install wasm-bindgen-cli --version $want --locked）" >&2
    exit 1
fi

# deck-pick は rlib なので、ここだけ cdylib として作る。`page` の feature は deck-web と別の呼び出しで
# 付け、deck-web の WASM に入らないようにする。
CARGO_PROFILE_RELEASE_OPT_LEVEL=z \
CARGO_PROFILE_RELEASE_LTO=true \
CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 \
CARGO_PROFILE_RELEASE_PANIC=abort \
CARGO_PROFILE_RELEASE_STRIP=true \
    cargo rustc --release --target wasm32-unknown-unknown -p deck-pick --features page --lib --crate-type cdylib

target="${CARGO_TARGET_DIR:-target}"
rm -rf "$out"
mkdir -p "$out"
wasm-bindgen --target web --no-typescript --out-dir "$out" "$target/wasm32-unknown-unknown/release/deck_pick.wasm"
# shadow DOM の中では `:root` が当たらないので、deck-web の見た目の `:root` を `:host` に替える。
{
    cat crates/deck-web/tokens.css
    LC_ALL=C cat crates/deck-web/style/*.css
} | sed -e 's/:root\[data-theme="light"\]/:host([data-theme="light"])/g' -e 's/:root/:host/g' >"$out/pick.css"
cat crates/deck-pick/page/page.css >>"$out/pick.css"
v="$(cat "$out/deck_pick.js" "$out/deck_pick_bg.wasm" "$out/pick.css" | sha256sum | cut -c1-16)"
sed -e "s|__VERSION__|$v|g" crates/deck-pick/page/loader.js >"$out/loader.js"
printf 'deck_pick_bg.wasm: %s バイト（gzip %s バイト）\n' \
    "$(wc -c <"$out/deck_pick_bg.wasm")" "$(gzip -9c "$out/deck_pick_bg.wasm" | wc -c)"
