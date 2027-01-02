// 「変更」の頭の、作業の要約と PR の結果（#483）を、headless Chrome で通す。
//
// 使い方: node review-head.mjs <deck-web の出力先> <API のオリジン>
// API は見本のサーバー（dev_server --sample）。見本のセッションは観測しているだけなので、応答を差し替えて Deck が起動した
// 作業（owned・work）に見せ、会話・変更・Track のカードの PR も台本の中で答える。送る要求はここで受けて中身を見る。
//
// 見ること：報告の要約と PR・CI の結果と変更が1つの画面に出ること、行へのコメントで直しを頼めること、報告が読めない・
// 途中の返答・途中で止まった返答・PR がない・別のブランチの PR・Track がないときに、そう言うこと、変更を取ったあとに作業が進んだら
// 古いと言って取り直せること、狭い画面で横にはみ出さないこと、axe の違反がないこと。
// 画面ごとに分けたビルド（#520）を渡すと、「変更」の部品を押すまで読まないことと、読めないときにわけと「もう一度」を出すことも見る。
// 画面の写真を review-head/ に残す（見た目の確かめに使う）。
// チェックポイントからの差分の画面の検査（checkpoint-diff.mjs、#100）も、ここから続けて回す。

import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright-core";
import { checkpointDiffChecks } from "./checkpoint-diff.mjs";
import { serve } from "./run.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));
const axeSource = fs.readFileSync(createRequire(import.meta.url).resolve("axe-core/axe.min.js"), "utf8");
const TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];
const SHOTS = path.join(here, "review-head");
const PARTS = /\/web\/(split|chunk)_[^/]*\.wasm/;
const SESSION = "5a3e1c20-0000-4000-8000-000000000012";
const PR_URL = "https://github.com/example/shop/pull/34";
const PR = { label: "Draft #34", url: PR_URL, ci: { label: "CI 失敗", tone: "failed" } };
const BRANCH = "fix/cart-total";
const SAID = "送料を足す前に合計を出していたので、順番を入れ替えました。";
const REPORT = {
  result: "done",
  did: "送料を足す前に合計を出していた所の、順番を入れ替えた",
  checks: ["cargo test -p cart → 42件 成功", "cargo clippy → 警告なし"],
  left: "クーポンと一緒に使ったときは、まだ確かめていない",
  question: null,
};
const report = (value) => `${SAID}\n\n\`\`\`deck-report\n${typeof value === "string" ? value : JSON.stringify(value)}\n\`\`\``;
const DIFF = {
  generated_at: "2026-12-24T00:00:00Z",
  session: SESSION,
  base: "origin/develop",
  merge_base: "3f2a1c9",
  branch: BRANCH,
  omitted_files: 0,
  truncated: false,
  files: [
    {
      path: "crates/cart/src/total.rs",
      status: "modified",
      binary: false,
      additions: 2,
      deletions: 1,
      truncated: false,
      hunks: [
        {
          header: "@@ -10,3 +10,4 @@ fn total(cart: &Cart) -> Yen {",
          old_start: 10,
          old_lines: 3,
          new_start: 10,
          new_lines: 4,
          lines: [
            { kind: "context", old_line: 10, new_line: 10, text: "    let items = cart.items.iter().map(Item::price).sum::<Yen>();" },
            { kind: "removed", old_line: 11, text: "    items" },
            { kind: "added", new_line: 11, text: "    let shipping = shipping_for(items);" },
            { kind: "added", new_line: 12, text: "    items + shipping" },
            { kind: "context", old_line: 12, new_line: 13, text: "}" },
          ],
        },
      ],
    },
  ],
};

async function main() {
  const [webDir, api] = process.argv.slice(2);
  if (!webDir || !api) {
    console.error("使い方: node review-head.mjs <deck-web の出力先> <API のオリジン>");
    process.exit(2);
  }
  fs.mkdirSync(SHOTS, { recursive: true });
  const split = fs.readdirSync(webDir).some((name) => /^split_.*\.wasm$/.test(name));
  const web = serve(webDir, api);
  await new Promise((done) => web.listen(0, "127.0.0.1", done));
  const base = `http://127.0.0.1:${web.address().port}`;
  const browser = await chromium.launch({ executablePath: process.env.CHROME_PATH || undefined, args: ["--no-sandbox"] });

  /// 作業の会話を開き、「変更」へ切り替える。`said` は会話の発言（[役割, 本文] の並び）、`pr` は Track のカードの PR
  /// （`null` なら PR なし）、`track` が偽なら、どの Track にも結び付けない。`stay` なら、「変更」へは切り替えない。
  async function open({ mobile = false, theme = "dark", state = "idle", said = [["user", "合計を直して"], ["assistant", report(REPORT)]], pr = PR, branch = BRANCH, track = true, stay = false } = {}) {
    // 途中で変えられる会話の発言と、分けた部品を読めなくするか。変更と分けた部品を読んだ回数。
    const now = { said: [...said], diffs: 0, parts: 0, cut: false };
    const context = await browser.newContext({
      viewport: mobile ? { width: 390, height: 844 } : { width: 1280, height: 1000 },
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
    const own = (session) => Object.assign(session, { ownership: { kind: "owned", data: { pid: 1 } }, role: "work", state });
    await page.route(/\/v2\/state(\?|$)/, async (route) => {
      const response = await route.fetch();
      const snapshot = await response.json();
      snapshot.sessions.filter(({ id }) => id === SESSION).forEach(own);
      snapshot.bindings = snapshot.bindings.filter(({ session }) => session !== SESSION);
      const [card] = snapshot.tracks;
      card.display.pr = pr ?? undefined;
      card.pr = pr
        ? { repo: "example/shop", number: 34, url: PR_URL, state: "draft", head_sha: "9c1e5d27aa", origin: branch ? { author: "example", head_branch: branch, cross_repository: false } : undefined }
        : undefined;
      if (track) snapshot.bindings.push({ session: SESSION, target: { kind: "track", data: card.track.id } });
      await route.fulfill({ response, json: snapshot });
    });
    await page.route(new RegExp(`/v2/sessions/${SESSION}$`), async (route) => {
      const response = await route.fetch();
      const body = await response.json();
      own(body.session);
      await route.fulfill({ response, json: body });
    });
    await page.route(new RegExp(`/v2/sessions/${SESSION}/diff$`), (route) => {
      now.diffs += 1;
      return route.fulfill({ json: DIFF });
    });
    await page.route(new RegExp(`/v2/sessions/${SESSION}/queue`), (route) => route.fulfill({ json: { messages: [] } }));
    await page.route(new RegExp(`/v2/sessions/${SESSION}/messages(\\?|$)`), (route) => {
      if (route.request().method() === "POST") {
        sent.push(route.request().postDataJSON());
        return route.fulfill({ json: { queued: false, duplicate: false } });
      }
      const messages = now.said.map(([role, text], index) => ({
        session: SESSION,
        seq: index + 1,
        role,
        blocks: [{ kind: "text", data: { text } }],
        at: "2026-12-24T00:00:00Z",
      }));
      return route.fulfill({ json: { session: SESSION, messages, has_more: false } });
    });
    await page.route(PARTS, (route) => {
      now.parts += 1;
      return now.cut ? route.abort("connectionreset") : route.continue();
    });
    await page.goto(`${base}/web/?theme=${theme}#/sessions/${SESSION}`);
    const tab = page.getByRole("button", { name: "変更", exact: true });
    await tab.waitFor();
    if (!stay) {
      await tab.click();
      await page.getByText("crates/cart/src/total.rs").waitFor();
    }
    return { page, errors, sent, now, tab, old: page.getByText(/この変更を取ったあとに、作業が進んでいます/), summary: page.getByRole("region", { name: "作業の要約" }), pr: page.getByRole("region", { name: "PR の結果" }) };
  }

  /// axe の違反と、画面の横のはみ出しがないことを見る。
  async function sound({ page }, what) {
    const wide = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    assert.ok(wide <= 1, `${what}：横に ${wide}px はみ出す`);
    await page.addScriptTag({ content: axeSource });
    const violations = await page.evaluate(
      async (tags) =>
        (await window.axe.run({ include: [[".review-head"], [".diff-view"]] }, { runOnly: { type: "tag", values: tags } })).violations.flatMap((v) => {
          // 変更の行の名前は「12行目・追加：本文」。axe は、読み上げから外した左の行番号と印も見える字として数え、名前に
          // ないと言う。本文（長い行は80字まで）が名前に入っていることは下で別に見るので、この行のこの規則だけ数えない。
          const nodes = v.nodes.filter((n) => v.id !== "label-content-name-mismatch" || !document.querySelector(n.target.at(-1))?.matches(".diff-row"));
          return nodes.length ? [`${v.id}: ${nodes.map((n) => n.target.join(" ")).join("、")}`] : [];
        }),
      TAGS,
    );
    assert.deepEqual(violations, [], what);
    const rows = await page.locator(".diff-row").evaluateAll((all) => all.map((row) => [row.getAttribute("aria-label"), row.querySelector(".diff-code").textContent.trim()]));
    assert.ok(rows.length > 0, `${what}：変更の行がない`);
    for (const [name, code] of rows) assert.ok(name.includes(code), `${what}：行の名前「${name}」に本文がない`);
  }
  const photo = ({ page }, name) => page.screenshot({ path: path.join(SHOTS, `${name}.png`) });
  const shows = (at, text) => at.getByText(text).first().waitFor();

  const checks = {
    async "報告の要約と PR の結果と変更が、1つの画面に出る"() {
      for (const [mobile, theme] of [[false, "dark"], [false, "light"], [true, "dark"], [true, "light"]]) {
        const at = await open({ mobile, theme });
        await shows(at.summary, "できた");
        await shows(at.summary, REPORT.did);
        const [title, badge] = [await at.summary.getByRole("heading").boundingBox(), await at.summary.getByText("できた", { exact: true }).boundingBox()];
        assert.ok(badge.y < title.y + title.height && badge.x - (title.x + title.width) < 40, "結果の札が題の横にない");
        await shows(at.summary, /42件 成功/);
        await shows(at.summary, REPORT.left);
        assert.equal(await at.summary.getByText(/deck-report/).count(), 0, "報告の JSON がそのまま出た");
        const link = at.pr.getByRole("link", { name: PR.label });
        assert.equal(await link.getAttribute("href"), PR_URL);
        assert.equal(await link.getAttribute("rel"), "noopener");
        await shows(at.pr, "CI 失敗");
        await shows(at.pr, "CI は PR の先頭（9c1e5d2）の結果です。");
        await shows(at.pr, /まだ commit や push をしていない分も入ります/);
        assert.equal(await at.old.count(), 0, "取ったばかりの変更を古いと言った");
        const what = `${mobile ? "mobile" : "desktop"}-${theme}`;
        await sound(at, what);
        await at.page.evaluate(() => window.scrollTo(0, 0));
        await photo(at, `report-${what}`);
        if (mobile) {
          await at.pr.scrollIntoViewIfNeeded();
          await at.page.getByText("crates/cart/src/total.rs").scrollIntoViewIfNeeded();
          await photo(at, `report-${what}-below`);
        }
        assert.deepEqual(at.errors, []);
      }
    },
    async "要約の下の変更の行へコメントして、直しを頼める"() {
      const at = await open();
      await at.page.getByText("let shipping = shipping_for(items);").click();
      await at.page.getByRole("textbox", { name: "この行へのコメント" }).fill("送料なしの店も見てください");
      await at.page.getByRole("button", { name: "コメントを足す" }).click();
      await at.page.getByRole("button", { name: "まとめて送る" }).click();
      for (let n = 0; n < 100 && at.sent.length === 0; n += 1) await at.page.waitForTimeout(50);
      assert.equal(at.sent.length, 1);
      assert.match(JSON.stringify(at.sent[0]), /送料なしの店も見てください/);
      assert.equal(await at.old.count(), 0, "自分が送っただけで、変更を古いと言った");
      assert.deepEqual(at.errors, []);
    },
    async "直しのあとに返答が届いたら、下の変更は古いと言い、取り直すと消える"() {
      for (const mobile of [false, true]) {
        const at = await open({ mobile, theme: mobile ? "light" : "dark" });
        await at.page.getByText("let shipping = shipping_for(items);").click();
        await at.page.getByRole("textbox", { name: "この行へのコメント" }).fill("送料なしの店も見てください");
        await at.page.getByRole("button", { name: "コメントを足す" }).click();
        at.now.said.push(["user", "送料なしの店も見てください"], ["assistant", report({ ...REPORT, did: "送料なしの店も直した" })]);
        await at.page.getByRole("button", { name: "まとめて送る" }).click();
        // 送ると会話へ戻る。「変更」を開き直すと、前に取った変更がそのまま出る。
        await at.page.getByRole("list", { name: "会話" }).waitFor();
        await at.tab.click();
        await shows(at.summary, "送料なしの店も直した");
        await at.old.waitFor();
        await sound(at, "古い変更");
        await at.old.scrollIntoViewIfNeeded();
        await photo(at, `old-diff-${mobile ? "mobile-light" : "desktop-dark"}`);
        // 書きかけのコメントがあれば、取り直すと消えると先に言う。
        const loses = at.page.getByText(/書きかけのコメントは消える/);
        assert.equal(await loses.count(), 0);
        await at.page.getByText("items + shipping").click();
        await at.page.getByRole("textbox", { name: "この行へのコメント" }).fill("書きかけ");
        await loses.waitFor();
        assert.equal(at.now.diffs, 1, "ひとりでに取り直した");
        await at.page.getByRole("region", { name: "作業の変更" }).getByRole("button", { name: "取り直す" }).click();
        await at.old.waitFor({ state: "detached" });
        assert.equal(at.now.diffs, 2);
        assert.deepEqual(at.errors, []);
      }
    },
    async "途中で止まった作業の返答と、別のブランチの PR は、そう言う"() {
      const at = await open({ state: "interrupted", said: [["user", "合計を直して"], ["assistant", "まず試験を足します"]], branch: "fix/coupon" });
      await shows(at.summary, "作業が途中で止まる前の返答です。");
      await shows(at.pr, "この PR は、下の変更とは別のブランチのものです。");
      await sound(at, "止まった作業");
      await photo(at, "halted-desktop-dark");
      const unknown = await open({ branch: null });
      await shows(unknown.pr, /同じブランチかは、確かめられていません/);
      assert.deepEqual([...at.errors, ...unknown.errors], []);
    },
    async "コメントは、送る前の一覧へ溜まる"() {
      const at = await open();
      await at.page.getByText("let shipping = shipping_for(items);").click();
      await at.page.getByRole("textbox", { name: "この行へのコメント" }).fill("ここも");
      await at.page.getByRole("button", { name: "コメントを足す" }).click();
      await at.page.getByRole("button", { name: "変更・コメント 1" }).waitFor();
      assert.deepEqual(at.errors, []);
    },
    async "報告がなければ返答の先頭を出し、途中の返答と PR がないことを言う"() {
      const at = await open({ state: "working", said: [["user", "合計を直して"], ["assistant", `${SAID}\n\n- 試験を足しています`]], pr: null });
      await shows(at.summary, SAID);
      await shows(at.summary, "作業の途中の返答です。終わると新しくなります。");
      await shows(at.pr, "この作業の PR はまだありません。");
      await sound(at, "返答の先頭");
      await photo(at, "text-desktop-dark");
      // 会話へ戻れる。
      await at.summary.getByRole("button", { name: "会話で全文を読む" }).click();
      await at.page.getByRole("list", { name: "会話" }).waitFor();
      assert.equal(await at.summary.count(), 0, "変更が隠れていない");
      assert.deepEqual(at.errors, []);
    },
    async "読めない報告は返答の先頭にし、次の文を送っていれば前の返答だと言う"() {
      const at = await open({ mobile: true, theme: "light", said: [["assistant", report('{"result":"done",}')], ["user", "ここも直して"]], track: false });
      await shows(at.summary, /形が崩れていて読めない/);
      await shows(at.summary, SAID);
      await shows(at.summary, "このあとに送った文への返答は、まだありません。");
      await shows(at.pr, /Track に結び付いていない/);
      await sound(at, "読めない報告");
      await at.page.evaluate(() => window.scrollTo(0, 0));
      await photo(at, "broken-mobile-light");
      assert.deepEqual(at.errors, []);
    },
    async "質問のある報告と、CI の結果がない PR と、返答のない会話"() {
      const question = { ask: "送料は税込みにしますか？", options: ["税込み", "税抜き"], recommended: "税込み" };
      const at = await open({ said: [["assistant", report({ result: "question", did: "", question })]], pr: { label: "PR #34", url: PR_URL } });
      await shows(at.summary, "質問がある");
      await shows(at.summary, question.ask);
      await shows(at.pr, /CI の結果は出せません/);
      await sound(at, "質問のある報告");
      await photo(at, "question-desktop-dark");
      const empty = await open({ said: [["user", "合計を直して"]] });
      await shows(empty.summary, "まだ返答はありません。");
      assert.deepEqual([...at.errors, ...empty.errors], []);
    },
  };

  if (split) {
    checks["分けた「変更」は押すまで読まず、読めなければわけを出し、もう一度押すと出る"] = async () => {
      const at = await open({ stay: true });
      await at.page.getByRole("list", { name: "会話" }).waitFor();
      await at.page.waitForTimeout(1_500);
      const before = at.now.parts;
      at.now.cut = true;
      await at.tab.click();
      const notice = at.page.locator('.session-pane [data-ui="part-missing"]');
      await notice.getByText(/変更を読み込めません/).waitFor();
      assert.ok(at.now.parts > before, "押す前に読んでいた");
      assert.equal(at.now.diffs, 0);
      at.now.cut = false;
      await notice.getByRole("button", { name: "もう一度", exact: true }).click();
      await shows(at.summary, REPORT.did);
      await at.page.getByText("crates/cart/src/total.rs").waitFor();
      assert.deepEqual(at.errors, []);
    };
  }

  Object.assign(checks, checkpointDiffChecks({ browser, base, shots: SHOTS }));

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
