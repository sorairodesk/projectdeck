// 画面ごとに分けた WASM（#520）を読めないとき、「読み込み中…」のまま止まらず、わけと「もう一度」が出るか（#943）を、
// 本番と同じビルドで確かめる。
//
// 使い方: node part-missing.mjs <deck-web の出力先> <API のオリジン>
// 出力先は、画面ごとに分けたもの（lazy.mjs と同じ）。API は見本のサーバー（dev_server --sample）。
//
// 見ること：分けたファイルが 404 のときと、回線が切れて読めないときに、画面・メニュー・カードの「場所」・
// コマンドパレット・判断待ちの続き・bot の一時停止の欄・要素を選ぶ部品のどれも、わけと「もう一度」を
// 出すこと。ほかの部分が動き続けること。読めるようになってから押すと、ページを読み直さずに開くこと。焦点を失わない
// こと。切れている間に開いた画面が、つながり直すと押さなくても出ること。写真を part-missing/ に残す。

import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright-core";
import { serve } from "./run.mjs";
import { wire } from "./reconnect.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));
const axeSource = fs.readFileSync(createRequire(import.meta.url).resolve("axe-core/axe.min.js"), "utf8");
const TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];
const SHOTS = path.join(here, "part-missing");
const PROJECT = "shop";
const PARTS = /\/web\/(split|chunk)_[^/]*\.wasm/;
const LOOKS = [
  { name: "desktop-dark", theme: "dark" },
  { name: "desktop-light", theme: "light" },
  { name: "mobile-dark", theme: "dark", mobile: true },
  { name: "mobile-light", theme: "light", mobile: true },
];

async function main() {
  const [webDir, api] = process.argv.slice(2);
  if (!webDir || !api) {
    console.error("使い方: node part-missing.mjs <deck-web の出力先> <API のオリジン>");
    process.exit(2);
  }
  const parts = fs.readdirSync(webDir).filter((name) => /^(split|chunk)_.*\.wasm$/.test(name));
  assert.ok(parts.length > 0, "画面ごとに分けていないビルド");
  // 名前に版が入っていないと、開いたままの古い画面が、新しい版の部品を読んでしまう。
  assert.ok(parts.every((name) => /\.[0-9a-f]{16}\.wasm$/.test(name)), "部品の名前に版がない");
  fs.mkdirSync(SHOTS, { recursive: true });
  const web = serve(webDir, api, { gzip: true });
  await new Promise((done) => web.listen(0, "127.0.0.1", done));
  const line = await wire(web.address().port);
  const base = `http://127.0.0.1:${line.port}`;
  const browser = await chromium.launch({ executablePath: process.env.CHROME_PATH || undefined, args: ["--no-sandbox"] });

  /// 画面を開く。`block` は、分けたファイルの読み込みの失敗のさせ方（"404" か "cut"。`null` なら読める）。
  async function open(route, { block = null, theme = "dark", mobile = false } = {}) {
    const context = await browser.newContext({
      viewport: mobile ? { width: 390, height: 844 } : { width: 1280, height: 900 },
      isMobile: mobile,
      hasTouch: mobile,
      reducedMotion: "reduce",
      locale: "ja-JP",
      timezoneId: "Asia/Tokyo",
    });
    const page = await context.newPage();
    page.setDefaultTimeout(30_000);
    const now = { block, failed: 0 };
    const errors = [];
    page.on("pageerror", (error) => errors.push(String(error)));
    await page.route(PARTS, (at) => {
      if (!now.block) return at.continue();
      now.failed += 1;
      return now.block === "404" ? at.fulfill({ status: 404, body: "" }) : at.abort("connectionreset");
    });
    await page.goto(`${base}/web/?theme=${theme}${route}`);
    await page.locator("[data-ui]").first().waitFor({ state: "attached" });
    // ページを読み直すと消える印。
    await page.evaluate(() => (window.kept = true));
    return { page, context, errors, now };
  }

  const go = (at, hash) => at.page.evaluate((to) => (location.hash = to), hash);
  const missing = (at, within = "body") => at.page.locator(`${within} [data-ui="part-missing"]`);
  const again = (notice) => notice.getByRole("button", { name: "もう一度", exact: true });
  const shot = (at, name) => at.page.screenshot({ path: path.join(SHOTS, `${name}.png`) });

  /// わけとボタンが出ている。
  async function told(notice) {
    await notice.waitFor();
    assert.match(await notice.innerText(), /を読み込めません。回線が切れているか/);
    await again(notice).waitFor();
    await notice.getByRole("button", { name: "画面を読み直す" }).waitFor();
  }

  /// 読めないまま押すとまた出て、読めるようになってから押すと、ページを読み直さずに `opened` が出る。
  async function recovers(at, notice, opened) {
    const before = at.now.failed;
    await again(notice).focus();
    await at.page.keyboard.press("Enter");
    await until(() => at.now.failed > before, "読み直した");
    await told(notice);
    // 枠に入れて出す所は、枠が画面に付いてから焦点を移すので、少し待つ。
    await until(() => at.page.evaluate(() => document.activeElement !== document.body), "焦点が残った");
    at.now.block = null;
    await again(notice).click();
    await opened.first().waitFor({ state: "attached" });
    await notice.waitFor({ state: "detached" });
    assert.equal(await at.page.evaluate(() => window.kept), true, "ページを読み直した");
  }

  async function until(done, what) {
    const end = Date.now() + 30_000;
    while (!(await done())) {
      if (Date.now() > end) throw new Error(`${what}、にならなかった`);
      await new Promise((next) => setTimeout(next, 100));
    }
  }

  async function sound(at, what) {
    await at.page.evaluate(axeSource);
    const violations = await at.page.evaluate(
      async (tags) =>
        (await window.axe.run(document.querySelector('[data-ui="part-missing"]'), { runOnly: { type: "tag", values: tags } })).violations.map(
          (v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join("、")}`,
        ),
      TAGS,
    );
    assert.deepEqual(violations, [], what);
  }

  /// 知らせが、右上の道具と重ならず、読める幅がある。
  async function clear(at) {
    const found = await at.page.evaluate(() => {
      const box = document.querySelector('main [data-ui="part-missing"]').getBoundingClientRect();
      const hit = [...document.querySelectorAll(".top button, .top a")]
        .map((tool) => tool.getBoundingClientRect())
        .filter((tool) => tool.width > 0)
        .some((tool) => tool.left < box.right && tool.right > box.left && tool.top < box.bottom && tool.bottom > box.top);
      return { hit, width: box.width };
    });
    assert.equal(found.hit, false, "右上の道具と重なった");
    assert.ok(found.width > 250, `知らせの幅が ${found.width}px しかない`);
  }

  async function finish(at) {
    assert.deepEqual(at.errors, [], "例外");
    await at.context.close();
  }

  /// 読み終えて落ち着いたホーム。このあとに `block` すれば、まだ読んでいない部品だけが失敗する。
  async function home(look = {}) {
    const at = await open("#/", look);
    await at.page.waitForLoadState("load");
    await at.page.waitForTimeout(2_500);
    return at;
  }

  const checks = {};
  for (const block of ["404", "cut"]) {
    const how = block === "404" ? "ファイルがない" : "回線が切れた";
    checks[`${how}：画面とメニュー`] = async () => {
      // 起動のときから読めない。ホームは出て、左の欄の「その他」の中にわけが出る。
      const at = await open("#/", { block });
      const menu = missing(at, ".nav-more");
      await told(menu);
      assert.equal(await missing(at, "main").count(), 0);
      await go(at, `#/projects/${PROJECT}`);
      const notice = missing(at, "main");
      await told(notice);
      await sound(at, "画面");
      // ほかの部分は動く：ホームへ戻れて、また開ける。
      await go(at, "#/");
      await at.page.locator('main [data-ui]').first().waitFor();
      await notice.waitFor({ state: "detached" });
      await go(at, `#/projects/${PROJECT}`);
      await told(notice);
      await recovers(at, notice, at.page.locator('main [data-ui="works-head"], main [data-ui="work-card"]'));
      at.now.block = null;
      await again(menu).click();
      await at.page.locator('.nav-more [data-ui="menu-link"]').first().waitFor();
      await finish(at);
    };
    checks[`${how}：コマンドパレット`] = async () => {
      const at = await home();
      at.now.block = block;
      await at.page.keyboard.press("Control+k");
      const notice = missing(at, ".palette");
      await told(notice);
      await until(() => at.page.evaluate(() => document.activeElement?.closest(".palette") != null), "焦点が枠の中に入った");
      await at.page.keyboard.press("Escape");
      await at.page.locator(".palette").waitFor({ state: "detached" });
      await at.page.keyboard.press("Control+k");
      await told(notice);
      await notice.getByRole("button", { name: "閉じる" }).click();
      await at.page.locator(".palette").waitFor({ state: "detached" });
      await at.page.keyboard.press("Control+k");
      await told(notice);
      await recovers(at, notice, at.page.locator(".palette input"));
      await finish(at);
    };
    checks[`${how}：カードの「場所」`] = async () => {
      const at = await open(`#/projects/${PROJECT}`, { mobile: true });
      await at.page.waitForTimeout(2_500);
      at.now.block = block;
      await places(at);
      const notice = missing(at, '[data-ui="track-places"]');
      await told(notice);
      await recovers(at, notice, at.page.locator('[data-ui="track-places"] > .hint[role="status"]'));
      await finish(at);
    };
    checks[`${how}：要素を選ぶ部品`] = async () => {
      const at = await open("#/", { block });
      await at.page.waitForTimeout(2_000);
      assert.equal(await missing(at, ".up-missing").count(), 0, "使っていないのに出た");
      await at.page.keyboard.press("Alt+Shift+KeyP");
      const notice = missing(at, ".up-missing");
      await told(notice);
      at.now.block = null;
      await again(notice).click();
      await until(() => at.page.evaluate(() => document.querySelector(".up-host")?.shadowRoot != null), "取り付けた");
      await notice.waitFor({ state: "detached" });
      await finish(at);
    };
    checks[`${how}：判断待ちの続き、bot の一時停止の欄`] = async () => {
      const at = await open("#/attention", { block });
      await told(missing(at, "main"));
      await at.page.locator('[data-ui="bot-control-button"]').click();
      const panel = missing(at, ".bot-control-panel");
      await told(panel);
      await recovers(at, panel, at.page.locator(".bot-control-panel .bot-control-headline"));
      await finish(at);
    };
  }

  /// 動いている作業のカードの「場所」を開く。
  async function places(at) {
    const card = at.page.locator('[data-ui="work-card"]', { has: at.page.locator('[data-ui="track-places"]') }).first();
    await card.waitFor({ state: "attached" });
    await card.scrollIntoViewIfNeeded();
    await card.locator(".work-more-toggle").click();
    await card.locator('[data-ui="track-places"] > summary').click();
  }

  Object.assign(checks, {
    async "スマホの幅で、読めない bot の一時停止の欄を閉じられる"() {
      const at = await open("#/", { block: "404", mobile: true });
      const button = at.page.locator('[data-ui="bot-control-button"]');
      const panel = missing(at, ".bot-control-panel");
      await button.tap();
      await told(panel);
      await panel.getByRole("button", { name: "閉じる" }).tap();
      await panel.waitFor({ state: "detached" });
      assert.equal(await button.evaluate((element) => document.activeElement === element), true, "焦点がボタンに戻らない");
      await button.tap();
      await told(panel);
      await again(panel).focus();
      await at.page.keyboard.press("Escape");
      await panel.waitFor({ state: "detached" });
      await finish(at);
    },
    async "切れている間に初めて開いた画面は、つながり直すと押さなくても出る"() {
      const res = await fetch(new URL(`/v2/projects/${PROJECT}/threads`, api), {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ idempotency_key: `part-${Date.now()}`, title: "切れている間に開く相談", body: "その本文" }),
      });
      if (!res.ok) throw new Error(`スレッドを作れない: ${res.status}`);
      const { thread } = await res.json();
      const at = await home();
      line.cut();
      await go(at, `#/threads/${encodeURIComponent(thread)}`);
      await told(missing(at, "main"));
      await at.page.waitForTimeout(1_000);
      line.join();
      await at.page.locator("h1.thread-title", { hasText: "切れている間に開く相談" }).waitFor();
      await at.page.getByText("その本文").waitFor();
      assert.equal(await missing(at, "main").count(), 0);
      assert.equal(await at.page.evaluate(() => window.kept), true, "ページを読み直した");
      await finish(at);
    },
    async "写真"() {
      for (const { name, theme, mobile = false } of LOOKS) {
        const at = await home({ theme, mobile });
        at.now.block = "404";
        await go(at, `#/projects/${PROJECT}/threads`);
        await told(missing(at, "main"));
        await clear(at);
        await shot(at, `missing-page-${name}`);
        // 右の欄のある画面。
        await go(at, `#/projects/${PROJECT}/dot`);
        await told(missing(at, ".rail-main"));
        await clear(at);
        await shot(at, `missing-rail-${name}`);
        await go(at, "#/");
        await missing(at, "main").waitFor({ state: "detached" });
        await at.page.keyboard.press("Control+k");
        await told(missing(at, ".palette"));
        await sound(at, `${name} のパレット`);
        await shot(at, `missing-palette-${name}`);
        await finish(at);

        const menu = await open("#/", { theme, mobile, block: "404" });
        if (mobile) await menu.page.locator('[data-ui="tab-item"][data-ui-key="more"]').click();
        await told(missing(menu, mobile ? ".sheet" : ".nav-more"));
        await sound(menu, `${name} のメニュー`);
        await missing(menu, mobile ? ".sheet" : ".nav-more").scrollIntoViewIfNeeded();
        await shot(menu, `missing-menu-${name}`);
        await finish(menu);

        if (!mobile) continue;
        const fold = await open(`#/projects/${PROJECT}`, { theme, mobile });
        await fold.page.waitForTimeout(2_500);
        fold.now.block = "404";
        await places(fold);
        const notice = missing(fold, '[data-ui="track-places"]');
        await told(notice);
        // 下のタブに隠れないように、画面の真ん中に出す。
        await notice.evaluate((element) => element.scrollIntoView({ block: "center" }));
        await shot(fold, `missing-fold-${name}`);
        await finish(fold);
      }
    },
  });

  let failed = 0;
  for (const [name, check] of Object.entries(checks)) {
    try {
      await check();
      console.log(`ok   ${name}`);
    } catch (error) {
      failed += 1;
      console.log(`NG   ${name}\n${error.stack}`);
    } finally {
      line.join();
    }
  }
  await browser.close();
  line.close();
  web.closeAllConnections();
  web.close();
  process.exit(failed ? 1 : 0);
}

main().catch((error) => {
  console.error(error);
  process.exit(1);
});
