# deck-web の style

配信物の `style.css` は、このフォルダの `NNN-<区画>.css` を名前の順（`LC_ALL=C`）につないで作る（`crates/deck-web/build.sh`）。`index.html` は今までどおり `./style.css` を読む。

- 規則を足すときは、その画面の区画のファイルに書く。区画のファイルの名前は `-<区画>.css` で終わる（例：`130-chat-sessions.css`、`060-merge_queue.css`）。終わりが区画の名前でないファイル（`010-base.css`、`020-parts.css`、`240-responsive.css` など）は共通の部分。
- 新しい区画のファイルを足すときは、つなぐ順の決まる番号を空いている所から選ぶ（10 ずつ空けてある）。後ろのファイルほど優先されるので、上書きしたい規則より後ろの番号にする。
- 指で触る画面（`@media (pointer: coarse), (max-width: 759px)`）の押す場所は `--size-touch`（44px）を取る。ボタンの押せる範囲を見た目を変えずに広げる仕組みと、入力欄の文字（`--text-input`、16px）は `350-touch.css` にある。広げると隣に重なる部品は、その区画のファイルで見た目の高さを `--size-touch` にする。注記の文字は `--text-note` から使い、`--text-xs`（11px）はバッジ・件数・札などの短い印だけに使う。例外として、スマホ幅の下のタブの名前（`240-responsive.css` の `.tab-item`）は 11px のままにする（5文字までの短い名前で、記号の下の狭い所に6つ並べるため）。
- 1つの規則や `@media` は1つのファイルの中で閉じる。色と px の直書きや、定義のない `var()` は避ける（値は tokens.css の変数を使う）。
- 番号は、1つのファイルだったころの `style.css` の並びをそのまま分けたもので、同じ区画が離れた番号に分かれている所がある（`060-merge_queue.css` と `210-band-merge_queue.css` など）。寄せるときは、間のファイルと selector が重ならないことを確かめてからにする。

## 配色のトークン（#168）

色の正本は `crates/deck-web/tokens.css` の1か所だけ。区画のファイルには色を書かず、下の名前を使う。ダークが既定で、`<html data-theme="light">` のときにライトの値に入れ替わる（`:root[data-theme="light"]`）。Swift のクライアント（apps/apple）も同じ名前と値をそろえて使う。

### 高いコントラスト・文字の大きさ・コードのフォント（#265）

この端末の設定（その他 › この端末の設定）で選び、localStorage に残す（サービスには送らない）。index.html の先頭のスクリプトが、WASM を読む前に `<html>` に付ける。値は tokens.css だけに置き、区画のファイルは今までどおりトークンの名前を使う。

- 高いコントラスト：`data-theme="contrast"`（`:root[data-theme="contrast"]`）。ダークを元に、面を黒に、文字を白に寄せ、境界の線を濃くする。トークンの文字の組は WCAG 1.4.6（強化）の 7:1 以上（`tests/a11y.rs` が見る。ダークとライトは 4.5:1）。「端末に合わせる」では、端末が `prefers-contrast: more` なら高いコントラストにする。
- 文字の大きさ：`data-text-size="small"`・`"large"` で `--text-*` をまとめて1段変える。入力欄（`--text-input`）は iOS が拡大しない 16px 以上のまま。文字の大きさは `--text-*` 以外で決めない（px を直接書くと、この設定が効かない）。
- コードのフォント：`data-code-font="coding"`（JetBrains Mono・Fira Code・Cascadia Code）・`"japanese"`（BIZ UDゴシック・Osaka−等幅・Noto Sans Mono CJK JP）で `--font-mono` を変える。どれも端末に入っているものを使い、フォントを外から読みに行かない。無ければ次の候補、最後は端末の標準の等幅。

### 表示の密度（#238）

その他 › この端末の設定 の「表示の密度」で、詰める・標準・集中を選ぶ。テーマと同じくこの端末にだけ残し、`index.html` の先頭のスクリプトが `<html data-density>` を付ける（標準のときは付けない）。

- 変えるのは余白だけ。`tokens.css` の `--card-pad`（カードとプレートの内側）、`--row-pad`（一覧の行の上下）、`--list-scale`（一覧の間隔の倍率）を使う。押す場所の大きさと文字の大きさは変えない（Material の density の考え方と同じ。押す場所は詰めても小さくしない）。
- 一覧の補足の項目には `data-detail="more"` を付ける。詰めるときは畳み、選んで開いている行（`.on`）の中では出す。答える欄（`view/answer.rs`）には付けない。
- 集中のときは、Idea の長い本文を最初から全文で出す。

### 質感の決まり

- 無彩色のグラファイトの面が約9割。アクセント（青灰）は「今ここ」（選んでいるもの、判断が要るもの）だけに使い、約5%に抑える。オレンジには寄せない。
- 面の明るさの差でメリハリを付ける。外から内へ明るくする（レール < 左右の欄 < 中央 < カード）。境界は髪の毛ほどの線（`--line`）と明るさの差で分ける。
- ボタンは操作面（`--surface-control`）のベタ塗りで、主張させない。選んでいる印・主ボタン・送るボタンは、アクセントの面（`--accent-fill`）にアクセントの文字（`--accent-ink`）と枠（`--accent-line`）。`--accent` そのもので面をベタに塗らない（細い印、チェック、進みの棒、選んだものの枠だけ）。
- `--accent-fill` は透けるので、単独で背景にしない。止まっているときの面（`--surface-control`、触れると明るくなるものは `--surface-hover`）に `linear-gradient(var(--accent-fill), var(--accent-fill)), var(--surface-control)` の形で重ね、枠（`border-color: var(--accent-line)`、枠の無いものは `box-shadow: inset 0 0 0 var(--border-hair) var(--accent-line)`）を付ける。選んでいるものが、触れただけのものより弱く見えないようにする。主ボタンの枠は `--accent` にし、押せないとき（薄くしたとき）もふつうのボタンと見分けられるようにする。
- 自分の発言の吹き出しはアクセントで塗らない（操作面より少し明るい面）。
- 発光や派手なグラデーションは使わない（`--background-page` は `none`）。補助の文字まで WCAG AA（4.5:1）を目安にする。

### 値の表

| トークン | 使う所 | ダーク | ライト |
| --- | --- | --- | --- |
| `--surface-rail` | レール（左の欄 `.deck-nav`、スマホ幅の下のタブ） | `#101011` | `#e8e8ea` |
| `--surface-side` | 左右の欄（bot の欄、UI pick の欄、下から開く欄） | `#161617` | `#f1f1f2` |
| `--surface-center` | 中央（ページの下地） | `#1d1d1f` | `#fafafa` |
| `--surface-card` | カード、簡易の編集欄、書類のエディタの下地 | `#27272a` | `#ffffff` |
| `--surface-footer` | フッター（bot の欄の書く欄） | `#232325` | `#f3f3f4` |
| `--surface-control` | 操作面（ボタン、タブ、選んでいない札） | `#303034` | `#ebebed` |
| `--surface-hover` | 押せるものに乗ったとき、自分の発言の吹き出し | `#323236` | `#e1e1e4` |
| `--ink` | 主の文字 | `#f0f0f2` | `#17181a` |
| `--ink-muted` | 副の文字 | `#c3c4c8` | `#3f4045` |
| `--ink-subtle` | 補助の文字（注記、経過、見出しの小さい文字） | `#999aa0` | `#5d5e64` |
| `--line` | 境界（hairline） | `rgba(255, 255, 255, 0.09)` | `rgba(23, 24, 26, 0.10)` |
| `--line-strong` | 境界（subtle） | `rgba(255, 255, 255, 0.14)` | `rgba(23, 24, 26, 0.16)` |
| `--accent` | アクセント（細い印だけ） | `#7c9cbf` | `#6d90b5` |
| `--accent-ink` | アクセントの文字 | `#d4e4f4` | `#3c5d80` |
| `--accent-fill` | アクセントの面 | `rgba(124, 156, 191, 0.16)` | `rgba(109, 144, 181, 0.16)` |
| `--accent-line` | アクセントの枠、選んだ文字の下地 | `rgba(124, 156, 191, 0.42)` | `rgba(109, 144, 181, 0.42)` |
| `--link` | リンク | `#9fbcdb` | `#1c5fa8` |

前からの名前は、上の面に当ててある：`--surface-page` = `--surface-center`、`--surface-bar` = `--surface-rail`、`--surface-panel` = `--surface-card`、`--surface-sunken`（入力欄・バッジの下地。明るい札の上の文字）= ダークは `--surface-side`、ライトは `--surface-card`、`--on-accent` = `--accent-ink`。

状態の色（`--ok`・`--warn`・`--danger`・`--info`・`--violet`・`--idle`・`--teal`・`--orange` と、その `-fill`）は前からの値のまま（`--neutral-fill` だけ無彩色にした：ダーク `#212123`、ライト `#f4f4f5`）。どれもダーク・ライトとも、カード・中央・左右の欄の面の上で 4.5:1 以上ある（いちばん低いのはライトの `--ok` を `--ok-fill` の上に置いたときの 4.65:1）。

### 企画の色相（#172）

企画ごとに色相環の角度（`hue`、0〜359 度）を1つ持たせ、企画の一覧の色と並びに使う。アクセント（「今ここ」）とは別の、企画を見分けるためだけの色。

- 色相の決め方：API の `ProjectSummary.hue` があればそれを使う。無ければ（古いサービス）企画の ID から決める：ID の UTF-8 のバイト列の FNV-1a（32ビット、初めの値 `0x811c9dc5`、掛ける数 `0x01000193`）を 360 で割った余り。今のサービスはいつもこの値を返す（保存はせず、読むときに決める。`deck_api::derived_hue` と `project_hue`）。利用者や AI（#169）が選んだ色相を持たせるときは、サービスがその値を `hue` に入れるだけにし、クライアントの決め方は変えない。Swift の側も同じ決め方にする。
- 色を付ける所：企画のカードの左端の太い棒（5px、ピン留めは 6px）、アイコンの線画（画像の無い企画の1文字目）、アイコンの下地と種類のタグの淡い色。カードの枠は無彩色の細線（`--line`、ピン留めは `--line-strong`）。進みの横棒・件数・タブ・背景は無彩色のまま。種類ごとの色（`ProjectSummary.tone`）は企画のカードでは使わない。左の欄の企画は、アイコンだけを色相で描く。
- 色の作り方：角度は要素の `style` に `--hue: <度>` として置き、`.has-hue` が OKLCH で色を作る。明るさ L と彩度 C は tokens.css の `--hue-*` で配色ごとに決め、彩度は低く（C 0.06〜0.08）する。発光やグラデーションは使わない。

| トークン | 使う所 | ダーク | ライト |
| --- | --- | --- | --- |
| `--hue-bar-l` / `--hue-bar-c` | 左端の棒（`oklch(L C hue)`） | `0.68` / `0.07` | `0.65` / `0.075` |
| `--hue-ink-l` / `--hue-ink-c` | アイコンの線画の文字 | `0.82` / `0.06` | `0.46` / `0.075` |
| `--hue-tint-alpha` | 淡い色（棒の色をこの透けで重ねる。アイコンの下地、種類のタグ、非アクティブの棒） | `0.14` | `0.12` |
| `--size-hue-bar` / `--size-hue-bar-pinned` | 左端の棒の太さ | `5px` / `6px` | 同じ |

- コントラスト（色相を1度ずつ回したときのいちばん低い値。淡い下地は棒の色をカードの上に線形の光の量で重ねて測る）：アイコンの線画の文字 / 淡い下地（カードの上）はダーク 5.33、ライト 6.28。左端の棒 / カードはダーク 4.99、ライト 3.12（文字ではない印の目安 3:1）。
- sRGB の内に収める：ライトの線画の彩度を 0.08 にすると、色相 189〜211 度で sRGB の外に出る（ブラウザが丸めて色がずれる）。そのため 0.075 にしてある。ほかの色（棒、淡い下地、ダークの線画）はどの色相でも sRGB の内にある。
- OKLCH を読めないブラウザ（`@supports not (color: oklch(0 0 0))`）では色相を付けず、棒を `--line-strong`、線画を `--ink-muted`、淡い下地を `--surface-control` にする。
- 並び：企画の一覧（Deck の企画のカード、左の欄の企画）は色相環の順（色相の小さい順、同じなら名前、ID の順）に並べる。スマホの縦の並びで、上から下へ色相が滑らかに移る。Active と非アクティブは今までどおり分け、それぞれの中で並べる。
- ピン留め：ピン留めした企画は、色相の順とは別に最上部に置く（ピン留めした企画どうしも色相の順）。カードの右上の押しピンのボタンで付け外しし（指の画面では、カードの右上の角から内側に 44px 四方を取る。ボタンの名前は「{企画} をピン留め」で変えず、状態は `aria-pressed` で伝える。付け外しは読み上げの欄 `.visually-hidden` で知らせ、並びが変わっても同じ企画のボタンへ焦点を戻す）、ピン留めした企画には塗った押しピンの印が出る（左の欄にも小さく出る）。ピンはこの端末の localStorage（`deck-web.pinned-projects`、`{"v":1,"ids":[…]}`）にだけ残し、ほかのタブとは `storage` の出来事で合わせる（`src/pin.rs`、`src/view/pins.rs`）。

### コントラスト（WCAG の比）

| 文字 / 面 | ダーク | ライト |
| --- | --- | --- |
| 補助の文字 `--ink-subtle` / カード `--surface-card` | 5.31 | 6.46 |
| 補助の文字 / 中央 `--surface-center` | 6.00 | 6.19 |
| 補助の文字 / レール `--surface-rail` | 6.78 | 5.28 |
| 補助の文字 / 操作面 `--surface-control` | 4.68 | 5.43 |
| 補助の文字 / 乗ったとき `--surface-hover` | 4.55 | 4.95 |
| 副の文字 `--ink-muted` / カード | 8.55 | 10.34 |
| 主の文字 `--ink` / カード | 13.09 | 17.77 |
| アクセントの文字 / アクセントの面（カードの上） | 8.83 | 5.81 |
| アクセントの文字 / アクセントの面（レールの上） | 11.74 | 4.86 |
| リンク `--link` / カード | 7.58 | 6.46 |

`--surface-hover` は、補助の文字を 4.5:1 より下げない明るさにしてある（ダークでこれより明るくすると割る）。

### 機械の検査（#220）

`tests/a11y.rs` が `cargo test` の中で（CI でも）次を見る。ブラウザは使わず、ソースと CSS を読むだけ。

- 文字の色の差：上の表のトークンの組（文字のトークン × すべての面、アクセント、状態の色 × 面とその淡い下地）と、`style/*.css` で文字の色と背景を同じ規則に書いたものを、ダークとライトの両方で 4.5:1（WCAG 1.4.3）に照らす。`--tone` などの区画の変数は、それを置く規則ごとに入れて測る。
- 名前の付け忘れ：`src/**/*.rs` の `<button>`（中身の文字、`aria-label`、`aria-labelledby`、`title`）、`<input>`・`<textarea>`・`<select>`（`<label>` の中、`for` の付いた `<label>`、`aria-label` など）、`<img>` の `alt`。アイコンだけのボタンは名前がないと数える。
- キーボード：`<div>` や `<span>` に `on:click` を付けたら、`role`・`tabindex`・`on:keydown` を揃える（中身のない幕と、中に押せる部品がある囲みは除く。読み上げから外した `aria-hidden="true"` の近道も除く）。`tabindex` に正の数は使わない。
- 対話の窓：`role="dialog"` には名前（`aria-label`・`aria-labelledby`）を付け、同じファイルで Esc を受けて閉じる。
- 焦点の枠：`outline: none` などで消したら、`border`・`box-shadow`・`background` のどれかで代わりを出す。`tabindex="-1"` の囲み（プログラムで焦点を移す対話の窓など）は除く。
- 動き：`animation`・`transition` を付けた規則は、`@media (prefers-reduced-motion: reduce)` で止める（`animation: none`、`display: none` など）。滑らかなスクロールも同じ設定を見る。

色だけの合図（列の色の点、状態の色）は機械では見つけにくいので、目で確かめる項目にする。色の点を置いたら、同じ場所に列や状態の名前を文字で出す（例：検索の結果は「企画・列・場所」と出す。読む作業の一覧は、行の右に列の名前を出す）。

前からある欠けは `a11y-baseline.txt` に並べ、増えたら落とす。直した欠けが残っていても落とす（書き直しは `DECK_A11Y_UPDATE=1 cargo test -p deck-web --test a11y`）。いまの一覧は空。新しい欠けは一覧に足さずに直す。

ブラウザでの検査（`a11y-browser/run.mjs`）は、`build.sh --dev` で作った画面を見本のサーバー（`deck-service` の `dev_server`）につないで Chrome で開き、axe-core（WCAG 2.2 の A と AA）で主な画面を回す。画面はダークとライトの机の幅、ダークのスマホの幅（「その他」の欄を開いた状態も）で見る。CI では `.github/workflows/a11y-browser.yml` が develop に入ったあとに回す（必須のチェックではない）。前からある違反は `a11y-browser-baseline.txt` に「規則・見え方・道のり」で並べ、表にない違反が出たら落ちる。手元では次のように回す（Chrome の場所を `CHROME_PATH` に渡す）。

```sh
cargo build -p deck-service --example dev_server && target/debug/examples/dev_server &
crates/deck-web/build.sh --dev target/a11y-web
(cd crates/deck-web/a11y-browser && npm ci)
CHROME_PATH=/usr/bin/google-chrome node crates/deck-web/a11y-browser/run.mjs target/a11y-web http://127.0.0.1:18767
```

### 切り替え

- 既定はダーク。その他 › この端末の設定 › 配色 で「ダーク」「ライト」「端末に合わせる」（`prefers-color-scheme`）を選べる。選択はこの端末の localStorage（`deck-web.theme`）にだけ残る（`src/theme.rs`）。
- `<html data-theme>` は `index.html` の先頭のスクリプトが、WASM を読む前に付ける（一瞬ダークで出ないように）。URL の `?theme=light`（`dark`）は、この端末の設定より先に従う（deck-ui と同じ）。
- 書類のエディタ（Monaco）の配色は、`src/vault/editor.js` が上のトークンを読んで作り、配色を切り替えたら付け直す。
- 別のオリジンの画面に付ける UI pick（`crates/deck-pick`）は、同じ tokens.css を `:host` に替えて使う。配色は `loader.js?theme=light` で選ぶ。
