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
//
// 回線を切れるので、切れている間の上の知らせが右上の道具に重ならず、読める幅があるか（#2221）もここで見る。
// 同じ上の帯の検査として、GitHub Projects への書き込みを止めている知らせが帯に出ず、「その他」の「通信と取得」に
// だけ出ること（#3020）もここで見る。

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

  /// 画面を開く。`block` は、分けたファイルの読み込みの失敗のさせ方（"404" か "cut"。"hang" は返事をしない。`null` なら読める）。
  /// `before` は、開く前にページへすること。
  async function open(route, { block = null, theme = "dark", mobile = false, width = 1280, touch = mobile, before } = {}) {
    const context = await browser.newContext({
      viewport: mobile ? { width: 390, height: 844 } : { width, height: 900 },
      isMobile: mobile,
      hasTouch: touch,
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
      if (now.block === "hang") return undefined;
      return now.block === "404" ? at.fulfill({ status: 404, body: "" }) : at.abort("connectionreset");
    });
    if (before) await before(page);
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

  /// 本文の上の知らせの場所。どれも右上の道具に重ならず、読める幅があり、間が空きすぎない。
  async function stacked(at, names, least) {
    const found = await at.page.evaluate(() => {
      const box = (element) => {
        const { left, right, top, bottom } = element.getBoundingClientRect();
        return { left, right, top, bottom };
      };
      return {
        notices: [...document.querySelectorAll("main > .notice")].map((element) => ({ text: element.innerText, ...box(element) })),
        tools: [...document.querySelectorAll(".top button, .top a")].map(box).filter((tool) => tool.right > tool.left),
        wide: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      };
    });
    assert.equal(found.notices.length, names.length, JSON.stringify(found.notices));
    assert.ok(found.wide <= 1, `画面が横に ${found.wide}px はみ出す`);
    found.notices.forEach((notice, index) => {
      assert.ok(notice.text.includes(names[index]), `${index + 1}つ目が「${names[index]}」でない：${notice.text}`);
      const hit = found.tools.some((tool) => tool.left < notice.right && tool.right > notice.left && tool.top < notice.bottom && tool.bottom > notice.top);
      assert.equal(hit, false, `「${names[index]}」が右上の道具に重なる`);
      assert.ok(notice.right - notice.left >= least, `「${names[index]}」の幅が ${notice.right - notice.left}px しかない`);
      const above = found.notices[index - 1];
      if (above) assert.ok(notice.top - above.bottom >= 0 && notice.top - above.bottom <= 12, `上の知らせとの間が ${notice.top - above.bottom}px`);
    });
    return found.notices;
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
      const focused = () => until(() => at.page.evaluate(() => document.activeElement?.closest(".palette") != null), "焦点が枠の中に入った");
      await focused();
      await at.page.keyboard.press("Escape");
      await at.page.locator(".palette").waitFor({ state: "detached" });
      await at.page.keyboard.press("Control+k");
      await told(notice);
      await notice.getByRole("button", { name: "閉じる" }).click();
      await at.page.locator(".palette").waitFor({ state: "detached" });
      await at.page.keyboard.press("Control+k");
      await told(notice);
      // 枠が出て少しあとに、焦点が枠へ移る。その前にボタンへ移すと、押す前に焦点を取られる。
      await focused();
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
      // コマンドパレットと同じく、枠は出て少しあとに焦点を取る。その前にボタンへ移すと、Enter が枠に行く。
      await until(() => at.page.evaluate(() => document.activeElement?.closest(".bot-control-panel") != null), "焦点が枠の中に入った");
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
    async "読み込み中の bot の一時停止の欄は、スマホの幅で閉じられる"() {
      const at = await open("#/", { block: "hang", mobile: true });
      const button = at.page.locator('[data-ui="bot-control-button"]');
      const panel = at.page.getByRole("dialog", { name: "bot の一時停止" });
      await button.tap();
      await panel.getByText("読み込み中…").waitFor();
      await panel.getByRole("button", { name: "閉じる" }).tap();
      await panel.waitFor({ state: "detached" });
      assert.equal(await button.evaluate((element) => document.activeElement === element), true, "焦点がボタンに戻らない");
      await finish(at);
    },
    async "読めない bot の一時停止の欄は、後ろのキーを止める枠で、焦点が外れても Esc で閉じる"() {
      const at = await open("#/", { block: "404" });
      await at.page.locator('[data-ui="bot-control-button"]').click();
      const panel = at.page.getByRole("dialog", { name: "bot の一時停止" });
      await told(panel.locator('[data-ui="part-missing"]'));
      await at.page.evaluate(() => document.activeElement?.blur());
      await at.page.keyboard.press("Escape");
      await panel.waitFor({ state: "detached" });
      await finish(at);
    },
    async "読み込み中と読めない bot の一時停止の欄の後ろで、判断待ちの A は効かず、欄の外の入力欄の Esc では閉じない"() {
      for (const block of ["404", "hang"]) {
        // 起動のときに読ませないでおくと、判断待ちの画面を読んだあとも、欄の中身だけが読まれていない。
        const at = await open("#/", { block: "404" });
        await at.page.waitForTimeout(2_000);
        at.now.block = null;
        const sent = [];
        await at.page.route(/\/v2\/attention\/[^/]+\/answer$/, (route) => void sent.push(route.request().url()));
        await go(at, "#/attention/sample-att-3");
        await at.page.locator(".attention-detail .choice-recommended").waitFor();
        at.now.block = block;
        await at.page.locator('[data-ui="bot-control-button"]').click();
        const panel = at.page.getByRole("dialog", { name: "bot の一時停止" });
        if (block === "hang") await panel.getByText("読み込み中…").waitFor();
        else await told(panel.locator('[data-ui="part-missing"]'));
        await until(() => at.page.evaluate(() => document.activeElement?.closest(".bot-control-panel") != null), "焦点が欄に入った");

        // 欄の中（上の帯の中）にある焦点は、それだけで A が効かないので、ページの地へ落としてから押す。
        await at.page.evaluate(() => document.activeElement?.blur());
        await at.page.keyboard.press("a");
        await at.page.waitForTimeout(500);
        const held = at.page.locator(".attention-detail .answer-hold");
        assert.equal(await held.count(), 0, `${block}：欄の後ろの A が効いた`);

        const field = at.page.locator(".attention-detail textarea").first();
        await field.focus();
        await at.page.keyboard.press("Escape");
        await at.page.waitForTimeout(500);
        assert.equal(await panel.count(), 1, `${block}：欄の外の入力欄の Esc で閉じた`);

        // 欄を閉じれば同じキーが効く（上の「効かない」が、欄のためであること）。
        await panel.getByRole("button", { name: "閉じる" }).click();
        await panel.waitFor({ state: "detached" });
        await at.page.evaluate(() => document.activeElement?.blur());
        await at.page.keyboard.press("a");
        await held.waitFor();
        await held.getByRole("button", { name: "取り消す" }).click();
        await held.waitFor({ state: "detached" });
        assert.deepEqual(sent, [], "答えを送った");
        await finish(at);
      }
    },
    async "知らせの外に焦点があるときに要素を選ぶ部品が読めても、焦点は元の所に残る"() {
      const at = await open("#/", { block: "404" });
      await at.page.waitForTimeout(2_000);
      await at.page.keyboard.press("Alt+Shift+KeyP");
      const notice = missing(at, ".up-missing");
      await told(notice);
      const link = at.page.locator('.deck-nav a[href="#/attention"]');
      await link.focus();
      at.now.block = null;
      line.cut();
      await at.page.locator(".top .link-state.offline").waitFor();
      line.join();
      await notice.waitFor({ state: "detached" });
      assert.equal(await link.evaluate((element) => document.activeElement === element), true, "焦点が奪われた");
      await finish(at);
    },
    async "要素を選ぶ部品がつながり直して読めても、焦点はページの先頭へ戻らない"() {
      const at = await open("#/", { block: "404" });
      await at.page.waitForTimeout(2_000);
      await at.page.keyboard.press("Alt+Shift+KeyP");
      const notice = missing(at, ".up-missing");
      await told(notice);
      await again(notice).focus();
      at.now.block = null;
      line.cut();
      await at.page.locator(".top .link-state.offline").waitFor();
      line.join();
      await notice.waitFor({ state: "detached" });
      assert.equal(await at.page.evaluate(() => document.activeElement?.closest(".up-missing") != null), true, "焦点が知らせのあった所にない");
      await finish(at);
    },
    async "左の欄のある狭い画面でも、読めない知らせは幅がある"() {
      for (const width of [760, 850]) {
        const at = await home({ width });
        at.now.block = "404";
        await go(at, `#/projects/${PROJECT}/threads`);
        await told(missing(at, "main"));
        await clear(at);
        const found = await missing(at, "main").evaluate((element) => ({
          notice: element.getBoundingClientRect().width,
          main: element.parentElement.clientWidth,
        }));
        assert.ok(found.notice > found.main * 0.8, `幅 ${width}px で知らせが ${found.notice}px（本文は ${found.main}px）`);
        await finish(at);
      }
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
    async "切れている間の上の知らせは、右上の道具に重ならず、押せる"() {
      const failed = { source: "claude_code", state: "failed", message: "終了コード 1 で終わった", last_success_at: "2026-12-24T00:00:00Z" };
      /// 応答を書き換える。切れている間は、そのまま失敗させる。
      const rewrite = (page, pattern, change) =>
        page.route(pattern, async (at) => {
          const response = await at.fetch().catch(() => null);
          if (!response) return at.abort("connectionreset");
          return at.fulfill({ response, json: change(await response.json()) });
        });
      /// 取得の失敗と、bot の一時停止の帯も出す。
      const before = async (page) => {
        await rewrite(page, /\/v2\/state$/, (state) => ({ ...state, sources: [failed] }));
        await rewrite(page, /\/v2\/bot-control$/, (now) => ({ ...now, phase: "paused", since: "2026-12-24T00:00:00Z" }));
      };
      const narrow = { theme: "dark", width: 800 };
      for (const { name, pane, ...look } of [
        ...LOOKS,
        { name: "bot-dark", theme: "dark", pane: true },
        { name: "narrow-dark", ...narrow },
        { name: "tablet-dark", ...narrow, touch: true },
      ]) {
        for (const others of [[], ["Claude Code の取得", "bot "]]) {
          const at = await open(`#/projects/${PROJECT}`, { ...look, before: others.length ? before : undefined });
          const offline = at.page.locator("main > .notice", { hasText: "オフライン：サービスに届きません。" });
          await at.page.locator('main [data-ui="works-head"]').waitFor();
          assert.equal(await at.page.evaluate(() => matchMedia("(pointer: coarse)").matches), Boolean(look.mobile || look.touch), "指で触る画面か");
          // 広い画面で bot の欄を開くと、道具は欄の左へ動く。
          if (pane && !(await at.page.locator(".works-split.bot-open").count())) await at.page.locator('[data-ui="works-bot"]').click();
          if (pane) await at.page.locator(".works-split.bot-open:not(.three-panes)").waitFor();
          await until(async () => (await at.page.locator("main > .notice").count()) === others.length, "ほかの知らせが出た");
          await at.page.waitForTimeout(1_000);
          await stacked(at, others, look.mobile ? 280 : 200);
          line.cut();
          await offline.waitFor();
          await at.page.waitForTimeout(500);
          const [first] = await stacked(at, ["オフライン", ...others], 280);
          // 指で触る画面では、道具の押せる範囲（44px）にも重ならない。
          if (look.mobile || look.touch) assert.ok(first.top >= 60, `いちばん上の知らせが ${first.top}px から始まる`);
          // 何にも隠れずに押せる（押すところまで確かめ、押しはしない）。
          await offline.getByRole("button", { name: "今すぐつなぐ" }).click({ trial: true });
          await at.page.locator(".top .link-state.offline").click({ trial: true });
          await shot(at, `offline-${others.length + 1}-${name}`);
          line.join();
          await offline.waitFor({ state: "detached" });
          await finish(at);
        }
      }
    },
    async "書き込みを止めている知らせは、上の帯に出ず、「その他」の「通信と取得」にだけ出る"() {
      const board = { source: "github_projects", state: "ok", last_success_at: "2026-12-24T00:00:00Z" };
      const github = { ...board, source: "github" };
      const claude = { ...board, source: "claude_code" };
      for (const { name, theme, mobile = false } of LOOKS) {
        for (const { held, state = "ok" } of [{ held: 3 }, { held: 0 }, { held: undefined }, { held: 3, state: "failed" }]) {
          const source = { ...board, state, held_writes: held, message: state === "failed" ? "取得できない" : undefined };
          const before = (page) =>
            page.route(/\/v2\/state$/, async (at) => {
              const response = await at.fetch().catch(() => null);
              if (!response) return at.abort("connectionreset");
              return at.fulfill({ response, json: { ...(await response.json()), sources: [github, claude, source] } });
            });
          const at = await open(`#/projects/${PROJECT}`, { theme, mobile, before });
          await at.page.locator('main [data-ui="works-head"]').waitFor();
          // 帯は画面の中身より先に出るので、行き先ごとの中身は待たず、描き直す間だけ置く。中身の少ない画面もある。
          for (const route of ["#/attention", "#/ideas", "#/", `#/projects/${PROJECT}`]) {
            await go(at, route);
            await at.page.waitForTimeout(500);
            assert.doesNotMatch(await at.page.locator("main").innerText(), /書き込みは止めて/, route);
          }
          // 失敗の赤い帯は、止めていても出る。帯はそれ1本だけ。
          const failure = at.page.locator('main [data-ui="source-failure"]', { hasText: "GitHub Projects との同期に失敗しています。" });
          if (state === "failed") await failure.waitFor();
          assert.equal(await at.page.locator("main > .notice").count(), state === "failed" ? 1 : 0, "上の帯の数が違う");
          // 右上の道具は、何にも隠れずに押せる（押しはしない）。
          for (const tool of await at.page.locator(".top button:visible, .top a:visible").all()) await tool.click({ trial: true });

          // 左の欄の「その他」はホームで開く（ほかの検査と同じ）。
          await go(at, "#/");
          await at.page.locator("main [data-ui]").first().waitFor({ state: "attached" });
          if (mobile) await at.page.locator('[data-ui="tab-item"][data-ui-key="more"]').click();
          const menu = at.page.locator(mobile ? ".sheet" : ".nav-more");
          if (!mobile && !(await menu.count())) await at.page.locator('[data-ui="nav-more"]').click();
          const row = menu.locator('[data-ui="source-status"][data-ui-key="github-projects"]');
          await row.waitFor();
          const note = row.locator(".menu-note");
          if (held === undefined) {
            assert.equal(await menu.locator(".menu-note").count(), 0, "止めていないのに出た");
          } else {
            const unsent = held ? `送っていない変更が ${held} 件あります。` : "";
            assert.equal(await note.innerText(), `書き込みは止めてあります。${unsent}`);
            assert.equal(await menu.locator(".menu-note").count(), 1, "ほかの行にも出た");
            await note.scrollIntoViewIfNeeded();
            const found = await note.evaluate((element) => {
              const box = element.getBoundingClientRect();
              const others = [...element.parentElement.children].filter((other) => other !== element);
              const close = document.querySelector(".sheet-close")?.getBoundingClientRect();
              return {
                below: others.every((other) => other.getBoundingClientRect().bottom <= box.top + 1),
                cut: element.scrollWidth - element.clientWidth,
                out: box.right - element.parentElement.getBoundingClientRect().right,
                close: Boolean(close) && close.left < box.right && close.right > box.left && close.top < box.bottom && close.bottom > box.top,
              };
            });
            assert.ok(found.below, "行のすぐ下にない");
            assert.ok(found.cut <= 1 && found.out <= 1, `文が切れる：${JSON.stringify(found)}`);
            assert.equal(found.close, false, "閉じるボタンに重なる");
          }
          // 失敗していれば、失敗の文と補足が同じ行に並ぶ。
          if (state === "failed") assert.match(await row.innerText(), /失敗（.+ の内容を表示）/, "行に失敗の文がない");
          // 取得元の印と「接続」の印は、止めていても変わらない。
          if (state === "ok") {
            assert.equal(await row.locator(".link-state.online").count(), 1, "取得元の印");
            const section = menu.locator("section", { has: at.page.locator('[data-ui="source-status"]') });
            await section.locator("p.menu-line > .link-state.online", { hasText: /^接続$/ }).waitFor();
          }
          await shot(at, `held-writes-${held ?? "none"}-${state}-${name}`);
          await finish(at);
        }
      }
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
