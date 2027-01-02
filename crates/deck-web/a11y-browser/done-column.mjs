// 看板の完了の列の「今日／すべて」（#2295）。queue-move.mjs から同じ見本のサーバーで走らせる。完了の Track と
// Done に入った時刻（`done_at`）は、`/v2/state` の返事をここで書き換えて作る。日付の区切りそのものは、
// cards.rs の試験で見る。
//
// 見ること（幅 1280px と 390px）：既定では今日の完了だけが出て件数も合うこと、「すべて」にして戻すのを2回くり返せる
// こと、キーボードでも切り替えられて焦点が残り、今どちらかが aria-pressed で分かること、開き直すと「今日」に戻ること、
// 今日の完了が0件なら文が出ること、横にはみ出さないこと、axe の違反がないこと。写真は queue-move/ に残す。

import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { createRequire } from "node:module";

const axeSource = fs.readFileSync(createRequire(import.meta.url).resolve("axe-core/axe.min.js"), "utf8");
const TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];
const TODAY = "今日終わった作業";
const OLD = "前に終わった作業";
const UNKNOWN = "いつ終わったか分からない作業";
const NONE_TODAY = "今日完了した Track はありません。前に完了した分は「すべて」で見られます。";
const EMPTY = "完了した Track はまだありません。";

export function doneChecks(browser, base, shots) {
  /// 看板を開き、完了の列を出す。`done` は、完了の Track の題と、Done に入ったのが何日前か（`null` は時刻なし）。
  async function open({ mobile = false, theme = "dark", done = [[TODAY, 0], [OLD, 3], [UNKNOWN, null]] } = {}) {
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
    page.on("pageerror", (error) => errors.push(String(error)));
    await page.route(/\/v2\/state(\?|$)/, async (route) => {
      const response = await route.fetch();
      const snapshot = await response.json();
      const template = snapshot.tracks.find(({ track }) => track.project === "shop");
      snapshot.tracks = snapshot.tracks.filter(({ track }) => track.project !== "shop" || track.column !== "done");
      done.forEach(([title, daysAgo], index) => {
        const card = structuredClone(template);
        card.track.id = `done-check-${index}`;
        card.track.title = title;
        card.track.column = "done";
        card.done_at = daysAgo === null ? undefined : new Date(Date.now() - daysAgo * 86_400_000).toISOString().replace(/\.\d+Z$/, "Z");
        snapshot.tracks.push(card);
      });
      await route.fulfill({ response, json: snapshot });
    });
    const at = { page, errors, mobile };
    at.column = page.locator('[data-ui="column"][data-ui-key="done"]');
    at.count = at.column.locator(".column-count");
    at.group = at.column.getByRole("group", { name: "完了の列に出す範囲" });
    at.choice = (name) => at.group.getByRole("button", { name, exact: true });
    at.press = (locator) => (mobile ? locator.tap() : locator.click());
    at.showColumn = async () => {
      await at.press(page.getByRole("checkbox", { name: "看板に Idea と Done の列も出す" }));
      if (mobile) await at.press(at.column.locator("summary"));
      await at.group.waitFor();
    };
    /// 出ているカードの題・列の件数・押されている側が、そろって `titles` と `pressed` になる。
    at.shows = async (pressed, titles) => {
      for (const name of ["今日", "すべて"]) {
        await at.group.getByRole("button", { name, exact: true, pressed: name === pressed }).waitFor();
      }
      await page.waitForFunction(
        (count) => document.querySelectorAll('[data-ui="column"][data-ui-key="done"] [data-ui="work-card"]').length === count,
        titles.length,
      );
      const shown = await at.column.locator(".work-title").allTextContents();
      assert.deepEqual(shown.toSorted(), titles.toSorted());
      assert.equal(await at.count.textContent(), String(titles.length), "列の件数がカードの数と違う");
    };
    await page.goto(`${base}/web/?theme=${theme}#/projects/shop`);
    await page.locator('[data-ui="works-board"]').waitFor();
    await page.evaluate(() => document.fonts.ready);
    await at.showColumn();
    return at;
  }

  async function sound({ page }, what) {
    const wide = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    assert.ok(wide <= 1, `${what}：横に ${wide}px はみ出す`);
    await page.addScriptTag({ content: axeSource });
    const violations = await page.evaluate(
      async (tags) =>
        (await window.axe.run('[data-ui="column"][data-ui-key="done"]', { runOnly: { type: "tag", values: tags } })).violations.map(
          (v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join("、")}`,
        ),
      TAGS,
    );
    assert.deepEqual(violations, [], what);
  }

  const views = [[false, "dark"], [false, "light"], [true, "dark"], [true, "light"]];
  const ALL = [TODAY, OLD, UNKNOWN];

  return {
    async "完了の列は今日の分から始まり、「すべて」との切り替えを2回くり返せる"() {
      for (const [mobile, theme] of views) {
        const what = `${mobile ? "mobile" : "desktop"}-${theme}`;
        const at = await open({ mobile, theme });
        await at.shows("今日", [TODAY]);
        await sound(at, what);
        await at.group.scrollIntoViewIfNeeded();
        await at.page.screenshot({ path: path.join(shots, `done-today-${what}.png`) });
        for (let round = 0; round < 2; round += 1) {
          await at.press(at.choice("すべて"));
          await at.shows("すべて", ALL);
          await at.press(at.choice("今日"));
          await at.shows("今日", [TODAY]);
        }
        await at.press(at.choice("すべて"));
        await at.shows("すべて", ALL);
        await sound(at, `${what} のすべて`);
        await at.page.reload();
        await at.page.locator('[data-ui="works-board"]').waitFor();
        await at.showColumn();
        await at.shows("今日", [TODAY]);
        assert.deepEqual(at.errors, []);
      }
    },
    async "完了の列はキーボードで切り替えられ、焦点が残る"() {
      const at = await open();
      for (const [name, key, titles] of [["すべて", "Enter", ALL], ["今日", "Space", [TODAY]], ["すべて", "Space", ALL], ["今日", "Enter", [TODAY]]]) {
        await at.choice(name).focus();
        await at.page.keyboard.press(key);
        await at.shows(name, titles);
        assert.ok(await at.choice(name).evaluate((el) => el === document.activeElement), "焦点が消えた");
      }
      assert.deepEqual(at.errors, []);
    },
    async "今日の完了が0件なら文を出し、「すべて」で前の分が見られる"() {
      for (const mobile of [false, true]) {
        const what = mobile ? "mobile" : "desktop";
        const at = await open({ mobile, done: [[OLD, 3], [UNKNOWN, null]] });
        await at.shows("今日", []);
        await at.column.getByText(NONE_TODAY, { exact: true }).waitFor();
        await sound(at, `${what} の0件`);
        await at.page.screenshot({ path: path.join(shots, `done-none-${what}.png`) });
        await at.press(at.choice("すべて"));
        await at.shows("すべて", [OLD, UNKNOWN]);
        assert.equal(await at.column.getByText(NONE_TODAY).count(), 0);
        const never = await open({ mobile, done: [] });
        await never.shows("今日", []);
        await never.column.getByText(EMPTY, { exact: true }).waitFor();
        assert.deepEqual([...at.errors, ...never.errors], []);
      }
    },
  };
}
