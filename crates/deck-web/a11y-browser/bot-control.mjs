// bot の一時停止と再開（#773）を、headless Chrome で、本物のサービスの受け口につないで通す。
//
// 使い方: node bot-control.mjs <deck-web の出力先> <API のオリジン> <API のトークン>
// API は見本のサーバーに、トークンを設定したもの（dev_server --sample --token …）。見本の bot の作業は、止めてから
// 8秒ほどで終わるので、「止めている途中」も見える（support/sample.rs の run_a_bot）。
//
// 見ること：止める→途中→停止済み→再開が画面だけでできる、キーボードだけでもできる、二度押しで要求は1つ、別の端末が
// 先に止めたとき、通信が切れたとき、取り消したあとに残る保護、操作できない画面、狭い画面ではみ出さないこと、axe の違反が
// ないこと。画面の写真を bot-control/ に残す（見た目の確かめに使う）。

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
const SHOTS = path.join(here, "bot-control");
const PATH = "/v2/bot-control";

const ui = (name) => `[data-ui="bot-control-${name}"]`;

async function main() {
  const [webDir, api, token] = process.argv.slice(2);
  if (!webDir || !api || !token) {
    console.error("使い方: node bot-control.mjs <deck-web の出力先> <API のオリジン> <API のトークン>");
    process.exit(2);
  }
  fs.mkdirSync(SHOTS, { recursive: true });
  const web = serve(webDir, api);
  await new Promise((done) => web.listen(0, "127.0.0.1", done));
  const base = `http://127.0.0.1:${web.address().port}`;
  const browser = await chromium.launch({ executablePath: process.env.CHROME_PATH || undefined, args: ["--no-sandbox"] });

  // ---- 画面の外（別の端末）からの操作 ----

  const headers = { authorization: `Bearer ${token}`, "content-type": "application/json" };
  const status = async () => (await fetch(`${api}${PATH}`, { headers })).json();
  let sent = 0;
  async function send(command) {
    const { revision } = await status();
    sent += 1;
    const body = JSON.stringify({ request_id: `mjs-${process.pid}-${sent}`, expected_revision: revision, ...command });
    return fetch(`${api}${PATH}`, { method: "POST", headers, body });
  }
  const pause = () => send({ op: "pause", handoff_mode: "none" });
  const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
  async function until(what, check) {
    for (let n = 0; n < 200; n += 1) {
      if (await check()) return;
      await sleep(200);
    }
    throw new Error(`${what}にならない：${JSON.stringify(await status())}`);
  }
  const phase = (wanted) => until(wanted, async () => (await status()).phase === wanted);
  /// bot が動いていて、残った保護もなく、見本の作業が始まっているところから始める。
  async function running() {
    await until("動いている状態", async () => {
      const now = await status();
      if (now.phase === "running" && now.unresolved === undefined) return true;
      if (now.phase === "paused") await send({ op: "resume", confirm: true });
      for (const held of now.phase === "running" ? now.unresolved : []) {
        await send({ op: "resolve_local_hold", hold_id: held.item_id, stop_generation: held.origin_generation, evidence_ref: "見本の後片付け" });
      }
      return false;
    });
    await sleep(1000);
  }

  // ---- 画面 ----

  async function open({ mobile = false, theme = "dark", change, answer } = {}) {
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
    const posts = [];
    page.on("pageerror", (error) => errors.push(String(error)));
    page.on("request", (request) => {
      if (request.method() === "POST" && request.url().endsWith(PATH)) posts.push(request.postDataJSON());
    });
    if (change) {
      await page.route(`**${PATH}`, async (route) => {
        if (route.request().method() !== "GET") {
          return answer ? route.fulfill({ json: await answer(route.request().postDataJSON()) }) : route.continue();
        }
        const response = await route.fetch();
        return route.fulfill({ response, json: change(await response.json()) });
      });
    }
    const read = page.waitForResponse((response) => response.url().endsWith(PATH));
    await page.goto(`${base}/web/?theme=${theme}#/projects/shop`);
    await read;
    // 狭い画面では、最初の列のカードが隠れていることがある。見えているものが1つ出るのを待つ。
    await page.locator('[data-ui="work-card"]:visible').first().waitFor();
    await page.evaluate(() => document.fonts.ready);
    const at = { page, errors, posts, panel: page.locator(ui("panel")), band: page.locator(ui("band")) };
    at.press = (locator) => (mobile ? locator.tap() : locator.click());
    at.show = async () => {
      await at.press(page.locator(ui("button")));
      await at.panel.waitFor();
    };
    at.headline = (text) => at.panel.locator(ui("headline")).getByText(text, { exact: true }).waitFor();
    return at;
  }

  const button = (at, name) => at.getByRole("button", { name, exact: true });
  const shot = ({ page }, name) => page.screenshot({ path: path.join(SHOTS, `${name}.png`) });

  /// 確かめの文を出してすぐの押し（二度押しの2回目）は送られないので、人が読む間だけ待つ。
  const reading = () => sleep(800);

  /// 欄と帯の中の axe の違反と、横のはみ出しがないことを見る。
  async function sound({ page, panel }, what) {
    const wide = await panel.evaluate((el) => el.scrollWidth - el.clientWidth);
    assert.ok(wide <= 1, `${what}：欄が横に ${wide}px はみ出す`);
    const body = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    assert.ok(body <= 1, `${what}：画面が横に ${body}px はみ出す`);
    const covered = await page.evaluate((mark) => {
      const [band, tools] = [document.querySelector(mark), document.querySelector(".top")].map((el) => el?.getBoundingClientRect());
      return Boolean(band && tools && band.right > tools.left + 1 && band.left < tools.right && band.bottom > tools.top && band.top < tools.bottom);
    }, ui("band"));
    assert.equal(covered, false, `${what}：帯が右上の道具に重なる`);
    await page.addScriptTag({ content: axeSource });
    const violations = await page.evaluate(
      async ({ tags, marks }) => {
        const found = [];
        for (const mark of marks) {
          const part = document.querySelector(mark);
          if (!part) continue;
          const { violations } = await window.axe.run(part, { runOnly: { type: "tag", values: tags } });
          found.push(...violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join("、")}`));
        }
        return found;
      },
      { tags: TAGS, marks: [ui("panel"), ui("band")] },
    );
    assert.deepEqual(violations, [], what);
  }

  /// 止める→途中→停止済み→再開を通し、それぞれの写真を残す。
  async function wholeWay(options, suffix) {
    await running();
    const at = await open(options);
    const { page, panel, band, press, headline } = at;
    assert.equal(await band.count(), 0);
    await at.show();
    await headline("bot は動いています");
    await press(button(panel, "bot を止める…"));
    await panel.getByText("止まるもの", { exact: true }).waitFor();
    await panel.getByText(/^あなたが画面から始める作業と、あなたの会話/).waitFor();
    assert.equal(at.posts.length, 0, "確かめの前に送った");
    await panel.getByLabel("メモ（書かなくてもよい）").fill("PR を手で直す");
    await sound(at, "止める前の確かめ");
    await shot(at, `1-before-${suffix}`);

    const stop = button(panel, "止める");
    await reading();
    if (options.mobile) await stop.tap();
    else await stop.dblclick();
    await headline("bot を止めています");
    assert.equal(new URL(page.url()).hash, "#/projects/shop", "2回目が、欄の下の看板を押した");
    await band.getByText("bot を止めています", { exact: true }).waitFor();
    await panel.getByText("停止中になるのを妨げているもの（1 件）").waitFor();
    await panel.getByText("メモ：PR を手で直す").waitFor();
    assert.equal(at.posts.length, 1, "二度押しで2つ送った");
    await sound(at, "止めている途中");
    await shot(at, `2-pausing-${suffix}`);

    await headline("bot は停止中です");
    await panel.getByText(/、画面 から止めました。$/).waitFor();
    await panel.getByText(/^止まるのは bot だけです。/).waitFor();
    await sound(at, "停止中");
    await shot(at, `3-paused-${suffix}`);
    // 欄を閉じても、ほかの画面へ移っても、帯は残る。
    await press(button(panel, "閉じる"));
    await page.evaluate(() => { window.location.hash = "#/"; });
    await band.getByText("bot は停止中です", { exact: true }).waitFor();
    await band.getByText(/から）$/).waitFor();
    await shot(at, `4-paused-home-${suffix}`);

    await press(band.getByRole("button"));
    await press(button(panel, "再開する…"));
    await panel.getByText(/^Deck の外で進めている作業/).waitFor();
    await sound(at, "再開の確かめ");
    await shot(at, `5-resume-${suffix}`);
    await reading();
    await press(button(panel, "再開する"));
    await headline("bot は動いています");
    await band.waitFor({ state: "detached" });
    await shot(at, `6-resumed-${suffix}`);
    assert.deepEqual(at.posts.map((p) => p.op), ["pause", "resume"]);
    assert.deepEqual(at.errors, []);
  }

  const checks = {
    async "止める→途中→停止済み→再開を、画面だけで通す"() {
      await wholeWay({}, "dark");
    },
    async "狭い画面でも、はみ出さずに通せる"() {
      await wholeWay({ mobile: true, theme: "light" }, "mobile-light");
    },
    async "キーボードだけで止めて、再開できる"() {
      await running();
      const at = await open();
      const { page, panel, band } = at;
      const active = () => page.evaluate(() => {
        const el = document.activeElement;
        return el?.getAttribute("data-ui") ?? (el?.className || el?.tagName.toLowerCase());
      });
      /// Tab で `wanted` まで進む。
      async function tabTo(wanted) {
        for (let n = 0; n < 200; n += 1) {
          if ((await active()) === wanted) return;
          await page.keyboard.press("Tab");
        }
        throw new Error(`${wanted} にたどり着けない（今は ${await active()}）`);
      }
      const focusOn = (wanted) => until(`焦点が ${wanted}`, async () => (await active()) === wanted);
      const TITLE = "bot-control-title";
      const CONFIRM = "bot-control-confirm-title";

      await tabTo("bot-control-button");
      await page.keyboard.press("Enter");
      await focusOn(TITLE);
      await tabTo("bot-control-ask");
      await page.keyboard.press("Enter");
      await focusOn(CONFIRM);
      // 「やめる」と Esc で戻れて、焦点は迷子にならない。
      await reading();
      await tabTo("bot-control-decline");
      await page.keyboard.press("Enter");
      await focusOn(TITLE);
      await page.keyboard.press("Escape");
      await panel.waitFor({ state: "detached" });
      assert.equal(await active(), "bot-control-button");

      await page.keyboard.press("Enter");
      await tabTo("bot-control-ask");
      await page.keyboard.press("Enter");
      await focusOn(CONFIRM);
      await reading();
      await tabTo("bot-control-send");
      await page.keyboard.press("Enter");
      await at.headline("bot を止めています");
      await focusOn(TITLE);
      await at.headline("bot は停止中です");
      await page.keyboard.press("Escape");
      await panel.waitFor({ state: "detached" });

      // 帯から開いたら、閉じると帯へ戻る。
      await tabTo("bot-control-band-open");
      await page.keyboard.press("Space");
      await focusOn(TITLE);
      await page.keyboard.press("Escape");
      await panel.waitFor({ state: "detached" });
      assert.equal(await active(), "bot-control-band-open");
      await page.keyboard.press("Enter");
      await tabTo("bot-control-ask");
      await page.keyboard.press("Enter");
      await focusOn(CONFIRM);
      await reading();
      await tabTo("bot-control-send");
      await page.keyboard.press("Enter");
      await at.headline("bot は動いています");
      await band.waitFor({ state: "detached" });
      await page.keyboard.press("Escape");
      await panel.waitFor({ state: "detached" });
      assert.equal(await active(), "bot-control-button", "帯が消えていたら、上のボタンへ");
      assert.deepEqual(at.errors, []);
    },
    async "別の端末が先に止めていたら、重ねて止めずに今の状態を出す"() {
      await running();
      const at = await open();
      await at.show();
      await at.press(button(at.panel, "bot を止める…"));
      await at.panel.getByText("止まるもの", { exact: true }).waitFor();
      assert.equal((await pause()).status, 200);
      await reading();
      await at.press(button(at.panel, "止める"));
      await at.panel.getByText(/^ほかの操作が先に入ったので、行いませんでした。/).waitFor();
      await at.panel.locator(ui("ask")).getByText("停止を取り消す…").waitFor();
      assert.equal(at.posts.length, 1);
      assert.deepEqual(at.errors, []);
    },
    async "欄の外を押すと、下にあるものを動かさずに閉じる"() {
      await running();
      const at = await open();
      const { page, panel } = at;
      await at.show();
      await at.press(button(panel, "bot を止める…"));
      const card = await page.locator('[data-ui="work-card"]:visible').first().boundingBox();
      await reading();
      await page.mouse.click(card.x + 10, card.y + card.height / 2);
      await panel.waitFor({ state: "detached" });
      assert.equal(new URL(page.url()).hash, "#/projects/shop");
      // 開き直すと、確かめは初めから。
      await at.show();
      await at.headline("bot は動いています");
      assert.equal(await panel.locator(ui("send")).count(), 0);
      assert.equal(at.posts.length, 0);
      assert.deepEqual(at.errors, []);
    },
    async "通信が切れたら成功と言わず、確かめられるまで押せない"() {
      await running();
      const at = await open();
      const { page, panel, band } = at;
      await at.show();
      await at.press(button(panel, "bot を止める…"));
      await page.route(`**${PATH}`, (route) => route.abort());
      await reading();
      await at.press(button(panel, "止める"));
      await panel.getByText(/^bot を止める操作が届いたか分かりません。/).waitFor();
      await panel.getByText(/^bot の状態は未確認です。最後に確かめたのは /).waitFor();
      assert.equal(await panel.locator(ui("ask")).count(), 0);
      await band.getByText("bot を止める操作が届いたか分かりません", { exact: true }).waitFor();
      await sound(at, "届いたか分からない");
      await shot(at, "7-unsure-dark");
      // つながったら、同じ要求をもう1度送れる。サービスには1度しか入らない。
      await page.unroute(`**${PATH}`);
      await at.press(button(panel, "bot を止める…"));
      await reading();
      await at.press(button(panel, "止める"));
      await at.headline("bot を止めています");
      assert.equal(at.posts.length, 2);
      assert.deepEqual(at.posts[0], at.posts[1]);
      await phase("paused");

      // 止まっている間に読めなくなったら、「停止中」とは言い切らない。
      await at.headline("bot は停止中です");
      await page.route(`**${PATH}`, (route) => route.abort());
      await page.evaluate(() => window.dispatchEvent(new Event("online")));
      await band.getByText("bot の状態は未確認です", { exact: true }).waitFor();
      assert.equal(await panel.locator(ui("ask")).count(), 0);
      await shot(at, "8-unconfirmed-dark");
      assert.deepEqual(at.errors, []);
    },
    async "取り消すと残る範囲を先に見せ、残っている間は動いていると言わない"() {
      await running();
      const at = await open();
      const { panel, band } = at;
      assert.equal((await pause()).status, 200);
      await until("妨げている項目がある状態", async () => ((await status()).unresolved ?? []).length > 0);
      await at.show();
      // 二度押しの2回目が、同じ場所に来た送るボタンに当たっても、読む前に送らない。
      await button(panel, "停止を取り消す…").dblclick();
      await panel.getByText(/^取り消しても、Deck 全体 では bot は止まったまま/).waitFor();
      await panel.getByText(/^Deck の外の作業を、まだ始めていないこと/).waitFor();
      await shot(at, "9-cancel-dark");
      await reading();
      assert.equal(at.posts.length, 0, "確かめの文を出した二度押しで送った");
      await button(panel, "取り消す").waitFor();
      await at.press(button(panel, "取り消す"));
      await band.getByText("bot は、止めたのを取り消したあとも、Deck 全体で止まったままです", { exact: true }).waitFor();
      await panel.getByText("残っている保護（1 件）").waitFor();
      await sound(at, "取り消したあとに残った保護");
      await shot(at, "10-held-dark");
      // 見本の作業（止めてから8秒で終わる）が終わったら、画面から解ける。
      await sleep(9000);
      await at.press(button(panel, "保護を解く…"));
      assert.equal(await button(panel, "解く").isDisabled(), true, "何を確かめたかを書く前に押せる");
      await panel.getByLabel("何を確かめたか（記録に残ります）").fill("会話が終わったのを見た");
      await reading();
      await sound(at, "保護を解く確かめ");
      await shot(at, "11-release-dark");
      await at.press(button(panel, "解く"));
      await panel.getByText("保護を解きました。", { exact: true }).waitFor();
      await at.headline("bot は動いています");
      await band.waitFor({ state: "detached" });
      assert.deepEqual(at.errors, []);
    },
    async "結果の分からない書き込みは、今の状態を見てから閉じる"() {
      await running();
      // 見本には GitHub への書き込みがないので、応答だけを作る。
      const minutes = (n) => new Date(Date.now() + n * 60_000).toISOString();
      let seen;
      let left = true;
      const sent = [];
      const write = () => ({
        code: "bot_pause_handoff_unresolved",
        target: "op-1",
        scope: { kind: "repo_all", repo: "example/shop" },
        detail: "PR #15 の label:remove:queue は、終わったと確かめる方法がない",
        item_id: "item-91",
        origin_generation: 1,
        closing: { operation_id: "op-1", risk: "閉じたあとに遅れて届くと、ラベルが変わる", not_before: minutes(-1), ...(seen && { seen }) },
      });
      const change = (now) => ({ ...now, unresolved: left ? [write()] : [] });
      for (const [options, suffix] of [[{}, "dark"], [{ mobile: true, theme: "light" }, "mobile-light"]]) {
        seen = undefined;
        left = true;
        sent.length = 0;
        const answer = (command) => {
          sent.push(command);
          if (command.confirm) left = false;
          else seen = { at: minutes(0), text: "PR #15（開いている、自動マージは無効、ラベル：なし）", failed: false, until: minutes(10) };
          return {};
        };
        const at = await open({ ...options, change, answer });
        const { panel } = at;
        await at.show();
        await panel.getByText("残っている保護（1 件）").waitFor();
        await at.press(button(panel, "GitHub の今の状態を見る"));
        await panel.getByText(/に見た今の状態：PR #15/).waitFor();
        await sound(at, "見たあと");
        await shot(at, `12-write-seen-${suffix}`);
        await reading();
        await at.press(button(panel, "確かめて閉じる…"));
        await panel.getByText("この書き込みを、確かめたものとして閉じますか", { exact: true }).waitFor();
        await panel.getByLabel("何を確かめたか（記録に残ります）").fill("PR の画面でラベルを見た");
        await sound(at, "閉じる前の確かめ");
        await shot(at, `13-write-close-${suffix}`);
        await reading();
        await at.press(button(panel, "閉じる").first());
        await panel.getByText("書き込みを閉じました。", { exact: true }).waitFor();
        assert.deepEqual(sent.map((c) => [c.op, c.confirm, c.evidence_ref]), [
          ["resolve_handoff", false, undefined],
          ["resolve_handoff", true, "PR の画面でラベルを見た"],
        ]);
        assert.deepEqual(at.errors, []);
      }
    },
    async "残った保護から会話へ移れ、開いた残りの一覧は描き直しても閉じない"() {
      await running();
      // 会話の画面があるものは、見本の1つ目を使う。残りは応答だけを作る。
      const session = (await (await fetch(`${api}/v2/state`, { headers })).json()).sessions[0].id;
      let count = 7;
      const change = (now) => ({
        ...now,
        unresolved: Array.from({ length: count }, (_, n) => ({
          code: "bot_pause_manual_hold_required",
          target: session,
          scope: { kind: "instance_all" },
          detail: "x",
          item_id: `item-${n}`,
          origin_generation: 1,
          sessions: [session],
          outside: [session],
        })),
      });
      const at = await open({ mobile: true, theme: "light", change });
      const { page, panel } = at;
      await at.show();
      await panel.getByText("残りの 2 件も見る").click();
      count = 8;
      await page.evaluate(() => window.dispatchEvent(new Event("online")));
      await panel.getByText("残りの 3 件も見る").waitFor();
      assert.equal(await panel.locator("details").first().evaluate((d) => d.open), true);
      await panel.getByText(/^別の端末（ssh）で動かした作業/).first().waitFor();
      await sound(at, "別の端末の保護");
      await shot(at, "14-held-far-mobile-light");
      await panel.getByRole("link", { name: "会話を開く" }).first().click();
      await panel.waitFor({ state: "detached" });
      assert.match(new URL(page.url()).hash, /^#\/sessions\//);
    },
    async "操作できない画面では、わけだけを出す"() {
      await running();
      const at = await open({ change: (now) => ({ ...now, read_only: "この Deck には API のトークンがない" }) });
      await at.show();
      await at.panel.getByText("この Deck には API のトークンがない").waitFor();
      assert.deepEqual(await at.panel.getByRole("button").allTextContents(), ["閉じる"]);
      await sound(at, "操作できない画面");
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
