// 看板のカードの面に、止まっている・待っている Track のわけが出るか（#2219）。queue-move.mjs から同じ見本の
// サーバーで走らせる。札・判断待ち・Issue の有無は、`/v2/state` の返事をここで書き換えて作る。
//
// 見ること（幅 390px と広い画面）：指を乗せず焦点も当てずにわけが読めること、長い文は1行に省き、カードのリンクの
// 読み上げの名前には全文が入ること、判断待ちを閉じても停止中のわけが残ること、札のないカードは bot の様子の
// ままで、どのカードも高さが 140px であること、Issue のないカードの操作をキーボードで開けること。写真は
// queue-move/ に残す。
//
// bot の様子の行の移り先と描き直し（#3136）も見る：わけのあるカードだけ重ねに様子と手順の進みが1回出ること、開いた
// ままわけが付く・替わる・消えても古い文と色が残らないこと、観測の時刻と手順がなくても行が崩れないこと。手順の一覧と
// 観測の時刻も `/v2/state` の返事で作る。

import assert from "node:assert/strict";
import path from "node:path";

const WAITING = "区画 web.board の空き待ち：「看板のカードの値が変わっても、開いた確かめと焦点を残す」が使用中（空いたら自動で開始）";
const STOPPED = "停止中 3/3回（再開は利用者が選ぶ）：試験が続けて失敗しました。ログを確かめてから、再開するかを選んでください";
const WORKING = "前の Track の merge 後に自動で開始";
const HEIGHT = 140;
// 見本のサーバー（sample.rs）の、#12 の作業のセッション。
const SESSION = "5a3e1c20-0000-4000-8000-000000000012";
const STEP = "送料を足してから合計を出す";
const STEPS = { session: SESSION, done: 1, total: 3, steps: [{ text: STEP, state: "in_progress" }] };
const LINE = `1/3 ${STEP}`;

export function reasonChecks(browser, base, shots) {
  /// 看板を開く。`now` を書き換えて `refresh` すると、#12 のカードの札・判断待ち・Issue の有無が変わる。`steps` は
  /// 手順の一覧（`null` ならなし）、`unobserved` は観測の時刻を落とす。
  async function open({ mobile = false, badge = null, attention = 0, issueless = false, steps = null, unobserved = false } = {}) {
    const now = { badge, attention, issueless, steps, unobserved, id: null, agents: [] };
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
      const card = snapshot.tracks.find(({ track, display }) => (now.id ? track.id === now.id : display.issue?.number === 12));
      now.id = card.track.id;
      // 観測が古いと画面は stale_agent を出すので、どちらも覚える。
      now.agents = [card.display.agent.label, card.display.stale_agent.label];
      card.open_attention = now.attention;
      card.display.order = now.badge ? { after: [], next: [], badge: now.badge } : undefined;
      if (now.issueless) card.display.issue = undefined;
      if (now.unobserved) card.observed_at = undefined;
      snapshot.steps = now.steps ? [now.steps] : [];
      await route.fulfill({ response, json: snapshot });
    });
    await page.addInitScript(() => {
      window.EventSource = class extends window.EventSource {
        constructor(...args) {
          super(...args);
          window.deckStream = this;
        }
      };
    });
    await page.goto(`${base}/web/#/projects/shop`);
    // 狭い画面では閉じた列のカードもあるので、見えるのは目当てのカードだけを待つ。
    await page.locator('[data-ui="work-card"]').first().waitFor({ state: "attached" });
    await page.evaluate(() => document.fonts.ready);
    await page.mouse.move(0, 0);
    const card = page.locator(`[data-ui="work-card"][data-ui-key="${now.id}"]`);
    await card.waitFor();
    const at = { page, errors, now, card, reason: card.locator('[data-ui="work-reason"]') };
    /// 開き直さずに全体を取り直させる。
    at.refresh = async () => {
      await page.waitForFunction(() => window.deckStream?.readyState === EventSource.OPEN);
      await page.evaluate(() => {
        const event = { kind: "gap", data: { since: 0, reason: "検査" } };
        window.deckStream.dispatchEvent(new MessageEvent("message", { data: JSON.stringify({ rev: 1_000_000, at: new Date().toISOString(), event }) }));
      });
    };
    return at;
  }

  /// 指を乗せず焦点も当てないまま、面にわけが見えて、重ねは閉じている。
  async function shown(at, label, tone, what) {
    await at.reason.waitFor();
    assert.equal(await at.reason.textContent(), label, what);
    assert.ok(await at.reason.evaluate((el, tone) => el.classList.contains(tone), tone), `${what}：色が ${tone} でない`);
    assert.ok(await at.reason.evaluate((el) => !!el.closest(".work-body")), `${what}：面の外にある`);
    assert.ok(!(await at.card.locator(".work-more").isVisible()), `${what}：重ねが開いている`);
    assert.ok(await at.card.evaluate((el) => !el.contains(document.activeElement)), `${what}：焦点が当たっている`);
    const [line, card] = [await at.reason.boundingBox(), await at.card.boundingBox()];
    assert.ok(line.height > 0 && line.y >= card.y && line.y + line.height <= card.y + card.height, `${what}：カードからはみ出る`);
  }

  /// 見えているカードはどれも 140px で、画面は横にはみ出さない。
  async function sized(at, what) {
    const heights = await at.page
      .locator('[data-ui="work-card"]:visible')
      .evaluateAll((cards) => cards.map((card) => card.getBoundingClientRect().height));
    assert.ok(heights.length > 0, what);
    assert.deepEqual(heights.filter((height) => Math.abs(height - HEIGHT) > 0.5), [], `${what}：カードの高さ`);
    const wide = await at.page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    assert.ok(wide <= 1, `${what}：横に ${wide}px はみ出す`);
  }

  /// bot の様子の行が `where`（面の `.work-body` か重ねの `.work-details`）に1つだけあり、文が「様子＋`line`」で、
  /// 手順の進みはカード全体で `line` のある分だけ出る。
  async function agentLine(at, where, line, what) {
    const status = at.card.locator(`${where} .work-status:not([data-ui="work-reason"])`);
    assert.equal(await status.count(), 1, `${what}：bot の様子の行の数`);
    const text = await status.textContent();
    assert.ok(at.now.agents.some((agent) => text === `${agent}${line}`), `${what}：bot の様子の行（${text}）`);
    const steps = at.card.locator('[data-ui="work-steps"]');
    assert.equal(await steps.count(), line ? 1 : 0, `${what}：手順の進みの数`);
    if (line) {
      assert.equal(await status.locator('[data-ui="work-steps"]').textContent(), line, what);
      assert.equal(await steps.getAttribute("title"), line, what);
    }
    return status;
  }

  /// 指で触る画面は「操作・詳細」を押し、そうでなければ指を乗せて、重ねを出す。
  async function reveal(at, mobile) {
    await (mobile ? at.card.locator(".work-more-toggle").tap() : at.card.hover());
    await at.card.locator(".work-more").waitFor();
  }

  const widths = [
    [false, "desktop"],
    [true, "mobile"],
  ];

  return {
    async "待っているわけと止まっているわけが、面で1行で読め、リンクの名前に全文が入る"() {
      for (const [mobile, width] of widths) {
        for (const [name, label, tone, shownTone] of [
          ["waiting", WAITING, "idle", "ses-idle"],
          ["problem", WAITING, "waiting", "ses-idle"],
          ["stopped", STOPPED, "failed", "ses-failed"],
        ]) {
          const what = `${width}-${name}`;
          const at = await open({ mobile, badge: { label, tone } });
          await shown(at, label, shownTone, what);
          assert.ok(await at.reason.evaluate((el) => el.scrollWidth > el.clientWidth), `${what}：1行に省いていない`);
          assert.equal(await at.card.getByRole("link", { name: label }).count(), 1, `${what}：リンクの名前にわけがない`);
          await sized(at, what);
          await at.card.screenshot({ path: path.join(shots, `reason-${what}.png`) });
          assert.deepEqual(at.errors, []);
        }
      }
    },
    async "判断待ちを閉じたあとも、停止中のわけが面に残る"() {
      for (const [mobile, width] of widths) {
        const at = await open({ mobile, badge: { label: STOPPED, tone: "failed" }, attention: 1 });
        const asks = at.card.locator(".work-wait-badge");
        await asks.waitFor();
        await shown(at, STOPPED, "ses-failed", width);
        at.now.attention = 0;
        await at.refresh();
        await asks.waitFor({ state: "detached" });
        await shown(at, STOPPED, "ses-failed", `${width} の閉じたあと`);
        assert.deepEqual(at.errors, []);
      }
    },
    async "札のないカードと、進みの札のカードは、bot の様子のままで高さも同じ"() {
      for (const [mobile, width] of widths) {
        for (const badge of [null, { label: WORKING, tone: "working" }]) {
          const at = await open({ mobile, badge });
          const status = at.card.locator(".work-body .work-status");
          assert.equal(await status.count(), 1);
          const text = await status.textContent();
          assert.ok(at.now.agents.some((agent) => text.startsWith(agent)), `${width}：bot の様子が出ていない（${text}）`);
          assert.equal(await at.reason.count(), 0);
          // 指を乗せられる画面では、Issue のあるカードのボタンは今までどおり出さない。
          assert.equal(await at.card.locator(".work-more-toggle").isVisible(), mobile);
          await sized(at, `${width}-plain`);
          assert.deepEqual(at.errors, []);
        }
      }
    },
    async "わけのあるカードだけ、重ねに bot の様子と手順の進みが1回出る"() {
      for (const [mobile, width] of widths) {
        for (const [name, badge, moved] of [
          ["stopped", { label: STOPPED, tone: "failed" }, true],
          ["waiting", { label: WAITING, tone: "idle" }, true],
          ["plain", null, false],
          ["progress", { label: WORKING, tone: "working" }, false],
        ]) {
          const what = `${width}-${name}`;
          const at = await open({ mobile, badge, steps: STEPS });
          await at.card.locator('[data-ui="work-steps"]').waitFor({ state: "attached" });
          await reveal(at, mobile);
          const status = await agentLine(at, moved ? ".work-details" : ".work-body", LINE, what);
          assert.ok(await status.isVisible(), `${what}：bot の様子が見えない`);
          const other = at.card.locator(`${moved ? ".work-body" : ".work-details"} .work-status:not([data-ui="work-reason"])`);
          assert.equal(await other.count(), 0, `${what}：bot の様子が2か所に出る`);
          assert.equal(await at.reason.count(), moved ? 1 : 0, what);
          assert.deepEqual(at.errors, []);
        }
      }
    },
    async "開いたままわけが付く・替わる・消えると、面の行が切り替わり、古い文と色が残らない"() {
      for (const [mobile, width] of widths) {
        const at = await open({ mobile, steps: STEPS });
        await at.card.locator('[data-ui="work-steps"]').waitFor({ state: "attached" });
        const face = at.card.locator(".work-body .work-status");
        const plain = { tone: await face.getAttribute("class"), title: await face.getAttribute("title") };
        await agentLine(at, ".work-body", LINE, width);
        for (const [badge, tone] of [
          [{ label: STOPPED, tone: "failed" }, "ses-failed"],
          [{ label: WAITING, tone: "waiting" }, "ses-idle"],
          [null, null],
        ]) {
          const what = `${width} → ${tone ?? "わけなし"}`;
          at.now.badge = badge;
          await at.refresh();
          if (badge) {
            await at.reason.filter({ hasText: badge.label }).waitFor();
            assert.equal(await face.count(), 1, `${what}：面の行の数`);
            assert.equal(await face.textContent(), badge.label, what);
            assert.equal(await face.getAttribute("class"), `work-status ${tone}`, what);
            assert.equal(await face.getAttribute("title"), badge.label, what);
            await agentLine(at, ".work-details", LINE, what);
          } else {
            await at.reason.waitFor({ state: "detached" });
            await agentLine(at, ".work-body", LINE, what);
            assert.equal(await face.getAttribute("class"), plain.tone, `${what}：色が戻らない`);
            assert.equal(await face.getAttribute("title"), plain.title, `${what}：title が戻らない`);
            assert.equal(await at.card.locator(".work-details .work-status").count(), 0, `${what}：重ねに残る`);
          }
          const stale = [STOPPED, WAITING].filter((label) => label !== badge?.label);
          const text = await at.card.textContent();
          assert.deepEqual(stale.filter((label) => text.includes(label)), [], `${what}：古いわけが残る`);
        }
        assert.deepEqual(at.errors, []);
      }
    },
    async "観測の時刻と手順がなくても、bot の様子の行は崩れず、title は空で手順の進みは出ない"() {
      for (const [mobile, width] of widths) {
        for (const [name, badge, where] of [
          ["plain", null, ".work-body"],
          ["stopped", { label: STOPPED, tone: "failed" }, ".work-details"],
        ]) {
          const what = `${width}-${name}`;
          const at = await open({ mobile, badge, unobserved: true });
          await reveal(at, mobile);
          const status = await agentLine(at, where, "", what);
          assert.equal(await status.getAttribute("title"), "", `${what}：title`);
          assert.ok(await status.isVisible(), `${what}：bot の様子が見えない`);
          assert.equal(await status.locator(".dot").count(), 1, `${what}：状態の丸がない`);
          await sized(at, what);
          assert.deepEqual(at.errors, []);
        }
      }
    },
    async "Issue のないカードの操作を、キーボードで開ける"() {
      const at = await open({ issueless: true });
      assert.equal(await at.card.locator("a.work-body").count(), 0);
      const toggle = at.card.locator(".work-more-toggle");
      const opacity = () => toggle.evaluate((el) => getComputedStyle(el).opacity);
      assert.equal(await opacity(), "0", "焦点を当てる前からボタンが見える");
      await sized(at, "Issue なし");
      let reached = false;
      for (let n = 0; n < 300 && !reached; n += 1) {
        await at.page.keyboard.press("Tab");
        reached = await toggle.evaluate((el) => el === document.activeElement);
      }
      assert.ok(reached, "Tab でボタンに止まれない");
      assert.equal(await opacity(), "1", "焦点を当ててもボタンが見えない");
      await at.card.locator(".work-more").waitFor();
      await at.card.screenshot({ path: path.join(shots, "reason-issueless-focus.png") });
      await at.page.keyboard.press("Tab");
      assert.ok(await at.card.locator(".work-more").evaluate((el) => el.contains(document.activeElement)), "操作へ進めない");
      await sized(at, "Issue なし（開いたあと）");
      assert.deepEqual(at.errors, []);
    },
  };
}
