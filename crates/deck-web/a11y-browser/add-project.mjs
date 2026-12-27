// 画面から企画を足す・外す（#419）を、headless Chrome で通す。
//
// 使い方: node add-project.mjs <deck-web の出力先> <API のオリジン>
// API は見本のサーバー（dev_server --sample）。見本のサーバーは足した企画の記録を持たないので、
// /v2/project-registry の口はここで受けて答え、送る要求の中身を見る（GitHub には何も送らない）。
//
// 見ること：企画が1つもない Deck から、キーボードだけで足せること、確かめるまでと、リポジトリを変えたあとは
// 押せないこと、名義・公開か・注意が押す前に見えること、失敗の文がそのまま出て入れた値が残り、同じ中身で
// 押し直せること、前の企画の続きは ID を変えられないこと、足せない相手ではわけが出て押せないこと、足した企画の
// 上の帯、手元の clone の用意と起点の枝、企画の設定から外せること、狭い画面、axe の違反がないこと。写真を add-project/ に残す。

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
const SHOTS = path.join(here, "add-project");
const LOOKS = [
  { name: "desktop-dark", theme: "dark" },
  { name: "desktop-light", theme: "light" },
  { name: "mobile-dark", theme: "dark", mobile: true },
  { name: "mobile-light", theme: "light", mobile: true },
];
const ID = "example-guide";
const REPO = "sorairodesk/example-guide";
const WARNINGS = ["名義 sorairodesk は書き込めない。看板は使えるが、作業の PR は出せない"];
const BUSY = "作業の会話が動いているか、答えか順番を待っているので外せない。終わるのを待つか、止めてから外す: 「見本の会話」";

const UNREADABLE = "projects.json を読めない（手で直すまで、企画を足す・外すは使えない）: expected value at line 1 column 1";

const checked = (more = {}) => ({
  login: "sorairodesk",
  found: { repo: { owner: "sorairodesk", name: "example-guide" }, private: false, default_branch: "main", size_kib: 5300 },
  suggested: { id: ID, name: "example-guide", resumes: false },
  refusals: [],
  warnings: [],
  ...more,
});

async function main() {
  const [webDir, api] = process.argv.slice(2);
  if (!webDir || !api) {
    console.error("使い方: node add-project.mjs <deck-web の出力先> <API のオリジン>");
    process.exit(2);
  }
  fs.mkdirSync(SHOTS, { recursive: true });
  const web = serve(webDir, api);
  await new Promise((done) => web.listen(0, "127.0.0.1", done));
  const base = `http://127.0.0.1:${web.address().port}`;
  const browser = await chromium.launch({ executablePath: process.env.CHROME_PATH || undefined, args: ["--no-sandbox"] });

  /// 画面を開く。`none` は企画のない Deck、`added` は初めから足してある企画。`early` は、足す答えより先に
  /// 企画が画面に届いたことにする（本物のサービスはこの順で返す）。`made` は、前に作った clone が残って
  /// いる。`checks`・`adds`・`removes`・`clones` は
  /// 口の答えを順に並べたもの（省くと、うまくいく）。
  async function open(at, { theme = "dark", mobile = false, none = false, added = [], early = false, change = {}, checks = [], adds = [], removes = [], clones = [], made = false } = {}) {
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
    const registry = { projects: added, config_projects: ["shop"], unused: [], ...change };
    const entry = ({ id, name, clone, base }, startable = false) => ({
      id,
      name,
      repos: [{ owner: "sorairodesk", name: "example-guide" }],
      added_at: new Date().toISOString().replace(/\.\d+Z$/, "Z"),
      startable,
      base,
      clone: clone === true ? { state: "queued" } : clone || undefined,
    });
    if (added.length > 0) registry.projects = added.map((project) => ({ ...entry(project, project.startable), ...project }));
    page.on("pageerror", (error) => errors.push(String(error)));
    await page.route(/\/v2\/state(\?|$)/, async (route) => {
      const response = await route.fetch();
      const snapshot = await response.json();
      const like = snapshot.projects.find((project) => project.id === "shop");
      const own = (project) => project === ID || none;
      if (none) snapshot.attention = [];
      if (early) snapshot.projects.push({ ...like, id: ID, name: "使い方の見本", active: true });
      for (const list of ["works", "tracks"]) snapshot[list] = snapshot[list].filter((row) => !own(row.work?.project ?? row.project));
      if (none) snapshot.projects = [];
      // 足した企画は、サービスが出来事で届ける。ここでは、足したあとに読む値に入れておく。
      for (const { id, name, repos } of registry.projects) {
        snapshot.projects.push({ ...like, id, name, repos, column: "todo", active: true });
      }
      await route.fulfill({ response, json: snapshot });
    });
    const failure = (message) => ({ status: 409, json: { kind: "conflict", message } });
    await page.route(/\/v2\/project-registry(\/check|\/clone|\/remove)?$/, async (route) => {
      const request = route.request();
      // 画面の印のない要求は、サービスが人のものとみなさない。
      assert.equal(await request.headerValue("x-deck-screen"), "project-registry");
      if (request.method() === "GET") return route.fulfill({ json: registry });
      const body = request.postDataJSON();
      const kind = new URL(request.url()).pathname.split("/").at(-1);
      sent.push([kind, body]);
      if (kind === "check") return route.fulfill({ json: checks.shift() ?? checked() });
      const refused = { remove: removes, clone: clones }[kind]?.shift() ?? (kind === "project-registry" ? adds.shift() : undefined);
      if (refused) return route.fulfill(failure(refused));
      if (kind === "remove") {
        if (!registry.projects.some(({ id }) => id === body.id)) registry.projects.push(entry({ id: body.id, name: body.id }));
        registry.projects.find(({ id }) => id === body.id).removed_at = "2026-12-25T00:00:00Z";
        registry.unused = registry.unused.filter(({ id }) => id !== body.id);
      }
      else if (kind === "clone") {
        const own = registry.projects.find(({ id }) => id === body.id);
        Object.assign(own, { base: body.base ?? own.base, ...(made ? { startable: true, clone: { state: "ready", path: "/work/a" } } : { clone: { state: "queued" } }) });
      } else registry.projects.push(entry(body));
      return route.fulfill({ json: registry });
    });
    await page.goto(`${base}/web/?theme=${theme}${at}`);
    return { page, errors, sent, registry };
  }

  const button = (at, name) => at.getByRole("button", { name, exact: true });
  const form = (page) => page.locator('[data-ui="add-project-form"]');
  const repoField = (page) => page.getByLabel(/^リポジトリ（/);
  const addButton = (page) => button(form(page), "企画を足す");
  const said = (page, text) => page.locator('[data-ui="add-project-said"]').getByText(text).waitFor();
  const shot = (page, name) => page.screenshot({ path: path.join(SHOTS, `${name}.png`), fullPage: true });

  /// 画面の axe の違反と、横のはみ出しがないことを見る。
  async function sound(page, what) {
    const wide = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    assert.ok(wide <= 1, `${what}：横に ${wide}px はみ出す`);
    await page.addScriptTag({ content: axeSource });
    const violations = await page.evaluate(
      async (tags) =>
        (await window.axe.run(document.querySelector("main"), { runOnly: { type: "tag", values: tags } })).violations.map(
          (v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join("、")}`,
        ),
      TAGS,
    );
    assert.deepEqual(violations, [], what);
  }

  /// リポジトリを入れて確かめる。
  async function check(page, repo = REPO) {
    await repoField(page).fill(repo);
    await button(page, "確かめる").click();
  }

  const checks = {
    async "企画が1つもない Deck から、キーボードだけで足せる"() {
      const { page, errors, sent } = await open("#/", { none: true, checks: [checked({ warnings: WARNINGS })] });
      await page.getByText("企画がありません").waitFor();
      /// Tab で `name` の部品まで進む。
      const tabTo = async (role, name) => {
        const target = page.getByRole(role, { name, exact: typeof name === "string" }).last();
        for (let n = 0; n < 60; n += 1) {
          await page.keyboard.press("Tab");
          if (await target.evaluate((el) => el === document.activeElement).catch(() => false)) return;
        }
        throw new Error(`Tab で「${name}」に届かない`);
      };
      await tabTo("link", "最初の企画を足す");
      await page.keyboard.press("Enter");
      await repoField(page).waitFor();
      assert.equal(await page.evaluate(() => location.hash), "#/new-project");
      assert.ok(await addButton(page).isDisabled());
      await page.getByText("先にリポジトリを確かめてください。").waitFor();
      await tabTo("textbox", /^リポジトリ（/);
      await page.keyboard.type(REPO);
      await page.keyboard.press("Enter");
      await said(page, "確かめました。足せます。注意が1件あります。");
      const result = page.locator('[data-ui="add-project-result"]');
      for (const text of [REPO, "sorairodesk", "公開（だれでも読めます）", "約 5 MB", WARNINGS[0]]) {
        await result.getByText(text, { exact: true }).waitFor();
      }
      await tabTo("textbox", "企画の名前");
      await page.keyboard.press("Control+A");
      await page.keyboard.type("使い方の見本");
      await tabTo("button", "企画を足す");
      await page.keyboard.press("Enter");
      await said(page, "足しました。企画の画面へ移ります。");
      await page.waitForFunction((id) => location.hash === `#/projects/${id}`, ID);
      assert.deepEqual(sent, [
        ["check", { repo: REPO }],
        // 初めの形のままなら、clone を用意し、枝は送らない。
        ["project-registry", { id: ID, name: "使い方の見本", repo: REPO, expected_login: "sorairodesk", clone: true }],
      ]);
      assert.deepEqual(errors, []);
    },
    async "足した企画が先に届いていても、足せたことを言ってから移る"() {
      const { page, errors } = await open("#/new-project", { early: true });
      await check(page);
      await addButton(page).click();
      await said(page, "足しました。企画の画面へ移ります。");
      await page.waitForFunction((id) => location.hash === `#/projects/${id}`, ID);
      await page.getByText("Issue を読み込んでいます（長くて約3分）").waitFor();
      assert.deepEqual(errors, []);
    },
    async "確かめたあとに名義が変わったら、わけを出し、確かめ直すと足せる"() {
      const why = "確かめたときの名義は sorairodesk で、今は other。もう一度確かめる";
      const { page, errors, sent } = await open("#/new-project", { checks: [checked(), checked({ login: "other" })], adds: [why] });
      await check(page);
      await page.getByLabel("企画の名前").fill("見本");
      await addButton(page).click();
      await page.getByRole("alert").getByText(why, { exact: true }).waitFor();
      await button(page, "確かめる").click();
      await page.locator('[data-ui="add-project-result"]').getByText("other", { exact: true }).waitFor();
      await addButton(page).click();
      await page.waitForFunction((id) => location.hash === `#/projects/${id}`, ID);
      assert.deepEqual(sent.at(-1), ["project-registry", { id: ID, name: "見本", repo: REPO, expected_login: "other", clone: true }]);
      assert.deepEqual(errors, []);
    },
    async "失敗の文がそのまま出て、入れた値は消えず、同じ中身で押し直せる"() {
      const why = "projects.json に書けない: 空きがない";
      const { page, errors, sent } = await open("#/new-project", { adds: [why] });
      await check(page);
      await page.getByLabel("企画の名前").fill("見本");
      await page.getByLabel(/^ID（/).fill("sample-guide");
      await addButton(page).click();
      await page.getByRole("alert").getByText(why).waitFor();
      await sound(page, "足せなかったとき");
      assert.equal(await repoField(page).inputValue(), REPO);
      assert.equal(await page.getByLabel("企画の名前").inputValue(), "見本");
      assert.equal(await page.getByLabel(/^ID（/).inputValue(), "sample-guide");
      await addButton(page).click();
      await page.waitForFunction(() => location.hash === "#/projects/sample-guide");
      const adds = sent.filter(([kind]) => kind === "project-registry").map(([, body]) => body);
      assert.equal(adds.length, 2);
      assert.deepEqual(adds[0], adds[1]);
      assert.deepEqual(errors, []);
    },
    async "リポジトリを変えたら、もう一度確かめるまで押せない"() {
      const refused = "sorairodesk/none を名義 sorairodesk で読めない。名前が違うか、sorairodesk に読む権限がない";
      const { page, errors } = await open("#/new-project", {
        checks: [checked(), checked({ found: undefined, suggested: undefined, refusals: [refused] }), checked({ suggested: { id: "other-guide", name: "other-guide", resumes: false } }), checked({ suggested: { id: "Old_Guide", name: "前の見本", resumes: true } })],
      });
      assert.ok(await button(page, "確かめる").isDisabled());
      await check(page);
      await page.getByLabel("企画の名前").fill("");
      await page.getByText("名前は1〜80文字で書いてください。").waitFor();
      assert.ok(await addButton(page).isDisabled());
      await page.getByLabel("企画の名前").fill("見本");
      assert.ok(await addButton(page).isEnabled());
      await repoField(page).fill("sorairodesk/none");
      await page.getByText("リポジトリを変えたので、もう一度確かめてください。").waitFor();
      assert.ok(await addButton(page).isDisabled());
      assert.equal(await page.locator('[data-ui="add-project-result"]').count(), 0);
      assert.equal(await page.locator('[data-ui="add-project-said"]').textContent(), "");
      await button(page, "確かめる").click();
      await page.getByText(refused).waitFor();
      await said(page, "確かめました。このリポジトリは足せません。");
      assert.ok(await addButton(page).isDisabled());
      await sound(page, "足せないリポジトリ");
      await shot(page, "refused-desktop-dark");
      // 間に足せないリポジトリを挟んでも、前のリポジトリの ID は残らない。
      await check(page, "sorairodesk/other-guide");
      const id = page.getByLabel(/^ID（/);
      await id.waitFor();
      assert.equal(await id.inputValue(), "other-guide");
      // 前の企画の続きは、前の ID でだけ足せる。
      await check(page);
      await page.locator('[data-ui="add-project-form"] input[readonly]').waitFor();
      assert.equal(await id.inputValue(), "Old_Guide");
      assert.equal(await id.getAttribute("readonly"), "");
      assert.equal(await page.getByLabel("企画の名前").inputValue(), "見本");
      assert.ok(await addButton(page).isEnabled());
      assert.deepEqual(errors, []);
    },
    async "足せない相手には、わけを出して押せないようにする"() {
      for (const [change, why] of [
        [{ read_only: "この画面からは企画を変えられない" }, "いまは企画を足せません：この画面からは企画を変えられない"],
        [{ unreadable: UNREADABLE }, `いまは企画を足せません：${UNREADABLE}`],
      ]) {
        const { page, errors } = await open("#/new-project", { change });
        await page.getByText(why).waitFor();
        await repoField(page).fill(REPO);
        assert.ok(await button(page, "確かめる").isDisabled());
        assert.ok(await addButton(page).isDisabled());
        await sound(page, String(why));
        assert.deepEqual(errors, []);
      }
    },
    async "ホームと左の欄から開け、企画がないときの案内も、どの見え方でも崩れない"() {
      for (const look of LOOKS) {
        const { page, errors } = await open("#/", { ...look, none: true });
        await page.getByRole("link", { name: "最初の企画を足す" }).waitFor();
        await sound(page, `企画がないとき ${look.name}`);
        // 右上の道具は本文に重ねて置いてあるので、案内の文と重ならないことを見る。
        const box = (at) => page.locator(at).boundingBox();
        const [tools, hint] = [await box(".top-end"), await box('[data-ui="deck-empty-hint"]')];
        assert.ok(hint.y >= tools.y + tools.height || hint.x + hint.width <= tools.x, `案内と右上の道具が重なる ${look.name}`);
        await shot(page, `empty-${look.name}`);
        const link = look.mobile ? page.locator('[data-ui="deck-add-project"]') : page.locator('[data-ui="nav-add-project"]');
        await link.click();
        await repoField(page).waitFor();
        assert.deepEqual(errors, []);
      }
    },
    async "足す画面が、どの見え方でも崩れない"() {
      for (const look of LOOKS) {
        const { page, errors } = await open("#/new-project", { ...look, checks: [checked({ warnings: WARNINGS })] });
        await check(page);
        await page.getByText(WARNINGS[0]).waitFor();
        await sound(page, `足す画面 ${look.name}`);
        await shot(page, `new-project-${look.name}`);
        assert.deepEqual(errors, []);
      }
    },
    async "足したばかりの企画に、読み込み中と、作業を始められないことを出す"() {
      for (const look of [LOOKS[0], LOOKS[3]]) {
        const { page, errors } = await open(`#/projects/${ID}`, { ...look, added: [{ id: ID, name: "使い方の見本" }] });
        await page.getByText("Issue を読み込んでいます（長くて約3分）").waitFor();
        await page.getByText("看板・Idea・会話だけを使えます。作業を始めるには、手元の clone が要ります。").waitFor();
        await sound(page, `足したばかりの企画 ${look.name}`);
        await shot(page, `loading-${look.name}`);
        assert.deepEqual(errors, []);
      }
      // 設定のファイルの企画には出さない。
      const { page } = await open("#/projects/shop", { added: [{ id: ID, name: "使い方の見本" }] });
      await page.locator('[data-ui="works-board"]').waitFor();
      await page.waitForTimeout(500);
      assert.equal(await page.locator('[data-ui="project-loading-issues"], [data-ui="project-clone"], [data-ui="project-stuck-issues"]').count(), 0);
    },
    async "起点の枝を変えたら、確かめ直すまで足せず、確かめた枝を送る"() {
      const missing = "sorairodesk/example-guide に、枝 develp がない";
      const notice = "起点の枝 develop は既定の枝でないので、PR を merge しても Issue は自動で閉じない";
      const { page, errors, sent } = await open("#/new-project", {
        checks: [checked(), checked({ refusals: [missing] }), checked({ base: "develop", warnings: [notice] })],
      });
      await check(page);
      await said(page, "確かめました。足せます。");
      assert.ok(await addButton(page).isEnabled());
      const fold = page.locator('[data-ui="add-project-base"]');
      await fold.locator("summary").click();
      const base = page.getByLabel(/^起点の枝（/);
      assert.equal(await base.getAttribute("placeholder"), "main");
      // 打ち間違いは、サービスのわけがそのまま出る。枝の欄は消えず、その場で Enter を押して確かめ直せる。
      await base.fill("develp");
      await page.getByText("起点の枝を変えたので、もう一度確かめてください。").waitFor();
      assert.ok(await addButton(page).isDisabled());
      await base.press("Enter");
      await page.getByText(missing).waitFor();
      assert.ok(await addButton(page).isDisabled());
      await base.fill("develop");
      await base.press("Enter");
      await page.getByText(notice).waitFor();
      await sound(page, "起点の枝");
      await shot(page, "base-desktop-dark");
      const clone = page.getByLabel(/^作業もできるようにする/);
      assert.ok(await clone.isChecked());
      await clone.uncheck();
      await page.getByText(/^看板・Idea・会話だけの企画になります/).waitFor();
      await addButton(page).click();
      await page.waitForFunction((id) => location.hash === `#/projects/${id}`, ID);
      assert.deepEqual(sent, [
        ["check", { repo: REPO }],
        ["check", { repo: REPO, base: "develp" }],
        ["check", { repo: REPO, base: "develop" }],
        // チェックを外したら、clone は送らない。
        ["project-registry", { id: ID, name: "example-guide", repo: REPO, expected_login: "sorairodesk", base: "develop" }],
      ]);
      assert.deepEqual(errors, []);
    },
    async "clone を用意できないリポジトリは、断りの文がそのまま出て、看板だけなら足せる"() {
      const why = "リポジトリ sorairodesk/.github の名前はフォルダ名にできないので、clone を用意できない";
      const { page, errors, sent } = await open("#/new-project", { checks: [checked({ warnings: [`${why}。看板だけなら足せる`] })], adds: [why] });
      await check(page);
      await page.getByText(`${why}。看板だけなら足せる`).waitFor();
      await addButton(page).click();
      await page.getByRole("alert").getByText(why, { exact: true }).waitFor();
      await page.getByLabel(/^作業もできるようにする/).uncheck();
      await addButton(page).click();
      await page.waitForFunction((id) => location.hash === `#/projects/${id}`, ID);
      assert.deepEqual(sent.slice(1).map(([, body]) => body.clone), [true, undefined]);
      assert.deepEqual(errors, []);
    },
    async "clone の用意の途中・失敗・やり直し・できたを、企画の画面で見る"() {
      const reason = "ディスクの空きが足りない";
      const { page, errors, sent, registry } = await open(`#/projects/${ID}`, { added: [{ id: ID, name: "使い方の見本", clone: { state: "cloning" } }] });
      const band = page.locator('[data-ui="project-clone"]');
      await band.getByText(/^手元の clone を用意しています/).waitFor();
      assert.equal(await band.getByRole("button").count(), 0);
      await sound(page, "clone を用意している");
      await shot(page, "clone-preparing-desktop-dark");
      // 様子は出来事で届かないので、画面が取り直す。
      registry.projects[0].clone = { state: "failed", reason };
      await band.getByText(`手元の clone を用意できませんでした：${reason}`).waitFor();
      await sound(page, "clone を用意できなかった");
      await shot(page, "clone-failed-desktop-dark");
      await button(band, "やり直す").focus();
      await page.keyboard.press("Enter");
      await band.getByText(/^手元の clone を用意しています/).waitFor();
      await page.waitForFunction(() => document.activeElement?.dataset.ui === "project-clone-state");
      assert.deepEqual(sent, [["clone", { id: ID }]]);
      Object.assign(registry.projects[0], { startable: true, clone: { state: "ready", path: "/work/.clones/sorairodesk/example-guide", stuck_issues: [3, 12] } });
      await band.getByRole("status").getByText("手元の clone を用意できました。作業を始められます。").waitFor();
      assert.equal(await page.evaluate(() => document.activeElement?.dataset.ui), "project-clone-state");
      await sound(page, "clone を用意できた");
      await shot(page, "clone-ready-desktop-dark");
      await page.getByText("前の作業フォルダが残っているので始められない Issue：#3、#12").waitFor();
      // できたあとは、もう取り直さない。
      let reads = 0;
      page.on("request", (request) => (reads += request.url().endsWith("/v2/project-registry") ? 1 : 0));
      await page.waitForTimeout(12_000);
      assert.equal(reads, 0);
      assert.deepEqual(errors, []);
    },
    async "前に作った clone があれば、頼むとすぐできたと言い、焦点を失わない"() {
      const { page, errors } = await open(`#/projects/${ID}`, { added: [{ id: ID, name: "使い方の見本" }], made: true });
      const band = page.locator('[data-ui="project-clone"]');
      await button(band, "作業もできるようにする").focus();
      await page.keyboard.press("Enter");
      await band.getByText("手元の clone を用意できました。作業を始められます。").waitFor();
      await page.waitForFunction(() => document.activeElement?.dataset.ui === "project-clone-state");
      assert.deepEqual(errors, []);
      // 開いたときにもうできている企画には、出さない。
      const ready = await open(`#/projects/${ID}`, { added: [{ id: ID, name: "使い方の見本", startable: true, clone: { state: "ready", path: "/work/a" } }] });
      await ready.page.locator('[data-ui="works-board"]').waitFor();
      await ready.page.waitForTimeout(500);
      assert.equal(await ready.page.locator('[data-ui="project-clone"]').count(), 0);
    },
    async "用意の途中と失敗が、スマホの幅と明るい画面でも崩れない"() {
      const closed = "この画面からは企画を変えられない";
      for (const look of [LOOKS[1], LOOKS[2], LOOKS[3]]) {
        for (const [name, clone] of [["preparing", { state: "queued" }], ["failed", { state: "failed", reason: "ディスクの空きが足りない" }]]) {
          const { page, errors } = await open(`#/projects/${ID}`, { ...look, added: [{ id: ID, name: "使い方の見本", clone }], change: { read_only: closed } });
          await page.locator('[data-ui="project-clone"]').waitFor();
          // 待つだけの間は、頼めないとは言わない。
          assert.equal(await page.getByText(/^いまは用意を頼めません/).count(), name === "failed" ? 1 : 0);
          await sound(page, `clone の様子 ${name} ${look.name}`);
          await shot(page, `clone-${name}-${look.name}`);
          assert.deepEqual(errors, []);
        }
      }
    },
    async "看板だけの企画に、あとから枝を選んで clone を用意できる"() {
      for (const look of LOOKS) {
        const why = "sorairodesk/example-guide に、枝 develop がない";
        const { page, errors, sent } = await open(`#/projects/${ID}`, { ...look, added: [{ id: ID, name: "使い方の見本" }], clones: [why] });
        const band = page.locator('[data-ui="project-clone"]');
        await band.locator("summary").click();
        await band.getByLabel(/^起点の枝（/).fill("develop");
        await band.getByText(/既定の枝でない枝に向けた PR は、merge しても Issue が自動で閉じません/).waitFor();
        await sound(page, `看板だけの企画 ${look.name}`);
        await shot(page, `clone-board-only-${look.name}`);
        await button(band, "作業もできるようにする").click();
        await band.getByRole("alert").getByText(why).waitFor();
        assert.equal(await band.getByLabel(/^起点の枝（/).inputValue(), "develop");
        await button(band, "作業もできるようにする").click();
        await band.getByText(/^手元の clone を用意しています/).waitFor();
        assert.deepEqual(sent, [["clone", { id: ID, base: "develop" }], ["clone", { id: ID, base: "develop" }]]);
        assert.deepEqual(errors, []);
      }
      const closed = "この画面からは企画を変えられない";
      const { page } = await open(`#/projects/${ID}`, { added: [{ id: ID, name: "使い方の見本", base: "develop" }], change: { read_only: closed } });
      const band = page.locator('[data-ui="project-clone"]');
      await band.getByText(`いまは用意を頼めません：${closed}`).waitFor();
      await band.getByText(/^起点の枝は develop に決めてあります。/).waitFor();
      assert.equal(await band.locator("summary").count(), 0);
      assert.ok(await button(band, "作業もできるようにする").isDisabled());
      await sound(page, "clone を頼めない相手");
    },
    async "企画の設定に、起点の枝と clone の場所を出す"() {
      const path_ = "/home/deck/worktrees/.clones/sorairodesk/example-guide";
      for (const look of LOOKS) {
        const { page, errors } = await open(`#/projects/${ID}/settings`, { ...look, added: [{ id: ID, name: "使い方の見本", base: "develop", startable: true, clone: { state: "ready", path: path_ } }] });
        const place = page.locator('[data-ui="project-place"]');
        await place.getByText("develop", { exact: true }).waitFor();
        await place.getByText(path_, { exact: true }).waitFor();
        await place.getByText(/外して足し直します/).waitFor();
        await sound(page, `起点の枝と clone の場所 ${look.name}`);
        await place.scrollIntoViewIfNeeded();
        await place.screenshot({ path: path.join(SHOTS, `place-${look.name}.png`) });
        assert.deepEqual(errors, []);
      }
    },
    async "企画の設定から外せる。断られたら、わけをそのまま出す"() {
      for (const look of LOOKS) {
        const { page, errors, sent } = await open(`#/projects/${ID}/settings`, { ...look, added: [{ id: ID, name: "使い方の見本" }], removes: [BUSY] });
        const panel = page.locator('[data-ui="remove-project-panel"]');
        await panel.locator("summary").click();
        await panel.getByText(/^止まるもの：/).waitFor();
        await panel.getByText(/^残るもの：/).waitFor();
        await sound(page, `外すところ ${look.name}`);
        // ダブルクリックでは外れない。
        await button(panel, "この企画を外す").dblclick();
        const again = button(panel, "もう一度押すと外します");
        await again.waitFor();
        assert.deepEqual(sent, []);
        await panel.scrollIntoViewIfNeeded();
        await panel.screenshot({ path: path.join(SHOTS, `remove-${look.name}.png`) });
        await again.click();
        await panel.getByRole("alert").getByText(BUSY).waitFor();
        await sound(page, `外せなかったとき ${look.name}`);
        await button(panel, "この企画を外す").click();
        await again.click();
        await panel.getByRole("status").getByText("外しました。").waitFor();
        await panel.getByText(/^この企画は外してあります/).waitFor();
        await sound(page, `外したあと ${look.name}`);
        assert.deepEqual(sent, [["remove", { id: ID }], ["remove", { id: ID }]]);
        assert.deepEqual(errors, []);
      }
    },
    async "キーボードだけで外せて、焦点が次に押すものへ移る"() {
      const { page, errors, sent } = await open(`#/projects/${ID}/settings`, { added: [{ id: ID, name: "使い方の見本" }], removes: [BUSY] });
      const panel = page.locator('[data-ui="remove-project-panel"]');
      const onFocus = async (target) => page.waitForFunction((el) => el === document.activeElement, await target.elementHandle());
      const first = button(panel, "この企画を外す");
      const again = button(panel, "もう一度押すと外します");
      await panel.locator("summary").focus();
      await page.keyboard.press("Enter");
      await first.waitFor();
      await page.keyboard.press("Tab");
      await onFocus(first);
      // Enter を押し続けても、確かめを読む前には外さない。
      await page.keyboard.down("Enter");
      await onFocus(again);
      for (let n = 0; n < 5; n += 1) await page.keyboard.down("Enter");
      await page.keyboard.up("Enter");
      assert.deepEqual(sent, []);
      // Tab は、押し続けて来ても止まらずに進む。
      await page.keyboard.press("Shift+Tab");
      await onFocus(panel.locator("summary"));
      await page.keyboard.down("Tab");
      await onFocus(again);
      await page.keyboard.down("Tab");
      await page.keyboard.up("Tab");
      await onFocus(button(panel, "やめる"));
      await page.keyboard.press("Enter");
      await onFocus(first);
      assert.deepEqual(sent, []);
      // 1回目は断られ、焦点が元のボタンに戻る。2回目で外れる。
      await page.keyboard.press("Enter");
      await onFocus(again);
      await page.keyboard.press("Enter");
      await panel.getByRole("alert").getByText(BUSY).waitFor();
      await onFocus(first);
      await page.keyboard.press("Enter");
      await onFocus(again);
      await page.keyboard.press("Enter");
      await panel.getByRole("status").getByText("外しました。").waitFor();
      await onFocus(panel.locator("summary"));
      assert.equal(sent.length, 2);
      assert.deepEqual(errors, []);
    },
    async "外す返事を待つ間にほかの欄へ移っていたら、焦点を奪わない"() {
      const { page, errors } = await open(`#/projects/${ID}/settings`, { added: [{ id: ID, name: "使い方の見本" }] });
      let answer;
      const asked = new Promise((begin) => {
        page.route(/\/v2\/project-registry\/remove$/, async (route) => {
          await new Promise((done) => {
            answer = done;
            begin();
          });
          await route.fallback();
        });
      });
      const panel = page.locator('[data-ui="remove-project-panel"]');
      await panel.locator("summary").click();
      await button(panel, "この企画を外す").click();
      await button(panel, "もう一度押すと外します").click();
      await asked;
      const other = page.getByRole("link", { name: "企画を足す画面" }).first();
      await other.focus();
      answer();
      await panel.getByRole("status").getByText("外しました。").waitFor();
      // 焦点は描き直しのあとで移すので、2回描き終わるまで待ってから見る。
      await page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
      assert.ok(await other.evaluate((el) => el === document.activeElement));
      assert.deepEqual(errors, []);
    },
    async "使っていない企画も、わけを読んで外せる"() {
      for (const [reason, config_wins] of [
        ["設定のファイルの企画「shop」に同じリポジトリがある", true],
        ["前にある企画「example-guide」と同じリポジトリを持つ", false],
      ]) {
        const { page, errors, sent } = await open("#/projects/tools/settings", {
          change: { unused: [{ id: "tools", reason, config_wins }] },
        });
        const panel = page.locator('[data-ui="remove-project-panel"]');
        await panel.locator("summary").click();
        await panel.getByText(`画面から足した企画ですが、いまは使っていません：${reason}`).waitFor();
        await panel.getByText(/ほかの企画が同じリポジトリを使っている間は、足し直せません/).waitFor();
        await sound(page, "使っていない企画");
        await button(panel, "この企画を外す").click();
        await button(panel, "もう一度押すと外します").click();
        await panel.getByText(/^この企画は外してあります/).waitFor();
        assert.deepEqual(sent, [["remove", { id: "tools" }]]);
        assert.deepEqual(errors, []);
      }
    },
    async "設定のファイルの企画は、外し方だけを書く"() {
      const { page, errors } = await open("#/projects/shop/settings");
      const panel = page.locator('[data-ui="remove-project-panel"]');
      await panel.locator("summary").click();
      await panel.getByText(/設定のファイルから消して、サービスを起動し直します/).waitFor();
      assert.equal(await panel.getByRole("button").count(), 0);
      await page.getByRole("link", { name: "企画を足す画面" }).waitFor();
      await sound(page, "設定のファイルの企画");
      assert.deepEqual(errors, []);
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
