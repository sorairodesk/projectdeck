// 作っているアプリの要素を選ぶスクリプト（crates/deck-service/src/preview_proxy/inspect.js、#102）を、headless
// Chrome で確かめる。Deck と別のオリジンの枠に見本のページを出し、入口と同じ所にスクリプトを入れる。
//
// 使い方: CHROME_PATH=/usr/bin/google-chrome node crates/deck-service/tests/inspect/browser.mjs
//   先に crates/deck-web/a11y-browser で npm ci（playwright-core は、そこに入れたものを使う）。
//
// 見ること：選ぶ前はアプリがふつうに動く、選んでいる間はアプリに何も届かない（モーダルの中、外を押すと閉じる
// メニュー、続けて2度目も）、ただの文も選べる、指でも選べて画面も送れる、送る中身、足した要素が残らない、
// 厳しい CSP でも枠が描ける、2度入れても1つだけ動く。1つでも違えば失敗する。

import assert from "node:assert/strict";
import fs from "node:fs";
import http from "node:http";
import { createRequire } from "node:module";

const { chromium } = createRequire(new URL("../../../deck-web/a11y-browser/package.json", import.meta.url))("playwright-core");

const script = fs.readFileSync(new URL("../../src/preview_proxy/inspect.js", import.meta.url));

/// 見本のアプリ。`log` に、アプリに届いたことを残す。
const APP = (nonce) => `<!doctype html><html><head><script src="/inspect.js" nonce="${nonce}"></script>
<script src="/inspect.js" nonce="${nonce}"></script>
<title>見本</title><meta name="viewport" content="width=device-width">
<script nonce="${nonce}">
  window.log = [];
  window.scripts = document.querySelectorAll('script[src="/inspect.js"]').length;
  for (const name of ["pointerdown", "mousedown", "touchstart", "pointerup", "click", "submit"])
    window.addEventListener(name, (event) => log.push(name), true);
</script></head><body>
<p id="plain" data-loc="src/Plain.tsx:12">ただの  文</p>
<form id="form"><label>名前<input id="field" value="ひみつ"></label><textarea>ひみつ2</textarea>
<button id="save" data-loc="src/Save.tsx:3">保存</button></form>
<button id="off" disabled>使えない</button>
<form id="edit"><input type="hidden" name="id" value="1"><p><span>編集</span></p></form>
<iframe id="inner" src="/inner" style="width: 200px; height: 60px; border: 0"></iframe>
<div id="menu" hidden><a id="item">項目</a></div>
<dialog id="modal"><button id="delete">削除</button></dialog>
<p><span>別</span></p><div style="height: 3000px"></div>
<script nonce="${nonce}">
  document.addEventListener("pointerdown", (event) => { if (!menu.contains(event.target)) menu.hidden = true; });
  document.getElementById("delete").addEventListener("click", () => log.push("deleted"));
  document.getElementById("form").addEventListener("submit", (event) => event.preventDefault());
</script></body></html>`;

/// 見本のアプリの中の枠。
const INNER = `<!doctype html><body style="margin: 0"><button id="deep" style="width: 200px; height: 60px">中</button>
<script>window.log = []; addEventListener("pointerdown", () => log.push("pointerdown"), true);
addEventListener("click", () => log.push("click"), true);</script>`;

/// Deck の側。枠から来たものを `got` に残す。
const DECK = (app) => `<!doctype html><title>Deck</title><meta name="viewport" content="width=device-width">
<iframe id="app" src="${app}" style="width: 390px; height: 600px; border: 0"
  sandbox="allow-scripts allow-same-origin allow-forms allow-modals"></iframe>
<script>
  window.got = [];
  addEventListener("message", (event) => {
    if (event.source === app.contentWindow && event.origin === "${new URL(app).origin}") got.push(JSON.parse(event.data));
  });
  window.say = (word) => app.contentWindow.postMessage(JSON.stringify({ deck_inspect: word }), "${new URL(app).origin}");
</script>`;

function serve(answer) {
  return new Promise((done) => {
    const server = http.createServer((request, response) => {
      const [type, body, headers = {}] = answer(new URL(request.url, "http://x"));
      response.writeHead(200, { "content-type": type, ...headers }).end(body);
    });
    server.listen(0, "127.0.0.1", () => done([server, `http://127.0.0.1:${server.address().port}`]));
  });
}

const HTML = "text/html; charset=utf-8";
const [appServer, app] = await serve((url) => {
  if (url.pathname === "/inspect.js") return ["text/javascript", script];
  if (url.pathname === "/inner") return [HTML, INNER];
  const strict = { "content-security-policy": "default-src 'none'; script-src 'nonce-n1'; require-trusted-types-for 'script'" };
  return [HTML, APP("n1"), url.pathname === "/strict" ? strict : {}];
});
const [deckServer, deck] = await serve((url) => [HTML, DECK(`${app}${url.pathname}?token=1#x`)]);
const browser = await chromium.launch({ executablePath: process.env.CHROME_PATH, args: ["--no-sandbox"] });

const picked = (page) => page.evaluate(() => got.filter((message) => message.deck_inspect === "picked"));

async function open(path, options = {}) {
  const context = await browser.newContext({ viewport: { width: 800, height: 700 }, ...options });
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (error) => errors.push(String(error)));
  await page.goto(`${deck}${path}`);
  await page.waitForFunction(() => got.some((message) => message.deck_inspect === "ready"));
  const frame = page.frames().find((one) => one.url().startsWith(app));
  await frame.waitForLoadState("load");
  return { page, frame, errors, log: () => frame.evaluate(() => log.splice(0)) };
}

/// 選ぶ状態にして `act` を行い、選ばれたものを返す。
async function pick({ page }, act) {
  const before = (await picked(page)).length;
  await page.evaluate(() => {
    got = got.filter((message) => message.deck_inspect !== "picking");
    say("start");
  });
  await page.waitForFunction(() => got.some((message) => message.deck_inspect === "picking" && message.on));
  await act();
  await page.waitForFunction(
    (count) => got.filter((message) => message.deck_inspect === "picked").length > count,
    before,
  );
  // 続けて届く click などが、アプリに渡らないことも見る。
  await page.waitForTimeout(700);
  return (await picked(page)).at(-1);
}

/// 枠の中の要素の真ん中を、本当のマウスで押す。
async function press({ page, frame }, selector) {
  const box = await frame.locator(selector).boundingBox();
  await page.mouse.click(box.x + box.width / 2, box.y + box.height / 2);
}

const checks = {
  async "選ぶ前は、アプリがふつうに動く。足した要素は残らず、2度入れても ready は1つ"() {
    const at = await open("/");
    assert.equal(await at.frame.evaluate(() => scripts), 0);
    assert.equal(await at.page.evaluate(() => got.length), 1);
    await press(at, "#save");
    assert.deepEqual(await at.log(), ["pointerdown", "mousedown", "pointerup", "click", "submit"]);
  },
  async "選んだ要素を知らせ、アプリには何も届かない。2度目も、そのあとのふつうの操作も"() {
    const at = await open("/");
    const plain = await pick(at, () => press(at, "#plain"));
    assert.deepEqual(plain, {
      deck_inspect: "picked",
      page: { path: "/", title: "見本" },
      element: { tag: "p", text: "ただの 文", selector: "#plain" },
      sources: [{ file: "src/Plain.tsx", line: 12 }],
    });
    const save = await pick(at, () => press(at, "#save"));
    assert.deepEqual(save.sources, [{ file: "src/Save.tsx", line: 3 }]);
    assert.deepEqual(await at.log(), []);
    // 枠は、しばらくすると消える。
    await at.page.waitForTimeout(1500);
    assert.equal(await at.frame.evaluate(() => document.documentElement.lastElementChild.localName), "body");
    await press(at, "#save");
    assert.deepEqual(await at.log(), ["pointerdown", "mousedown", "pointerup", "click", "submit"]);
  },
  async "入力欄に書いたものは送らない"() {
    const at = await open("/");
    const field = await pick(at, () => press(at, "#field"));
    assert.equal(field.element.text, "");
    const form = await pick(at, async () => {
      const box = await at.frame.locator("#form").boundingBox();
      await at.page.mouse.click(box.x + box.width - 2, box.y + 2);
    });
    assert.equal(form.element.tag, "form");
    assert.equal(form.element.text, "名前 保存");
  },
  async "使えないボタン、開いたメニューの項目、モーダルの中も選べて、処理は動かない"() {
    const at = await open("/");
    assert.equal((await pick(at, () => press(at, "#off"))).element.selector, "#off");
    await at.frame.evaluate(() => { menu.hidden = false; });
    assert.equal((await pick(at, () => press(at, "#item"))).element.selector, "#item");
    assert.equal(await at.frame.evaluate(() => menu.hidden), false);
    await at.frame.evaluate(() => modal.showModal());
    assert.equal((await pick(at, () => press(at, "#delete"))).element.selector, "#delete");
    assert.deepEqual(await at.log(), []);
  },
  async "アプリの中の枠は、枠そのものが選ばれ、中には届かない。終わればふつうに押せる"() {
    const at = await open("/");
    const inner = at.page.frames().find((one) => one.url().endsWith("/inner"));
    const log = () => inner.evaluate(() => log.splice(0));
    assert.equal((await pick(at, () => press(at, "#inner"))).element.selector, "#inner");
    assert.deepEqual(await log(), []);
    await press(at, "#inner");
    assert.deepEqual(await log(), ["pointerdown", "click"]);
    assert.equal(await at.frame.evaluate(() => document.adoptedStyleSheets.length), 0);
  },
  async "名前が id の欄のあるフォームの中でも、セレクタが要素を指す"() {
    const at = await open("/");
    const { selector } = (await pick(at, () => press(at, "#edit span"))).element;
    assert.equal(await at.frame.evaluate((found) => document.querySelector(found).textContent, selector), "編集");
    assert.ok(!selector.includes("object"), selector);
  },
  async "押している途中でやめても、その続きはアプリに届かない"() {
    const at = await open("/");
    await at.page.evaluate(() => say("start"));
    await at.page.waitForFunction(() => got.at(-1).on);
    const box = await at.frame.locator("#save").boundingBox();
    await at.page.mouse.move(box.x + 5, box.y + 5);
    await at.page.mouse.down();
    await at.page.evaluate(() => say("stop"));
    await at.page.waitForFunction(() => got.at(-1).on === false);
    await at.page.mouse.up();
    await at.page.waitForTimeout(700);
    assert.deepEqual(await at.log(), []);
  },
  async "stop と Escape でやめる。結果のすぐあとの stop は、続きの click を通さない"() {
    const at = await open("/");
    await at.page.evaluate(() => say("start"));
    await at.page.evaluate(() => say("stop"));
    await at.page.waitForFunction(() => got.at(-1).deck_inspect === "picking" && !got.at(-1).on);
    await press(at, "#save");
    assert.equal((await at.log()).at(-1), "submit");
    await at.page.evaluate(() => say("start"));
    await at.page.waitForFunction(() => got.at(-1).on);
    await at.frame.locator("#field").focus();
    await at.page.keyboard.press("Escape");
    await at.page.waitForFunction(() => got.at(-1).deck_inspect === "picking" && !got.at(-1).on);
    await at.page.evaluate(() => {
      addEventListener("message", (event) => JSON.parse(event.data).deck_inspect === "picked" && say("stop"));
    });
    await pick(at, () => press(at, "#save"));
    assert.deepEqual(await at.log(), []);
  },
  async "指で選べて、選んでいる間も画面を送れる"() {
    const at = await open("/", { hasTouch: true, isMobile: true, viewport: { width: 400, height: 700 } });
    const tap = async (selector) => {
      const box = await at.frame.locator(selector).boundingBox();
      await at.page.touchscreen.tap(box.x + box.width / 2, box.y + box.height / 2);
    };
    assert.equal((await pick(at, () => tap("#plain"))).element.selector, "#plain");
    assert.deepEqual(await at.log(), []);

    const client = await at.page.context().newCDPSession(at.page);
    const swipe = async () => {
      const before = await at.frame.evaluate(() => scrollY);
      const touch = (type, y) =>
        client.send("Input.dispatchTouchEvent", { type, touchPoints: y === null ? [] : [{ x: 200, y }] });
      await touch("touchStart", 500);
      for (let y = 480; y >= 200; y -= 20) {
        await touch("touchMove", y);
        await at.page.waitForTimeout(16);
      }
      await touch("touchEnd", null);
      await at.page.waitForTimeout(500);
      return (await at.frame.evaluate(() => scrollY)) - before;
    };
    assert.ok((await swipe()) > 100, "選んでいなくても画面が動かない（試験の側の誤り）");
    await at.page.evaluate(() => say("start"));
    await at.page.waitForFunction(() => got.at(-1).on);
    const count = (await picked(at.page)).length;
    assert.ok((await swipe()) > 100, "選んでいる間は画面が動かない");
    assert.equal((await picked(at.page)).length, count, "送っただけで選ばれた");
  },
  async "厳しい CSP のページでも選べて、枠が描ける"() {
    const at = await open("/strict");
    await pick(at, () => press(at, "#plain"));
    const box = await at.frame.evaluate(() => {
      const last = document.documentElement.lastElementChild;
      return [last.localName, getComputedStyle(last).position, last.getBoundingClientRect().width > 100];
    });
    assert.deepEqual(box, ["div", "fixed", true]);
    assert.deepEqual(at.errors, []);
  },
};

let failed = 0;
for (const [name, check] of Object.entries(checks)) {
  try {
    await check();
    console.log(`ok   ${name}`);
  } catch (error) {
    failed += 1;
    console.log(`NG   ${name}\n${error.stack}`);
  }
}
await browser.close();
appServer.close();
deckServer.close();
process.exit(failed ? 1 : 0);
