// 作業中の会話の「今すぐ伝える」（#487）と、待っている会話のわけ（#1699）を、headless Chrome で通す。
//
// 使い方: node tell-now.mjs <deck-web の出力先> <API のオリジン>
// API は見本のサーバー（dev_server --sample）。見本のセッションは観測しているだけなので、応答を差し替えて
// Deck が起動したもの（owned）に見せ、送る要求はここで受けて中身を見る（本物の claude には渡さない）。
//
// 見ること：1回押しただけでは送らず確かめを出すこと、送る要求に割り込みの印が付くこと、ふつうの送信には
// 付かないこと、割り込めなかったときと届いたか分からないときの見せ方、キーボードの焦点、狭い画面、axe の
// 違反がないこと。断られた文と、届いたか分からない文を、もう一度送れること（#90）。Codex に渡らなかった
// 確認の答えの知らせが、閉じるまで残ること。応答を受け取れなかった答えは、届いたかを確かめて言うこと。後から増えた「許可」は、
// すぐには押せないこと（#90）。Codex で始める前に説明を出し、1回だけ始めること。Codex の会話を、確かめてから1回だけ終わらせること（#90）。順番待ちと、枠切れ・bot の停止・失敗で止めた Track が重なったとき、画面が本当のわけを言うこと。
// 先に届いているかもしれない文を欄へ戻したら、空にするか送るまで、欄の下に注意が残ること（#1639）。画面の写真を tell-now/ に残す（見た目の確かめに使う）。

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
  async function open({ mobile = false, theme = "dark", state = "working", answers = [], waits = {}, at = null, mode = null } = {}) {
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
    const resent = [];
    const closed = [];
    const started = [];
    // 途中で変えられる、セッションの今の状態。`hold` は順番待ちを渡せないわけ、`limit` は枠が戻るのを待つ会話の印、
    // `paused` は更新のために止めた時刻、`stops` は「稼働状況」の一覧、`mark` は順番待ちの文に付いた印、`resends` は
    // 「もう一度送る」への答えを順に並べたもの（省くと、受け付けて印を外す。関数なら、それが答える）、`cards` は開いている
    // 判断待ち（省くと、見本のまま）、`codex` は状態の全体に付く Codex の欄、`closes` は「終わらせる」への答えを順に並べた
    // もの（省くと、終わる途中に入る。関数なら、それが答える）、`starts` は会話を始める要求への答えを順に並べたもの（省くと、
    // この会話が始まったことにする）、`others` は一覧に足す会話。
    const now = { state, provider: undefined, mark: {}, resends: [], hold: undefined, limit: undefined, paused: undefined, stops: [], codex: undefined, closes: [], starts: [], others: [], imports: undefined, taken: [], importWaits: false, ...waits };
    page.on("pageerror", (error) => errors.push(String(error)));
    const own = (session) => {
      session.ownership = { kind: "owned", data: { pid: 1 } };
      session.state = now.state;
      if (now.provider) session.provider = now.provider;
      if (now.paused) session.paused_for_update = now.paused;
      return session;
    };
    await page.route(/\/v2\/state(\?|$)/, async (route) => {
      const response = await route.fetch();
      const snapshot = await response.json();
      snapshot.sessions.filter(({ id }) => id === SESSION).forEach(own);
      if (now.cards) snapshot.attention = now.cards;
      if (now.codex) snapshot.codex = { projects: ["shop"], ...now.codex };
      const [like] = snapshot.sessions.filter(({ id }) => id === SESSION);
      snapshot.sessions.push(...now.others.map((other) => ({ ...like, ...other })));
      snapshot.limit_waits = now.limit ? [{ session: SESSION, ...now.limit }] : [];
      await route.fulfill({ response, json: snapshot });
    });
    const one = async (route) => {
      const response = await route.fetch({ url: `${base}/v2/sessions/${SESSION}`, method: "GET" });
      const body = await response.json();
      own(body.session);
      await route.fulfill({ response, json: body });
    };
    await page.route(new RegExp(`/v2/sessions/${SESSION}$`), one);
    await page.route(/\/v2\/sessions$/, (route) => {
      if (route.request().method() !== "POST") return route.fallback();
      started.push(route.request().postDataJSON());
      const answer = now.starts.shift();
      return answer ? route.fulfill(answer) : one(route);
    });
    await page.route(new RegExp(`/v2/sessions/${SESSION}/close$`), async (route) => {
      closed.push(route.request().method());
      const answer = now.closes.shift();
      if (typeof answer === "function") return answer(route);
      if (answer) return route.fulfill(answer);
      now.state = "interrupted";
      return one(route);
    });
    await page.route(new RegExp(`/v2/sessions/${SESSION}/queue`), (route) =>
      route.fulfill({ json: { messages: [{ id: "q1", text: WAITING, queued_at: "2026-12-24T00:00:00Z", ...now.mark }], hold: now.hold } }),
    );
    await page.route(/\/v2\/queued-messages\/q1\/resend$/, (route) => {
      resent.push(route.request().postDataJSON());
      const answer = now.resends.shift();
      if (answer === "offline") return route.abort("internetdisconnected");
      if (typeof answer === "function") return answer(route);
      if (answer) return route.fulfill(answer);
      now.mark = {};
      return route.fulfill({ json: { id: "q1", text: WAITING, queued_at: "2026-12-24T00:00:00Z" } });
    });
    // Codex の取り込み（#90）。見本の Deck にはトークンがないので、ここで答える。`imports` は取り込みの欄の様子、
    // `taken` は「取り込む」で送られた中身、`importWaits` はその作業が取り込み待ちか。
    await page.route(/\/v2\/codex\/uncommitted$/, (route) => route.fulfill({ json: { uncommitted: 2 } }));
    await page.route(/\/v2\/codex\/import-waits$/, (route) => route.fulfill({ json: { waiting: now.importWaits } }));
    await page.route(/\/v2\/sessions\/[^/]+\/codex-import(\/take)?$/, (route) => {
      if (route.request().method() === "POST") {
        now.taken.push(route.request().postDataJSON());
        now.imports = { state: "not_waiting" };
      }
      return route.fulfill({ json: now.imports ?? { state: "not_waiting" } });
    });
    await page.route(/\/v2\/limit-resume$/, (route) => route.fulfill({ json: { enabled: true, stops: now.stops } }));
    await page.route(new RegExp(`/v2/sessions/${SESSION}/messages$`), (route) => {
      if (route.request().method() !== "POST") return route.fallback();
      sent.push(route.request().postDataJSON());
      const answer = answers.shift() ?? { json: { queued: false, duplicate: false } };
      return answer === "offline" ? route.abort("internetdisconnected") : route.fulfill(answer);
    });
    if (mode) await page.addInitScript((chosen) => localStorage.setItem("deck-web.data-mode", chosen), mode);
    await page.goto(`${base}/web/?theme=${theme}${at ?? `#/sessions/${SESSION}`}`);
    if (at) return { page, errors, sent, resent, closed, started, now };
    const field = page.getByRole("textbox", { name: now.provider === "codex" ? "Codex に送る文" : "Claude に送る文" });
    await field.waitFor();
    await page.getByText(WAITING).waitFor();
    return { page, field, errors, sent, resent, closed, started, now };
  }

  const tell = ({ page }) => page.locator('[data-ui="tell-now"]');
  const confirm = ({ page }) => page.locator('[data-ui="tell-now-confirm"]');
  const end = ({ page }) => page.locator('[data-ui="codex-close"]');
  const ending = ({ page }) => page.locator('[data-ui="codex-close-confirm"]');
  const WORK = "#/reading/shop/example/shop/12";
  const guide = ({ page }) => page.locator('[data-ui="codex-start-guide"]');
  const why = ({ page }) => page.locator('[data-ui="codex-start-blocked"]');
  const button = (at, name) => at.getByRole("button", { name, exact: true });
  const focused = (at) => at.evaluate((el) => el === document.activeElement);
  /// 上に何も重ならず、そのまま押せる所にあるか。
  const clear = (at) =>
    at.evaluate((el) => {
      const { left, top, width, height } = el.getBoundingClientRect();
      return el.contains(document.elementFromPoint(left + width / 2, top + height / 2));
    });
  const settled = async (check, what) => {
    for (let n = 0; n < 100; n += 1) {
      if (await check()) return;
      await new Promise((done) => setTimeout(done, 50));
    }
    throw new Error(`${what}にならない`);
  };

  /// 前に押した所の近くを続けて押すと、ブラウザは2度押しの2つ目と数え、画面はそれを受けない。読んでから押す人と同じに
  /// 間を空ける。返すのは、この後に押した回の数え方を読む関数。
  async function apart({ page }) {
    await page.waitForTimeout(1_000);
    await page.evaluate(() => {
      window.presses = [];
      document.addEventListener("click", (event) => window.presses.push(event.detail), true);
    });
    return () => page.evaluate(() => window.presses.join("、"));
  }

  /// 確かめの欄の axe の違反と、画面の横のはみ出しがないことを見る。
  async function sound({ page }, what) {
    const wide = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    assert.ok(wide <= 1, `${what}：横に ${wide}px はみ出す`);
    await page.addScriptTag({ content: axeSource });
    const violations = await page.evaluate(
      async (tags) =>
        (await window.axe.run({ include: [[".composer-field"], [".tell-now"], [".queued"], [".thread-reply"]] }, { runOnly: { type: "tag", values: tags } }))
          .violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join("、")}`),
      TAGS,
    );
    assert.deepEqual(violations, [], what);
  }

  async function shot(at, name) {
    await confirm(at).scrollIntoViewIfNeeded();
    await at.page.screenshot({ path: path.join(SHOTS, `${name}.png`) });
  }

  /// 出来事のストリームを1度だけ断り、つなぎ直しで今の状態を取り直させる。
  async function refresh({ page }) {
    await page.route(/\/v2\/events(\?|$)/, (route) => route.fulfill({ status: 503 }), { times: 1 });
    await page.evaluate(() => window.dispatchEvent(new Event("online")));
  }
  const shows = (at, ui, text) => at.page.locator(`[data-ui="${ui}"]`).getByText(text).waitFor();
  const photo = (at, name) => at.page.screenshot({ path: path.join(SHOTS, `${name}.png`) });
  const row = ({ page }) => page.locator('[data-ui="queued-message"]');
  const asked = ({ page }) => page.locator('[data-ui="queued-resend-confirm"]');
  const rowButtons = (at) => row(at).getByRole("button").allInnerTexts();
  const codex = (mark, more = {}) => ({ state: "idle", waits: { provider: "codex", mark, ...more } });
  const chip = (at, text) => at.page.locator(".reading-row .chip", { hasText: text }).waitFor();

  // 先に届いているかもしれない文（#1639）。
  const UNKNOWN = { status: 500, json: { kind: "internal", message: "届いたかは分からない", approval_kind: "delivery_unknown" } };
  const LOOKS = [false, true].flatMap((mobile) => ["dark", "light"].map((theme) => ({ mobile, theme })));
  const doubt = ({ page }) => page.locator('[data-ui="maybe-sent"]');
  const outbox = ({ page }) => page.locator(".outbox");
  const visit = ({ page }, hash) => page.evaluate((to) => void (location.hash = to), hash);
  const saved = ({ page }, key) => page.evaluate((name) => localStorage.getItem(`deck-web.draft:${name}`), key);
  /// 画面を移って、戻る。
  async function away(at) {
    await visit(at, "#/attention");
    await at.field.waitFor({ state: "detached" });
    await visit(at, `#/sessions/${SESSION}`);
    await at.field.waitFor();
  }
  /// 欄のすぐ下に、注意が1つだけ出ているか。
  async function warned(at, field = at.field) {
    await doubt(at).getByText(/2回届くことがあります/).waitFor();
    assert.equal(await doubt(at).count(), 1);
    // 欄の高さは、開いたあとに文の長さへ合わせて変わる。2つの場所を別々に測ると、その間に動いてずれるので、一度に測る。
    const note = await doubt(at).elementHandle();
    await settled(() => field.evaluate((el, below) => below.getBoundingClientRect().top >= el.getBoundingClientRect().bottom, note), "注意が欄の下にある状態");
  }
  async function snap(at, scene, { mobile, theme }) {
    await photo(at, `1639-${scene}-${mobile ? "mobile" : "desktop"}-${theme}`);
  }

  const checks = {
    async "順番待ちは、待っていても進まないわけを言う"() {
      // わけのない応答では、直す前（#1699）と同じ文になる。写真はその比べに使う。
      const at = await open({ state: "idle" });
      await shows(at, "queue-note", "相手のターンが終わったら、渡せるものから順に、1つずつ渡します。");
      await photo(at, "wait-queue-before");
      for (const [hold, text] of [
        ["bot_stopped", /^bot を再開したら/],
        ["repo_protected", /^リポジトリの保護を解いたら/],
        ["track_stopped", /作業の失敗が続いて止めている/],
        ["track_and_bot_stopped", /先に bot を再開してください/],
      ]) {
        at.now.hold = hold;
        // 状態の取り直しだけでは版が進まないので、開き直して取り直す。
        await at.page.reload();
        await shows(at, "queue-note", text);
        await photo(at, `wait-queue-${hold}`);
      }
      assert.deepEqual(at.errors, []);
    },
    async "渡そうとしていない文は、今までどおりの欄になる"() {
      const at = await open();
      assert.deepEqual(await rowButtons(at), ["書き直す", "取り消す"]);
      await row(at).getByText("順番待ち", { exact: true }).waitFor();
      assert.equal(await at.page.locator('[data-ui="queued-said"]').count(), 0);
      assert.deepEqual(at.errors, []);
    },
    async "断られた文は、相手の文を文字のまま見せ、押したらすぐ送り直す"() {
      const at = await open(codex({ state: "rejected", reason: "上限です <b>x</b>" }));
      await shows(at, "queued-said", "相手に断られました：上限です <b>x</b>");
      assert.deepEqual(await rowButtons(at), ["もう一度送る", "書き直す", "取り消す"]);
      await sound(at, "断られた文");
      await photo(at, "queued-rejected");
      await button(row(at), "もう一度送る").focus();
      await at.page.keyboard.press("Enter");
      await row(at).getByText("順番待ち", { exact: true }).waitFor();
      assert.equal(at.resent.length, 1);
      await settled(() => focused(at.field), "焦点が書く欄にある状態");
      assert.deepEqual(at.errors, []);
    },
    async "届いたか分からない文は、確かめてから送り直し、結果が分からなければ同じ鍵で送る"() {
      const refused = { status: 409, json: { kind: "conflict", message: "準備中です", hint: "retry_later" } };
      const at = await open(codex({ state: "unknown", reason: "service_stopped" }, { resends: ["offline", refused] }));
      await shows(at, "queued-said", /サービスが止まったので、届いたか分かりません/);
      assert.deepEqual(await rowButtons(at), ["もう一度送る", "取り消す"]);
      const again = button(row(at), "もう一度送る");
      await again.dblclick();
      await asked(at).getByText(/2回届くことがあります/).waitFor();
      assert.equal(await again.getAttribute("aria-expanded"), "true");
      assert.deepEqual(at.resent, [], "確かめる前に送った");
      await sound(at, "届いたか分からない文");
      await photo(at, "queued-unknown");
      // やめると送らず、焦点は押したボタンに戻る。
      await button(asked(at), "やめる").click();
      await asked(at).waitFor({ state: "detached" });
      assert.ok(await focused(again), "焦点が押したボタンに戻らない");
      for (const said of [/もう一度送れたか分かりません/, "もう一度送れませんでした：準備中です"]) {
        await again.click();
        await button(asked(at), "確かめたので送る").click();
        await at.page.locator(".queued").getByRole("alert").getByText(said).waitFor();
        await asked(at).waitFor({ state: "detached" });
      }
      await again.click();
      await button(asked(at), "確かめたので送る").click();
      await row(at).getByText("順番待ち", { exact: true }).waitFor();
      assert.equal(at.resent.length, 3);
      assert.ok(at.resent[0].idempotency_key);
      assert.equal(new Set(at.resent.map((sent) => sent.idempotency_key)).size, 1, "送り直しの鍵が違う");
      assert.deepEqual(at.errors, []);
    },
    async "確かめの要らなくなった文は確かめを閉じ、また分からなくなっても、開いたまま出さない"() {
      const mark = { state: "unknown", reason: "service_stopped" };
      const at = await open(codex(mark));
      const again = button(row(at), "もう一度送る");
      await again.click();
      await asked(at).waitFor();
      // 状態の取り直しだけでは版が進まないので、次の文を送って、一覧を取り直させる。
      const reread = async (next, chip) => {
        at.now.mark = next;
        await at.field.fill(TEXT);
        await at.page.keyboard.press("Control+Enter");
        await row(at).getByText(chip, { exact: true }).waitFor();
      };
      await reread({}, "順番待ち");
      await asked(at).waitFor({ state: "detached" });
      await reread(mark, "届いたか不明");
      await again.waitFor();
      assert.equal(await asked(at).count(), 0, "確かめが開いたまま出た");
      assert.equal(await again.getAttribute("aria-expanded"), "false");
      assert.deepEqual(at.resent, []);
      assert.deepEqual(at.errors, []);
    },
    async "送り直しの答えを待つ間に焦点を移したら、断られても動かさない"() {
      let refuse;
      const held = new Promise((done) => (refuse = done));
      const slow = async (route) => {
        await held;
        await route.fulfill({ status: 409, json: { kind: "conflict", message: "準備中です", hint: "retry_later" } });
      };
      const at = await open(codex({ state: "rejected", reason: "上限です" }, { resends: [slow] }));
      await button(row(at), "もう一度送る").click();
      await settled(() => at.resent.length === 1, "送り直した状態");
      await at.field.focus();
      refuse();
      await at.page.locator(".queued").getByRole("alert").getByText("もう一度送れませんでした：準備中です").waitFor();
      // 焦点を戻すのは、次の描画のとき。
      await at.page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
      assert.ok(await focused(at.field), "書く欄から焦点が動いた");
      assert.deepEqual(at.errors, []);
    },
    async "断られた文と届いたか分からない文は、スマホの幅でもはみ出さない"() {
      const long = `上限です https://example.com/${"a".repeat(120)}`;
      for (const [name, mark] of [
        ["rejected", { state: "rejected", reason: long }],
        ["unknown", { state: "unknown", reason: "service_stopped" }],
      ]) {
        const at = await open({ mobile: true, theme: "light", ...codex(mark) });
        const again = button(row(at), "もう一度送る");
        await again.waitFor();
        if (name === "unknown") {
          await again.tap();
          await asked(at).waitFor();
        }
        await sound(at, `狭い画面の ${name}`);
        // 順番待ちは中で送るので、中のはみ出しは画面の幅には出ない。
        const wide = await at.page.locator(".queued").first().evaluate((el) => el.scrollWidth - el.clientWidth);
        assert.ok(wide <= 1, `${name}：順番待ちの中で横に ${wide}px はみ出す`);
        await photo(at, `queued-${name}-mobile-light`);
        assert.deepEqual(at.resent, []);
        assert.deepEqual(at.errors, []);
      }
    },
    async "返事待ちと、もう続きを送れない会話と、知らない状態では、できないことを出さない"() {
      for (const [name, state, mark, buttons, text] of [
        ["sending", "working", { state: "sending" }, [], /返事を待っています/],
        ["newer", "idle", { state: "paused_by_peer", reason: "peer_busy" }, ["取り消す"], /この画面では分からない状態/],
        ["over-unknown", "interrupted", { state: "unknown", reason: "peer_busy" }, ["取り消す"], /^届いたか分かりません。会話に出ていれば/],
        ["over-rejected", "unknown", { state: "rejected" }, ["取り消す"], /^相手に断られました。$/],
      ]) {
        const at = await open({ state, waits: { provider: "codex", mark } });
        await shows(at, "queued-said", text);
        assert.deepEqual(await rowButtons(at), buttons, name);
        await photo(at, `queued-${name}`);
        assert.deepEqual(at.errors, []);
      }
    },
    async "Codex に渡ったか分からない答えの知らせは、渡し終わりを待って出し、閉じるまで残す"() {
      const card = (choices, delivery, answer_summary) => ({
        id: "permission:s:1",
        kind: "permission",
        status: delivery ? "answered" : "open",
        ask: "x",
        options: [],
        multi_select: false,
        session: SESSION,
        permission: {
          request_id: "1",
          tool_name: "commandExecution",
          input_preview: "ls",
          approval: { generation: "g", fingerprint: "f", choices, ...(delivery && { delivery: { state: delivery } }) },
        },
        created_at: "2026-12-24T00:00:00Z",
        on_timeout: "cancel",
        ...(delivery && { answer: { kind: "allow", data: { remember: false } }, resolved_at: "2026-12-24T00:01:00Z" }),
        display: {
          kind_label: "権限の確認",
          title: "コマンドを実行してよいですか",
          permission_input: "ls",
          can_remember: false,
          ...(answer_summary && { answer_summary }),
        },
      });
      const detail = (page, ui) => page.locator(`.attention-detail [data-ui="${ui}"]`);

      const cannot = await open({ at: "#/attention", waits: { cards: [card(["deny"])] } });
      await cannot.page.locator(".attention-detail").getByText(/Deck からは許可できません/).waitFor();
      assert.equal(await button(cannot.page.locator(".attention-detail"), "許可").count(), 0);
      await photo(cannot, "approval-cannot-allow");

      // 「許可」が増えた時に、押せるかを見ておく。
      const all = ["allow_once", "deny"];
      await cannot.page.evaluate(() => {
        window.allowCame = undefined;
        new MutationObserver(() => {
          const buttons = [...document.querySelectorAll(".attention-detail button")];
          const allow = buttons.find((el) => el.textContent.trim() === "許可");
          if (allow) window.allowCame ??= allow.disabled ? "押せない" : "押せる";
        }).observe(document.body, { childList: true, subtree: true });
      });
      cannot.now.cards = [card(all)];
      await refresh(cannot);
      const allow = button(cannot.page.locator(".attention-detail"), "許可");
      await allow.waitFor();
      assert.equal(await cannot.page.evaluate(() => window.allowCame), "押せない");
      await settled(() => allow.isEnabled(), "後から増えた「許可」が押せる形");
      assert.deepEqual(cannot.errors, []);

      const at = await open({ at: "#/attention", waits: { cards: [card(all)] } });
      const { page, now } = at;
      let end;
      const ended = new Promise((done) => (end = done));
      await page.route(/\/v2\/attention\/resolved$/, async (route) => {
        await ended;
        await route.fulfill({ json: { items: [card(all, "unknown", "許可（渡ったか分からない）")] } });
      });
      await page.route(/\/v2\/attention\/[^/]+\/answer$/, (route) =>
        route.fulfill({ json: card(all, "pending", "許可（Codex に渡している途中）") }),
      );
      await button(page.locator(".attention-detail"), "許可").click();
      now.cards = [];
      await refresh(at);
      await detail(page, "answer-receipt").getByText(/渡している途中/).waitFor();
      await photo(at, "approval-going");
      end();
      const lost = detail(page, "answer-undelivered");
      await lost.getByText(/渡ったか分からない/).waitFor();
      assert.equal(await lost.getAttribute("role"), "alert");
      assert.equal(await detail(page, "answer-receipt").count(), 0, "渡したように見える");
      await photo(at, "approval-unknown");
      // ふつうの知らせが消える間（15秒）より長く待つ。
      await page.waitForTimeout(17_000);
      await button(lost, "閉じる").click();
      await lost.waitFor({ state: "detached" });
      assert.deepEqual(at.errors, []);

      const cut = await open({ at: "#/attention", waits: { cards: [card(all)] } });
      let tell;
      const told = new Promise((done) => (tell = done));
      await cut.page.route(/\/v2\/attention\/resolved$/, async (route) => {
        await told;
        await route.fulfill({ json: { items: [card(all, "written", "許可（Codex に渡した。実行したかは別）")] } });
      });
      await cut.page.route(/\/v2\/attention\/[^/]+\/answer$/, (route) => route.abort("internetdisconnected"));
      await button(cut.page.locator(".attention-detail"), "許可").click();
      await cut.page.locator(".attention-detail .answer .notice-error").waitFor();
      cut.now.cards = [];
      await refresh(cut);
      await detail(cut.page, "answer-receipt").getByText(/確かめています/).waitFor();
      await photo(cut, "approval-checking");
      tell();
      await detail(cut.page, "answer-receipt").getByText(/Codex に渡した/).waitFor();
      assert.equal(await detail(cut.page, "answer-undelivered").count(), 0);
      assert.deepEqual(cut.errors, []);
    },
    async "枠が戻るのを待つ会話は、そう言い、bot の停止中は続けるとは言わない"() {
      const at = await open({ state: "idle" });
      await chip(at, "次の送信待ち");
      await photo(at, "wait-limit-before");
      at.now.limit = {};
      await refresh(at);
      await chip(at, "利用枠の戻り待ち");
      await shows(at, "session-limited", /枠が戻ったら、同じ会話で続けます/);
      await photo(at, "wait-limit");
      at.now.limit = { hold: "bot_stopped" };
      await refresh(at);
      await shows(at, "session-limited", /bot を再開したあと/);
      await photo(at, "wait-limit-bot-stopped");
      // 更新をはさんでも、枠のほうを言う。
      Object.assign(at.now, { state: "unknown", paused: "2026-12-24T00:00:00Z" });
      await refresh(at);
      await shows(at, "queue-note", /^更新が済んで、続けられるようになったら/);
      await shows(at, "session-limited", /bot を再開したあと/);
      await chip(at, "利用枠の戻り待ち");
      assert.equal(await at.page.locator('[data-ui="session-paused"]').count(), 0);
      assert.deepEqual(at.errors, []);
    },
    async "「稼働状況」の一覧も、同じわけを言う"() {
      const stopped = { session: SESSION, name: "検索の下書き", stopped_at: "2026-12-24T00:00:00Z", state: "waiting" };
      const kept = { ...stopped, session: "5a3e1c20-0000-4000-8000-0000000000ff", name: "止めた作業", state: "track_stopped" };
      const at = await open({ waits: { stops: [stopped, kept], limit: {} }, at: "#/load" });
      await shows(at, "limit-resume", "枠が戻りしだい、同じ会話で続けます");
      await shows(at, "limit-resume", /閉じていれば、この会話に話しかけるか/);
      at.now.limit = { hold: "bot_stopped" };
      await refresh(at);
      await shows(at, "limit-resume", /bot を再開したあと/);
      await at.page.locator('[data-ui="limit-resume"]').scrollIntoViewIfNeeded();
      await photo(at, "wait-load-bot-stopped");
      assert.deepEqual(at.errors, []);
    },
    async "割り込めないまま更新のために止まったら、渡るときを1つだけ言う"() {
      const at = await open({ answers: [{ json: { queued: true, duplicate: false } }] });
      await at.field.fill(TEXT);
      await tell(at).click();
      await button(confirm(at), "今の手を止めて伝える").click();
      await at.page.getByText(/今は割り込めない状態/).waitFor();
      Object.assign(at.now, { state: "interrupted", paused: "2026-12-24T00:00:00Z" });
      await refresh(at);
      await shows(at, "queue-note", "更新が済んで、続けられるようになったら、続きと一緒に渡します。");
      assert.equal(await at.page.getByText(/今は割り込めない状態/).count(), 0);
      assert.deepEqual(at.errors, []);
    },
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
      await warned(at);
      assert.equal(await at.field.inputValue(), TEXT);
      assert.equal(at.sent.length, 1, "ひとりでに送り直した");
      assert.deepEqual(at.errors, []);
    },
    async "届いたか分からないまま画面を移って戻ると、欄の下に注意が出る"() {
      for (const look of LOOKS) {
        const at = await open({ ...look, state: "idle", answers: [UNKNOWN] });
        await at.field.fill(TEXT);
        await at.page.keyboard.press("Control+Enter");
        await outbox(at).getByText("届いたか不明", { exact: true }).waitFor();
        assert.equal(await doubt(at).count(), 0, "空の欄に注意が出た");
        await away(at);
        assert.equal(await at.field.inputValue(), TEXT);
        await warned(at);
        await sound(at, "先に届いているかもしれない下書き");
        await doubt(at).scrollIntoViewIfNeeded();
        await snap(at, "draft", look);
        assert.equal(at.sent.length, 1, "ひとりでに送り直した");
        assert.deepEqual(at.errors, []);
      }
    },
    async "先に届いているかもしれない注意は、読み直しても残り、空にするか送ると消える"() {
      const at = await open({ state: "idle", answers: [UNKNOWN] });
      const key = `session:${SESSION}`;
      await at.field.fill(TEXT);
      await at.page.keyboard.press("Control+Enter");
      await outbox(at).getByText("届いたか不明", { exact: true }).waitFor();
      await away(at);
      await warned(at);
      await at.field.fill(`${TEXT}。お願いします`);
      await settled(async () => (await saved(at, key))?.includes("お願いします"), "書き足した下書きが残った状態");
      await at.page.reload();
      await at.field.waitFor();
      assert.equal(await at.field.inputValue(), `${TEXT}。お願いします`);
      await warned(at);
      const kept = await saved(at, key);
      // 送ると消え、次の文にも、戻ってきた欄にも付かない。
      await at.field.focus();
      await at.page.keyboard.press("Control+Enter");
      await settled(() => at.sent.length === 2, "送った状態");
      assert.notEqual(at.sent[1].idempotency_key, at.sent[0].idempotency_key);
      await doubt(at).waitFor({ state: "detached" });
      await at.field.fill("次の文");
      await away(at);
      assert.equal(await at.field.inputValue(), "次の文");
      assert.equal(await doubt(at).count(), 0, "送ったあとの文に注意が付いた");
      // 空にしても消える。
      await at.page.evaluate(([name, raw]) => localStorage.setItem(`deck-web.draft:${name}`, raw), [key, kept]);
      await at.page.reload();
      await at.field.waitFor();
      await warned(at);
      await at.field.fill("");
      await doubt(at).waitFor({ state: "detached" });
      await settled(async () => (await saved(at, key)) === null, "下書きが消えた状態");
      await at.field.fill("書き直した文");
      await away(at);
      assert.equal(await at.field.inputValue(), "書き直した文");
      assert.equal(await doubt(at).count(), 0, "空にしたあとの文に注意が付いた");
      assert.deepEqual(at.errors, []);
    },
    async "届いていたので外した文と、断られた文には、注意を付けない"() {
      const at = await open({ state: "idle", answers: [UNKNOWN, { status: 409, json: { kind: "conflict", message: "今は送れない" } }] });
      await at.field.fill(TEXT);
      await at.page.keyboard.press("Control+Enter");
      await button(outbox(at), "届いていたので外す").click();
      await outbox(at).waitFor({ state: "detached" });
      await away(at);
      assert.equal(await at.field.inputValue(), "");
      assert.equal(await doubt(at).count(), 0);
      await at.field.fill(TEXT);
      await at.page.keyboard.press("Control+Enter");
      await outbox(at).getByText(/今は送れない/).waitFor();
      await away(at);
      assert.equal(await at.field.inputValue(), TEXT);
      assert.equal(await doubt(at).count(), 0, "断られた文に注意が付いた");
      assert.deepEqual(at.errors, []);
    },
    async "つながらずに待っている文も、先に届いているかもしれないと言い、書き戻すと注意が付く"() {
      for (const look of LOOKS) {
        const at = await open({ ...look, state: "idle", answers: Array(9).fill("offline") });
        await at.field.fill(TEXT);
        await at.page.keyboard.press("Control+Enter");
        const said = at.page.locator('[data-ui="outbox-maybe-sent"]');
        await said.getByText(/届いたか分かりません/).waitFor();
        await sound(at, "つながらずに待っている文");
        await said.scrollIntoViewIfNeeded();
        await snap(at, "waiting", look);
        await button(outbox(at), "取りやめて書き戻す").click();
        await outbox(at).waitFor({ state: "detached" });
        assert.equal(await at.field.inputValue(), TEXT);
        await warned(at);
        await away(at);
        await warned(at);
        assert.deepEqual(at.errors, []);
      }
    },
    async "印のない前の下書きも読め、注意はほかの会話の下書きへ移らない"() {
      const at = await open({ state: "idle" });
      const put = (key, draft) =>
        at.page.evaluate(([name, raw]) => localStorage.setItem(`deck-web.draft:${name}`, raw), [key, JSON.stringify({ at: Date.now(), ...draft })]);
      await put(`session:${SESSION}`, { text: "前の版の下書き" });
      await put("dot:shop", { text: "bot への下書き", maybe_sent: true });
      await at.page.reload();
      await at.field.waitFor();
      assert.equal(await at.field.inputValue(), "前の版の下書き");
      assert.equal(await doubt(at).count(), 0);
      // ほかのタブで開いた bot の欄にも、残した注意が出る。
      const other = { page: await at.page.context().newPage() };
      await other.page.goto(`${base}/web/?theme=dark#/projects/shop/dot`);
      const bot = other.page.getByRole("textbox", { name: "bot への本文" });
      await bot.waitFor();
      assert.equal(await bot.inputValue(), "bot への下書き");
      await warned(other, bot);
      // bot の欄でも、送って、つながらずに待っている文を書き戻すと、注意が付く。
      await other.page.route(/\/v2\/coordinators\/[^/]+\/messages$/, (route) => route.abort("internetdisconnected"));
      await settled(() => button(other.page.locator('[data-draft-key="dot:shop"]'), "送る").isEnabled(), "bot へ送れる状態");
      await bot.focus();
      await other.page.keyboard.press("Control+Enter");
      await doubt(other).waitFor({ state: "detached" });
      await button(outbox(other), "取りやめて書き戻す").click();
      await warned(other, bot);
      assert.equal(await bot.inputValue(), "bot への下書き");
      assert.equal(await doubt(at).count(), 0);
      assert.deepEqual(at.errors, []);
    },
    async "スレッドの返信の欄にも注意が出て、相談の欄へは移らない"() {
      const made = await fetch(new URL("/v2/projects/shop/threads", api), {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ idempotency_key: `tell-now-${Date.now()}`, title: "返信の確かめ", body: "確かめの投稿" }),
      });
      assert.ok(made.ok, `スレッドを作れない: ${made.status}`);
      const { thread } = await made.json();
      const here = `#/threads/${encodeURIComponent(thread)}`;
      for (const look of LOOKS) {
        const at = await open({ ...look, at: here });
        const { page } = at;
        await page.route(/\/v2\/threads\/[^/]+\/posts$/, (route) =>
          route.request().method() === "POST" ? route.abort("internetdisconnected") : route.fallback(),
        );
        const reply = page.getByRole("textbox", { name: "スレッドへの返信" });
        const mode = (name) => button(page.locator(".thread-modes"), name);
        await mode("返信だけ残す").click();
        await reply.fill(TEXT);
        await button(page, "返信する").click();
        await page.locator('[data-ui="outbox-maybe-sent"]').waitFor();
        assert.equal(await doubt(at).count(), 0);
        // つながらないまま画面を移って、戻る。
        await visit(at, "#/attention");
        await reply.waitFor({ state: "detached" });
        await visit(at, here);
        const ask = page.getByRole("textbox", { name: "スレッドへの本文" });
        await ask.waitFor();
        assert.equal(await ask.inputValue(), "");
        assert.equal(await doubt(at).count(), 0, "相談の欄へ注意が移った");
        await mode("返信だけ残す").click();
        assert.equal(await reply.inputValue(), TEXT);
        await warned(at, reply);
        await sound(at, "先に届いているかもしれない返信");
        await doubt(at).scrollIntoViewIfNeeded();
        await snap(at, "reply", look);
        await reply.fill("");
        await doubt(at).waitFor({ state: "detached" });
        assert.deepEqual(at.errors, []);
      }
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
      await refresh(at);
      await confirm(at).waitFor({ state: "detached" });
      await settled(() => focused(at.field), "焦点が書く欄にある状態");
      assert.equal(await tell(at).count(), 0);
      assert.equal(await at.field.inputValue(), TEXT);
      assert.deepEqual(at.sent, []);
      assert.deepEqual(at.errors, []);
    },
    async "Codex の会話は、確かめてから1回だけ終わらせ、終わる途中は送れないと言う"() {
      let release;
      const held = new Promise((done) => (release = done));
      // 前のプロセスが残っていると断られても、終わる途中に入っていれば、失敗と言わない。
      const slow = async (route) => {
        await held;
        await route.fulfill({ status: 409, json: { kind: "conflict", message: "前のプロセスがまだ残っている" } });
      };
      const at = await open(codex({}, { closes: [slow] }));
      at.now.state = "working";
      await refresh(at);
      await shows(at, "session-codex", /^Codex の会話です。/);
      await at.page.locator('[data-ui="session-facts"]').getByText(/^Codex・/).waitFor();
      await button(at.page, "中断").waitFor();
      assert.equal(await tell(at).count(), 0, "割り込めないのに「今すぐ伝える」が出た");
      // 続けて2度押しても、確かめを出すだけにする。
      await end(at).dblclick();
      await ending(at).getByText(/^今の作業は途中で止まり/).waitFor();
      assert.equal(await end(at).getAttribute("aria-expanded"), "true");
      assert.deepEqual(at.closed, [], "確かめる前に終わらせた");
      await sound(at, "終わらせる確かめ");
      await photo(at, "codex-close-dark");
      const go = button(ending(at), "終わらせる");
      await go.dblclick();
      await settled(() => go.isDisabled(), "頼んでいる間、押せない状態");
      assert.ok(await end(at).isDisabled(), "頼んでいる間に、もう一度押せる");
      at.now.state = "interrupted";
      release();
      await refresh(at);
      await chip(at, "終わらせている途中");
      const why = at.page.getByText("この会話は、終わらせている途中なので、送れません。");
      await why.waitFor();
      await ending(at).waitFor({ state: "detached" });
      await settled(() => focused(why), "焦点が、わけの行にある状態");
      assert.equal(await at.page.getByText(/終わらせられませんでした/).count(), 0);
      assert.equal(await end(at).count(), 0);
      assert.equal(await at.page.locator('[data-ui="session-codex"]').count(), 0);
      assert.ok(await at.field.isDisabled(), "終わる途中なのに書ける");
      assert.deepEqual(at.closed, ["POST"]);
      await photo(at, "codex-ending");
      at.now.state = "done";
      await refresh(at);
      const done = at.page.getByText(/^このセッションは終わっているので、送れません。/);
      await done.waitFor();
      assert.ok(await focused(done), "終わったら焦点が外れた");
      assert.deepEqual(at.errors, []);
    },
    async "終わらせるのをやめても、断られても、会話はそのまま"() {
      const refused = { status: 500, json: { kind: "internal", message: "保存できない <b>x</b>" } };
      const at = await open(codex({}, { closes: [refused] }));
      await end(at).focus();
      await at.page.keyboard.press("Enter");
      await ending(at).waitFor();
      assert.equal(await ending(at).getByText(/途中で止まり/).count(), 0, "手が空いているのに、作業が止まると言った");
      await button(ending(at), "やめる").focus();
      await at.page.keyboard.press("Enter");
      await ending(at).waitFor({ state: "detached" });
      assert.ok(await focused(end(at)), "焦点が押したボタンに戻らない");
      assert.deepEqual(at.closed, []);
      await at.page.keyboard.press("Enter");
      const go = button(ending(at), "終わらせる");
      await go.focus();
      await at.page.keyboard.press("Enter");
      await ending(at).getByRole("alert").getByText("終わらせられませんでした：保存できない <b>x</b>").waitFor();
      await settled(() => focused(go), "焦点が「終わらせる」に戻った状態");
      await go.click();
      await settled(() => at.closed.length === 2, "もう一度頼んだ状態");
      await refresh(at);
      await ending(at).waitFor({ state: "detached" });
      assert.deepEqual(at.errors, []);
    },
    async "終わらせる確かめは、スマホの幅でもはみ出さずに押せる"() {
      const at = await open({ mobile: true, theme: "light", state: "waiting_permission", waits: { provider: "codex" } });
      await end(at).tap();
      const go = button(ending(at), "終わらせる");
      await go.waitFor();
      await sound(at, "狭い画面の終わらせる確かめ");
      await settled(() => clear(go), "「終わらせる」が見えている状態");
      await photo(at, "codex-close-mobile-light");
      const presses = await apart(at);
      await go.tap();
      await settled(() => at.closed.length === 1, "終わらせた状態").catch(async (error) => {
        throw new Error(`${error.message}（押した回の数え：${await presses()}）`);
      });
      assert.deepEqual(at.errors, []);
    },
    async "前の Codex が残っていて続けられない Claude の会話は、そのわけを言う"() {
      const at = await open({ state: "idle", waits: { codex: { guards: [{ session: "gone", ending: false }], held: [SESSION] } } });
      await shows(at, "session-held", /^この会話の作業フォルダを使っていた Codex が/);
      assert.equal(await end(at).count(), 0, "Claude に「この会話を終わらせる」が出た");
      assert.equal(await at.page.locator('[data-ui="session-codex"]').count(), 0);
      await photo(at, "codex-held");
      at.now.codex = { guards: [] };
      await refresh(at);
      await at.page.locator('[data-ui="session-held"]').waitFor({ state: "detached" });
      assert.deepEqual(at.errors, []);
    },
    async "Codex の設定がない Deck の作業の画面は、今までどおり"() {
      const at = await open({ at: WORK });
      await button(at.page, "作業用を始める").click();
      await settled(() => at.started.length === 1, "始めた状態");
      const { idempotency_key, ...asked } = at.started[0];
      assert.ok(idempotency_key);
      const work = { project: "shop", repo: { owner: "example", name: "shop" }, issue: 12 };
      assert.deepEqual(asked, { role: "work", target: { kind: "work", data: work } });
      assert.equal(await at.page.getByText(/Codex/).count(), 0);
      assert.deepEqual(at.errors, []);
    },
    async "Codex をまだ使えない Deck は、わけだけを1行で言う"() {
      const at = await open({ at: WORK, waits: { codex: { refused: "隔離を、まだ確かめていない <b>x</b>" } } });
      await shows(at, "codex-refused", "Codex は、まだ使えません：隔離を、まだ確かめていない <b>x</b>");
      assert.equal(await button(at.page, "Codex で始める").count(), 0);
      await photo(at, "codex-refused");
      assert.deepEqual(at.errors, []);
    },
    async "Codex は、説明を見せてから1回だけ始め、断られたら同じ鍵でやり直せる"() {
      const message = "Codex の実行枠が空いていない <b>x</b>";
      const refused = { status: 409, json: { kind: "conflict", message, hint: "retry_later", approval_kind: "no_slot" } };
      const at = await open({ at: WORK, waits: { codex: {}, starts: [refused] } });
      const start = button(at.page, "Codex で始める");
      await start.dblclick();
      await guide(at).getByText(/^Codex は専用の写しの中だけで動き/).waitFor();
      assert.equal(await guide(at).getByRole("listitem").count(), 9);
      await guide(at).getByText(/commit していない変更 2 件は、写しに入りません/).waitFor();
      assert.equal(await start.getAttribute("aria-expanded"), "true");
      assert.deepEqual(at.started, [], "説明を見る前に始めた");
      await sound(at, "始める前の説明");
      await photo(at, "codex-guide-dark");
      await button(guide(at), "やめる").click();
      await guide(at).waitFor({ state: "detached" });
      assert.ok(await focused(start), "焦点が押したボタンに戻らない");
      await at.page.keyboard.press("Enter");
      const go = button(guide(at), "始める");
      await go.dblclick();
      // 開いている会話がないので、行き先は添えない。
      await at.page.getByRole("alert").getByText(`会話を始められません：${message}`).waitFor();
      assert.equal(await why(at).count(), 0);
      await settled(() => focused(go), "焦点が「始める」に戻った状態");
      await at.page.keyboard.press("Enter");
      await settled(() => at.page.evaluate((id) => location.hash === `#/sessions/${id}`, SESSION), "始めた会話の画面");
      assert.equal(at.started.length, 2);
      assert.equal(new Set(at.started.map((asked) => asked.idempotency_key)).size, 1, "やり直しの鍵が違う");
      for (const asked of at.started) {
        assert.equal(asked.provider, "codex");
        assert.ok(!("model" in asked) && !("effort" in asked) && !("prompt" in asked));
      }
      assert.deepEqual(at.errors, []);
    },
    async "今は Codex を始められないなら、押せなくして、わけと行き先を言う"() {
      const at = await open({ at: WORK, waits: { codex: { guards: [{ session: "gone", ending: true }] } } });
      await button(at.page, "Codex で始める").click();
      const go = button(guide(at), "始める");
      await why(at).getByText(/^前の Codex を終わらせている途中です/).waitFor();
      assert.ok(await go.isDisabled());
      await photo(at, "codex-blocked-ending");
      at.now.codex = { guards: [{ session: "gone", ending: false }] };
      await refresh(at);
      await why(at).getByText(/PC を再起動すると確かめられます/).waitFor();
      assert.equal(await why(at).getByRole("link").getAttribute("href"), "#/sessions/gone");
      at.now.codex = {};
      const other = { id: "other", provider: "codex", state: "idle", name: "調べもの", ownership: { kind: "owned", data: { pid: 2 } } };
      at.now.others = [other];
      await refresh(at);
      await why(at).getByText(/開いています。そこで続けるか、終わらせてください。/).waitFor();
      const link = why(at).getByRole("link", { name: "調べもの", exact: true });
      assert.equal(await link.getAttribute("href"), "#/sessions/other");
      assert.ok(await go.isDisabled());
      await sound(at, "始められないわけ");
      await photo(at, "codex-blocked-open");
      at.now.others = [{ ...other, state: "done" }];
      await refresh(at);
      await settled(() => go.isEnabled(), "「始める」を押せる状態");
      assert.equal(await why(at).count(), 0);
      assert.deepEqual(at.started, []);
      assert.deepEqual(at.errors, []);
    },
    async "Codex に断られた文は、説明を見せてから、新しい Codex の会話で始める"() {
      const over = { status: 409, json: { kind: "conflict", message: "もう続けられない", hint: "new_session" } };
      const at = await open({ mobile: true, theme: "light", state: "idle", answers: [over], waits: { provider: "codex", codex: {} } });
      await at.field.fill(TEXT);
      await at.page.getByRole("button", { name: "送る", exact: true }).tap();
      await at.page.locator(".outbox").getByText(/もう続けられない/).waitFor();
      at.now.state = "done";
      await refresh(at);
      const again = button(at.page, "新しいセッションで始める");
      await again.tap();
      await guide(at).waitFor();
      assert.deepEqual(at.started, [], "説明を見る前に始めた");
      await at.page.locator(".outbox").getByText(TEXT).waitFor();
      await sound(at, "狭い画面の、始める前の説明");
      const go = button(guide(at), "始める");
      await settled(() => clear(go), "「始める」が見えている状態");
      await photo(at, "codex-guide-mobile-light");
      await button(guide(at), "やめる").tap();
      await guide(at).waitFor({ state: "detached" });
      await again.tap();
      await guide(at).waitFor();
      at.now.codex = { refused: "x" };
      await refresh(at);
      await guide(at).waitFor({ state: "detached" });
      at.now.codex = {};
      await refresh(at);
      await again.waitFor();
      assert.equal(await guide(at).count(), 0, "押していないのに、説明が開き直した");
      await again.tap();
      await apart(at);
      await go.tap();
      await settled(() => at.started.length === 1, "始めた状態");
      assert.equal(at.started[0].provider, "codex");
      assert.equal(at.started[0].prompt, TEXT);
      assert.equal(at.started[0].role, "work");
      assert.deepEqual(at.errors, []);
      // 使えない Deck では、黙って Claude で始めない。
      const cannot = await open({ state: "idle", answers: [over], waits: { provider: "codex", codex: { refused: "x" } } });
      await cannot.field.fill(TEXT);
      await cannot.page.keyboard.press("Control+Enter");
      await cannot.page.locator(".outbox").getByText(/もう続けられない/).waitFor();
      cannot.now.state = "done";
      await refresh(cannot);
      await chip(cannot, "終了");
      assert.equal(await button(cannot.page, "新しいセッションで始める").count(), 0);
      assert.deepEqual(cannot.errors, []);
    },
    // 会話を出している画面（企画の看板の右の bot の欄を含む）から移ると、片付いた前の画面が、共有の会話が
    // 変わった知らせで描き直そうとして、異常終了していた。表示は動くので、例外の数だけで気づける。
    async "会話を出している画面から別の会話へ移っても、例外が出ない"() {
      const OTHER = "5a3e1c20-0000-4000-8000-000000000070";
      const BOT = "5a3e1c20-0000-4000-8000-000000000099";
      // 会話ごとに違う文にし、移った先の会話が出たことまで見る。
      const said = (session) => `直しました（${session.slice(-2)}）`;
      const go = async (at, hash, label, session) => {
        await at.page.evaluate((to) => { location.hash = to; }, hash);
        await at.page.getByRole("list", { name: label, exact: true }).getByText(said(session)).waitFor();
        await at.page.waitForTimeout(500);
      };
      // 起動したばかりの見本のサーバーには、企画の bot がない。
      const made = await fetch(`${api}/v2/coordinators`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ project: "shop" }),
      });
      assert.ok(made.ok, await made.text());
      for (const mode of ["normal", "saver"]) {
        const at = await open({ at: "#/", mode });
        // 看板の右に bot の欄が並ぶ幅。
        await at.page.setViewportSize({ width: 1760, height: 1000 });
        // 見本の会話は空なので、発言と、畳んだツールの行を入れて返す。
        await at.page.route(/\/v2\/sessions\/[^/]+\/messages(\?|$)/, (route) => {
          const session = new URL(route.request().url()).pathname.split("/")[3];
          const say = (seq, role, ...blocks) => ({ session, seq, role, blocks, at: "2026-12-24T00:00:00Z" });
          const text = (words) => ({ kind: "text", data: { text: words } });
          const use = (n) => ({ kind: "tool_use", data: { block_id: `u${n}`, tool_use_id: `t${n}`, name: "Bash", input_preview: "ls" } });
          const messages = [say(1, "user", text("直してください")), say(2, "assistant", use(1)), say(3, "assistant", use(2)), say(4, "assistant", text(said(session)))];
          return route.fulfill({ json: { session, messages, has_more: false } });
        });
        // 見本の bot には会話がないので、1つあることにする。
        await at.page.route(/\/v2\/coordinators\/project-shop$/, async (route) => {
          const response = await route.fetch();
          const detail = await response.json();
          detail.coordinator.session = BOT;
          await route.fulfill({ response, json: detail });
        });
        const steps = [
          ["#/projects/shop", "bot との会話", BOT],
          [`#/sessions/${SESSION}`, "会話", SESSION],
          [`#/sessions/${OTHER}`, "会話", OTHER],
          [`#/sessions/${SESSION}`, "会話", SESSION],
          ["#/projects/shop/dot", "bot との会話", BOT],
          [`#/sessions/${OTHER}`, "会話", OTHER],
        ];
        const seen = [];
        for (const [hash, label, session] of steps) {
          const before = at.errors.length;
          await go(at, hash, label, session);
          seen.push(`${hash}: ${at.errors.length - before}`);
        }
        assert.deepEqual(seen, steps.map(([hash]) => `${hash}: 0`), `通信のモード ${mode}`);
      }
    },
    async "終わった Codex の会話の取り込みは、選んでから確かめて送り、名前は文字のまま出す"() {
      const file = (bytes) => ({ kind: "file", exec: false, bytes, sha256: "a".repeat(64) });
      const lines = {
        hunks: [{ header: "@@ -1 +1 @@", old_start: 1, old_lines: 1, new_start: 1, new_lines: 1, lines: [
          { kind: "removed", old_line: 1, text: "<b>old</b>" },
          { kind: "added", new_line: 1, text: "<img src=x onerror=alert(1)>" },
        ] }],
        additions: 1, deletions: 1, truncated: false, open_end_before: false, open_end_after: false,
      };
      const change = (sort, shown, more = {}) => ({ sort, shown, id: sort === "refused" ? undefined : shown, before: file(3), after: file(4), reasons: [], ...more });
      const imports = { state: "changes", version: "v1", ignored: 3, unread: [], changes: [
        change("plain", "src/<i>a</i>.rs", { lines }),
        change("marked", "build.rs", { reasons: ["あとで自動で動くか、道具やエージェントの動きを変えるファイル"], lines }),
        change("marked", "logo.png", { before: undefined, reasons: ["文字のファイルではない"] }),
        change("refused", ".claude/a\\u{202e}b", { reasons: ["エージェントや git の設定になる名前"] }),
      ] };
      const panel = ({ page }) => page.locator('[data-ui="codex-import"]');
      for (const [mobile, theme] of [[false, "dark"], [true, "light"]]) {
        const at = await open({ mobile, theme, state: "done", at: `#/sessions/${SESSION}`, waits: { provider: "codex", imports } });
        await panel(at).getByText("src/<i>a</i>.rs").waitFor();
        await panel(at).getByText(/^無視されるもの/).waitFor();
        for (const summary of await panel(at).locator("summary").all()) await summary.click();
        await panel(at).getByText("<img src=x onerror=alert(1)>").first().waitFor();
        assert.equal(await panel(at).locator("img, i, b").count(), 0, "中身を HTML として入れた");
        await sound(at, "取り込みの欄");
        await at.page.screenshot({ path: path.join(SHOTS, `codex-import-${mobile ? "mobile" : "wide"}.png`), fullPage: true });
        await panel(at).getByRole("checkbox", { name: "build.rs を取り込む" }).check();
        await at.page.locator('[data-ui="codex-take"]').click();
        const confirmed = at.page.locator('[data-ui="codex-take-confirm"]');
        await confirmed.getByText(/cargo watch/).waitFor();
        assert.deepEqual(at.now.taken, [], "確かめる前に送った");
        await button(confirmed, "取り込む").click();
        await panel(at).getByText(/^取り込みました/).waitFor();
        assert.deepEqual(at.now.taken, [{ version: "v1", picked: ["build.rs"] }]);
        assert.deepEqual(at.errors, []);
      }
    },
    async "読めないものがある Codex の取り込みは、押せない"() {
      const imports = { state: "changes", version: "v1", ignored: 0, unread: ["big.bin"], changes: [] };
      const at = await open({ state: "done", at: `#/sessions/${SESSION}`, waits: { provider: "codex", imports } });
      await at.page.getByText("読めなかったものがあるので、取り込めません。").waitFor();
      assert.ok(await at.page.locator('[data-ui="codex-take"]').isDisabled());
      await sound(at, "読めないもの");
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
      await settled(() => clear(go), "確かめのボタンが見えている状態");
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
