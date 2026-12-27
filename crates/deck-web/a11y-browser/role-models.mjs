// 「モデルと推論」の役割ごとの既定（#407）を、headless Chrome で、本物のサービスの受け口につないで通す。
//
// 使い方: node role-models.mjs <deck-web の出力先> <API のオリジン> <API のトークン>
// API は見本のサーバーに、トークンを設定したもの（dev_server --sample --token …）。既定を変えられるのは、画面を
// 開いている人だけなので、ログインしたのと同じ Cookie で開く。
//
// 見ること：選んで保存すると今の値とその出どころが変わる、読み直しても残る、外すと元に戻る、画面の印のない要求は
// 断られる、ほかの画面での変更を上書きしない、もう選んだ値になっていれば保存できたと言う、変えられない相手には
// 選ぶ欄を出さない、狭い画面ではみ出さない、axe の違反がない。
// 画面の写真を role-models/ に残す（見た目の確かめに使う）。

import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright-core";
import { serve } from "./run.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));
const axeSource = fs.readFileSync(createRequire(import.meta.url).resolve("axe-core/axe.min.js"), "utf8");
const TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];
const SHOTS = path.join(here, "role-models");
const PATH = "/v2/role-models";

async function main() {
  const [webDir, api, token] = process.argv.slice(2);
  if (!webDir || !api || !token) {
    console.error("使い方: node role-models.mjs <deck-web の出力先> <API のオリジン> <API のトークン>");
    process.exit(2);
  }
  fs.mkdirSync(SHOTS, { recursive: true });
  const web = serve(webDir, api);
  await new Promise((done) => web.listen(0, "127.0.0.1", done));
  const base = `http://127.0.0.1:${web.address().port}`;
  const browser = await chromium.launch({ executablePath: process.env.CHROME_PATH || undefined, args: ["--no-sandbox"] });

  async function open({ mobile = false, theme = "dark", change } = {}) {
    const context = await browser.newContext({
      viewport: mobile ? { width: 390, height: 844 } : { width: 1280, height: 900 },
      isMobile: mobile,
      hasTouch: mobile,
      reducedMotion: "reduce",
      locale: "ja-JP",
      timezoneId: "Asia/Tokyo",
    });
    await context.addCookies([{ name: "deck_token", value: token, url: base }]);
    const page = await context.newPage();
    page.setDefaultTimeout(30_000);
    const errors = [];
    page.on("pageerror", (error) => errors.push(String(error)));
    if (change) {
      await page.route(`**${PATH}`, async (route) => {
        const response = await route.fetch();
        await route.fulfill({ response, json: change(await response.json()) });
      });
    }
    await page.goto(`${base}/web/?theme=${theme}#/models`);
    const panel = page.getByRole("region", { name: "役割ごとの既定" });
    await panel.getByText(/^今は モデル/).first().waitFor();
    const role = (name) => ({
      row: panel.getByRole("listitem").filter({ has: page.getByText(name, { exact: true }) }),
      model: panel.getByLabel(`${name} のモデル`),
      effort: panel.getByLabel(`${name} の推論の強さ`),
      save: panel.getByRole("button", { name: `${name} の既定を保存` }),
    });
    return { page, panel, role, errors };
  }

  async function sound({ page, panel }, what) {
    const wide = await panel.evaluate((el) => el.scrollWidth - el.clientWidth);
    assert.ok(wide <= 1, `${what}：横に ${wide}px はみ出す`);
    await page.addScriptTag({ content: axeSource });
    const violations = await page.evaluate(
      async (tags) =>
        (await window.axe.run(document.querySelector('[aria-label="役割ごとの既定"]'), { runOnly: { type: "tag", values: tags } }))
          .violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join("、")}`),
      TAGS,
    );
    assert.deepEqual(violations, [], what);
  }

  const shot = ({ panel }, name) => panel.screenshot({ path: path.join(SHOTS, `${name}.png`) });

  const checks = {
    async "選んで保存すると、今の値と出どころが変わり、読み直しても残り、外すと戻る"() {
      const at = await open();
      const { page } = at;
      const { row, model, effort, save } = at.role("作業用");
      await row.getByText(/^今は モデル sonnet（組み込みの既定）/).waitFor();
      assert.ok(await save.isDisabled(), "変えるまで押せない");
      await model.selectOption("opus");
      await effort.selectOption("high");
      await sound(at, "選んだところ");
      await save.click();
      await row.getByText("今は モデル opus（画面で保存した値）・推論の強さ high").waitFor();
      await row.getByText("保存しました").waitFor();
      assert.ok(await save.isDisabled());
      assert.equal(await at.panel.getByText(/（画面で保存した値）/).count(), 1, "ほかの役割は変わらない");
      await sound(at, "保存したところ");
      await shot(at, "saved-dark");

      await page.reload();
      await row.getByText("今は モデル opus（画面で保存した値）・推論の強さ high").waitFor();
      assert.equal(await model.inputValue(), "opus");
      assert.equal(await effort.inputValue(), "high");
      await model.selectOption({ label: "指定しない：sonnet（組み込みの既定）" });
      await effort.selectOption({ label: "Claude Code の既定" });
      await save.click();
      await row.getByText(/^今は モデル sonnet（組み込みの既定）/).waitFor();
      assert.deepEqual(at.errors, []);
    },
    async "狭い画面でも、はみ出さずに変えられる"() {
      const at = await open({ mobile: true, theme: "light" });
      const { row, model, save } = at.role("作業用");
      await model.selectOption("opus");
      await save.tap();
      await row.getByText(/^今は モデル opus（画面で保存した値）/).waitFor();
      await sound(at, "狭い画面");
      await shot(at, "saved-mobile-light");
      await model.selectOption("");
      await save.tap();
      await row.getByText(/^今は モデル sonnet（組み込みの既定）/).waitFor();
      assert.deepEqual(at.errors, []);
    },
    async "開いている間にほかの画面で変わっていたら、上書きせずに知らせ、もう一度押すと保存できる"() {
      const at = await open();
      const { row, model, effort, save } = at.role("会話用");
      await model.selectOption("haiku");
      const other = await open();
      const there = other.role("会話用");
      await there.effort.selectOption("high");
      await there.save.click();
      await there.row.getByText("保存しました").waitFor();

      await save.click();
      await row.getByText(/ほかの画面で変わっていたので、まだ保存していません/).waitFor();
      await row.getByText("今は モデル sonnet（組み込みの既定）・推論の強さ high").waitFor();
      assert.equal(await model.inputValue(), "haiku", "選んだ値は残る");
      await effort.selectOption("high");
      await save.click();
      await row.getByText("今は モデル haiku（画面で保存した値）・推論の強さ high").waitFor();
      await model.selectOption("");
      await effort.selectOption("");
      await save.click();
      await row.getByText("今は モデル sonnet（組み込みの既定）・推論の強さ Claude Code の既定").waitFor();
      assert.deepEqual([...at.errors, ...other.errors], []);
    },
    async "選んだ値にもうなっていれば、ほかの画面で選ばれていても、応答だけ落ちて押し直しても、保存できたと言う（#1686）"() {
      const at = await open();
      const { row, model, save } = at.role("会話用");
      const moved = row.getByText(/ほかの画面で変わっていた/);
      await model.selectOption("haiku");
      const other = await open();
      const there = other.role("会話用");
      await there.model.selectOption("haiku");
      await there.save.click();
      await there.row.getByText("保存しました").waitFor();
      await save.click();
      await row.getByText("保存しました").waitFor();
      assert.equal(await moved.count(), 0);
      await row.getByText(/^今は モデル haiku（画面で保存した値）/).waitFor();
      assert.ok(await save.isDisabled());

      // 保存は届き、応答だけが落ちる。
      let writes = 0;
      const cut = async (route) => {
        if (route.request().method() !== "POST") return route.fallback();
        writes += 1;
        await route.fetch();
        await route.abort("connectionreset");
      };
      await at.page.route(`**${PATH}`, cut);
      await model.selectOption("");
      await save.click();
      await row.getByText(/^保存できません：/).waitFor();
      assert.equal(await row.getByText("保存しました").count(), 0);
      await save.click();
      await row.getByText("保存しました").waitFor();
      assert.equal(await row.getByText(/^保存できません：/).count(), 0);
      await row.getByText(/^今は モデル sonnet（組み込みの既定）/).waitFor();
      assert.ok(await save.isDisabled());
      assert.equal(writes, 1, "もう届いている値は、送り直さない");
      assert.deepEqual([...at.errors, ...other.errors], []);
    },
    async "選んでいる間に別の役割を保存しても、ほかの画面での変更を上書きしない（#1686）"() {
      const at = await open();
      const chat = at.role("会話用");
      const work = at.role("作業用");
      await chat.model.selectOption("haiku");
      const other = await open();
      const there = other.role("会話用");
      await there.effort.selectOption("high");
      await there.save.click();
      await there.row.getByText("保存しました").waitFor();

      // 作業用の保存で、会話用の「今は…」も新しくなる。
      await work.model.selectOption("opus");
      await work.save.click();
      await work.row.getByText("保存しました").waitFor();
      const changed = chat.row.getByText("今は モデル sonnet（組み込みの既定）・推論の強さ high");
      await changed.waitFor();
      await chat.save.click();
      await chat.row.getByText(/ほかの画面で変わっていたので、まだ保存していません/).waitFor();
      await changed.waitFor();
      await other.page.reload();
      await there.row.getByText("今は モデル sonnet（組み込みの既定）・推論の強さ high").waitFor();
      assert.equal(await chat.model.inputValue(), "haiku", "選んだ値は残る");
      // 今の値を選ぶと保存は押せないので、「もう一度保存してください」を残さない。
      await chat.model.selectOption("");
      await chat.effort.selectOption("high");
      await chat.row.getByText(/ほかの画面で変わっていた/).waitFor({ state: "detached" });
      assert.ok(await chat.save.isDisabled());
      await chat.model.selectOption("haiku");
      await chat.effort.selectOption("");

      // 知らせたあとは、もう一度押すと保存できる。
      await chat.save.click();
      await chat.row.getByText("今は モデル haiku（画面で保存した値）・推論の強さ Claude Code の既定").waitFor();
      for (const { row, model, save } of [chat, work]) {
        await model.selectOption("");
        await save.click();
        await row.getByText("今は モデル sonnet（組み込みの既定）・推論の強さ Claude Code の既定").waitFor();
      }
      assert.deepEqual([...at.errors, ...other.errors], []);
    },
    async "保存できなかったら、わけを出して、選んだ値を残す"() {
      const at = await open();
      const { row, model, save } = at.role("作業用");
      await at.page.route(`**${PATH}`, (route) =>
        route.request().method() === "POST" ? route.abort("connectionrefused") : route.continue(),
      );
      await model.selectOption("opus");
      await save.click();
      await row.getByText(/^保存できません：/).waitFor();
      assert.equal(await model.inputValue(), "opus");
      assert.ok(await save.isEnabled(), "もう一度押せる");
      await row.getByText(/^今は モデル sonnet/).waitFor();
    },
    async "画面の印のない要求では、変えられない"() {
      const { page } = await open();
      const status = await page.evaluate(
        async (url) =>
          (await fetch(url, { method: "POST", headers: { "content-type": "application/json" }, body: '{"role":"work","model":"opus"}' })).status,
        PATH,
      );
      assert.equal(status, 403);
    },
    async "変えられない相手には、今の値だけを出す"() {
      for (const [change, why] of [
        [(shown) => ({ ...shown, read_only: "この画面からは変えられない" }), "この画面からは変えられない"],
        [(shown) => ({ ...shown, unreadable: true }), /^保存した既定（role-models\.json）を読めない/],
      ]) {
        const at = await open({ change });
        await at.panel.getByText(why).waitFor();
        assert.equal(await at.panel.getByText(/^今は モデル/).count(), 3);
        assert.equal(await at.panel.getByRole("combobox").count(), 0);
        await sound(at, String(why));
        assert.deepEqual(at.errors, []);
      }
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
