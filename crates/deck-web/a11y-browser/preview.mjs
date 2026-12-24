// 「アプリを見る」で要素を選び、ソースを見て、入力欄に入れるまでを、headless Chrome で通す（#102）。
//
// 使い方: node preview.mjs <deck-web の出力先> <API のオリジン>
// API は keyboard.mjs と同じ見本のサーバー（--sample）。見本には Deck の起動したセッションも dev server も
// ないので、セッションの持ち主と `/v2/track-preview` の応答だけをこの台本が返す。アプリは別のオリジンの
// 見本のページで、入口と同じ所に本物の inspect.js を入れる。
//
// 見ること：選ぶ・ソースを開く・候補を替える・入力欄に入れる、頼んでいない知らせやよそのオリジンの知らせを
// 受けない、壊れた文字、速い押し直し、選んでいる途中の読み込み直し、Escape、スクリプトのないページの断り。
// bot が残した写真（#1225）は、この欄と、Preview の列のカードで見る。

import assert from "node:assert/strict";
import fs from "node:fs";
import http from "node:http";
import { chromium } from "playwright-core";
import { serve } from "./run.mjs";

const SESSION = "5a3e1c20-0000-4000-8000-000000000012";
const SCRIPT = fs.readFileSync(new URL("../../deck-service/src/preview_proxy/inspect.js", import.meta.url));
const LINES = Array.from({ length: 41 }, (_, n) => `const line${n + 10} = "<b>${n}</b>";`);

const appPage = (script) => `<!doctype html><html><head>${script ? '<script src="/inspect.js"></script>' : ""}<title>店</title></head>
<body><button id="buy" data-loc="src/Buy.tsx:30:2">買う</button><div data-loc="src/Layout.tsx:7"><p id="note" data-loc="src/index.ts:1">説明</p></div>
<script>window.clicks = 0; buy.onclick = () => { clicks += 1; };
window.tell = (message) => parent.postMessage(JSON.stringify(message), "*");</script></body></html>`;

const listen = (server) =>
  new Promise((done) => server.listen(0, "127.0.0.1", () => done(`http://127.0.0.1:${server.address().port}`)));
const json = (data) => ({ status: 200, contentType: "application/json", body: JSON.stringify(data) });

async function main() {
  const [webDir, api] = process.argv.slice(2);
  if (!webDir || !api) {
    console.error("使い方: node preview.mjs <deck-web の出力先> <API のオリジン>");
    process.exit(2);
  }
  const web = serve(webDir, api);
  const app = http.createServer((request, response) => {
    const { pathname } = new URL(request.url, "http://x");
    const script = pathname === "/inspect.js";
    response.writeHead(200, { "content-type": script ? "text/javascript" : "text/html; charset=utf-8" });
    response.end(script ? SCRIPT : appPage(pathname !== "/bare"));
  });
  const [base, origin] = [await listen(web), await listen(app)];
  const browser = await chromium.launch({ executablePath: process.env.CHROME_PATH || undefined, args: ["--no-sandbox"] });

  /// 作業 12 を Deck の作業のセッションが Preview まで進めた Deck。アプリの `path` を開かせる。`kept.photos` は残した
  /// 写真で、あとから替えられる。`kept.wait` は、次の一覧の返事だけを遅らせるミリ秒。
  async function deck(path, { mobile = false, photos = [] } = {}) {
    const kept = { photos, wait: 0, fail: false };
    const context = await browser.newContext({
      viewport: mobile ? { width: 390, height: 844 } : { width: 1280, height: 900 },
      isMobile: mobile,
      hasTouch: mobile,
      reducedMotion: "reduce",
    });
    const page = await context.newPage();
    page.setDefaultTimeout(30_000);
    const errors = [];
    const resolved = [];
    page.on("pageerror", (error) => errors.push(String(error)));
    const own = (session) => {
      session.ownership = { kind: "owned", data: { pid: 1 } };
      return session;
    };
    await page.route(/\/v2\/state(\?|$)/, async (route) => {
      const response = await route.fetch();
      const state = await response.json();
      state.sessions.filter(({ id }) => id === SESSION).forEach(own);
      const mine = ({ track }) => track.links.some(({ item }) => item.data.repo.name === "shop" && item.data.number === 12);
      state.tracks.filter(mine).forEach(({ track }) => { track.column = "preview"; });
      await route.fulfill({ response, json: state });
    });
    await page.route(/\/v2\/track-preview/, async (route) => {
      const request = route.request();
      const url = new URL(request.url());
      const track = url.searchParams.get("track") ?? request.postDataJSON()?.track;
      const what = url.pathname.slice("/v2/track-preview".length);
      if (what === "/open") return route.fulfill(json({ url: `${origin}${path}`, expires_secs: 60 }));
      if (what === "/source/resolve") {
        const { files } = request.postDataJSON();
        resolved.push(files);
        const answer = (file) =>
          file.endsWith("index.ts")
            ? { paths: ["a/src/index.ts", "b/src/index.ts"], more: false }
            : { paths: [`web/${file}`], more: false };
        return route.fulfill(json({ track, sessions: [SESSION], files: files.map(answer) }));
      }
      if (what === "/source") {
        const line = Number(url.searchParams.get("line"));
        return route.fulfill(
          json({ sessions: [SESSION], path: url.searchParams.get("path"), line, start: 10, lines: LINES, total: 90 }),
        );
      }
      return route.fulfill(json({ track, state: "running", approval: "approved", viewable: true }));
    });
    const asked = [];
    await page.route(/\/v2\/track-photo/, async (route) => {
      const { pathname, searchParams } = new URL(route.request().url());
      asked.push(pathname);
      const { photos, wait, fail } = kept;
      const photo = photos.find(({ id }) => id === searchParams.get("id"));
      if (photo) return route.fulfill({ status: 200, contentType: "image/png", body: photo.png });
      kept.wait = 0;
      await new Promise((done) => setTimeout(done, wait));
      if (fail) return route.abort();
      const listed = photos.map(({ png, ...rest }) => rest);
      return route.fulfill(json({ track: searchParams.get("track"), enabled: true, photos: listed }));
    });
    return { page, errors, resolved, asked, kept };
  }

  /// セッションの「アプリを見る」で、`path` のアプリを枠の中に開く。
  async function open(path = "/", options = {}) {
    const { page, errors, resolved, kept } = await deck(path, options);
    await page.goto(`${base}/web/#/sessions/${SESSION}/app`);
    await page.getByRole("button", { name: "ここで開く" }).click();
    await page.getByRole("button", { name: "要素を選ぶ" }).waitFor();
    const frame = await until(() => page.frames().find((one) => one.url().startsWith(origin)));
    await frame.waitForLoadState("load");
    return { page, frame, errors, resolved, kept };
  }

  async function until(check, what = "待っていたこと") {
    for (let n = 0; n < 100; n += 1) {
      const found = await check();
      if (found) return found;
      await new Promise((done) => setTimeout(done, 100));
    }
    throw new Error(`${what}が起きない`);
  }

  const start = async ({ page }) => {
    await page.getByRole("button", { name: "要素を選ぶ" }).click();
    await page.getByRole("button", { name: "選ぶのをやめる" }).waitFor();
    await page.waitForTimeout(300);
  };
  const card = ({ page }) => page.getByRole("region", { name: "選んだ要素" });

  /// 選ぶ・ソースを見る・入力欄に入れる。
  async function pickAndQuote({ mobile }) {
    const at = await open("/", { mobile });
    const { page, frame, resolved } = at;
    await start(at);
    const buy = frame.locator("#buy");
    await (mobile ? buy.tap() : buy.click());
    await card(at).getByRole("button", { name: "web/src/Buy.tsx:30", pressed: true }).waitFor();
    const source = card(at).getByLabel("web/src/Buy.tsx の一部");
    await source.waitFor();
    await page.waitForTimeout(300);
    assert.equal(await source.locator(".here code").textContent(), `${LINES[20]}\n`);
    // 結果も、指す行も、見える所にある。
    const seen = await source.locator(".here").evaluate((line) => {
      const [row, box] = [line, line.parentElement].map((el) => el.getBoundingClientRect());
      return row.top >= box.top && row.bottom <= box.bottom && row.top >= 0 && row.bottom <= innerHeight;
    });
    assert.ok(seen, "指す行が見えない");
    assert.deepEqual(resolved, [["src/Buy.tsx"]]);
    assert.equal(await frame.evaluate(() => clicks), 0);
    // 下に貼り付いた入力欄に隠れず、そのまま押せる。
    const insert = card(at).getByRole("button", { name: "入力欄に入れる" });
    const clear = await insert.evaluate((button) => {
      const { left, top, width, height } = button.getBoundingClientRect();
      return document.elementFromPoint(left + width / 2, top + height / 2) === button;
    });
    assert.ok(clear, "「入力欄に入れる」が隠れている");
    await insert.click();
    const text = await page.locator(".session-foot textarea").inputValue();
    assert.ok(text.includes("`web/src/Buy.tsx:30`") && text.includes("`買う`"), text);
    // 選んだ押しの続きは半秒だけアプリに渡さない。そのあとは、アプリはふつうに動く。
    await page.waitForTimeout(700);
    await (mobile ? buy.tap() : buy.click());
    await until(() => frame.evaluate(() => clicks === 1), "アプリが動くこと");
    assert.deepEqual(at.errors, []);
  }

  /// PC とスマホの幅で撮った写真。スマホのほうは、撮ったあとに直した。
  async function twoPhotos() {
    const shot = async (id, width, height, rest) => {
      const page = await browser.newPage({ viewport: { width, height } });
      await page.goto(origin);
      const png = await page.screenshot();
      await page.close();
      return { id, png, taken_at: "2026-12-24T09:00:00Z", ...rest };
    };
    return [
      await shot("2-pc", 1280, 800, { width: "pc", state: "current" }),
      await shot("1-phone", 390, 844, { width: "phone", state: "outdated" }),
    ];
  }

  /// `within` に2枚が並び、いつのものかが読める。
  async function seesPhotos(within) {
    const images = within.locator("[data-ui=screen-photos] img");
    await until(async () => (await images.count()) === 2, "写真が2枚並ぶこと");
    await images.first().scrollIntoViewIfNeeded();
    const loaded = () => images.evaluateAll((all) => all.every((image) => image.naturalWidth > 0));
    await until(loaded, "写真を読むこと");
    const [pc, phone] = await images.evaluateAll((all) => all.map((image) => image.getBoundingClientRect().toJSON()));
    assert.ok(phone.left >= pc.right && Math.abs(phone.top - pc.top) < 2, "2枚が並んでいない");
    assert.ok(Math.abs(phone.height - pc.height) < 8, `高さがそろっていない: ${pc.height} ${phone.height}`);
    await within.getByText(/^PC：.*、今の画面$/).waitFor();
    await within.getByText(/^スマホ：.*、この写真のあとに変更あり$/).waitFor();
  }

  async function photosOnTheBoard({ mobile }) {
    const { page, errors, asked } = await deck("/", { mobile, photos: await twoPhotos() });
    await page.goto(`${base}/web/#/projects/shop`);
    const all = page.locator("[data-ui=work-card]");
    await all.first().waitFor({ state: "attached" });
    if (mobile) await page.locator("[data-ui=column][data-ui-key=preview] > summary").tap();
    const one = all.filter({ has: page.locator(".issue", { hasText: /^#12$/ }) });
    await (mobile ? one.getByRole("button", { name: "操作・詳細" }).tap() : one.hover());
    const fold = one.locator("[data-ui=track-photos]");
    // 開くまでは、サービスに画面のファイルを読ませない。
    assert.deepEqual(asked, []);
    await fold.locator("summary").click();
    await seesPhotos(fold);
    // ほかの列のカードと、Deck の作業のないカードには出さない。
    assert.equal(await page.locator("[data-ui=track-photos]").count(), 1);
    assert.deepEqual(errors, []);
  }

  /// 撮り直した写真。前のものは、直す前の画面。
  const retaken = (photos) => photos.map((photo) => ({ ...photo, id: `new-${photo.id}`, taken_at: "2026-12-24T10:40:00Z" }));
  const shownIds = (within) =>
    within.locator("[data-ui=screen-photos] img").evaluateAll((all) => all.map((image) => new URL(image.src).searchParams.get("id")));
  const seesNew = (within) => until(async () => (await shownIds(within)).join() === "new-2-pc,new-1-phone", "新しい写真に替わること");

  const checks = {
    async "見えているあいだに撮り直した写真に替わる"() {
      const { page, kept, errors } = await deck("/", { photos: await twoPhotos() });
      await page.clock.install();
      await page.goto(`${base}/web/#/sessions/${SESSION}/app`);
      const within = page.locator(".app-preview");
      await seesPhotos(within);
      // 隠していたタブに戻ったら、すぐ読み直す。
      kept.photos = retaken(kept.photos);
      await page.clock.fastForward(11_000);
      await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange", { bubbles: true })));
      await seesNew(within);
      // 読み直せなければ、前の写真を残して、そう言う。
      kept.fail = true;
      await page.clock.fastForward(61_000);
      await within.getByText("写真を取得できません").waitFor();
      await seesNew(within);
      assert.deepEqual(errors, []);
    },
    async "Preview に戻ってきたカードは、撮り直した写真を見せる"() {
      const { page, kept } = await deck("/", { photos: await twoPhotos() });
      await page.clock.install();
      await page.goto(`${base}/web/#/projects/shop`);
      const one = page.locator("[data-ui=work-card]").filter({ has: page.locator(".issue", { hasText: /^#12$/ }) });
      await one.hover();
      const fold = one.locator("[data-ui=track-photos]");
      await fold.locator("summary").click();
      await seesPhotos(fold);
      // 本物の API で動かし、出来事で届かせる。
      const track = await one.getAttribute("data-ui-key");
      const move = async (column) => {
        const answer = await fetch(`${api}/v2/tracks/${track}`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ column, idempotency_key: `${column}-${Date.now()}` }),
        });
        assert.equal(answer.status, 200);
        await page.locator(`[data-ui=column][data-ui-key=${column}]`).locator(".issue", { hasText: /^#12$/ }).waitFor({ state: "attached" });
      };
      await move("todo");
      kept.photos = retaken(kept.photos);
      await page.clock.fastForward(15_000);
      await move("preview");
      await one.hover();
      await seesNew(fold);
      await move("in_progress");
    },
    async "遅れて届いた古い返事は捨てる"() {
      const { page, kept } = await deck("/", { photos: await twoPhotos() });
      await page.goto(`${base}/web/#/projects/shop`);
      const one = page.locator("[data-ui=work-card]").filter({ has: page.locator(".issue", { hasText: /^#12$/ }) });
      await one.hover();
      const fold = one.locator("[data-ui=track-photos]");
      kept.wait = 1500;
      await fold.locator("summary").click();
      await page.waitForTimeout(300);
      kept.photos = retaken(kept.photos);
      await fold.locator("summary").click();
      await fold.locator("summary").click();
      await seesNew(fold);
      await page.waitForTimeout(1800);
      await seesNew(fold);
    },
    async "bot が残した写真を、アプリの欄で見る"() {
      const { page, errors } = await open("/", { photos: await twoPhotos() });
      await seesPhotos(page.locator(".app-preview"));
      assert.deepEqual(errors, []);
    },
    async "写真がなければ、ないと言う"() {
      const { page } = await open();
      await page.getByText("bot が撮った画面の写真は、まだありません").waitFor();
    },
    "bot が残した写真を、Preview のカードで見る": () => photosOnTheBoard({ mobile: false }),
    "同じ写真を、狭い画面のカードで": () => photosOnTheBoard({ mobile: true }),
    "選んだ要素のソースを見て、入力欄に入れる": () => pickAndQuote({ mobile: false }),
    "同じことを、狭い画面と指で": () => pickAndQuote({ mobile: true }),
    async "1つに決まらないファイルは、勝手に開かず選ばせる"() {
      const at = await open();
      await start(at);
      await at.frame.locator("#note").click();
      const second = card(at).getByRole("button", { name: "b/src/index.ts:1" });
      await second.waitFor();
      await at.page.waitForTimeout(500);
      assert.equal(await card(at).locator("pre").count(), 0);
      await second.click();
      await card(at).getByLabel("b/src/index.ts の一部").waitFor();
      assert.equal(await second.getAttribute("aria-pressed"), "true");
    },
    async "頼んでいない知らせと、枠の外からの知らせは受けない"() {
      const at = await open();
      const fake = {
        deck_inspect: "picked",
        page: { path: "/", title: "" },
        element: { tag: "b", text: "うそ", selector: "b" },
        sources: [],
      };
      await at.frame.evaluate((message) => tell(message), fake);
      await at.page.waitForTimeout(500);
      assert.equal(await card(at).count(), 0);
      await start(at);
      await at.page.evaluate((message) => window.postMessage(JSON.stringify(message), "*"), fake);
      await at.page.waitForTimeout(500);
      assert.equal(await card(at).count(), 0);
      // 選んでいる間の1回だけを受ける。
      await at.frame.evaluate((message) => { tell(message); tell({ ...message, element: { ...message.element, text: "2つ目" } }); }, fake);
      await card(at).getByText("うそ").waitFor();
      assert.equal(await card(at).getByText("2つ目").count(), 0);
    },
    async "枠がよそのオリジンへ移ったら、そこからの知らせは受けない"() {
      const at = await open();
      await start(at);
      await at.frame.evaluate((to) => location.replace(to), `${origin.replace("127.0.0.1", "localhost")}/bare`);
      await until(() => at.frame.url().includes("localhost"), "移ること");
      await at.frame.waitForFunction(() => document.readyState === "complete" && window.tell);
      await at.frame.evaluate(() =>
        tell({ deck_inspect: "picked", page: { path: "/", title: "" }, element: { tag: "b", text: "うそ", selector: "b" }, sources: [] }),
      );
      await at.page.getByText("このページでは要素を選べません").waitFor();
      assert.equal(await card(at).count(), 0);
    },
    async "選んでいる途中で読み込み直しても、続けて選べる。Escape でやめる"() {
      const at = await open();
      await start(at);
      await at.frame.evaluate(() => { window.old = true; location.reload(); });
      await at.frame.waitForFunction(() => !window.old && document.readyState === "complete" && window.clicks === 0);
      await at.page.waitForTimeout(500);
      await at.frame.locator("#buy").click();
      await card(at).waitFor();
      await start(at);
      await at.page.keyboard.press("Escape");
      await at.page.getByRole("button", { name: "要素を選ぶ" }).waitFor();
      await at.page.waitForTimeout(700);
      await at.frame.locator("#buy").click();
      assert.equal(await at.frame.evaluate(() => clicks), 1);
    },
    async "絵文字の半分のような、壊れた文字のある要素も選べる"() {
      const at = await open();
      await at.frame.evaluate(() => { buy.textContent = "\ud83d"; });
      await start(at);
      await at.frame.locator("#buy").click();
      await card(at).getByText("\ufffd").waitFor();
    },
    async "速く押し直しても、枠だけが選ぶ状態に残らない"() {
      const at = await open();
      await at.page.evaluate(() => {
        const button = document.querySelector(".app-pick-start button");
        for (let n = 0; n < 3; n += 1) button.click();
      });
      await at.page.waitForTimeout(500);
      const on = await at.page.getByRole("button", { name: "選ぶのをやめる" }).count();
      await at.frame.locator("#buy").click();
      await at.page.waitForTimeout(700);
      // 選べるか、アプリに届くかのどちらか。どちらでもない（飲み込まれる）ことがない。
      assert.equal(await card(at).count(), on);
      assert.equal(await at.frame.evaluate(() => clicks), 1 - on);
    },
    async "スクリプトの入らないページでは、選べないと言う"() {
      const at = await open("/bare");
      await start(at);
      await at.page.getByText("このページでは要素を選べません").waitFor();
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
  for (const server of [web, app]) {
    server.closeAllConnections();
    server.close();
  }
  process.exit(failed ? 1 : 0);
}

main().catch((error) => {
  console.error(error);
  process.exit(1);
});
