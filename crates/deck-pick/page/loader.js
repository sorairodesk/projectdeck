// UI pick を、deck-web の外の別のオリジンの画面に付ける。
//
// 画面の側は1行だけ足す。Deck のアドレスはこのファイルの URL から決める。
//   <script type="module" src="http://<Deck>/web/pick/loader.js"></script>
// 明るい配色の画面では `loader.js?theme=light` にする。
//
// 使えるのは、企画の設定の mod「UI pick」の画面の指定に、その画面のオリジンを書いたときだけ。
// サービスはそのオリジンにだけ CORS を開ける。`__VERSION__` は build.sh が中身のハッシュに替える。
const here = new URL(import.meta.url);
const file = (name) => new URL(`./${name}?v=__VERSION__`, here).href;
const { default: init, start_pick } = await import(file("deck_pick.js"));
await init({ module_or_path: file("deck_pick_bg.wasm") });
start_pick(here.origin, file("pick.css"), here.searchParams.get("theme"));
