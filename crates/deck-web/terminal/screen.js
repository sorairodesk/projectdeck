// 端末の表示の部品（@wterm/dom）を、決めた口だけで使う。ほかの部品（xterm.js など）に替えるときは、
// このファイルと style/400-terminal.css と build.sh の置き方だけを替える。
//
// 部品に頼まないこと：
// - WebMCP（ページの中の AI に端末を渡す）は使わない。build.sh が中身を空の部品（off.js）に置き換える。
// - 画像と WebGL の描き方も使わないので、同じく空にする。
// - クリップボードへの書き込み（OSC 52）は受けない（onClipboardWrite を渡さない）。
import { WTerm } from "./wterm/dom/index.js";

const WASM = new URL("./wterm/wterm.wasm", import.meta.url).href;
/// 上へ送った分も含めて全部消し、初めの状態に戻す。
const RESET = "\x1bc\x1b[3J";

export async function openScreen(host, { onData, onResize }) {
  const term = new WTerm(host, { wasmUrl: WASM, onData, onResize });
  await term.init();
  return {
    write: (bytes) => term.write(bytes),
    reset: () => term.write(RESET),
    /// 今までに書いた分を描き終わるのを待つ。隠れている間は描かないので、時間でも進む。
    settled: () =>
      new Promise((done) => {
        const timer = setTimeout(done, 300);
        requestAnimationFrame(() =>
          requestAnimationFrame(() => {
            clearTimeout(timer);
            done();
          }),
        );
      }),
    size: () => ({ cols: term.cols, rows: term.rows }),
    focus: () => term.focus(),
    /// 押した鍵を、いま動いているプログラムの求める形にする（矢印は、全画面のプログラムで変わる）。
    keyText: (key) => term.input?.encodeKey({ ctrlKey: false, altKey: false, shiftKey: false, metaKey: false, ...key }) ?? null,
    /// 貼り付けとして送る形にする（`onData` で出てくる）。
    paste: (text) => term.input?.sendPaste(text),
    dispose: () => term.destroy(),
  };
}
