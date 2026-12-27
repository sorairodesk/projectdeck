# Web 画面の WASM の大きさ

Web 画面（`crates/deck-web`）の WASM が、何でどれだけ大きくなっているかの測り方と、減らす策の一覧です（#520）。予算は `crates/deck-web/build.sh --check-size` が見ています（gzip で 最初の分 705,000・ほかの1つ 150,000・合計 2,450,000）。最初の分と1つの部品の予算は上げずに、ここにある策で減らします。合計は、画面の機能を足すたびに増えるので、超えたら新しい依存や重複でないことを確かめてから上げ、理由を `build.sh` に残します。

ターミナル（#170）を開いたときに読む JavaScript と WASM は、この3つに入れず、別の予算（gzip で 115,000）で見ます。開くまで読まないので、最初の分には響きません。

`build.sh` はもう `opt-level = "z"`・LTO・`codegen-units = 1`・`panic = "abort"`・strip・`--cfg erase_components`・分割（`wasm-split-cli`）・`wasm-opt -O2` をかけています。設定で減らせる余地はほぼないので、減らすにはコードの側を変えます。

## 測り方

`--check-size` と同じ作り方で、関数の名前だけ残した WASM を作り、[twiggy](https://github.com/rustwasm/twiggy) にかけます。手元に `wasm-split-cli`・`wasm-bindgen 0.2.130`・`wasm-opt 0.116.1`・`twiggy` を入れておきます（`cargo install --locked twiggy`）。

```sh
export CARGO_TARGET_DIR=/tmp/wsz/target   # ふだんの target を汚さない
RUSTFLAGS="--cfg erase_components -Clink-args=--emit-relocs" \
CARGO_PROFILE_RELEASE_OPT_LEVEL=z CARGO_PROFILE_RELEASE_LTO=true \
CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 CARGO_PROFILE_RELEASE_PANIC=abort \
CARGO_PROFILE_RELEASE_STRIP=false \
  cargo build --release --locked --target wasm32-unknown-unknown -p deck-web --features split
wasm-split-cli --out-name deck_web $CARGO_TARGET_DIR/wasm32-unknown-unknown/release/deck_web.wasm /tmp/wsz/split
wasm-bindgen --target web --no-typescript --keep-lld-exports --keep-debug \
  --out-dir /tmp/wsz/split/out /tmp/wsz/split/deck_web.wasm

twiggy top -n 1000000 -f csv /tmp/wsz/split/out/deck_web_bg.wasm > first.csv   # 最初に読む分
for f in /tmp/wsz/split/*.wasm; do                                                  # 分けた分
  case $f in */deck_web.wasm) continue;; esac
  twiggy top -n 1000000 -f csv "$f" > "part_$(basename $f).csv"
done
twiggy monos -m 12 -n 3 /tmp/wsz/split/out/deck_web_bg.wasm                        # 型ごとに作り直された関数
```

- `STRIP=false` と `--keep-debug` は、twiggy に関数の名前を見せるためだけのものです。本番の作り方（`build.sh`）は変えません。
- ここの数字は `wasm-opt` の前の生の大きさ（バイト）です。`--check-size` の gzip の数字とは違います。生の大きさに、最初の分ではおよそ 0.28、合計ではおよそ 0.31 をかけると、gzip でどれだけ減るかの見込みになります。
- 「関数の名前」の節（`"function names" subsection` など）は測るために残したものなので、割合から外します。
- `twiggy dominators` は、ほとんどの関数が `table[0]`（間接呼び出しの表）の下にぶら下がって見えるため、この WASM では役に立ちません。`top` を仕組みごとにまとめ、`monos` と合わせて見ます。
- CSV を仕組みごと（serde、`.rodata`、`reactive_graph`、画面ごと、など）にまとめるときは、名前の `[0123456789abcdef]` のハッシュを外し、`deck_web::view::<画面>`・crate の名前・`serde`/`serde_json`/`serde_core` で振り分けます。

## 上位（2026-12-14、develop 4d2835f）

### 最初に読む分（deck_web_bg.wasm）

生の大きさ。左が直す前、右が下の「済み 1」を入れた後です。

| 仕組み | 直す前 | 割合 | 直した後 | 割合 |
|---|---:|---:|---:|---:|
| serde（JSON の読み書き） | 905,877 | 34.3% | 621,274 | 26.3% |
| 定数のデータ（.rodata） | 199,211 | 7.5% | 199,691 | 8.5% |
| reactive_graph（Leptos の反応） | 177,855 | 6.7% | 176,577 | 7.5% |
| 画面 view::attention | 119,416 | 4.5% | 119,384 | 5.1% |
| alloc | 114,668 | 4.3% | 113,567 | 4.8% |
| core | 94,869 | 3.6% | 94,947 | 4.0% |
| tachys（Leptos の描画） | 84,576 | 3.2% | 84,549 | 3.6% |
| 画面 view::answer | 83,278 | 3.2% | 83,241 | 3.5% |
| Markdown（pulldown_cmark） | 72,989 | 2.8% | 72,932 | 3.1% |
| wasm の表・型・出入り口 | 58,391 | 2.2% | 57,523 | 2.4% |
| hashbrown | 39,410 | 1.5% | 39,407 | 1.7% |
| deck_web::snooze | 38,745 | 1.5% | 38,809 | 1.6% |
| 画面 view::nav | 38,321 | 1.4% | 38,308 | 1.6% |
| deck_web::answer | 36,300 | 1.4% | 36,412 | 1.5% |
| 文字の組み立て（core::fmt・浮動小数） | 34,750 | 1.3% | 34,884 | 1.5% |
| Unicode の表（unicase など） | 10,084 | 0.4% | 10,084 | 0.4% |
| **合計** | **2,643,198** | | **2,361,244** | |

serde の内訳（最初の分）:

| 内訳 | 直す前 | 直した後 |
|---|---:|---:|
| 読み取り（Deserialize） | 525,292 | 482,008 |
| Content（`tag`+`content` の溜め置き） | 321,171 | 53,145 |
| 書き出し（Serialize） | 50,456 | 75,560 |

- 書き出しのほとんどは `cache.rs` が状態（`StateSnapshot`）をブラウザに保存するときのものです（`AttentionItem`・`AgentSession`・`StateSnapshot`・`TrackCard`… と型ごとに 1〜2KB ずつ）。
- 読み取りは型ごとに 5〜12KB（`AttentionItem`・`AgentSession`・`MergeQueueEntry`・`PrReview`・`StateSnapshot`・`CardDisplay`・`Track` が上位）。`serde_json` の本体が 56KB。
- `twiggy monos` の上位（直す前）: `visit_content_map` 91KB・`visit_content_seq` 52KB（どちらも Content の溜め置き）、`untrack_with_diagnostics` 65KB（Leptos。型ごとに作り直されている）、型を捨てる処理（drop glue）41KB、並べ替え（sort）の作り直し計 35KB ほど。
- 正規表現（regex）は入っていません。日時（chrono）は RFC 3339 の読み書きだけで 6.6KB です。`format!` の組み立てそのものは小さく、浮動小数の表示（`flt2dec` の dragon・grisu、約 15KB）が目立つ程度です。

### 合計（最初の分＋分けた分、直した後）

| 仕組み | 生の大きさ | 割合 |
|---|---:|---:|
| serde | 1,459,453 | 19.4% |
| reactive_graph | 627,992 | 8.4% |
| 定数のデータ（.rodata） | 473,362 | 6.3% |
| alloc | 263,708 | 3.5% |
| deck_web::cards | 158,204 | 2.1% |
| 画面 view::session | 143,938 | 1.9% |
| 画面 view::attention | 119,384 | 1.6% |
| 画面 view::ideas | 97,958 | 1.3% |
| 画面 view::vault | 97,097 | 1.3% |
| 画面 view::works | 88,431 | 1.2% |
| Markdown（pulldown_cmark） | 73,037 | 1.0% |
| deck_pick | 63,560 | 0.8% |
| **合計** | **7,507,269** | |

合計でも serde がいちばん大きく、そのうち Content が 141,929（9.7%）、書き出しが 115,528 です。分けた分ごとに同じ型の読み取りが入り直している（分割で別の WASM になるため）ことも、合計を押し上げています。`reactive_graph` は分けた分それぞれに入っています。

## 済み

1. **出来事（`DeckEvent`）を種類を見てから読む**（web.shell、`src/deck.rs`、#520）。`DeckEvent` は `#[serde(tag = "kind", content = "data")]` の隣接タグで、serde の derive は `data` が `kind` より先に来たときのために、24 種類すべての中身を一度 `Content` に溜めて読み直す道を作ります。`kind` を先に読み、`data` は `RawValue` で受けて、その種類の型だけで読むようにしました。並びの順は derive と同じく問わず、知らない種類は今までどおり読み飛ばします。種類の一覧は JSON Schema と突き合わせる試験で守っています。
   - `--check-size`（gzip）: 最初の分 684,144 → 633,431（−50,713）、合計 2,084,467 → 2,027,274（−57,193）、いちばん大きい分 135,538 → 135,795。

2. **deck-api の隣接タグの enum を手書きの読み取りにする**（api、`crates/deck-api/src/adjacent.rs`、#745）。19 個の隣接タグの enum の `Deserialize` を、`adjacent_deserialize!` で書くようにしました。`kind` が先なら `data` をその種類の型で直接読み、`data` が先のとき（`serde_json::Value` から読むときはキーが名前の順なので、いつもこちら）だけ `data` を `RawValue` で受けて、種類が分かってから読みます。受け付ける形は derive と同じで、derive と同じ結果になるかを入力の表で突き合わせる試験、`kind` の一覧を JSON Schema と突き合わせる試験、見本（`tests/fixtures/api`）を両方の道で読む試験で守っています。書き出しと JSON Schema・Swift の生成物は変わりません。
   - `--check-size`（gzip、develop df7ccf8 の上で前後）: 最初の分 625,819 → 610,816（−15,003）、合計 2,042,880 → 2,014,746（−28,134）、いちばん大きい分 142,009 → 141,613。
   - 残りの Content は、内部タグ（`#[serde(tag = "kind")]` だけ）の `WeeklyEvidence`（合計で生 17KB ほど、振り返りの画面）です。`#[serde(other)]` を持つので、同じ形では置き換えられません。

3. **並べ替えを1つの処理にまとめる**（web.shell、`crates/deck-web/src/sort.rs`）。標準の `sort_by`・`sort_by_key` は、要素の型と比べ方の組ごとに一式（生で 4KB ほど）が入り、画面の 54 か所で生 21 万バイト（コードの 2.8%）になっていました。要素の番号だけを1つの処理で並べ、要素はあとで動かす `small_sort`・`small_sort_by`・`small_sort_by_key` に替えました。並びは標準と同じで、突き合わせる試験があります。**画面のコードで並べ替えるときは、こちらを使います**（標準のほうでも動きますが、1か所ごとに gzip で 1KB 弱増えます）。
   - `--check-size`（gzip、develop 5165282 と aefbcc6a にこの直しを足したもの）: 最初の分 671,662 → 661,520（−10,142）、合計 2,212,125 → 2,168,878（−43,247）、いちばん大きい分 140,349 → 134,786。前後で土台が違い、間に画面の変更も入っているので、実際の減りはもう少し大きい。

4. **wasm-opt のかけ方を直す**（`build.sh` の `wasm_opt_args`）。とても小さい関数をいつも埋め込み、ブラウザが読まない節を落とします。合計で約 −19KB、最初の分で約 −1KB です。

5. **Leptos の部品に渡すクロージャの型をそろえる**（web.shell、`crates/deck-web/src/view/small.rs`・`src/row_key.rs`）。`Memo::new`・`Effect::new`・`<Show>`・`<For>`・`on:click` などは、渡すクロージャごとに中の一式（生で 0.4〜4 KB ほど）が作り直されます。クロージャを `Box` か `Arc` に入れてから渡すようにして、一式を1つ（`effect` は値の型ごとに1つ。`memo` は、このときは値の型ごとに1つで、下の7で1つになりました）にしました。動きは同じです。**画面のコードでは、`small.rs` の `memo`・`effect`・`click_fn`・`change_fn`（`on:change` と `on:input`）・`spawn_local`・`Show`・`For` を使います**（Leptos のものをそのまま使っても動きますが、使う所の数だけ増えます）。
   - 生のコードの減り（分ける前・wasm-opt の前、develop 077c62f の 7,823,431 から）: `memo`・`effect` −158,168、`on:` −214,836、`Show`・`For` −394,879、`spawn_local` −58,926。合わせて −826,809（−10.6%）。
   - `--check-size`（gzip、develop 077c62f の上で前後）: 最初の分 682,905 → 679,187（−3,718）、合計 2,247,842 → 2,104,192（−143,650）、いちばん大きい分 148,455 → 135,226（−13,229）。

6. **状態をブラウザに残すとき、型から書き出さない**（web.shell、`crates/deck-web/src/cache.rs`、#746）。開き直したときに前回の状態を出すための保存を、`StateSnapshot` の書き出し（Serialize）から、サービスから届いた文字列をそのまま残す形に替えました。最後に取った全体の応答と、そのあとに当てた出来事の列を別の鍵に置き、読み戻すときに同じ当て方（`deck::apply`）で当て直します。状態に入る型を増やしても、保存のための書き出しは増えません。**`StateSnapshot` や、そこに入る型を、最初に読む分で `serde_json::to_string` しないでください**（1か所でも使うと、型ごとの書き出しがすべて戻ります）。
   - `--check-size`（gzip、develop d5d0656 の上で前後）: 最初の分 702,387 → 693,189（−9,198）、合計 2,418,768 → 2,413,884（−4,884）、いちばん大きい分 145,230 → 145,837（+607）。見込み（最初の分 −15〜20KB）より小さい。状態に入る型の書き出しがなくなったことは、関数の名前の一覧で確かめた。残っているのは、送る要求の本文と、端末に残す小さな表の分である。上の内訳の「書き出し」は、この直しの前の値。

7. **計算した値（`Memo`）の型を隠す**（web.shell、`crates/deck-web/src/view/small.rs` の `Memo`・`src/memo_value.rs`、#2376）。Leptos の `Memo<T>` は、計算し直し・比べ・読むための一式が値の型ごとに入り、画面の約 180 の型で、`reactive_graph` のうち一番大きいかたまりになっていました。値を `Box<dyn …>` に入れて型を1つにそろえ、読むときに元の型へ戻します。動きは同じです（`==` も元の型のもの）。**画面のコードで `Memo` の型を書くときは、`use crate::view::small::Memo` で名前を挙げます**（挙げないと Leptos のものになり、`memo` の答えと型が合わず、組めません）。
   - 手元で数えた生のコード（x86-64、opt-level=z、画面の全部を1つに組んだもの）: 7,038,624 → 6,347,227（−691,397、−9.8%）。
   - `--check-size`（gzip、develop e578e63 の上で前後）: 最初の分 692,813 → 687,885（−4,928）、合計 2,434,865 → 2,375,860（−59,005）、いちばん大きい分 145,697 → 141,609（−4,088）。

試して、やめたもの:

- 構造体を JSON の配列の形から読む道を省く包み（`Deserializer` を1枚かぶせる）: 生で 367KB 増えた。包みの分だけ型ごとの関数が増えるため。
- 小数の表示（`{:.1}` など、桁を決めた16か所。有効数字で丸める `measurement.rs` の1か所は残した）を、整数の計算で同じ文字を作る関数1つに替える（#2376）: 替えると gzip で最初の分が 806、合計が 1,454 増えた（develop e578e63 に 7 を足したものの上で前後）。標準の小数の表示は、serde が「型が違う」と断る文（`Unexpected::Float`）と、桁を決めない表示からも呼ばれていて、画面の側を全部替えても残るため。足した関数の分だけ増える。
- `opt-level = "s"`: 合計が gzip で約 14% 増えた。
- wasm-opt の `--flatten --rereloop`: 合計がさらに約 13KB 減るが、制御の流れを組み直すので、速さを測ってから。LLVM の `-inline-threshold=0` も約 10KB 減るが、rustc の版で意味が変わる指定なので見送り。

## 増え方（2026-12-22、511e01d から 077c62f まで）

合計の gzip は、画面の変更が入るたびに増えます。この間は 2,166,762 → 2,247,842（+81,080）で、最初の分は 660,771 → 682,905（+22,134）でした。新しい依存はありません。

| develop の先頭 | 入った PR | 合計 | 増えた分 |
|---|---|---:|---:|
| 242f59a | #960（と、その前の変更） | 2,184,885 | +18,123 |
| 306bc20 | #957 | 2,186,770 | +1,885 |
| 8a82c47 | #970 | 2,188,900 | +2,130 |
| 96a5514 | #961 | 2,192,665 | +3,765 |
| 5aa18e2 | #972 | 2,217,769 | +25,104 |
| 67703ba | #966 | 2,229,288 | +11,519 |
| 1567c6b | #988・#996 | 2,229,613 | +325 |
| ac46ae6 | #1000 | 2,233,889 | +4,276 |
| 3c76fef | #1008 | 2,233,924 | +35 |
| fef0266 | #1002 | 2,235,787 | +1,863 |
| 077c62f | #1017（と、その前の変更） | 2,247,842 | +12,055 |

新しい画面や欄を足す PR は 1 本で 10〜25 KB、ほかは 5 KB までです。

## 減らす策の候補

見込みは gzip です（生の減り幅 × 0.28、合計は × 0.31 のおおよそ）。「動きが変わる」策は Issue に書くだけで、直すのは担当の区画です。

| 策 | 見込み | 区画 | 危うさ |
|---|---|---|---|
| Markdown（pulldown_cmark・unicase）を分けた分に移し、初めて Markdown を出すときに読む（#747） | 最初の分 −20〜23KB（合計はほぼ同じ） | web.shell（呼ぶ側は web.sessions の `answer.rs` ほか） | 初めて Markdown を出すときに一瞬待つ。動きが変わるので Issue |
| 判断待ちの画面（view::attention・view::answer・`answer.rs`・`snooze.rs`）のうち、開いたときだけ要る欄（回答の入力の詳しい部品、あとで見る、似た判断の組など）を分けた分に移す（#748） | 最初の分 −30〜50KB（移す量しだい） | web.sessions | 開いたときに一瞬待つ。動きが変わるので Issue |
| `untrack_with_diagnostics` が型ごとに作り直されている所（Leptos の `untrack`）をまとめる | 最初の分 −10KB 前後 | 呼ぶ側の区画ごと | Leptos の中なので、呼び方を減らすしかない。調べてから |
| 分けた分ごとに入り直している同じ型の読み取りを、最初の分の1つにまとめる | 合計 −数十KB | web.shell | 最初の分が少し増える。分割の仕組み（wasm-split）の持ち方しだいで、調べてから |
| `RwSignal<T>` も、`Memo` と同じように値の型を隠す | 手元で数えた生のコードで −20万バイトほど（`Memo` の3割） | web.shell | 使う所が 560 か所を超え、書き込みの一式も要る。`Memo` で足りなくなってから |
| serde_json に代わる小さい読み取り（miniserde など）にする | 大きいが見積もれない | api・web 全体 | 契約の型の derive を全部変える。最後の手 |

調べて、減りが小さかった形（2026-12-27、手元で数えた生のコード。全部で 634 万バイト）: `Signal::derive` 22,413、`Callback::new` 12,253、`on:keydown` 12,122、`on:pointer…` の合計 約 17,000、`on:toggle` 5,892。箱に入れても、どれも全部の 0.4% に届かないので、そのままにしています。

`deck_pick`（要素を選ぶ）はほとんど分けた分に入っていて、最初の分は 3KB ほどです。
