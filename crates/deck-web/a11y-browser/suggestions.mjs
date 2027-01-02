// Idea の提案（#203）の画面を、見本のサーバー（dev_server --sample）につないで通す。keyboard.mjs が呼ぶ。
//
// 見本のサーバーは提案を作らない（GitHub と AI の精査が要る）ので、画面に届く状態に提案の判断待ちを3件足し、
// その答えは台本の中で受ける。確度のしきい値の口は、見本のサーバーのまま。見本の判断待ちは残すが、keyboard.mjs の流れが
// 先に答えているので、提案でない判断待ちも1件足す。
//
// 見ること：まとめて判断する欄の選び方と確かめ、一部が失敗したときのやり直し、1件の提案の欄、企画の設定の
// しきい値、axe の違反がないこと。

import assert from "node:assert/strict";
import fs from "node:fs";
import { createRequire } from "node:module";

const axeSource = fs.readFileSync(createRequire(import.meta.url).resolve("axe-core/axe.min.js"), "utf8");
const TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];

const APPROVE = "精査済みにする";
const REJECT = "精査済みにしない";

/// 足す提案。`title` は見本の Idea の Track（support/sample.rs）の題。
const SUGGESTIONS = [
  { id: "suggestion-1", title: "お気に入りの一覧を作る", confidence: 62, recommend: "adopt", label: "採用を勧める", rationale: "利用者からの要望が3件あります" },
  { id: "suggestion-2", title: "在庫の少ない商品に印をつける", confidence: 35, recommend: "hold", label: "保留を勧める", rationale: "しきい値の決め方がまだありません" },
  { id: "suggestion-3", title: "古い記録を書き出して片づける", confidence: 18, recommend: "decline", label: "見送りを勧める", rationale: "消してよい記録の範囲が分かりません" },
];
const TITLES = SUGGESTIONS.map((s) => s.title).sort();
const PLAIN = { id: "suggestion-plain", kind: "question", status: "open", ask: "提案でない問い：締めは何時にしますか", options: [], multi_select: false, on_timeout: "hold" };

function attention(snapshot, suggestion) {
  const card = snapshot.tracks.find(({ track }) => track.title === suggestion.title);
  assert.ok(card, `見本に「${suggestion.title}」の Track がない`);
  const ask = `提案 ${suggestion.id}：この Idea を精査済みにしますか`;
  return {
    id: suggestion.id,
    kind: "decision",
    status: "open",
    ask,
    options: [APPROVE, REJECT],
    multi_select: false,
    created_at: new Date().toISOString(),
    on_timeout: "hold",
    suggestion: {
      track: card.track.id,
      confidence: suggestion.confidence,
      recommend: suggestion.recommend,
      rationale_markdown: suggestion.rationale,
    },
    // 提案は1タップで答えないことを見るので、サービスが1タップを許したことにする。
    display: { kind_label: "判断", title: ask, can_remember: false, one_tap: true },
  };
}

/// `base` は、見本のサーバーと画面を同じオリジンで配る所。失敗した検査の数を返す。
export async function suggestionChecks(browser, base) {
  const contexts = [];

  async function open(hash, { mobile = false, theme = "dark" } = {}) {
    const context = await browser.newContext({
      viewport: mobile ? { width: 390, height: 844 } : { width: 1280, height: 900 },
      isMobile: mobile,
      hasTouch: mobile,
      reducedMotion: "reduce",
      locale: "ja-JP",
      timezoneId: "Asia/Tokyo",
    });
    contexts.push(context);
    const page = await context.newPage();
    page.setDefaultTimeout(30_000);
    const errors = [];
    page.on("pageerror", (error) => errors.push(String(error)));
    // 送られた答え（判断待ちの ID と本文）と、次の1回だけ失敗させる判断待ち。
    const sent = [];
    const fail = new Set();
    let added = [];
    await page.route("**/v2/state**", async (route) => {
      const response = await route.fetch();
      if (!response.ok()) return route.fulfill({ response });
      const snapshot = await response.json();
      added = SUGGESTIONS.map((suggestion) => attention(snapshot, suggestion));
      snapshot.attention.push(...added, { ...PLAIN, created_at: new Date().toISOString() });
      return route.fulfill({ response, json: snapshot });
    });
    await page.route(/\/v2\/attention\/suggestion-\d\/answer$/, (route) => {
      const id = new URL(route.request().url()).pathname.split("/").at(-2);
      const body = route.request().postDataJSON();
      sent.push({ id, ...body });
      if (fail.delete(id)) return route.fulfill({ status: 500, json: { kind: "internal", message: "見本の失敗" } });
      const item = added.find((a) => a.id === id);
      return route.fulfill({ json: { ...item, status: "answered", answer: body.answer, resolved_at: new Date().toISOString() } });
    });
    await page.goto(`${base}/web/?theme=${theme}${hash}`);
    return { page, context, errors, sent, fail };
  }

  const bulkOf = ({ page }) => page.locator('[data-ui="suggestion-bulk"]');
  const box = (at, title) => bulkOf(at).getByRole("checkbox", { name: title });
  const choose = (at, count, label) => bulkOf(at).getByRole("button", { name: `選んだ ${count} 件を${label}`, exact: true });
  const send = (at) => bulkOf(at).getByRole("button", { name: "この内容で答える" });
  const close = (at) => bulkOf(at).getByRole("button", { name: "閉じる" });
  const titles = async (list) => (await list.locator("li").allInnerTexts()).map((text) => text.trim()).sort();
  const done = (at) => bulkOf(at).locator('[data-ui="suggestion-bulk-done"]');
  const failed = (at) => bulkOf(at).locator('[data-ui="suggestion-bulk-failed"]');
  const reasonOf = (at) => bulkOf(at).getByRole("textbox", { name: "まとめて判断する理由" });

  /// 違反は集めて返す。最初の画面で止めず、残りの画面も見る。
  async function sound({ page }, what) {
    await page.addScriptTag({ content: axeSource });
    const violations = await page.evaluate(
      async (tags) =>
        (await window.axe.run(document, { runOnly: { type: "tag", values: tags } })).violations.map(
          (v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join("、")}`,
        ),
      TAGS,
    );
    return violations.map((violation) => `${what} ${violation}`);
  }

  const checks = {
    async "まとめて判断する欄は何も選ばずに始まり、選んだ分だけを確かめに出す"() {
      const at = await open("#/attention");
      await bulkOf(at).waitFor();
      const boxes = bulkOf(at).getByRole("checkbox");
      assert.equal(await boxes.count(), SUGGESTIONS.length, "提案でない判断待ちが欄に出ている");
      for (const { title, confidence, label } of SUGGESTIONS) {
        assert.equal(await box(at, title).isChecked(), false, `${title} が始めから選ばれている`);
        await bulkOf(at).getByRole("listitem").filter({ hasText: title }).getByText(`確度 ${confidence}%・${label}`).waitFor();
      }
      for (const label of [APPROVE, REJECT]) assert.ok(await choose(at, 0, label).isDisabled(), `選ぶ前に「${label}」が押せる`);
      // 提案でない判断待ちは、欄ではなく一覧に残る。
      await at.page.locator(`[data-ui="attention-item"][data-ui-key="${PLAIN.id}"]`).waitFor();
      assert.equal(await bulkOf(at).getByText(PLAIN.ask).count(), 0);

      await box(at, TITLES[0]).check();
      assert.ok(await choose(at, 1, APPROVE).isEnabled());
      await box(at, TITLES[1]).check();
      await choose(at, 2, APPROVE).click();
      const confirm = bulkOf(at).getByRole("status");
      await confirm.getByText(`次の 2 件を「${APPROVE}」で答えます。`).waitFor();
      assert.deepEqual(await titles(confirm), TITLES.slice(0, 2));
      assert.equal(at.sent.length, 0, "確かめる前に送った");
      await bulkOf(at).getByRole("button", { name: "選び直す" }).click();
      await box(at, TITLES[1]).uncheck();
      await choose(at, 1, REJECT).click();
      await confirm.getByText(`次の 1 件を「${REJECT}」で答えます。`).waitFor();
      assert.deepEqual(await titles(confirm), TITLES.slice(0, 1));
      assert.equal(at.sent.length, 0);
      assert.deepEqual(at.errors, []);
    },
    async "一部が失敗したら分けて出し、失敗した分だけを同じ鍵で送り直し、閉じたあとも使える"() {
      const at = await open("#/attention");
      for (const title of TITLES) await box(at, title).check();
      await reasonOf(at).fill("  まとめて確かめた  ");
      const broken = SUGGESTIONS[1];
      at.fail.add(broken.id);
      await choose(at, 3, REJECT).click();
      await send(at).click();
      await failed(at).getByText("答えられなかった：1 件").waitFor();
      assert.match(await failed(at).getByRole("listitem").innerText(), new RegExp(`^${broken.title}：.*見本の失敗`));
      await done(at).getByText(`「${REJECT}」で答えた：2 件`).waitFor();
      assert.deepEqual(await titles(done(at)), TITLES.filter((title) => title !== broken.title));
      assert.deepEqual(at.sent.map((s) => s.id).sort(), SUGGESTIONS.map((s) => s.id));
      for (const { answer } of at.sent) assert.deepEqual(answer, { kind: "choice", data: { indexes: [1], reason: "まとめて確かめた" } });
      const first = at.sent.find((s) => s.id === broken.id);

      await bulkOf(at).getByRole("button", { name: "失敗した分をやり直す" }).click();
      await done(at).getByText(`「${REJECT}」で答えた：3 件`).waitFor();
      assert.equal(await failed(at).count(), 0);
      assert.equal(at.sent.length, 4, "成功した分も送り直した");
      assert.deepEqual(at.sent[3], first, "失敗した分を、同じ鍵と答えで送り直していない");

      await close(at).click();
      for (const title of TITLES) assert.equal(await box(at, title).isChecked(), false, "閉じても選択が残る");
      assert.equal(await reasonOf(at).inputValue(), "", "閉じても理由が残る");
      for (const title of TITLES) await box(at, title).check();
      await choose(at, 3, REJECT).click();
      await send(at).click();
      await done(at).getByText(`「${REJECT}」で答えた：3 件`).waitFor();
      assert.equal(at.sent.length, 7);
      const keys = at.sent.map((s) => s.idempotency_key);
      assert.equal(new Set(keys).size, 6, "新しくまとめて送るときは、新しい鍵にする");
      assert.deepEqual(at.errors, []);
    },
    async "1件の提案の欄は確度・勧め・根拠を出し、理由を押した添字と一緒に送る"() {
      for (const [suggestion, label, index] of [
        [SUGGESTIONS[0], REJECT, 1],
        [SUGGESTIONS[1], APPROVE, 0],
      ]) {
        const at = await open(`#/attention/${suggestion.id}`);
        const panel = at.page.locator('.attention-detail [data-ui="answer-suggestion"]');
        await panel.getByText(`確度 ${suggestion.confidence}%・勧め：${suggestion.label}`).waitFor();
        await panel.getByText(suggestion.rationale).waitFor();
        const detail = at.page.locator(".attention-detail");
        assert.equal(await detail.getByRole("textbox", { name: "文章で答える" }).count(), 0, "文章での回答が出ている");
        assert.equal(await detail.getByRole("button", { name: /取り下げ/ }).count(), 0, "取り下げが出ている");
        await panel.getByRole("textbox", { name: "選んだ理由" }).fill(" 重複している ");
        await panel.getByRole("button", { name: label, exact: true }).click();
        const end = Date.now() + 30_000;
        while (!at.sent.length && Date.now() < end) await new Promise((next) => setTimeout(next, 100));
        assert.deepEqual(at.sent.map((s) => [s.id, s.answer]), [[suggestion.id, { kind: "choice", data: { indexes: [index], reason: "重複している" } }]]);
        assert.deepEqual(at.errors, []);
      }
      // 上の「出ない」が空回りでないこと：提案でない問いには、文章の欄と取り下げがある。
      const at = await open(`#/attention/${PLAIN.id}`);
      const detail = at.page.locator(".attention-detail");
      await detail.getByRole("textbox", { name: "文章で答える" }).waitFor();
      await detail.getByRole("button", { name: /取り下げ/ }).first().waitFor();
    },
    async "企画の設定で、しきい値を 0 と 100 にでき、101 は送らず、なしに戻せる"() {
      const at = await open("#/projects/shop/settings");
      const panel = at.page.locator('[data-ui="idea-confidence-panel"]');
      const field = panel.getByRole("spinbutton");
      const save = panel.getByRole("button", { name: "保存", exact: true });
      const clear = panel.getByRole("button", { name: "しきい値をなしにする" });
      const posts = [];
      let broken = false;
      await at.page.route("**/v2/idea-confidence-settings", (route) => {
        if (route.request().method() !== "POST") return route.continue();
        posts.push(route.request().postDataJSON());
        if (!broken) return route.continue();
        broken = false;
        return route.abort("connectionreset");
      });
      await panel.getByText("今は未設定です。").waitFor();
      assert.ok(await clear.isDisabled());
      for (const value of [0, 100]) {
        await field.fill(String(value));
        await save.click();
        await panel.getByText(`今のしきい値は ${value}% です。`).waitFor();
        await panel.getByText("保存しました").waitFor();
        await at.page.reload();
        await panel.getByText(`今のしきい値は ${value}% です。`).waitFor();
        assert.equal(await field.inputValue(), String(value));
      }
      await field.fill("101");
      await save.click();
      await panel.getByRole("alert").getByText("しきい値は 0〜100 の整数で入れてください。").waitFor();
      assert.deepEqual(posts.map((p) => p.threshold), [0, 100], "101 を送った");
      await panel.getByText("今のしきい値は 100% です。").waitFor();

      broken = true;
      await field.fill("70");
      await save.click();
      await panel.getByRole("alert").waitFor();
      await panel.getByText("今のしきい値は 100% です。").waitFor();
      assert.equal(await field.inputValue(), "70", "打った値が残る");
      await save.click();
      await panel.getByText("今のしきい値は 70% です。").waitFor();
      assert.equal(posts.length, 4);
      assert.deepEqual(posts[3], posts[2], "失敗した保存を、同じ鍵で送り直していない");

      await clear.click();
      await panel.getByText("今は未設定です。").waitFor();
      assert.equal(posts[4].threshold ?? null, null);
      await at.page.reload();
      await panel.getByText("今は未設定です。").waitFor();
      assert.deepEqual(at.errors, []);
    },
    async "提案の欄と、まとめて判断する欄を出した画面に、axe の違反がない"() {
      const found = [];
      for (const look of [{ theme: "dark" }, { theme: "light" }, { mobile: true }]) {
        const what = JSON.stringify(look);
        const list = await open("#/attention", look);
        await box(list, TITLES[0]).check();
        found.push(...(await sound(list, `選んだところ ${what}`)));
        await choose(list, 1, APPROVE).click();
        await send(list).waitFor();
        found.push(...(await sound(list, `確かめ ${what}`)));
        list.fail.add(SUGGESTIONS.find((s) => s.title === TITLES[0]).id);
        await send(list).click();
        await failed(list).waitFor();
        found.push(...(await sound(list, `失敗 ${what}`)));
        const one = await open(`#/attention/${SUGGESTIONS[0].id}`, look);
        await one.page.locator('[data-ui="answer-suggestion"]').waitFor();
        found.push(...(await sound(one, `1件 ${what}`)));
      }
      assert.deepEqual(found, []);
    },
  };

  let failures = 0;
  for (const [name, check] of Object.entries(checks)) {
    try {
      await check();
      console.log(`ok   提案：${name}`);
    } catch (error) {
      failures += 1;
      console.log(`NG   提案：${name}\n${error.stack}`);
    } finally {
      for (const context of contexts.splice(0)) await context.close();
    }
  }
  return failures;
}
