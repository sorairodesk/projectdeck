// 作っているアプリの要素のソースの読み方（crates/deck-service/src/preview_proxy/inspect.js、#102）の試験。
// ブラウザも npm のパッケージも要らない。
//
// 使い方: node --test crates/deck-service/tests/inspect/sources.test.mjs

import assert from "node:assert/strict";
import fs from "node:fs";
import test from "node:test";
import vm from "node:vm";

const file = new URL("../../src/preview_proxy/inspect.js", import.meta.url);
// window のない所では、読み方の関数を返す。
const inspect = vm.runInNewContext(fs.readFileSync(file, "utf8"), { URL });
const plain = (value) => JSON.parse(JSON.stringify(value));

const ORIGIN = "http://deck:28767";

function element({ attributes = {}, parent = null, ...rest } = {}) {
  return {
    parentElement: parent,
    getAttribute: (name) => attributes[name] ?? null,
    getRootNode: () => ({}),
    ...rest,
  };
}
const sources = (at) => plain(inspect.sourcesOf(at, ORIGIN));

test("属性は「パス:行」に、列とタグ名が続くことがある", () => {
  for (const [value, want] of [
    ["src/App.tsx:12", { file: "src/App.tsx", line: 12 }],
    ["/src/App.tsx:12:5", { file: "/src/App.tsx", line: 12 }],
    ["src/a b/日本.vue:3:1:div", { file: "src/a b/日本.vue", line: 3 }],
    ["ja:12", null],
    ["src/App.tsx", null],
    ["12:30", null],
  ]) {
    assert.deepEqual(plain(inspect.readAttribute(value)), want, value);
  }
});

test("スタックの行は、Chrome と Safari の両方の形を読む", () => {
  for (const [row, want] of [
    ["    at Button (http://deck:28767/src/Button.tsx?t=1:12:34)", "http://deck:28767/src/Button.tsx?t=1"],
    ["    at http://deck:28767/src/Button.tsx:12:34", "http://deck:28767/src/Button.tsx"],
    ["Button@http://deck:28767/src/Button.tsx:12:34", "http://deck:28767/src/Button.tsx"],
    ["@http://deck:28767/src/Button.tsx:12:34", "http://deck:28767/src/Button.tsx"],
    ["    at Page (webpack-internal:///(app)/./src/app/page.tsx:3:4)", "webpack-internal:///(app)/./src/app/page.tsx"],
    ["    at Page (about://React/Server/webpack-internal:///(rsc)/./a.tsx?12:3:4)", "webpack-internal:///(rsc)/./a.tsx?12"],
    ["Error: react-stack-top-frame", null],
    ["    at <anonymous>", null],
  ]) {
    assert.equal(inspect.frameUrl(row), want, row);
  }
});

test("アプリの書いたファイルだけを、パスにする", () => {
  for (const [url, want] of [
    [`${ORIGIN}/src/App.tsx?t=1`, "/src/App.tsx"],
    [`${ORIGIN}/src/%E6%97%A5%E6%9C%AC%20a.tsx`, "/src/日本 a.tsx"],
    [`${ORIGIN}/@fs/home/me/w/packages/ui/a.tsx`, "/home/me/w/packages/ui/a.tsx"],
    ["webpack-internal:///(app)/./src/app/(shop)/page.tsx", "src/app/(shop)/page.tsx"],
    ["webpack-internal:///./src/a.js", "src/a.js"],
    ["webpack-internal:///(rsc)/./src/app/page.tsx?12", "src/app/page.tsx"],
    ["file:///w/src/a.ts", "/w/src/a.ts"],
    ["file:///w/app/.next/dev/server/chunks/ssr/%5Broot%5D_0ab._.js?12", null],
    ["https://cdn.example/src/App.tsx", null],
    [`${ORIGIN}/node_modules/.vite/deps/react.js`, null],
    [`${ORIGIN}/@fs/w/node_modules/x/a.js`, null],
    [`${ORIGIN}/@vite/client`, null],
    [`${ORIGIN}/@react-refresh`, null],
    [`${ORIGIN}/_next/static/chunks/main.js`, null],
    [`${ORIGIN}/.deck-preview/inspect-0.js`, null],
    [`${ORIGIN}/`, null],
    [`${ORIGIN}/%E0%A4%A.tsx`, null],
  ]) {
    assert.equal(inspect.fileOfUrl(url, ORIGIN), want, url);
  }
});

test("スタックは、React が部品を呼んだ所より下を見ない", () => {
  const handler = `    at onClick (${ORIGIN}/src/Handler.tsx:1:2)`;
  for (const bottom of ["react_stack_bottom_frame", "react-stack-bottom-frame"]) {
    const above = [
      "Error: react-stack-top-frame",
      `    at exports.jsxDEV (${ORIGIN}/node_modules/.vite/deps/react.js:1:2)`,
      `    at Button (${ORIGIN}/src/Button.tsx:12:34)`,
      `    at Object.${bottom} (${ORIGIN}/node_modules/.vite/deps/react-dom.js:1:2)`,
      handler,
    ];
    assert.equal(inspect.fileOfStack(above.join("\n"), ORIGIN), "/src/Button.tsx");
    // Safari は、部品の行を消すことがある。別のファイルを元と言わない。
    above.splice(2, 1);
    assert.equal(inspect.fileOfStack(above.join("\n"), ORIGIN), null);
  }
  assert.equal(inspect.fileOfStack(handler, ORIGIN), "/src/Handler.tsx");
});

test("属性は外側へたどり、同じファイルが続く間は一番内側だけ", () => {
  const at = (value, parent) => element({ attributes: { "data-tsd-source": value }, parent });
  const page = at("/src/Page.tsx:3:1", null);
  const outer = at("/src/Card.tsx:5:1", element({ parent: page }));
  assert.deepEqual(sources(at("/src/Card.tsx:9:3", outer)), [
    { file: "/src/Card.tsx", line: 9 },
    { file: "/src/Page.tsx", line: 3 },
  ]);
});

test("React 18 と 19 は、作った所と使った所を内側から外側へ", () => {
  function App() {}
  function Card() {}
  const source = (fileName, lineNumber) => ({ _debugSource: { fileName, lineNumber } });
  const app = { type: App, ...source("/w/src/main.tsx", 4) };
  const card = { type: Card, _debugOwner: app, ...source("/w/src/App.tsx", 10) };
  const button = { type: "button", _debugOwner: card, ...source("/w/src/Card.tsx", 7) };
  assert.deepEqual(sources(element({ __reactFiber$x1: button })), [
    { file: "/w/src/Card.tsx", line: 7, name: "Card" },
    { file: "/w/src/App.tsx", line: 10, name: "App" },
    { file: "/w/src/main.tsx", line: 4 },
  ]);

  const made = (path) => ({ _debugStack: { stack: path && `Card@${ORIGIN}${path}:1:2` } });
  const server = { name: "Page", owner: null, debugStack: { stack: "" } };
  const card19 = { type: { displayName: "Card" }, _debugOwner: server, ...made("/src/Page.tsx") };
  const button19 = { type: "button", _debugOwner: card19, ...made("") };
  // 文字だけの子のように、fiber のない要素は外側のものを使う。
  assert.deepEqual(sources(element({ parent: element({ __reactFiber$x1: button19 }) })), [
    { name: "Card" },
    { file: "/src/Page.tsx", name: "Page" },
  ]);
});

test("Vue と Svelte", () => {
  const root = { type: { __file: "/w/src/App.vue", __name: "App" }, parent: null };
  const library = { type: { __file: "/w/node_modules/ui/Box.vue" }, parent: root };
  const mine = { type: { __file: "/w/src/Card.vue", name: "Card" }, parent: library };
  assert.deepEqual(sources(element({ __vueParentComponent: mine })), [
    { file: "/w/src/Card.vue", name: "Card" },
    { file: "/w/src/App.vue", name: "App" },
  ]);

  const loc = { file: "src/A.svelte", line: 3, column: 1 };
  assert.deepEqual(sources(element({ __svelte_meta: { loc } })), [{ file: "src/A.svelte", line: 3 }]);
  // 前の版は行の数え方が違うので、ファイルだけ。
  assert.deepEqual(sources(element({ __svelte_meta: { loc: { ...loc, char: 9 } } })), [{ file: "src/A.svelte" }]);
});

test("読めないものや、巡るものがあっても、止まらず壊れない", () => {
  assert.deepEqual(sources(element()), []);
  const trap = element();
  Object.defineProperty(trap, "__vueParentComponent", {
    get() {
      throw new Error("x");
    },
  });
  assert.deepEqual(sources(trap), []);
  const loop = { type: function Loop() {} };
  loop._debugOwner = loop;
  assert.deepEqual(sources(element({ __reactFiber$a: loop })), [{ name: "Loop" }]);
  const long = element({ attributes: { "data-loc": `${"a/".repeat(300)}b.tsx:1` } });
  assert.deepEqual(sources(long), []);
  const many = { type: { __file: "/a.vue" }, parent: null };
  let at = many;
  for (let n = 0; n < 20; n += 1) at = { type: { __file: `/${n}.vue` }, parent: at };
  assert.equal(sources(element({ __vueParentComponent: at })).length, 8);
});
