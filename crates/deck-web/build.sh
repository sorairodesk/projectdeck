#!/usr/bin/env bash
# Web の配信物（index.html、tokens.css、style.css、manifest、icons、deck_web.js、deck_web_bg.wasm、
# 別のオリジンの画面に付ける UI pick の pick/）を作る。
# 使い方: crates/deck-web/build.sh [出力先]    出力先の既定は target/deck-web-leptos
# 要るもの: wasm32-unknown-unknown と、Cargo.lock と同じ版の wasm-bindgen-cli。
# 書類のエディタ（Monaco Editor、MIT）は npm の配布物を版とハッシュを決めて取り、monaco/ に置く。
# 取れなくても止めない（書類の画面は簡易の編集欄になる）。DECK_MONACO_TGZ に手元の .tgz を渡してもよい。
# 出力先をサービスの `<web_dir>/web/` に置くと、`/web/` で配られる。
# crates/deck-web/build.sh --check-size は、WASM を本番と同じ設定で画面ごとに分けてビルドして大きさだけを測り、
# 予算（下の wasm_budget_*）を超えたら失敗する（CI の wasm-size が使う。wasm-split-cli と wasm-bindgen-cli が要る）。
# 画面ごとの WASM の分割（#520）: wasm-split-cli があれば、ホームと判断待ち以外の画面を別の WASM
# （split_lazy_*.wasm と、画面どうしで共有する chunk_*.wasm、それを読み込む __wasm_split.js）に分け、
# 最初に読む deck_web_bg.wasm を小さくする。無ければ今までどおり1つの WASM を作る（動きは同じ）。
# 入れ方: cargo install --locked wasm_split_cli_support@0.2.5 --features build-binary
# DECK_WASM_SPLIT にコマンドの場所を渡してもよく、DECK_WASM_SPLIT=off で分けない。
# crates/deck-web/build.sh --dev [出力先] は、最適化しない debug のビルドで手早く作る。UI pick と
# Monaco は入れない。ブラウザでのアクセシビリティの検査（a11y-browser/、#220）が使う。本番には使わない。
set -euo pipefail
cd "$(dirname "$0")/../.."

# WASM の予算（#582）。本番と同じく画面ごとに分けて（#520）、gzip -9 にした大きさで3つを見る。
# - 最初に読む分：wasm-bindgen を通した deck_web_bg.wasm。ホームと判断待ちの画面と、全部の画面が使う部分。
#   利用者が待つのはここなので、一番きつく置く。
# - 一番大きい部品：画面ごとの split_*.wasm と、画面どうしで共有する chunk_*.wasm のうち一番大きいもの。
#   開いた時に読むので、最初の分より緩くする。どの部品が増えたかは --check-size が大きい順に並べて出す。
# - 全部の合計：最初の分と部品を足したもの。どこかに大きな依存が入ったのを捕まえる。
# 決めた時（12/14、develop 76bef34）の大きさは、最初 788,355、一番大きい部品 128,205（作業の画面）、
# 合計 1,963,811。予算はそれに、最初は約 2.7%（約 22 KB）、部品は約 17%、合計は約 4.4%（約 86 KB）を足した。
# 1本の時は余りが数百バイトしかなく、小さな機能ごとに予算を上げていた（1800000 → 1810000 → 1815000 →
# 1850000、#575・#585・#576）。数 KB の機能が何回か入っても通り、数十 KB の依存が入ると落ちる幅にしている。
# 超えたら、何が増やしたかを確かめてから上げ、上げた理由をここに1行足す。
# 合計 2050000 → 2150000：「その他」のメニュー・コマンドパレット・要素を選ぶ部品を分けた WASM に移した
# （最初の分は 788,338 → 676,428）。移した量より合計が約 7.4 万バイト増えた（2,059,745）。部品ごとに
# 持つ読み込みの表と、部品を別々に圧縮する分と見ている（中身の重複は wasm-split-cli の作りでは起きない）。
# 最初の分の予算は下げず、余りに回した。
# 合計 2150000 → 2250000：#614 のあとの約 20 本の画面の機能（#619〜#703、1本あたり数 KB）で 2,059,745 から
# 2,145,440 まで積み上がり、#701（判断待ちの上限）の 8,762 バイト（最初の分 +4,376 は判断待ちの帯の
# 止めている企画の行と上限の型、企画の設定の部品 +4,702）で 2,154,202 になって超えた。新しい依存や重複は
# なく、ふつうの積み上がりと見た。余りは前と同じ約 4.4%（約 96 KB）。最初の分と部品は超えていないので変えない。
wasm_budget_first=810000
wasm_budget_part=150000
wasm_budget_total=2250000

build_wasm() {
    # 引数は cargo build に足すもの（分ける時の --features split）。
    # profile は workspace の Cargo.toml にしか置けないので、ここだけ環境変数で小さくする。
    # `erase_components` は Leptos の画面の型を消して1つの型にまとめる（#149）。画面ごとに型が展開されなく
    # なり、WASM が gzip で15%ほど小さくなる。動きは変わらない。この cfg は wasm32 のビルドにだけ付く
    # （--target を付けたビルドでは、RUSTFLAGS は build script や proc macro に掛からない）。
    RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }--cfg erase_components${split_rustflags:-}" \
    CARGO_PROFILE_RELEASE_OPT_LEVEL=z \
    CARGO_PROFILE_RELEASE_LTO=true \
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 \
    CARGO_PROFILE_RELEASE_PANIC=abort \
    CARGO_PROFILE_RELEASE_STRIP=true \
        cargo build --release --locked --target wasm32-unknown-unknown -p deck-web "$@"
}

if [ "${1:-}" = "--check-size" ]; then
    # 本番と同じく画面ごとに分けて作り、分けたあとの部品を測る（#582）。分けないビルドでは測らない。
    split_tool="${DECK_WASM_SPLIT:-wasm-split-cli}"
    if ! command -v "$split_tool" >/dev/null 2>&1; then
        echo "--check-size には wasm-split-cli が要る" \
            "（cargo install --locked wasm_split_cli_support@0.2.5 --features build-binary）" >&2
        exit 1
    fi
    split_rustflags=" -Clink-args=--emit-relocs" build_wasm --features split
    target="${CARGO_TARGET_DIR:-target}"
    split_dir="$target/deck-web-split-size"
    rm -rf "$split_dir"
    mkdir -p "$split_dir"
    "$split_tool" --out-name deck_web "$target/wasm32-unknown-unknown/release/deck_web.wasm" "$split_dir"
    # 最初に読む分は、wasm-bindgen が飾りの節を落としたあとの、配る deck_web_bg.wasm で測る（本番の作り方と同じ
    # 引数）。画面ごとの部品は wasm-split-cli が作ったものをそのまま配るので、そのまま測る。
    want="$(awk '$0 == "name = \"wasm-bindgen\"" { getline; gsub(/version = |"/, ""); print; exit }' Cargo.lock)"
    have="$(wasm-bindgen --version 2>/dev/null | awk '{print $2}' || true)"
    if [ "$have" != "$want" ]; then
        echo "wasm-bindgen-cli $want が要る（cargo install wasm-bindgen-cli --version $want --locked）" >&2
        exit 1
    fi
    wasm-bindgen --target web --no-typescript --keep-lld-exports --no-demangle \
        --out-dir "$split_dir/out" "$split_dir/deck_web.wasm"
    gz() { gzip -9c "$1" | wc -c; }
    first="$(gz "$split_dir/out/deck_web_bg.wasm")"
    printf '（wasm-bindgen を通す前の最初の分: gzip %s バイト）\n' "$(gz "$split_dir/deck_web.wasm")"
    total="$first"
    largest=0
    largest_name=-
    rows=""
    for f in "$split_dir"/split_*.wasm "$split_dir"/chunk_*.wasm; do
        [ -f "$f" ] || continue
        n="$(gz "$f")"
        total=$((total + n))
        rows+="$n $(basename "$f")"$'\n'
        if [ "$n" -gt "$largest" ]; then
            largest="$n"
            largest_name="$(basename "$f")"
        fi
    done
    echo "画面ごとの部品（gzip、大きい順）:"
    printf '%s' "$rows" | sort -rn | awk '{ printf "  %9d  %s\n", $1, $2 }'
    printf '最初に読む WASM: gzip %s バイト（予算 %s）\n' "$first" "$wasm_budget_first"
    printf '一番大きい部品: gzip %s バイト、%s（予算 %s）\n' "$largest" "$largest_name" "$wasm_budget_part"
    printf '全部の合計: gzip %s バイト（予算 %s）\n' "$total" "$wasm_budget_total"
    over=false
    if [ "$first" -gt "$wasm_budget_first" ]; then
        echo "最初に読む WASM が予算を超えた。ホームと判断待ちの画面と、全部の画面が使う部分の何が増えたかを確かめる" >&2
        over=true
    fi
    if [ "$largest" -gt "$wasm_budget_part" ]; then
        echo "$largest_name が予算を超えた。その画面の何が増えたかを確かめる" >&2
        over=true
    fi
    if [ "$total" -gt "$wasm_budget_total" ]; then
        echo "全部の合計が予算を超えた。上の部品のうち、どれが増えたかを確かめる" >&2
        over=true
    fi
    if $over; then
        echo "（大きくした依存や総称型の使い方も見る。#149）" >&2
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
split_tool="${DECK_WASM_SPLIT:-wasm-split-cli}"
split=false
if ! $dev && [ "$split_tool" != off ]; then
    if command -v "$split_tool" >/dev/null 2>&1; then
        split=true
    else
        echo "wasm-split-cli が無いので、画面ごとに分けず1つの WASM を作る" \
            "（cargo install --locked wasm_split_cli_support@0.2.5 --features build-binary）" >&2
    fi
fi
if $dev; then
    RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }--cfg erase_components" \
        cargo build --locked --target wasm32-unknown-unknown -p deck-web
    profile=debug
elif $split; then
    # wasm-split-cli は、リンカが残す再配置の情報を見て関数を分ける。
    split_rustflags=" -Clink-args=--emit-relocs" build_wasm --features split
    profile=release
else
    build_wasm
    profile=release
fi

rm -rf "$out"
mkdir -p "$out/icons"
wasm="$target/wasm32-unknown-unknown/$profile/deck_web.wasm"
if $split; then
    split_dir="$target/deck-web-split"
    rm -rf "$split_dir"
    mkdir -p "$split_dir"
    "$split_tool" --out-name deck_web "$wasm" "$split_dir"
    # 分けた部品は、wasm-bindgen が残すリンカの export と、元の名前で互いを呼ぶ。
    wasm-bindgen --target web --no-typescript --keep-lld-exports --no-demangle --out-dir "$out" "$split_dir/deck_web.wasm"
    cp "$split_dir"/__wasm_split.js "$split_dir"/split_*.wasm "$out/"
    if compgen -G "$split_dir/chunk_*.wasm" >/dev/null; then
        cp "$split_dir"/chunk_*.wasm "$out/"
    fi
else
    wasm-bindgen --target web --no-typescript --out-dir "$out" "$wasm"
fi
cp crates/deck-web/tokens.css crates/deck-web/manifest.webmanifest "$out/"
# style.css は区画ごとのファイル（crates/deck-web/style/NNN-<区画>.css）を名前の順につないで作る。
LC_ALL=C cat crates/deck-web/style/*.css >"$out/style.css"
cp crates/deck-web/icons/*.png "$out/icons/"
# 内容のハッシュを URL に付ける。サービスは `?v=` の付いた URL に長いキャッシュを指定する。
# 分けた部品も同じハッシュに入れ、読み込む側の URL に `?v=` を付ける。deck_web.js は index.html と同じ URL に
# しないと、2度読まれて別のモジュールになる。
parts=("$out/deck_web.js" "$out/deck_web_bg.wasm" "$out/tokens.css" "$out/style.css")
if $split; then
    parts+=("$out/__wasm_split.js")
    for f in "$out"/split_*.wasm "$out"/chunk_*.wasm; do
        if [ -f "$f" ]; then parts+=("$f"); fi
    done
fi
v="$(cat "${parts[@]}" | sha256sum | cut -c1-16)"
if $split; then
    # deck_web.js には `import * as importN from "./__wasm_split.js"` と、WASM に渡す表の鍵
    # `"./__wasm_split.js": importN` の2つがある。鍵は WASM の import の名前と同じでないと起動できない
    # （「Import "./__wasm_split.js": module is not an object or function」）ので、import の行だけに付ける。
    sed -i -e "s|from \"\./__wasm_split\.js\"|from \"./__wasm_split.js?v=$v\"|g" "$out/deck_web.js"
    sed -i -e "s|\"\./deck_web\.js\"|\"./deck_web.js?v=$v\"|g" \
        -e "s|\.wasm\", import\.meta\.url|.wasm?v=$v\", import.meta.url|g" "$out/__wasm_split.js"
fi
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
if $split; then
    printf '画面ごとの部品: %s 個、合わせて %s バイト（gzip %s バイト）\n' \
        "$(ls "$out"/split_*.wasm "$out"/chunk_*.wasm 2>/dev/null | wc -l)" \
        "$(cat "$out"/split_*.wasm "$out"/chunk_*.wasm 2>/dev/null | wc -c)" \
        "$(cat "$out"/split_*.wasm "$out"/chunk_*.wasm 2>/dev/null | gzip -9c | wc -c)"
fi
