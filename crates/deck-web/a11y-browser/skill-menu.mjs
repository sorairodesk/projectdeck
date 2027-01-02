// 作業の会話の入力欄で「/」を打つと出す技能の一覧（#2431）を、headless Chrome で通す。
//
// 使い方: node skill-menu.mjs <deck-web の出力先> <API のオリジン>
// API は見本のサーバー（dev_server --sample）。見本のセッションは観測しているだけなので、応答を差し替えて
// Deck が起動した作業の会話に見せる。技能の一覧の応答もここで作り、送る要求は受けて中身を見る
// （本物の claude には渡さない）。
//
// 見ること：空の欄に「/」を打つと出て、打つと絞り込むこと、↑↓・Tab・Enter・クリック・指で入れて、焦点が欄に
// 残り、送らないこと、2回続けて開けること、Esc、IME の変換中と選べる候補がないときのキーは今までどおりなこと、
// まだない・0件・取得の失敗の1行、Codex・会話用の会話では何も変わらないこと、読み上げに渡す属性、axe の違反が
// ないこと。画面の写真を skill-menu/ に残す。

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
const SHOTS = path.join(here, "skill-menu");
const SESSION = "5a3e1c20-0000-4000-8000-000000000012";
const SKILLS = [
  { name: "code-review", description: "今の差分を見直す" },
  { name: "release-notes", description: "" },
  { name: "review", description: "PR を見直す" },
];
const MANY = Array.from({ length: 40 }, (_, n) => ({ name: `skill-${String(n).padStart(2, "0")}`, description: "長い一覧の1件。説明が長くても1行に収めて、画面の横にはみ出さないことを見る" }));
const ready = (skills = SKILLS) => ({ json: { session: SESSION, state: "ready", skills } });

async function main() {
  const [webDir, api] = process.argv.slice(2);
  if (!webDir || !api) {
    console.error("使い方: node skill-menu.mjs <deck-web の出力先> <API のオリジン>");
    process.exit(2);
  }
  fs.mkdirSync(SHOTS, { recursive: true });
  const web = serve(webDir, api);
  await new Promise((done) => web.listen(0, "127.0.0.1", done));
  const base = `http://127.0.0.1:${web.address().port}`;
  const browser = await chromium.launch({ executablePath: process.env.CHROME_PATH || undefined, args: ["--no-sandbox"] });

  /// 会話を開く。`skills` は一覧の要求への答え（並びなら順に答え、尽きたら最後のものを返す）。
  async function open({ mobile = false, theme = "dark", role = "work", provider = "claude_code", skills = ready() } = {}) {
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
    const asked = [];
    page.on("pageerror", (error) => errors.push(String(error)));
    const own = (session) => {
      session.ownership = { kind: "owned", data: { pid: 1 } };
      session.state = "idle";
      session.role = role;
      session.provider = provider;
    };
    await page.route(/\/v2\/state(\?|$)/, async (route) => {
      const response = await route.fetch();
      const snapshot = await response.json();
      snapshot.sessions.filter(({ id }) => id === SESSION).forEach(own);
      await route.fulfill({ response, json: snapshot });
    });
    await page.route(new RegExp(`/v2/sessions/${SESSION}$`), async (route) => {
      const response = await route.fetch();
      const body = await response.json();
      own(body.session);
      await route.fulfill({ response, json: body });
    });
    await page.route(new RegExp(`/v2/sessions/${SESSION}/skills$`), (route) => {
      asked.push(route.request().method());
      return route.fulfill(Array.isArray(skills) ? skills[Math.min(asked.length, skills.length) - 1] : skills);
    });
    await page.route(new RegExp(`/v2/sessions/${SESSION}/messages$`), (route) => {
      if (route.request().method() !== "POST") return route.fallback();
      sent.push(route.request().postDataJSON());
      return route.fulfill({ json: { queued: false, duplicate: false } });
    });
    await page.goto(`${base}/web/?theme=${theme}#/sessions/${SESSION}`);
    const field = page.getByRole("textbox", { name: provider === "codex" ? "Codex に送る文" : "Claude に送る文" });
    await field.waitFor();
    return { page, field, errors, sent, asked };
  }

  const menu = ({ page }) => page.locator('[data-ui="skill-menu"]');
  const options = (at) => menu(at).getByRole("option");
  const names = (at) => menu(at).locator(".skill-name").allInnerTexts();
  const status = ({ page }) => page.locator('[data-ui="skill-menu-status"]');
  const focused = ({ field }) => field.evaluate((el) => el === document.activeElement);
  const press = ({ page }, key) => page.keyboard.press(key);
  const type = ({ page }, text) => page.keyboard.type(text);
  const settled = async (check, what) => {
    for (let n = 0; n < 100; n += 1) {
      if (await check()) return;
      await new Promise((done) => setTimeout(done, 50));
    }
    throw new Error(`${what}にならない`);
  };

  /// 選んでいる項目が1つで、欄の `aria-activedescendant` がそれを指しているか。返すのはその名前。
  async function chosen(at) {
    const on = menu(at).locator('[role="option"][aria-selected="true"]');
    assert.equal(await on.count(), 1);
    assert.equal(await at.field.getAttribute("aria-activedescendant"), await on.getAttribute("id"));
    assert.equal(await at.field.getAttribute("aria-controls"), await menu(at).getAttribute("id"));
    return on.locator(".skill-name").innerText();
  }

  /// 欄を空にして「/」を打ち直し、一覧が出るのを待つ。
  async function reopen(at) {
    await at.field.fill("");
    await at.field.focus();
    await type(at, "/");
    await options(at).first().waitFor();
  }

  /// 欄が何も出さず、読み上げの属性も付けていないか。
  async function silent(at) {
    assert.equal(await menu(at).count(), 0);
    assert.equal((await status(at).allInnerTexts()).join("").trim(), "");
    for (const name of ["aria-controls", "aria-activedescendant", "aria-autocomplete"]) {
      assert.equal(await at.field.getAttribute(name), null, name);
    }
  }

  /// 欄の axe の違反と、画面の横のはみ出しがないことを見る。
  async function sound({ page }, what) {
    const wide = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    assert.ok(wide <= 1, `${what}：横に ${wide}px はみ出す`);
    await page.addScriptTag({ content: axeSource });
    const violations = await page.evaluate(
      async (tags) =>
        (await window.axe.run({ include: [[".composer-field"]] }, { runOnly: { type: "tag", values: tags } }))
          .violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join("、")}`),
      TAGS,
    );
    assert.deepEqual(violations, [], what);
  }

  /// IME が変換中に出すキー。欄が受け取らなければ `true`。
  const composing = ({ field }, key, init) =>
    field.evaluate((el, event) => el.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...event })), { key, ...init });

  const checks = {
    async "空の欄に「/」を打つと出て、打つと絞り込み、↑↓で切り替える"() {
      const at = await open();
      await at.field.focus();
      await type(at, "a/");
      await silent(at);
      assert.deepEqual(at.asked, []);
      await reopen(at);
      assert.deepEqual(await names(at), ["/code-review", "/release-notes", "/review"]);
      assert.equal(await chosen(at), "/code-review");
      assert.match(await status(at).innerText(), /技能 3件/);
      await sound(at, "一覧");
      await at.page.screenshot({ path: path.join(SHOTS, "list-desktop-dark.png") });
      await type(at, "REV");
      assert.deepEqual(await names(at), ["/review", "/code-review"]);
      assert.equal(await chosen(at), "/review");
      await press(at, "ArrowDown");
      assert.equal(await chosen(at), "/code-review");
      await press(at, "ArrowDown");
      assert.equal(await chosen(at), "/review");
      await press(at, "ArrowUp");
      assert.equal(await chosen(at), "/code-review");
      assert.equal(await at.field.inputValue(), "/REV");
      assert.deepEqual(at.errors, []);
    },
    async "Enter・Tab・クリックで入れ、焦点は欄に残り、送らない。続けて何度でも開ける"() {
      const at = await open();
      for (const [round, put] of [
        () => press(at, "Enter"),
        () => press(at, "Tab"),
        () => options(at).first().click(),
      ].entries()) {
        await reopen(at);
        await put();
        await menu(at).waitFor({ state: "detached" });
        assert.equal(await at.field.inputValue(), "/code-review ");
        await settled(() => focused(at), "欄に焦点がある状態");
        await type(at, "直して");
        assert.equal(await at.field.inputValue(), "/code-review 直して");
        await silent(at);
        // 打ち始めるたびに取り直す。
        await settled(() => at.asked.length === round + 1, `${round + 1}回目の取り直し`);
      }
      assert.deepEqual(at.sent, []);
      assert.deepEqual(at.errors, []);
    },
    async "指で触っても入り、送らない"() {
      for (const theme of ["dark", "light"]) {
        const at = await open({ mobile: true, theme });
        await reopen(at);
        assert.ok((await menu(at).boundingBox()).y >= 0, "一覧が画面の上へはみ出す");
        await sound(at, `狭い画面の一覧（${theme}）`);
        await at.page.screenshot({ path: path.join(SHOTS, `list-mobile-${theme}.png`) });
        await options(at).nth(2).tap();
        await menu(at).waitFor({ state: "detached" });
        assert.equal(await at.field.inputValue(), "/review ");
        assert.equal(await focused(at), true);
        assert.deepEqual(at.sent, []);
        assert.deepEqual(at.errors, []);
      }
    },
    async "IME の変換中のキーは受け取らない"() {
      const at = await open();
      await reopen(at);
      for (const key of ["Tab", "Enter", "ArrowDown", "ArrowUp", "Escape"]) {
        assert.equal(await composing(at, key, { isComposing: true }), true, key);
        // Safari は確定の Enter を keyCode だけで知らせることがある。
        assert.equal(await composing(at, key, { keyCode: 229 }), true, `${key}（229）`);
      }
      assert.equal(await at.field.inputValue(), "/");
      assert.equal(await chosen(at), "/code-review");
      // 変換していないキーは受け取る。
      assert.equal(await composing(at, "ArrowDown", {}), false);
      assert.equal(await chosen(at), "/release-notes");
      assert.deepEqual(at.errors, []);
    },
    async "Esc で閉じ、閉じたあとと焦点が外れた間は今までどおり"() {
      const at = await open();
      await reopen(at);
      await press(at, "Escape");
      await menu(at).waitFor({ state: "detached" });
      await type(at, "re");
      await silent(at);
      await press(at, "Enter");
      assert.equal(await at.field.inputValue(), "/re\n");
      await reopen(at);
      await at.field.blur();
      await menu(at).waitFor({ state: "detached" });
      await at.field.focus();
      await options(at).first().waitFor();
      // Shift+Tab は焦点の移動のまま。
      await press(at, "Shift+Tab");
      assert.equal(await focused(at), false);
      assert.equal(await at.field.inputValue(), "/");
      assert.deepEqual(at.errors, []);
    },
    async "合うものがないときは1行出し、Enter は改行、Tab は焦点の移動のまま"() {
      const at = await open();
      await reopen(at);
      await type(at, "zzz");
      await status(at).getByText("合う技能はありません").waitFor();
      assert.equal(await menu(at).count(), 0);
      await sound(at, "合うものがない");
      await press(at, "Enter");
      assert.equal(await at.field.inputValue(), "/zzz\n");
      await at.field.fill("");
      await type(at, "/zzz");
      await press(at, "Tab");
      assert.equal(await focused(at), false);
      assert.deepEqual(at.errors, []);
    },
    async "Ctrl+Enter は一覧が出ていても送る"() {
      const at = await open();
      await reopen(at);
      await type(at, "re");
      await press(at, "Control+Enter");
      await settled(() => at.sent.length === 1, "送った状態");
      assert.equal(at.sent[0].text, "/re");
      assert.equal(await at.field.inputValue(), "");
      await silent(at);
      assert.deepEqual(at.errors, []);
    },
    async "戻した下書きの「/」では出さない"() {
      const at = await open();
      await reopen(at);
      await type(at, "rev");
      await at.page.evaluate(() => void (location.hash = "#/attention"));
      await at.field.waitFor({ state: "detached" });
      await at.page.evaluate((id) => void (location.hash = `#/sessions/${id}`), SESSION);
      await at.field.waitFor();
      assert.equal(await at.field.inputValue(), "/rev");
      await at.field.focus();
      await silent(at);
      assert.deepEqual(at.errors, []);
    },
    async "まだない・0件・取得の失敗は1行出し、入力と送信は今までどおり"() {
      for (const [skills, text, shot] of [
        [{ json: { session: SESSION, state: "not_yet", skills: [] } }, "技能の一覧はまだありません", "not-yet"],
        [ready([]), "この会話で使える技能はありません", "empty"],
        [{ status: 500, json: { kind: "internal", message: "失敗" } }, "技能の一覧を読めませんでした", "failed"],
      ]) {
        const at = await open({ skills });
        await at.field.focus();
        await type(at, "/");
        await status(at).getByText(text).waitFor();
        assert.equal(await menu(at).count(), 0);
        await at.page.screenshot({ path: path.join(SHOTS, `${shot}.png`) });
        await press(at, "Enter");
        await type(at, "続き");
        assert.equal(await at.field.inputValue(), "/\n続き");
        await press(at, "Control+Enter");
        await settled(() => at.sent.length === 1, "送った状態");
        assert.equal(at.sent[0].text, "/\n続き");
        assert.deepEqual(at.errors, []);
      }
    },
    async "取り直しに失敗しても、前の一覧が出たままで、選んで入れられる"() {
      const at = await open({ skills: [ready(), { status: 500, json: { kind: "internal", message: "失敗" } }] });
      await reopen(at);
      const again = at.page.waitForResponse((response) => response.url().endsWith("/skills") && response.status() === 500);
      await reopen(at);
      await (await again).finished();
      // 失敗を受けた画面が描き直すのを待つ。
      await at.page.waitForTimeout(500);
      assert.equal(at.asked.length, 2);
      assert.deepEqual(await names(at), ["/code-review", "/release-notes", "/review"]);
      assert.equal((await status(at).innerText()).includes("読めませんでした"), false);
      await press(at, "ArrowDown");
      await press(at, "Enter");
      await menu(at).waitFor({ state: "detached" });
      assert.equal(await at.field.inputValue(), "/release-notes ");
      assert.deepEqual(at.sent, []);
      assert.deepEqual(at.errors, []);
    },
    async "プレビューの間は一覧を隠し、編集に戻しても文は変わらず、キーは今までどおり"() {
      const at = await open();
      const tool = (name) => at.page.locator(".composer-field").getByRole("button", { name, exact: true });
      const before = await tool("プレビュー").boundingBox();
      await reopen(at);
      await type(at, "re");
      // 一覧は重ねて出すので、下のボタンは動かない（動くと、押したクリックが空振りする）。
      assert.deepEqual(await tool("プレビュー").boundingBox(), before);
      await tool("プレビュー").click();
      await menu(at).waitFor({ state: "hidden" });
      await tool("編集に戻る").click();
      assert.equal(await at.field.inputValue(), "/re");
      // 欄に戻ると一覧がまた出て、↑↓と Esc が効く。
      await at.field.focus();
      await options(at).first().waitFor();
      await press(at, "ArrowDown");
      assert.equal(await chosen(at), "/review");
      await press(at, "Escape");
      await menu(at).waitFor({ state: "detached" });
      // 閉じたあとの Enter と Tab は、改行と焦点の移動。
      await press(at, "End");
      await press(at, "Enter");
      assert.equal(await at.field.inputValue(), "/re\n");
      await press(at, "Tab");
      assert.equal(await focused(at), false);
      assert.deepEqual(at.sent, []);
      assert.deepEqual(at.errors, []);
    },
    async "not_offered・会話用・Codex の会話では何も変わらない"() {
      for (const [opening, asks] of [
        [{ skills: { json: { session: SESSION, state: "not_offered", skills: [] } } }, 1],
        [{ role: "chat" }, 0],
        [{ provider: "codex" }, 0],
      ]) {
        const at = await open(opening);
        await at.field.focus();
        await type(at, "/");
        await at.page.waitForTimeout(500);
        assert.equal(at.asked.length, asks);
        await silent(at);
        await press(at, "Enter");
        assert.equal(await at.field.inputValue(), "/\n");
        await press(at, "Tab");
        assert.equal(await focused(at), false);
        assert.deepEqual(at.errors, []);
      }
    },
    async "長い一覧は中を送り、選んだ項目が見える"() {
      const at = await open({ skills: ready(MANY) });
      await reopen(at);
      const visible = () =>
        menu(at).evaluate((list) => {
          const on = list.querySelector('[aria-selected="true"]').getBoundingClientRect();
          const box = list.getBoundingClientRect();
          return on.top >= box.top - 1 && on.bottom <= box.bottom + 1;
        });
      await press(at, "ArrowUp");
      assert.equal(await chosen(at), "/skill-39");
      assert.equal(await visible(), true);
      await press(at, "ArrowDown");
      assert.equal(await chosen(at), "/skill-00");
      assert.equal(await visible(), true);
      assert.ok((await menu(at).boundingBox()).y >= 0, "一覧が画面の上へはみ出す");
      await sound(at, "長い一覧");
      await at.page.screenshot({ path: path.join(SHOTS, "long-desktop-dark.png") });
      assert.deepEqual(at.errors, []);
    },
  };

  const failed = [];
  for (const [name, check] of Object.entries(checks)) {
    try {
      await check();
      console.log(`ok ${name}`);
    } catch (error) {
      failed.push(name);
      console.log(`NG ${name}\n${error.stack ?? error}`);
    } finally {
      await Promise.all(browser.contexts().map((context) => context.close()));
    }
  }
  await browser.close();
  web.close();
  web.closeAllConnections();
  // 通ったときも終わらせる。中継の接続が残ると node が終わらず、CI の job が時間切れになる。
  process.exit(failed.length ? 1 : 0);
}

main().catch((error) => {
  console.error(error);
  process.exit(1);
});
