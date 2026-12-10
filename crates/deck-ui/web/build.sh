#!/usr/bin/env bash
# Web の配信物（index.html、deck_ui.js、deck_ui_bg.wasm）を作る。
# 使い方: crates/deck-ui/web/build.sh [出力先] ［見本のデータ入りにするなら FEATURES=demo］
# 要るもの: wasm32-unknown-unknown と、Cargo.lock と同じ版の wasm-bindgen-cli。
set -euo pipefail
cd "$(dirname "$0")/../../.."
out="${1:-target/deck-web}"

want="$(awk '$0 == "name = \"wasm-bindgen\"" { getline; gsub(/version = |"/, ""); print; exit }' Cargo.lock)"
have="$(wasm-bindgen --version 2>/dev/null | awk '{print $2}' || true)"
if [ "$have" != "$want" ]; then
    echo "wasm-bindgen-cli $want が要る（cargo install wasm-bindgen-cli --version $want --locked）" >&2
    exit 1
fi

# profile は workspace の Cargo.toml にしか置けないので、ここだけ環境変数で小さくする。
CARGO_PROFILE_RELEASE_OPT_LEVEL=z \
CARGO_PROFILE_RELEASE_LTO=true \
CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 \
CARGO_PROFILE_RELEASE_PANIC=abort \
CARGO_PROFILE_RELEASE_STRIP=true \
    cargo build --release --target wasm32-unknown-unknown -p deck-ui --features "${FEATURES:-}"

target="${CARGO_TARGET_DIR:-target}"
wasm-bindgen --target web --no-typescript --out-dir "$out" "$target/wasm32-unknown-unknown/release/deck_ui.wasm"
cp crates/deck-ui/web/favicon.png "$out/favicon.png"
# 内容のハッシュを URL に付ける。サービスは `?v=` の付いた URL に長いキャッシュを指定する。
v="$(cat "$out/deck_ui.js" "$out/deck_ui_bg.wasm" | sha256sum | cut -c1-16)"
sed -e "s|\./deck_ui\.js\"|./deck_ui.js?v=$v\"|g" -e "s|\./deck_ui_bg\.wasm\"|./deck_ui_bg.wasm?v=$v\"|g" \
    crates/deck-ui/web/index.html >"$out/index.html"
printf 'deck_ui_bg.wasm: %s バイト（gzip %s バイト）\n' \
    "$(wc -c <"$out/deck_ui_bg.wasm")" "$(gzip -9c "$out/deck_ui_bg.wasm" | wc -c)"
