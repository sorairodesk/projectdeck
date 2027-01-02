// 看板のカードの「キューから外す」と「キューに入れる」（#2213）を、headless Chrome で通す。
//
// 使い方: node queue-move.mjs <deck-web の出力先> <API のオリジン>
// API は見本のサーバー（dev_server --sample）。キューの件と、入れる・外す口は、台本の中で答える。
//
// 見ること：待っている PR のカードだけに「キューから外す」が出ること、確かめてから1回だけ外すこと、外すと「キューに
// 入れる」に戻ること、断られたらわけがカードに出てやり直せること、キーボードだけでもできること（途中で操作の欄が
// 隠れない）、観測の時刻が変わって取り直しても確かめと焦点が残ること、返事を待つ間に取り直しても断られたわけが出ること、
// merge 済みと別のリポジトリの同じ番号では出ないこと、本番に入ると言わないこと、狭い画面で横にはみ出さない
// こと、axe の違反がないこと。画面の写真を queue-move/ に残す（見た目の確かめに使う）。
//
// カードの描き直し（#3135）も見る：観測の時刻だけが変わっても、カード、ボタン、入力の途中の値が残ること、押せる操作が
// 変わると確かめは閉じ、断られたわけは次に押すまで残ること、モデルの欄は開き直すと読み直し、失敗しても前の値が残ること。
//
// 同じ看板のカードの面に止まっている・待っているわけが出るか（#2219、board-reason.mjs）と、完了の列の
// 「今日／すべて」（#2295、done-column.mjs）も、ここから走らせる。

import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright-core";
import { reasonChecks } from "./board-reason.mjs";
import { doneChecks } from "./done-column.mjs";
import { serve } from "./run.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));
const axeSource = fs.readFileSync(createRequire(import.meta.url).resolve("axe-core/axe.min.js"), "utf8");
const TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];
const SHOTS = path.join(here, "queue-move");
const PR = { repo: { owner: "example", name: "shop" }, number: 41 };
const ENTRY = {
  id: "mq1",
  project: "shop",
  pr: PR,
  title: "カートの合計に送料を足す",
  url: "https://github.com/example/shop/pull/41",
  base: "develop",
  head_sha: "9c1e5d27aa",
  state: "waiting",
  position: 0,
  enqueued_at: "2026-12-24T00:00:00Z",
  updated_at: "2026-12-24T00:00:00Z",
  message: "キューに入れた",
};
const OUT_ASK = "#41 を外すと、今の変更は自動では入りません。新しい push があると、また入ることがあります。止めておくなら、GitHub で hold ラベルを付けます。";
const IN_ASK = "#41 を入れると、検査が通ったときに、マージキューの merge 先に merge されます。";
// 観測の時刻の前と後。カードの状態の title に、日本時間の時刻で出る。
const SEEN = { at: "2026-12-30T01:02:00Z", shown: "10:02" };
const SEEN_LATER = { at: "2026-12-30T03:04:00Z", shown: "12:04" };

async function main() {
  const [webDir, api] = process.argv.slice(2);
  if (!webDir || !api) {
    console.error("使い方: node queue-move.mjs <deck-web の出力先> <API のオリジン>");
    process.exit(2);
  }
  fs.mkdirSync(SHOTS, { recursive: true });
  const web = serve(webDir, api);
  await new Promise((done) => web.listen(0, "127.0.0.1", done));
  const base = `http://127.0.0.1:${web.address().port}`;
  const browser = await chromium.launch({ executablePath: process.env.CHROME_PATH || undefined, args: ["--no-sandbox"] });

  /// 看板を開き、#12 のカードの操作を出す。`queue` はキューの件（`null` ならなし）、`refuse` は外すのを断る回数、`held`
  /// なら、返事を `at.release()` まで待たせる。`observed` は、カードの観測の時刻（`at.observe` で変える）。
  async function open({ mobile = false, theme = "dark", queue = ENTRY, refuse = 0, held = false, observed } = {}) {
    const now = { queue, refuse, observed };
    let release;
    const free = held ? new Promise((done) => (release = done)) : undefined;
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
    const errors = [];
    const sent = [];
    page.on("pageerror", (error) => errors.push(String(error)));
    await page.route(/\/v2\/state(\?|$)/, async (route) => {
      const response = await route.fetch();
      const snapshot = await response.json();
      const card = snapshot.tracks.find(({ track }) => track.links.some(({ item }) => item.kind === "pr" && item.data.number === 41));
      const waiting = now.queue?.state === "waiting" && now.queue.pr.repo.name === "shop";
      card.display.queue = waiting ? { label: "キュー 先頭", tone: "working" } : undefined;
      card.display.enqueue = waiting || now.queue?.state === "merged" ? undefined : PR;
      snapshot.merge_queue = now.queue ? [now.queue] : [];
      if (now.observed) {
        // 観測の時刻は、状態の分かるカードにだけ出る。
        card.activity ??= "idle";
        card.observed_at = now.observed.at;
      }
      await route.fulfill({ response, json: snapshot });
    });
    await page.route(/\/v2\/merge-queue(\/[^/]+\/remove)?$/, async (route) => {
      const { pathname } = new URL(route.request().url());
      sent.push(pathname);
      await free;
      if (pathname.endsWith("/remove") && now.refuse > 0) {
        now.refuse -= 1;
        return route.fulfill({ status: 409, json: { kind: "conflict", message: "GitHub が断った" } });
      }
      now.queue = pathname.endsWith("/remove") ? { ...ENTRY, state: "removed" } : ENTRY;
      return route.fulfill({ json: now.queue });
    });
    // 取り直しの合図を入れられるように、出来事の流れを覚える。
    await page.addInitScript(() => {
      window.EventSource = class extends window.EventSource {
        constructor(...args) {
          super(...args);
          window.deckStream = this;
        }
      };
    });
    await page.goto(`${base}/web/?theme=${theme}#/projects/shop`);
    const card = page.locator('[data-ui="work-card"]').filter({ has: page.locator(".issue", { hasText: /^#12$/ }) });
    await card.waitFor();
    await page.evaluate(() => document.fonts.ready);
    const at = { page, errors, sent, now, card, mobile, release };
    at.press = (locator) => (mobile ? locator.tap() : locator.click());
    at.show = () => (mobile ? card.getByRole("button", { name: "操作・詳細" }).tap() : card.hover());
    at.button = (name) => card.getByRole("button", { name, exact: true });
    /// 全体を取り直して、ほかの端末からの動きや、出来事で届く分を読む。
    at.reload = async () => {
      await page.reload();
      await card.waitFor();
      await at.show();
    };
    at.seen = (time) => card.locator(`.work-status[title*="${time.shown}"]`).waitFor({ state: "attached" });
    /// 開き直さずに、観測の時刻だけを変えて全体を取り直させ、描き直されるまで待つ。
    at.observe = async (time) => {
      now.observed = time;
      await page.waitForFunction(() => window.deckStream?.readyState === EventSource.OPEN);
      await page.evaluate(() => {
        const event = { kind: "gap", data: { since: 0, reason: "検査" } };
        window.deckStream.dispatchEvent(new MessageEvent("message", { data: JSON.stringify({ rev: 1_000_000, at: new Date().toISOString(), event }) }));
      });
      await at.seen(time);
    };
    return at;
  }

  const hasFocus = (locator) => locator.evaluate((el) => el === document.activeElement);

  async function sound({ page }, what) {
    const wide = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    assert.ok(wide <= 1, `${what}：横に ${wide}px はみ出す`);
    await page.addScriptTag({ content: axeSource });
    const violations = await page.evaluate(
      async (tags) =>
        (await window.axe.run(".queue-move", { runOnly: { type: "tag", values: tags } })).violations.map(
          (v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join("、")}`,
        ),
      TAGS,
    );
    assert.deepEqual(violations, [], what);
  }
  const photo = async (at, name) => {
    await at.card.locator(".queue-move").scrollIntoViewIfNeeded();
    await at.page.screenshot({ path: path.join(SHOTS, `queue-${name}.png`) });
  };

  const checks = {
    ...reasonChecks(browser, base, SHOTS),
    ...doneChecks(browser, base, SHOTS),
    async "確かめてから外し、外すと「キューに入れる」に戻る"() {
      for (const [mobile, theme] of [[false, "dark"], [false, "light"], [true, "dark"], [true, "light"]]) {
        const what = `${mobile ? "mobile" : "desktop"}-${theme}`;
        const at = await open({ mobile, theme });
        await at.show();
        await at.button("キューから外す").waitFor();
        assert.equal(await at.button("キューに入れる").count(), 0);
        await sound(at, what);
        await photo(at, `waiting-${what}`);
        await at.press(at.button("キューから外す"));
        await at.card.getByText(OUT_ASK, { exact: true }).waitFor();
        assert.deepEqual(at.sent, [], "確かめる前に外した");
        await sound(at, `${what} の確かめ`);
        await photo(at, `ask-${what}`);
        await at.press(at.button("やめる"));
        await at.button("外す").waitFor({ state: "detached" });
        await at.press(at.button("キューから外す"));
        await at.press(at.button("外す"));
        await at.button("外す").waitFor({ state: "detached" });
        assert.deepEqual(at.sent, ["/v2/merge-queue/mq1/remove"]);
        await at.reload();
        await at.button("キューに入れる").waitFor();
        assert.equal(await at.button("キューから外す").count(), 0);
        assert.deepEqual(at.errors, []);
      }
    },
    async "断られたら、わけがカードに出て、やり直せる"() {
      for (const mobile of [false, true]) {
        const at = await open({ mobile, theme: mobile ? "light" : "dark", refuse: 1 });
        await at.show();
        await at.press(at.button("キューから外す"));
        await at.press(at.button("外す"));
        await at.card.getByText(/キューから外せません：.*GitHub が断った/).waitFor();
        await sound(at, "断られた");
        await photo(at, `refused-${mobile ? "mobile-light" : "desktop-dark"}`);
        await at.press(at.button("外す"));
        await at.button("外す").waitFor({ state: "detached" });
        assert.equal(await at.card.getByText(/キューから外せません/).count(), 0);
        assert.equal(at.sent.length, 2);
        assert.deepEqual(at.errors, []);
      }
    },
    async "キーボードだけで外せて、途中で操作の欄が隠れない"() {
      const at = await open({ refuse: 1 });
      // 指を乗せずに、焦点だけで欄を出す。
      await at.page.mouse.move(0, 0);
      await at.card.locator("a, button").first().focus();
      await at.button("キューから外す").focus();
      await at.page.keyboard.press("Enter");
      await at.card.getByText(OUT_ASK, { exact: true }).waitFor();
      const focused = (name) => at.button(name).evaluate((el) => el === document.activeElement);
      assert.ok(await focused("やめる"), "確かめを開いたら焦点が消えた");
      const described = await at.button("やめる").evaluate((el) => document.getElementById(el.getAttribute("aria-describedby"))?.textContent);
      assert.equal(described, OUT_ASK, "確かめの文が読み上げに結ばれていない");
      await at.page.keyboard.press("Shift+Tab");
      assert.ok(await focused("外す"));
      await at.page.keyboard.press("Enter");
      await at.card.getByText(/キューから外せません/).waitFor();
      assert.ok(await focused("外す"), "断られたら焦点が消えた");
      await at.page.keyboard.press("Enter");
      await at.button("外す").waitFor({ state: "detached" });
      assert.equal(at.sent.length, 2);
      assert.deepEqual(at.errors, []);
    },
    async "確かめを開いたまま観測の時刻が変わっても、確かめと焦点が残る"() {
      for (const mobile of [false, true]) {
        const at = await open({ mobile, observed: SEEN });
        await at.show();
        await at.seen(SEEN);
        await at.press(at.button("キューから外す"));
        await at.card.getByText(OUT_ASK, { exact: true }).waitFor();
        await at.button("やめる").focus();
        const before = await at.button("やめる").elementHandle();
        await at.observe(SEEN_LATER);
        assert.ok(await at.card.getByText(OUT_ASK, { exact: true }).isVisible(), "確かめが消えた");
        assert.ok(await before.evaluate((el) => el === document.activeElement), "焦点が消えた");
        assert.deepEqual(at.sent, []);
        assert.deepEqual(at.errors, []);
      }
    },
    async "観測の時刻だけが変わると、面だけが新しくなり、要素と開いた欄と入力の途中の値は残る"() {
      for (const mobile of [false, true]) {
        const at = await open({ mobile, observed: SEEN });
        await at.show();
        await at.seen(SEEN);
        const order = at.card.locator('[data-ui="track-order"]');
        await at.press(order.locator("summary"));
        const before = order.getByRole("checkbox").first();
        await at.press(before);
        const auto = order.getByRole("checkbox", { name: "前の Track がすべて merge されたら、作業を自動で始める" });
        await at.press(auto);
        const instruction = order.getByRole("textbox", { name: "自動で始めるときの指示" });
        await instruction.fill("書きかけの指示");
        const card = await at.card.elementHandle();
        const button = await at.button("キューから外す").elementHandle();
        const input = await instruction.elementHandle();
        await at.observe(SEEN_LATER);
        await at.card.locator(`.work-body .work-status[title*="${SEEN_LATER.shown}"]`).waitFor({ state: "attached" });
        assert.ok(await card.evaluate((el) => el.isConnected), "カードが作り直された");
        assert.ok(await button.evaluate((el) => el.isConnected), "ボタンが作り直された");
        assert.ok(await input.evaluate((el) => el === document.activeElement), "入力の欄の焦点が消えた");
        assert.equal(await instruction.inputValue(), "書きかけの指示");
        assert.ok(await before.isChecked(), "選んだ前の Track が消えた");
        assert.ok(await auto.isChecked(), "自動で始める指定が消えた");
        assert.ok(await order.evaluate((el) => el.open), "開いた欄が閉じた");
        if (mobile) {
          assert.equal(await at.card.locator(".work-more-toggle").getAttribute("aria-expanded"), "true", "「操作・詳細」が閉じた");
        }
        assert.deepEqual(at.errors, []);
      }
    },
    async "押せる操作が変わると確かめは閉じ、断られたわけは次に押すまで残る"() {
      for (const mobile of [false, true]) {
        const at = await open({ mobile, refuse: 1, observed: SEEN });
        const refused = at.card.getByText(/キューから外せません：.*GitHub が断った/);
        /// キューの件を差し替えて取り直させ、指を乗せる画面では指を乗せ直す。
        const change = async (queue, time) => {
          at.now.queue = queue;
          await at.observe(time);
          if (!mobile) await at.show();
        };
        const closed = async (ask) => {
          assert.equal(await at.card.getByText(ask, { exact: true }).count(), 0, "確かめが残った");
          assert.equal(await at.button("やめる").count(), 0, "確かめが残った");
        };
        await at.show();
        await at.seen(SEEN);
        await at.press(at.button("キューから外す"));
        await at.press(at.button("外す"));
        await refused.waitFor();

        // 「外す」から「入れる」に替わる。
        await change({ ...ENTRY, state: "removed" }, SEEN_LATER);
        await at.button("キューに入れる").waitFor();
        await closed(OUT_ASK);
        assert.equal(await at.button("外す").count(), 0);
        await refused.waitFor();

        // ボタンがなくなる。
        await change({ ...ENTRY, state: "merged" }, SEEN);
        await at.card.locator(".queue-move").waitFor({ state: "detached" });
        await refused.waitFor();

        // ボタンが戻って押すと、わけは消える。
        await change(null, SEEN_LATER);
        await refused.waitFor();
        await at.press(at.button("キューに入れる"));
        await at.card.getByText(IN_ASK, { exact: true }).waitFor();
        await refused.waitFor({ state: "detached" });

        // 「入れる」の確かめを開いたまま「外す」に替わる。
        await change(ENTRY, SEEN);
        await at.button("キューから外す").waitFor();
        await closed(IN_ASK);
        assert.equal(await at.button("入れる").count(), 0);
        assert.equal(at.sent.length, 1, "確かめる前に送った");
        assert.deepEqual(at.errors, []);
      }
    },
    async "モデルの欄は開き直すと読み直し、読み直しに失敗したら前の値を残してエラーを出す"() {
      // 指を乗せる画面は欄が縮むと重ねが隠れるので、押して開いたままになる狭い画面で見る。
      const at = await open({ mobile: true });
      let answer = "first";
      await at.page.route(/\/v2\/agent-defaults$/, async (route) => {
        if (answer === "fail") {
          return route.fulfill({ status: 500, json: { kind: "internal", message: "読めない" } });
        }
        const response = await route.fetch();
        const defaults = await response.json();
        if (answer === "second") defaults.models.push({ ...defaults.models[0], model: "reread-model" });
        await route.fulfill({ response, json: defaults });
      });
      await at.show();
      const panel = at.card.locator('[data-ui="track-model"]');
      const summary = panel.locator("summary");
      const select = panel.locator('[data-ui="track-model-select"]');
      const added = select.locator('option[value="reread-model"]');
      const failure = panel.getByText(/選べるモデルを取得できません：/);
      await summary.tap();
      await select.waitFor();
      assert.equal(await added.count(), 0);
      await summary.tap();
      await select.waitFor({ state: "hidden" });
      answer = "second";
      await summary.tap();
      await added.waitFor({ state: "attached" });
      const options = await select.locator("option").allTextContents();
      await summary.tap();
      await select.waitFor({ state: "hidden" });
      answer = "fail";
      await summary.tap();
      await failure.waitFor();
      assert.ok(await select.isVisible(), "前の欄が消えた");
      assert.deepEqual(await select.locator("option").allTextContents(), options, "前の値が消えた");
      assert.deepEqual(at.errors, []);
    },
    async "返事を待つ間にカードを描き直しても、断られたわけが出る"() {
      const at = await open({ held: true, refuse: 1, observed: SEEN });
      await at.show();
      await at.seen(SEEN);
      await at.button("キューから外す").click();
      const go = at.button("外す");
      await go.click();
      await at.card.locator('.queue-move button[aria-disabled="true"]').first().waitFor();
      await at.observe(SEEN_LATER);
      at.release();
      await at.card.getByText(/キューから外せません：.*GitHub が断った/).waitFor();
      assert.ok(await hasFocus(go), "断られたら焦点が消えた");
      assert.deepEqual(at.sent, ["/v2/merge-queue/mq1/remove"]);
      assert.deepEqual(at.errors, []);
    },
    async "続けて2回押しても、確かめを飛ばさない"() {
      const at = await open();
      await at.show();
      await at.button("キューから外す").dblclick();
      await at.page.waitForTimeout(500);
      assert.deepEqual(at.sent, [], "確かめを飛ばして外した");
      assert.deepEqual(at.errors, []);
    },
    async "返事を待つ間に押しても、送るのは1回で、焦点も残る"() {
      const at = await open({ held: true });
      await at.show();
      await at.button("キューから外す").click();
      const go = at.button("外す");
      await go.click();
      await at.card.locator('.queue-move button[aria-disabled="true"]').first().waitFor();
      // Playwright は aria-disabled のボタンが使えるようになるのを待つので、押した出来事を直に送る。
      await go.dispatchEvent("click");
      await at.button("やめる").dispatchEvent("click");
      assert.ok(await go.evaluate((el) => el === document.activeElement || el.parentElement.contains(document.activeElement)), "送っている間に焦点が消えた");
      at.release();
      await go.waitFor({ state: "detached" });
      assert.deepEqual(at.sent, ["/v2/merge-queue/mq1/remove"]);
      assert.deepEqual(at.errors, []);
    },
    async "merge 済みと、同じ番号の別のリポジトリでは出ない"() {
      const merged = await open({ queue: { ...ENTRY, state: "merged" } });
      await merged.show();
      await merged.card.locator('[data-ui="work-docs"]').waitFor();
      assert.equal(await merged.card.locator(".queue-move").count(), 0);
      const other = await open({ queue: { ...ENTRY, pr: { repo: { owner: "example", name: "tools" }, number: 41 } } });
      await other.show();
      await other.button("キューに入れる").waitFor();
      assert.equal(await other.button("キューから外す").count(), 0);
      assert.deepEqual([...merged.errors, ...other.errors], []);
    },
    async "入れる確かめは、merge 先に merge すると言い、本番とは言わない"() {
      const at = await open({ queue: null });
      await at.show();
      await at.press(at.button("キューに入れる"));
      await at.card.getByText(IN_ASK, { exact: true }).waitFor();
      assert.equal(await at.card.getByText(/本番/).count(), 0);
      await sound(at, "入れる確かめ");
      await photo(at, "enqueue-desktop-dark");
      await at.press(at.button("入れる"));
      await at.button("入れる").waitFor({ state: "detached" });
      assert.deepEqual(at.sent, ["/v2/merge-queue"]);
      await at.reload();
      await at.button("キューから外す").waitFor();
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
  web.closeAllConnections();
  web.close();
  process.exit(failed ? 1 : 0);
}

main().catch((error) => {
  console.error(error);
  process.exit(1);
});
