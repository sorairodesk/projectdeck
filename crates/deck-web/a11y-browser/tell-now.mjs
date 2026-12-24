// 作業中の会話の「今すぐ伝える」（#487）を、headless Chrome で通す。
//
// 使い方: node tell-now.mjs <deck-web の出力先> <API のオリジン>
// API は見本のサーバー（dev_server --sample）。見本のセッションは観測しているだけなので、応答を差し替えて
// Deck が起動したもの（owned）に見せ、送る要求はここで受けて中身を見る（本物の claude には渡さない）。
//
// 見ること：1回押しただけでは送らず確かめを出すこと、送る要求に割り込みの印が付くこと、ふつうの送信には
// 付かないこと、割り込めなかったときと届いたか分からないときの見せ方、キーボードの焦点、狭い画面、axe の
// 違反がないこと。画面の写真を tell-now/ に残す（見た目の確かめに使う）。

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
const SHOTS = path.join(here, "tell-now");
const SESSION = "5a3e1c20-0000-4000-8000-000000000012";
const WAITING = "あとでテストも足して";
const TEXT = "方針を変えます。先に型の直しだけ入れてください";

async function main() {
  const [webDir, api] = process.argv.slice(2);
  if (!webDir || !api) {
    console.error("使い方: node tell-now.mjs <deck-web の出力先> <API のオリジン>");
    process.exit(2);
  }
  fs.mkdirSync(SHOTS, { recursive: true });
  const web = serve(webDir, api);
  await new Promise((done) => web.listen(0, "127.0.0.1", done));
  const base = `http://127.0.0.1:${web.address().port}`;
  const browser = await chromium.launch({ executablePath: process.env.CHROME_PATH || undefined, args: ["--no-sandbox"] });

  /// 作業中の会話を開く。`answers` は送る要求への答えを順に並べたもの（省くと、割り込めたという答え）。
  async function open({ mobile = false, theme = "dark", state = "working", answers = [] } = {}) {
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
    // 途中で変えられる、セッションの今の状態。
    const now = { state };
    page.on("pageerror", (error) => errors.push(String(error)));
    const own = (session) => {
      session.ownership = { kind: "owned", data: { pid: 1 } };
      session.state = now.state;
      return session;
    };
    await page.route(/\/v2\/state(\?|$)/, async (route) => {
      const response = await route.fetch();
      const snapshot = await response.json();
      snapshot.sessions.filter(({ id }) => id === SESSION).forEach(own);
      await route.fulfill({ response, json: snapshot });
    });
    await page.route(new RegExp(`/v2/sessions/${SESSION}/queue`), (route) =>
      route.fulfill({ json: { messages: [{ id: "q1", text: WAITING, queued_at: "2026-12-24T00:00:00Z" }] } }),
    );
    await page.route(new RegExp(`/v2/sessions/${SESSION}/messages$`), (route) => {
      if (route.request().method() !== "POST") return route.fallback();
      sent.push(route.request().postDataJSON());
      const answer = answers.shift() ?? { json: { queued: false, duplicate: false } };
      return answer === "offline" ? route.abort("internetdisconnected") : route.fulfill(answer);
    });
    await page.goto(`${base}/web/?theme=${theme}#/sessions/${SESSION}`);
    const field = page.getByRole("textbox", { name: "Claude に送る文" });
    await field.waitFor();
    await page.getByText(WAITING).waitFor();
    return { page, field, errors, sent, now };
  }

  const tell = ({ page }) => page.locator('[data-ui="tell-now"]');
  const confirm = ({ page }) => page.locator('[data-ui="tell-now-confirm"]');
  const button = (at, name) => at.getByRole("button", { name, exact: true });
  const focused = (at) => at.evaluate((el) => el === document.activeElement);
  const settled = async (check, what) => {
    for (let n = 0; n < 100; n += 1) {
      if (await check()) return;
      await new Promise((done) => setTimeout(done, 50));
    }
    throw new Error(`${what}にならない`);
  };

  /// 確かめの欄の axe の違反と、画面の横のはみ出しがないことを見る。
  async function sound({ page }, what) {
    const wide = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    assert.ok(wide <= 1, `${what}：横に ${wide}px はみ出す`);
    await page.addScriptTag({ content: axeSource });
    const violations = await page.evaluate(
      async (tags) =>
        (await window.axe.run({ include: [[".composer-field"], [".tell-now"]] }, { runOnly: { type: "tag", values: tags } }))
          .violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join("、")}`),
      TAGS,
    );
    assert.deepEqual(violations, [], what);
  }

  async function shot(at, name) {
    await confirm(at).scrollIntoViewIfNeeded();
    await at.page.screenshot({ path: path.join(SHOTS, `${name}.png`) });
  }

  const checks = {
    async "確かめてから、割り込みの印を付けて1回だけ送る"() {
      const at = await open();
      const { page, field, sent } = at;
      assert.ok(await tell(at).isDisabled(), "空の欄で押せる");
      await field.fill(TEXT);
      // 続けて2度押しても、確かめを出すだけにする。
      await tell(at).dblclick();
      await confirm(at).getByText(/サブエージェントも止まります/).waitFor();
      assert.equal(await tell(at).getAttribute("aria-expanded"), "true");
      assert.deepEqual(sent, [], "確かめる前に送った");
      await sound(at, "広い画面");
      await shot(at, "confirm-dark");
      await button(confirm(at), "今の手を止めて伝える").click();
      await settled(() => sent.length === 1, "1回送った状態");
      assert.equal(sent[0].text, TEXT);
      assert.equal(sent[0].interrupt, true);
      await confirm(at).waitFor({ state: "detached" });
      await settled(async () => (await field.inputValue()) === "", "欄が空");
      assert.ok(await focused(field), "焦点が書く欄に戻らない");
      // 順番待ちの文は消えない。
      await page.getByText(WAITING).waitFor();
      assert.equal(sent.length, 1);
      assert.deepEqual(at.errors, []);
    },
    async "やめると送らず、書いた文も焦点も残る"() {
      const at = await open();
      await at.field.fill(TEXT);
      await tell(at).focus();
      await at.page.keyboard.press("Enter");
      await confirm(at).waitFor();
      // 次の Tab で確かめのボタンに届く。
      await at.page.keyboard.press("Tab");
      assert.ok(await focused(button(confirm(at), "今の手を止めて伝える")), "Tab で確かめのボタンに届かない");
      await at.page.keyboard.press("Tab");
      await at.page.keyboard.press("Enter");
      await confirm(at).waitFor({ state: "detached" });
      assert.ok(await focused(tell(at)), "焦点が押したボタンに戻らない");
      assert.equal(await at.field.inputValue(), TEXT);
      assert.deepEqual(at.sent, []);
      assert.deepEqual(at.errors, []);
    },
    async "ふつうの送信は、今までどおり印を付けない"() {
      const at = await open({ answers: [{ json: { queued: true, duplicate: false } }] });
      await at.field.fill(TEXT);
      await at.page.keyboard.press("Control+Enter");
      await settled(() => at.sent.length === 1, "送った状態");
      assert.ok(!at.sent[0].interrupt);
      assert.equal(await at.page.getByText(/今は割り込めない状態/).count(), 0);
      assert.deepEqual(at.errors, []);
    },
    async "割り込めなかったら、順番待ちに入ったと知らせる"() {
      const at = await open({ answers: [{ json: { queued: true, duplicate: false } }] });
      await at.field.fill(TEXT);
      await tell(at).click();
      await button(confirm(at), "今の手を止めて伝える").click();
      await at.page.getByText(/今は割り込めない状態/).waitFor();
      assert.deepEqual(at.errors, []);
    },
    async "届いたか分からないときは、送り直しを勧めず、見てから決めてもらう"() {
      const message = "届いたかは分からない";
      const failed = { status: 500, json: { kind: "internal", message, approval_kind: "delivery_unknown" } };
      const at = await open({ answers: [failed] });
      await at.field.fill(TEXT);
      await tell(at).click();
      await button(confirm(at), "今の手を止めて伝える").click();
      const box = at.page.locator(".outbox");
      await box.getByText("届いたか不明", { exact: true }).waitFor();
      await box.getByText(message).waitFor();
      await box.getByText(/2回届くことがあります/).waitFor();
      assert.equal(await button(at.page, "送り直す").count(), 0);
      await button(box, "欄に書き戻す").click();
      await box.waitFor({ state: "detached" });
      assert.equal(await at.field.inputValue(), TEXT);
      assert.equal(at.sent.length, 1, "ひとりでに送り直した");
      assert.deepEqual(at.errors, []);
    },
    async "断られたら理由を出し、同じ鍵と印で送り直せる"() {
      const at = await open({ answers: [{ status: 409, json: { kind: "conflict", message: "今は送れない" } }] });
      await at.field.fill(TEXT);
      await tell(at).click();
      await button(confirm(at), "今の手を止めて伝える").click();
      await at.page.getByText(/今は送れない/).waitFor();
      await at.page.locator(".outbox .chip", { hasText: "今すぐ伝える" }).waitFor();
      // 前の文が残っている間は、次の「今すぐ」を押せない。
      await at.field.fill("次の文");
      assert.ok(await tell(at).isDisabled(), "前の文が残っているのに押せる");
      await button(at.page, "送り直す").click();
      await settled(() => at.sent.length === 2, "送り直した状態");
      assert.equal(at.sent[1].idempotency_key, at.sent[0].idempotency_key);
      assert.equal(at.sent[1].interrupt, true);
      assert.deepEqual(at.errors, []);
    },
    async "つながらなかった「今すぐ」は、ひとりでには送らず、押すのを待つ"() {
      const at = await open({ answers: ["offline"] });
      await at.field.fill(TEXT);
      await tell(at).click();
      await button(confirm(at), "今の手を止めて伝える").click();
      await at.page.getByText(/ひとりでには送りません/).waitFor();
      // ふつうの文がひとりでに送り直される間（15秒）より長く待つ。
      await at.page.waitForTimeout(17_000);
      assert.equal(at.sent.length, 1, "ひとりでに割り込んだ");
      await button(at.page, "今すぐ送る").click();
      await settled(() => at.sent.length === 2, "送った状態");
      assert.equal(at.sent[1].idempotency_key, at.sent[0].idempotency_key);
      assert.equal(at.sent[1].interrupt, true);
      assert.deepEqual(at.errors, []);
    },
    async "確かめの間に作業が終わったら閉じて、焦点を書く欄へ移す"() {
      const at = await open();
      await at.field.fill(TEXT);
      await tell(at).click();
      await button(confirm(at), "今の手を止めて伝える").focus();
      at.now.state = "idle";
      // 出来事のストリームを1度だけ断り、つなぎ直しで今の状態を取り直させる。
      await at.page.route(/\/v2\/events(\?|$)/, (route) => route.fulfill({ status: 503 }), { times: 1 });
      await at.page.evaluate(() => window.dispatchEvent(new Event("online")));
      await confirm(at).waitFor({ state: "detached" });
      await settled(() => focused(at.field), "焦点が書く欄にある状態");
      assert.equal(await tell(at).count(), 0);
      assert.equal(await at.field.inputValue(), TEXT);
      assert.deepEqual(at.sent, []);
      assert.deepEqual(at.errors, []);
    },
    async "許可を待っている間は出さない"() {
      const at = await open({ state: "waiting_permission" });
      await at.field.fill(TEXT);
      await button(at.page, "中断").waitFor();
      assert.equal(await tell(at).count(), 0);
      assert.deepEqual(at.errors, []);
    },
    async "スマホの幅でも、はみ出さずに押せる"() {
      const at = await open({ mobile: true, theme: "light" });
      await at.field.fill(TEXT);
      await tell(at).tap();
      await confirm(at).waitFor();
      await sound(at, "狭い画面");
      // 下のタブに隠れず、そのまま押せる。
      const go = button(confirm(at), "今の手を止めて伝える");
      const clear = () =>
        go.evaluate((el) => {
          const { left, top, width, height } = el.getBoundingClientRect();
          return el.contains(document.elementFromPoint(left + width / 2, top + height / 2));
        });
      await settled(clear, "確かめのボタンが見えている状態");
      await at.page.screenshot({ path: path.join(SHOTS, "confirm-mobile-light.png") });
      await button(confirm(at), "今の手を止めて伝える").tap();
      await settled(() => at.sent.length === 1, "送った状態");
      assert.equal(at.sent[0].interrupt, true);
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
