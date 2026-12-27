#!/usr/bin/env bash
# Web の配信物（index.html、tokens.css、style.css、manifest、icons、deck_web.js、deck_web_bg.wasm、
# 別のオリジンの画面に付ける UI pick の pick/）を作る。
# 使い方: crates/deck-web/build.sh [出力先]    出力先の既定は target/deck-web-leptos
# 要るもの: wasm32-unknown-unknown と、Cargo.lock と同じ版の wasm-bindgen-cli。
# 書類のエディタ（Monaco Editor、MIT）は npm の配布物を版とハッシュを決めて取り、monaco/ に置く。
# 取れなくても止めない（書類の画面は簡易の編集欄になる）。DECK_MONACO_TGZ に手元の .tgz を渡してもよい。
# ターミナル（#170）の表示の部品（@wterm/dom・@wterm/core、Apache-2.0）も、同じく npm の配布物を版とハッシュを
# 決めて取り、crates/deck-web/terminal/ の JS と一緒に terminal/ に置く。取れなければ、ターミナルだけ使えない。
# 出力先をサービスの `<web_dir>/web/` に置くと、`/web/` で配られる。
# crates/deck-web/build.sh --check-size は、WASM を本番と同じ設定で画面ごとに分けてビルドして大きさだけを測り、
# 予算（下の wasm_budget_*）を超えたら失敗する（CI の wasm-size が使う。wasm-split-cli と wasm-bindgen-cli が要る）。
# 画面ごとの WASM の分割（#520）: wasm-split-cli があれば、ホームと判断待ち以外の画面を別の WASM
# （split_*.wasm と、画面どうしで共有する chunk_*.wasm、それを読み込む __wasm_split.js）に分け、
# 最初に読む deck_web_bg.wasm を小さくする。無ければ今までどおり1つの WASM を作る（動きは同じ）。
# 入れ方: cargo install --locked wasm_split_cli_support@0.2.5 --features build-binary
# DECK_WASM_SPLIT にコマンドの場所を渡してもよく、DECK_WASM_SPLIT=off で分けない。
# wasm-opt（binaryen）があれば、配る WASM（wasm-bindgen を通した deck_web_bg.wasm と、分けた部品の全部）に
# かけて小さくする。無ければ今までどおりかけずに作る（動きは同じ）。DECK_WASM_OPT にコマンドの場所を渡してもよく、
# DECK_WASM_OPT=off でかけない。入れ方: cargo install --locked wasm-opt@0.116.1（binaryen 116 を入れる）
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
# 最初 810000 → 705000、合計 2250000 → 2115000：配る WASM に wasm-opt をかけた（上の wasm_opt_args）。CI で最初の分
# 704,771 → 682,670（-3.1%）、一番大きい部品 133,376 → 125,586（-5.8%）、合計 2,168,967 → 2,023,578（-6.7%）。
# 余りは決めた時と同じ考えで、最初は約 22 KB（約 3.3%）、合計は約 4.4%（約 91 KB）残した。部品は 17% 余るので
# 変えない。wasm-opt の無い所で --check-size を回すと、かけない大きさで測るので最初の分が予算に近くなる。
# 合計 2115000 → 2215000：#712 が入った直後の develop で 2,068,457 だったものが、画面の機能で
# 2,112,315（8cb02a3）まで積み上がり、
# #882（説明パックの質問の修正して承認と書きかけの保持）の 10,860 バイトで 2,123,175 になって超えた。新しい
# 依存はなく、ふつうの積み上がりと見た。余りは前と同じ約 4.3%（約 92 KB）。最初の分（666,557）と一番大きい
# 部品（137,841）は予算の中なので変えない。
# 合計 2215000 → 2310000：作っているアプリの画面・Idea の判定・カードの行き先など（#902〜#940）で 2,214,402
# （aefbcc6a）まで積み上がり、#944（カードからアプリを開く入口）の約 870 バイトで 2,215,267 になって超えた。
# 新しい依存はなく、ふつうの積み上がりと見た。余りは前と同じ約 4.3%（約 95 KB）。最初の分（672,033）と
# 一番大きい部品（140,520）は予算の中なので変えない。
# 合計 2310000 → 2250000：#944 で上げたあと、並べ替えを1つの処理にまとめ（src/sort.rs、約 -43 KB）、wasm-opt の
# かけ方を直して（下、約 -19 KB）減らした分を引いた。画面の PR は1本で約 10〜18 KB 増えるので、余りの約 100 KB は
# 5〜10 本分。次に超えたら、上げる前に docs/wasm-size.md の測り方と策を見る。
# 合計 2250000 のまま：#1017 までで 2,247,842（077c62f）まで積み上がったので、上げずに、Leptos の部品に渡す
# クロージャの型をそろえて（src/view/small.rs）2,104,192 に減らした（約 -144 KB）。余りは約 146 KB（6.5%）。
# 画面や欄を足す PR は1本で 10〜25 KB 増えるので、大きいもので 5〜6 本分。
# 合計 2250000 → 2350000：#1579 までで 2,208,436（179e4ea7）まで積み上がり、#773 の bot の一時停止の欄と帯
# （間をおいて聞く所・段の移り変わり・確かめの文・状態の型の読み取り。分けた部品 42,923）で 2,264,282 になって
# 超えた。入口を3つから1つにまとめ、応答の読み取りを省いて約 1 万バイト減らしたあとの値。新しい依存はなく、
# 残りは分け方が変わって画面どうしで共有する chunk が 55 → 57 個に増えた分。余りは前と同じ約 4%（約 86 KB）。
# 最初の分（680,826）と一番大きい部品（135,815）は予算の中なので変えない。
# 合計 2350000 → 2450000：develop が 2,327,855（6ecacf0）まで積み上がり、#419 の企画を足す・外す画面で約 2,365,000 に
# なって超えた。新しい依存はなく、足す画面の部品 19,066、企画の設定 +3,140、看板 +1,303。残りの約 1.4 万は、画面どうしで
# 共有する chunk の分け方が変わった分（最初の分は 692,739 → 681,920 に減り、chunk へ移った）。余りは前と同じ約 4%。
# 最初の分と一番大きい部品（139,841）は予算の中なので変えない。
wasm_budget_first=705000
wasm_budget_part=150000
wasm_budget_total=2450000

# wasm-opt のかけ方。分けたあと・wasm-bindgen のあとに、1つずつかける。
# - 分ける前には置けない：wasm-split-cli はリンカが残す再配置の情報（--emit-relocs）を見て分けるが、wasm-opt は
#   それを消す。wasm-bindgen の前にも置けない：wasm-bindgen は自分の飾りの節と関数を読んで JS を作る。
# - 部品どうしは、本体の関数の表の決まった番号と、表・メモリ・global の export の名前でつながる。wasm-opt は
#   export を消さず、export した表の中身（番号）も動かさない。かける前とあとで import・export の名前と、表に
#   入れる位置と数が同じことを、-O2 と上限 10 だけの時に全部の部品で確かめた。export を消す指定（--remove-unused-module-elements の強い
#   もの、--closed-world など）は使わない。
# - -Oz・-Os をそのまま使うと、1か所からしか呼ばれない関数を大きさの上限なしに埋め込み、そのままの大きさは
#   減るが gzip では最初の分が約 12% 増えた。埋め込む大きさを 10 に抑えた -O2 が gzip で一番小さかった
#   （-Oz・-Os・-O2 と上限 0〜80 を比べた）。
# - とても小さい関数は、いつも埋め込む（--always-inline-max-function-size 4、既定は 2）。呼び出しの手間が減って
#   合計が gzip で 0.75% 減る。0〜20 を比べ、合計は 4〜6 でほぼ同じ。
#   最初の分は 5 から既定より増えるので、4 にした。
# - 作った道具の名前と機能の一覧の節は、ブラウザが読まないので落とす（部品の数だけ付くので、合わせて 2.7 KB）。
# - --gufa-optimizing は合計が 5% 減って見えるが、使わない。分けた部品の関数は本体の表を通して呼ばれるので、
#   「どこからも呼ばれない」と読み違えて消している恐れがある（表を持つ最初の分だけは減らない）。
# - 機能（bulk memory など）は rustc の wasm32-unknown-unknown の既定に合わせて書く。書かないと検証で落ちる。
wasm_opt_args=(-O2 --one-caller-inline-max-function-size 10 --always-inline-max-function-size 4
    --strip-producers --strip-target-features
    --enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext
    --enable-reference-types --enable-multivalue --enable-mutable-globals)

# wasm-opt のコマンド。無いか off なら空にする。
find_wasm_opt() {
    local tool="${DECK_WASM_OPT:-wasm-opt}"
    if [ "$tool" = off ]; then
        echo "DECK_WASM_OPT=off なので、wasm-opt をかけない" >&2
        return 0
    fi
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "wasm-opt が無いので、かけずに作る（cargo install --locked wasm-opt@0.116.1）" >&2
        return 0
    fi
    echo "$tool"
}

# 引数の WASM に、その場で wasm-opt をかける。
optimize_wasm() {
    local tool="$1"
    shift
    local f
    for f in "$@"; do
        # wasm-split-cli が書く名前の節の新しい形（id 3）を binaryen 116 は知らず、部品ごとに警告を出す。
        # 名前の節は配る WASM には要らない（wasm-opt は既定で落とす）ので、その警告だけを省く。
        if ! "$tool" "${wasm_opt_args[@]}" "$f" -o "$f.opt" 2>"$f.log"; then
            cat "$f.log" >&2
            rm -f "$f.log" "$f.opt"
            return 1
        fi
        grep -v 'unknown name subsection' "$f.log" >&2 || true
        rm -f "$f.log"
        mv "$f.opt" "$f"
    done
}

# npm の配布物を1つ取る。引数は 名前・版・SHA-512（16進）。取れてハッシュが合えば、.tgz の場所を出す。
# 1度取ったものは target/ に残して使い回す。
npm_tgz() {
    local name="$1" version="$2" want="$3" file="${1##*/}-$2.tgz"
    local tgz="${CARGO_TARGET_DIR:-target}/npm/$file"
    if [ ! -f "$tgz" ]; then
        mkdir -p "$(dirname "$tgz")"
        if ! curl -fsSL --retry 3 -o "$tgz.part" "https://registry.npmjs.org/$name/-/$file"; then
            rm -f "$tgz.part"
            echo "$name $version を取れない" >&2
            return 1
        fi
        mv "$tgz.part" "$tgz"
    fi
    if [ "$(sha512sum "$tgz" | cut -d' ' -f1)" != "$want" ]; then
        # 残すと、次も同じものを使って失敗する。
        rm -f "$tgz"
        echo "$name $version のハッシュが違う" >&2
        return 1
    fi
    echo "$tgz"
}

# ターミナル（#170）の JS と、表示の部品を引数のフォルダに置く。画面を開いたときにだけ読む。
# 部品は配布物の JS をそのまま使い（まとめる道具を足さない）、次の2つだけを変える。
# - @wterm/core の読み込み先を、置いた場所にする。
# - Deck で使わない部品（ページの中の AI に端末を渡す WebMCP、WebGL、画像、調べる道具）を terminal/off.js に
#   置き換える。渡さないことを、設定ではなく、中身がないことで守る。
wterm_version="0.6.1"
wterm_dom_sha512="3630448a5c17b7e5317459924696f14efb4366eee784c894592d37a4e941d1cfd3bad3d5ceca2cfde0c46298b39ac809ee9a91f432c391dbaf2e33d92f59628c"
wterm_core_sha512="78c037c3a9a6925d6cdfb09d43ae87c3c43ceb06c1b6c3ac9e1fa07d20f99cf9146717a05cbff97b0459223cb2c84dc13e706cc426cf65f4d5652c4477b1f10f"
# 呼ぶ側が `if` の中で呼ぶので `set -e` は効かない。1つずつ確かめる。
place_terminal() {
    local to="$1" dom core off
    local hint="Press Escape, then Tab to move focus out of the terminal, or Shift+Tab to move focus backward."
    dom="$(npm_tgz @wterm/dom "$wterm_version" "$wterm_dom_sha512")" || return 1
    core="$(npm_tgz @wterm/core "$wterm_version" "$wterm_core_sha512")" || return 1
    rm -rf "$to"
    mkdir -p "$to/wterm/dom" "$to/wterm/core" &&
        cp crates/deck-web/terminal/{index,connection,guard,keys,screen}.js "$to/" &&
        tar -xzf "$dom" -C "$to/wterm/dom" --strip-components=2 --exclude='*.d.ts' --exclude='*.map' package/dist &&
        tar -xzf "$core" -C "$to/wterm/core" --strip-components=2 --exclude='*.d.ts' --exclude='*.map' package/dist &&
        tar -xzf "$core" -O package/wasm/wterm.wasm >"$to/wterm/wterm.wasm" &&
        tar -xzf "$dom" -O package/src/terminal.css >"$to/wterm/terminal.css" &&
        tar -xzf "$dom" -O package/LICENSE >"$to/wterm/LICENSE" || return 1
    # WASM は別に置いて渡す（JS に埋めたものは読まない）。ほかも、読まれないものは置かない。
    rm "$to"/wterm/core/{wasm-inline,core-worker,worker-core,worker-protocol}.js || return 1
    # 読み上げる説明は日本語にする。
    grep -qF "$hint" "$to/wterm/dom/input-accessibility.js" &&
        sed -i "s|$hint|Esc のあとに Tab を押すと、ターミナルから出ます。Shift+Tab なら前へ戻ります。|" \
            "$to/wterm/dom/input-accessibility.js" &&
        sed -i 's|"@wterm/core"|"../core/index.js"|g' "$to"/wterm/dom/*.js || return 1
    # 版を上げて、名前や読み込み方が変わったら気づく。
    for off in webmcp gpu-renderer graphics-layer debug; do
        if [ ! -f "$to/wterm/dom/$off.js" ]; then
            echo "ターミナルの部品に、置き換えるはずの $off.js がない" >&2
            return 1
        fi
        cp crates/deck-web/terminal/off.js "$to/wterm/dom/$off.js" || return 1
    done
    if grep -rlE "(from|import\\() *['\"][^.'\"]" "$to" --include='*.js'; then
        echo "ターミナルの部品に、置いていない読み込み先がある（上のファイル）" >&2
        return 1
    fi
}

# ターミナルを開いたときに読む分（gzip）の予算。WASM の予算とは別に見る（最初に読む分にも、画面の部品にも
# 入らない）。決めたときは 104,779（うち端末を解くWASMが 24,000）。まとめて縮める道具（bundler）を足していない
# ので、設計（#170）で見込んだ 90,000 より大きい。その道具を足すより、開いた人だけが読む 15KB を取る。
terminal_budget=115000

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
    printf '（wasm-bindgen を通す前の最初の分: gzip %s バイト）\n' "$(gz "$split_dir/deck_web.wasm")"
    # 配る WASM を1か所に集めて測る。wasm-opt をかけるなら、かける前も測って並べる。
    parts_dir="$split_dir/parts"
    mkdir -p "$parts_dir"
    cp "$split_dir/out/deck_web_bg.wasm" "$parts_dir/"
    for f in "$split_dir"/split_*.wasm "$split_dir"/chunk_*.wasm; do
        if [ -f "$f" ]; then cp "$f" "$parts_dir/"; fi
    done
    # measure は、最初の分・一番大きい部品とその名前・合計を first largest largest_name total に入れる。
    measure() {
        first="$(gz "$parts_dir/deck_web_bg.wasm")"
        total="$first"
        largest=0
        largest_name=-
        rows=""
        for f in "$parts_dir"/split_*.wasm "$parts_dir"/chunk_*.wasm; do
            [ -f "$f" ] || continue
            n="$(gz "$f")"
            total=$((total + n))
            rows+="$n $(basename "$f")"$'\n'
            if [ "$n" -gt "$largest" ]; then
                largest="$n"
                largest_name="$(basename "$f")"
            fi
        done
    }
    measure
    opt_tool="$(find_wasm_opt)"
    if [ -n "$opt_tool" ]; then
        before_first="$first"
        before_largest="$largest"
        before_total="$total"
        optimize_wasm "$opt_tool" "$parts_dir"/*.wasm
        measure
        echo "wasm-opt をかけた（$("$opt_tool" --version)、${wasm_opt_args[*]:0:5}）:"
        printf '  %s: gzip %s → %s バイト（%s）\n' \
            最初に読む分 "$before_first" "$first" "$(awk -v a="$before_first" -v b="$first" 'BEGIN { printf "%+.1f%%", (b - a) * 100 / a }')" \
            一番大きい部品 "$before_largest" "$largest" "$(awk -v a="$before_largest" -v b="$largest" 'BEGIN { printf "%+.1f%%", (b - a) * 100 / a }')" \
            全部の合計 "$before_total" "$total" "$(awk -v a="$before_total" -v b="$total" 'BEGIN { printf "%+.1f%%", (b - a) * 100 / a }')"
    else
        echo "wasm-opt をかけなかった。下はかけない大きさ"
    fi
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
    if place_terminal "$split_dir/terminal"; then
        terminal="$(find "$split_dir/terminal" -type f \( -name '*.js' -o -name '*.css' -o -name '*.wasm' \) -exec sh -c 'gzip -9c "$1" | wc -c' _ {} \; | awk '{ sum += $1 } END { print sum }')"
        printf 'ターミナルを開いたときに読む分: gzip %s バイト（予算 %s）\n' "$terminal" "$terminal_budget"
        if [ "$terminal" -gt "$terminal_budget" ]; then
            echo "ターミナルの部品が予算を超えた。@wterm/dom の版と、置き換える部品（terminal/off.js）を確かめる" >&2
            over=true
        fi
    else
        echo "ターミナルの部品を置けない（上のわけ）" >&2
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
# 配る WASM に wasm-opt をかける（上の wasm_opt_args の説明）。debug のビルドにはかけない。
if ! $dev; then
    opt_tool="$(find_wasm_opt)"
    if [ -n "$opt_tool" ]; then
        optimize_wasm "$opt_tool" "$out"/*.wasm
        echo "wasm-opt をかけた（$("$opt_tool" --version)）"
    fi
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
        -e "s|\.wasm\", import\.meta\.url|.$v.wasm?v=$v\", import.meta.url|g" "$out/__wasm_split.js"
    # 部品はファイルの名前にも入れる。サービスは `?v=` を見ないので、版を切り替えたあと、開いたままの古い画面が
    # 新しい版の部品を読むと、最初の WASM と合わずに壊れる。名前が違えば 404 になり、読み直しを勧められる（#943）。
    for f in "$out"/split_*.wasm "$out"/chunk_*.wasm; do
        if [ -f "$f" ]; then mv "$f" "${f%.wasm}.$v.wasm"; fi
    done
fi
sed -e "s|\./deck_web\.js\"|./deck_web.js?v=$v\"|g" \
    -e "s|\./deck_web_bg\.wasm\"|./deck_web_bg.wasm?v=$v\"|g" \
    -e "s|\./tokens\.css\"|./tokens.css?v=$v\"|g" \
    -e "s|\./style\.css\"|./style.css?v=$v\"|g" \
    crates/deck-web/index.html >"$out/index.html"
if ! place_terminal "$out/terminal"; then
    rm -rf "$out/terminal"
    echo "ターミナルの表示の部品を置けない。ターミナルの画面は使えない" >&2
fi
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
