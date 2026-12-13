#!/usr/bin/env bash
# Web の配信物（index.html、tokens.css、style.css、manifest、icons、deck_web.js、deck_web_bg.wasm、
# 別のオリジンの画面に付ける UI pick の pick/）を作る。
# 使い方: crates/deck-web/build.sh [出力先]    出力先の既定は target/deck-web-leptos
# 要るもの: wasm32-unknown-unknown と、Cargo.lock と同じ版の wasm-bindgen-cli。
# 書類のエディタ（Monaco Editor、MIT）は npm の配布物を版とハッシュを決めて取り、monaco/ に置く。
# 取れなくても止めない（書類の画面は簡易の編集欄になる）。DECK_MONACO_TGZ に手元の .tgz を渡してもよい。
# 出力先をサービスの `<web_dir>/web/` に置くと、`/web/` で配られる。
# crates/deck-web/build.sh --check-size は、WASM を本番と同じ設定でビルドして大きさだけを測り、
# 予算（下の wasm_budget）を超えたら失敗する（CI の wasm-size が使う。wasm-bindgen-cli は要らない）。
# crates/deck-web/build.sh --dev [出力先] は、最適化しない debug のビルドで手早く作る。UI pick と
# Monaco は入れない。ブラウザでのアクセシビリティの検査（a11y-browser/、#220）が使う。本番には使わない。
set -euo pipefail
cd "$(dirname "$0")/../.."

# WASM の予算。wasm-bindgen を通す前の deck_web.wasm を gzip -9 にした大きさで見る（配る本文は
# wasm-bindgen が飾りの節を落とすので、これより少し小さい）。増えたら、何が増やしたかを確かめてから上げる。
wasm_budget=1800000

build_wasm() {
    # profile は workspace の Cargo.toml にしか置けないので、ここだけ環境変数で小さくする。
    # `erase_components` は Leptos の画面の型を消して1つの型にまとめる（#149）。画面ごとに型が展開されなく
    # なり、WASM が gzip で15%ほど小さくなる。動きは変わらない。この cfg は wasm32 のビルドにだけ付く
    # （--target を付けたビルドでは、RUSTFLAGS は build script や proc macro に掛からない）。
    RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }--cfg erase_components" \
    CARGO_PROFILE_RELEASE_OPT_LEVEL=z \
    CARGO_PROFILE_RELEASE_LTO=true \
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 \
    CARGO_PROFILE_RELEASE_PANIC=abort \
    CARGO_PROFILE_RELEASE_STRIP=true \
        cargo build --release --locked --target wasm32-unknown-unknown -p deck-web
}

if [ "${1:-}" = "--check-size" ]; then
    build_wasm
    wasm="${CARGO_TARGET_DIR:-target}/wasm32-unknown-unknown/release/deck_web.wasm"
    size="$(gzip -9c "$wasm" | wc -c)"
    printf 'deck_web.wasm: %s バイト（gzip %s バイト、予算 %s バイト）\n' "$(wc -c <"$wasm")" "$size" "$wasm_budget"
    if [ "$size" -gt "$wasm_budget" ]; then
        echo "deck-web の WASM が予算を超えた。大きくした依存や総称型の使い方を確かめる（#149）" >&2
        exit 1
    fi
    exit 0
fi

dev=false
if [ "${1:-}" = "--dev" ]; then
    dev=true
    shift
fi
out="${1:-target/deck-web-leptos}"

want="$(awk '$0 == "name = \"wasm-bindgen\"" { getline; gsub(/version = |"/, ""); print; exit }' Cargo.lock)"
have="$(wasm-bindgen --version 2>/dev/null | awk '{print $2}' || true)"
if [ "$have" != "$want" ]; then
    echo "wasm-bindgen-cli $want が要る（cargo install wasm-bindgen-cli --version $want --locked）" >&2
    exit 1
fi

target="${CARGO_TARGET_DIR:-target}"
if $dev; then
    RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }--cfg erase_components" \
        cargo build --locked --target wasm32-unknown-unknown -p deck-web
    profile=debug
else
    build_wasm
    profile=release
fi

rm -rf "$out"
mkdir -p "$out/icons"
wasm-bindgen --target web --no-typescript --out-dir "$out" "$target/wasm32-unknown-unknown/$profile/deck_web.wasm"
cp crates/deck-web/tokens.css crates/deck-web/manifest.webmanifest "$out/"
# style.css は区画ごとのファイル（crates/deck-web/style/NNN-<区画>.css）を名前の順につないで作る。
LC_ALL=C cat crates/deck-web/style/*.css >"$out/style.css"
cp crates/deck-web/icons/*.png "$out/icons/"
# 内容のハッシュを URL に付ける。サービスは `?v=` の付いた URL に長いキャッシュを指定する。
v="$(cat "$out/deck_web.js" "$out/deck_web_bg.wasm" "$out/tokens.css" "$out/style.css" | sha256sum | cut -c1-16)"
sed -e "s|\./deck_web\.js\"|./deck_web.js?v=$v\"|g" \
    -e "s|\./deck_web_bg\.wasm\"|./deck_web_bg.wasm?v=$v\"|g" \
    -e "s|\./tokens\.css\"|./tokens.css?v=$v\"|g" \
    -e "s|\./style\.css\"|./style.css?v=$v\"|g" \
    crates/deck-web/index.html >"$out/index.html"
if ! $dev; then
    # 書類のエディタ。1度取った .tgz は target/ に残して使い回す。
    monaco_version="0.58.0"
    monaco_sha512="2e3e6195f4f8cdd3391921bd5714c7b255a7c226c606f3ba77d32affef7399bd4291366789be3eb806542a5d7383eb4c1d1818d8e19ac7a847299341b65751d6"
    monaco_tgz="${DECK_MONACO_TGZ:-$target/monaco/monaco-editor-$monaco_version.tgz}"
    if [ ! -f "$monaco_tgz" ]; then
        mkdir -p "$(dirname "$monaco_tgz")"
        curl -fsSL --retry 3 -o "$monaco_tgz.part" \
            "https://registry.npmjs.org/monaco-editor/-/monaco-editor-$monaco_version.tgz" &&
            mv "$monaco_tgz.part" "$monaco_tgz" || rm -f "$monaco_tgz.part"
    fi
    if [ -f "$monaco_tgz" ] && [ "$(sha512sum "$monaco_tgz" | cut -d' ' -f1)" = "$monaco_sha512" ]; then
        mkdir -p "$out/monaco"
        tar -xzf "$monaco_tgz" -C "$out/monaco" --strip-components=2 --exclude='*.d.ts' package/min/vs
        tar -xzf "$monaco_tgz" -O package/LICENSE >"$out/monaco/LICENSE"
    else
        echo "Monaco Editor $monaco_version を取れないか、ハッシュが違う。書類の画面は簡易の編集欄になる" >&2
    fi
    # 別のオリジンの画面に付ける UI pick の単体の bundle。サービスの `/web/pick/` で配る。
    crates/deck-pick/build.sh "$out/pick"
fi
printf 'deck_web_bg.wasm: %s バイト（gzip %s バイト）\n' \
    "$(wc -c <"$out/deck_web_bg.wasm")" "$(gzip -9c "$out/deck_web_bg.wasm" | wc -c)"
