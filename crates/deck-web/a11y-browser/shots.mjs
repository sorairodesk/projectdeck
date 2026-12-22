// 確認用の一時の台本（#264）。確かめ終わったら元に戻す。
import fs from "node:fs";
import path from "node:path";
import { createRequire } from "node:module";
import { chromium } from "playwright-core";
import { serve } from "./run.mjs";
const require = createRequire(import.meta.url);
const axeSource = fs.readFileSync(require.resolve("axe-core/axe.min.js"), "utf8");
const [dir, api, outDir] = process.argv.slice(2);
fs.mkdirSync(outDir, { recursive: true });
const server = serve(dir, api);
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${server.address().port}`;
const browser = await chromium.launch({ executablePath: process.env.CHROME_PATH, args: ["--no-sandbox"] });
let failed = 0;
const check = (label, ok, note = "") => { if (!ok) failed++; console.log(`${ok ? "OK  " : "NG  "}${label}${note !== "" ? `: ${note}` : ""}`); };
const KEY = "deck-web.gestures";
async function open(stored, phone = true) {
  const context = await browser.newContext({ viewport: phone ? { width: 390, height: 844 } : { width: 1280, height: 900 }, isMobile: phone, hasTouch: phone, deviceScaleFactor: 2, reducedMotion: "reduce", locale: "ja-JP", timezoneId: "Asia/Tokyo" });
  if (stored !== undefined) await context.addInitScript(([k, v]) => { if (sessionStorage.getItem("seeded")) return; sessionStorage.setItem("seeded", "1"); localStorage.setItem(k, v); }, [KEY, stored]);
  const page = await context.newPage();
  page.setDefaultTimeout(20000);
  page.errors = [];
  page.on("pageerror", (e) => page.errors.push(String(e)));
  page.sent = [];
  // 書き込みはサービスに渡さず、断る（見本のデータを変えない）。
  await page.route("**/v2/**", (route) => {
    const q = route.request();
    if (q.method() === "GET") return route.continue();
    page.sent.push(`${q.method()} ${new URL(q.url()).pathname}`);
    return route.fulfill({ status: 503, contentType: "application/json", body: "{}" });
  });
  await page.goto(`${base}/web/?theme=dark#/projects/shop`);
  await page.waitForSelector('[data-ui="works-board"]', { state: "attached" });
  await page.waitForTimeout(1000);
  page.cdp = await context.newCDPSession(page);
  return page;
}
async function swipe(page, selector, dx, dy) {
  const b = await page.locator(selector).first().boundingBox();
  const x = Math.min(Math.max(b.x + b.width / 2, 110), 280), y = Math.min(b.y + Math.min(b.height / 2, 60), 780);
  const at = (t) => [{ x: x + dx * t, y: y + dy * t }];
  await page.cdp.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: at(0) });
  for (const t of [0.25, 0.5, 0.75, 1]) await page.cdp.send("Input.dispatchTouchEvent", { type: "touchMove", touchPoints: at(t) });
  await page.cdp.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
  await page.waitForTimeout(400);
}
const column = (page) => page.evaluate(() => document.querySelector(".board details[open] .column-name")?.textContent ?? "");
async function board(stored) {
  const page = await open(stored);
  const seen = [await column(page)];
  for (const dx of [-90, 90, 90, -50]) { await swipe(page, '[data-ui="works-board"]', dx, 0); seen.push(await column(page)); }
  check(`エラーなし（看板 ${stored}）`, page.errors.length === 0, page.errors.join());
  await page.context().close();
  return seen.join(" ");
}
const usual = await board(undefined);
console.log("看板 既定:", usual);
check("看板：既定は左で右の列、右で左の列、50px は動かない", new Set(usual.split(" ")).size === 3 && usual.split(" ")[0] === usual.split(" ")[2] && usual.split(" ")[3] === usual.split(" ")[4], usual);
const offBoard = await board("board-column");
check("看板：切ると動かない", new Set(offBoard.split(" ")).size === 1, offBoard);
const swapBoard = await board("swap-idea");
check("看板：Idea の入れ替えでは変わらない", swapBoard === usual, swapBoard);
check("看板：読めない値は既定", (await board("{broken")) === usual);

async function ideas(page) {
  if (!(await page.isChecked(".board-more input"))) await page.click(".board-more label, label.board-more, .board-more").catch(() => page.check(".board-more input"));
  await page.waitForTimeout(400);
  await page.evaluate(() => { const b = document.querySelector('[data-ui="idea-swipe-open"]'); b.closest("details")?.setAttribute("open", ""); b.click(); });
  await page.waitForSelector('[data-ui="idea-swipe-card"]');
  await page.waitForTimeout(300);
}
// 1回の動きで何が起きたか。
async function result(page, before) {
  if (await page.locator('[data-ui="idea-swipe-undo"]').count()) { await page.click('[data-ui="idea-swipe-undo"]'); await page.waitForTimeout(200); return page.sent.length === before ? "見送り→取消" : "見送り(書いた)"; }
  const text = await page.locator(".idea-swipe [aria-live]").innerText();
  if (page.sent.length > before) return `採用? ${page.sent.at(-1)} ${text.slice(0, 20)}`;
  return "なし";
}
const card = (page) => page.getAttribute('[data-ui="idea-swipe-card"]', "data-ui-key");
async function idea(stored) {
  const page = await open(stored);
  await ideas(page);
  const buttons = (await page.locator(".idea-swipe-actions button").allInnerTexts()).join("|");
  const hint = (await page.locator(".idea-swipe .hint").first().innerText()).slice(0, 14);
  const got = { buttons, hint };
  const start = await card(page);
  await swipe(page, '[data-ui="idea-swipe-card"]', 4, -90);
  got.up = (await card(page)) === start ? "そのまま" : "次";
  await swipe(page, '[data-ui="idea-swipe-card"]', 4, 90);
  got.down = (await card(page)) === start ? "先頭" : "次のまま";
  for (const [name, dx] of [["right", 90], ["left", -90]]) { const n = page.sent.length; await swipe(page, '[data-ui="idea-swipe-card"]', dx, 4); got[name] = await result(page, n); await page.waitForTimeout(300); }
  for (const key of ["ArrowRight", "ArrowLeft"]) { const n = page.sent.length; await page.keyboard.press(key); await page.waitForTimeout(400); got[key] = await result(page, n); await page.waitForTimeout(300); }
  const box = await page.locator('[data-ui="idea-swipe-card"] .work-title').boundingBox();
  await page.mouse.move(box.x + 5, box.y + 5);
  for (const [name, dx] of [["wheel-右へ", -100], ["wheel-左へ", 100]]) { const n = page.sent.length; await page.waitForTimeout(500); await page.mouse.wheel(dx, 0); await page.waitForTimeout(500); got[name] = await result(page, n); }
  if (stored === undefined || stored === "swap-idea") await page.screenshot({ path: path.join(outDir, `idea-${stored ?? "default"}.png`) });
  check(`エラーなし（Idea ${stored}）`, page.errors.length === 0, page.errors.join());
  await page.context().close();
  console.log(`Idea ${stored}:`, JSON.stringify(got));
  return got;
}
const adopt = (s) => s.startsWith("採用?"), decline = (s) => s === "見送り→取消", none = (s) => s === "なし";
let g = await idea(undefined);
check("Idea 既定", adopt(g.right) && decline(g.left) && adopt(g.ArrowRight) && decline(g.ArrowLeft) && adopt(g["wheel-右へ"]) && decline(g["wheel-左へ"]) && g.up === "次" && g.down === "先頭" && g.buttons.startsWith("← 見送る") && g.buttons.endsWith("採用 →"));
g = await idea("swap-idea");
check("Idea 入れ替え", decline(g.right) && adopt(g.left) && decline(g.ArrowRight) && adopt(g.ArrowLeft) && decline(g["wheel-右へ"]) && adopt(g["wheel-左へ"]) && g.up === "次" && g.buttons.startsWith("← 採用") && g.buttons.endsWith("見送る →"));
g = await idea("idea-adopt");
check("Idea 採用を切る（キーは残る）", none(g.right) && decline(g.left) && adopt(g.ArrowRight) && none(g["wheel-右へ"]) && decline(g["wheel-左へ"]));
g = await idea("idea-decline");
check("Idea 見送りを切る（キーは残る）", adopt(g.right) && none(g.left) && decline(g.ArrowLeft) && none(g["wheel-左へ"]));
g = await idea("idea-step");
check("Idea 上下を切る", g.up === "そのまま" && adopt(g.right) && decline(g.left));

// 設定の欄：押すとすぐ効き、読み直しても残り、戻すと戻る。
for (const phone of [true, false]) {
  const page = await open(undefined, phone);
  const reveal = async () => {
    if (phone) await page.locator("nav button", { hasText: "その他" }).last().click();
    await page.evaluate(() => { let n = document.querySelector('[data-ui="gestures"]'); for (let p = n?.parentElement; p; p = p.parentElement) if (p.tagName === "DETAILS") p.open = true; });
    await page.locator('[data-ui="gestures"] > summary').scrollIntoViewIfNeeded();
    await page.locator('[data-ui="gestures"] > summary').click();
    await page.waitForTimeout(300);
  };
  await reveal();
  const label = phone ? "スマホ" : "PC";
  const rows = await page.locator('[data-ui="gestures"] .menu-line').allInnerTexts();
  console.log(label, JSON.stringify(rows));
  check(`${label}：一覧に6行`, rows.length === 6);
  const boxes = await page.locator('[data-ui="gestures"] input').evaluateAll((l) => l.map((i) => i.checked));
  check(`${label}：既定は4つ入り・入れ替えなし`, boxes.join() === "true,true,true,true,false", boxes.join());
  const over = await page.evaluate(() => [...document.querySelectorAll('[data-ui="gestures"], [data-ui="gestures"] *')].filter((e) => { const r = e.getBoundingClientRect(); return r.width && (r.right > innerWidth + 0.5 || e.scrollWidth > e.clientWidth + 1 && getComputedStyle(e).display !== "inline"); }).map((e) => e.tagName + e.className));
  check(`${label}：横にはみ出さない`, over.length === 0, over.join());
  const heights = await page.locator('[data-ui="gestures"] label.check').evaluateAll((l) => l.map((e) => Math.round(e.getBoundingClientRect().height)));
  console.log(label, "行の高さ", heights.join());
  await page.locator('[data-ui="gestures"]').scrollIntoViewIfNeeded();
  await page.locator('[data-ui="gestures"] .hint').scrollIntoViewIfNeeded();
  await page.screenshot({ path: path.join(outDir, `settings-${phone ? "phone" : "pc"}.png`) });
  await page.evaluate(axeSource);
  const axe = await page.evaluate(() => axe.run('[data-ui="gestures"]', { runOnly: { type: "tag", values: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"] } }));
  check(`${label}：axe の違反なし`, axe.violations.length === 0, axe.violations.map((v) => `${v.id} ${v.nodes.map((n) => n.target)}`).join(" | "));
  const get = () => page.evaluate((k) => localStorage.getItem(k), KEY);
  await page.click('[data-ui="gesture"][data-ui-key="board-column"]');
  await page.click('[data-ui="gesture-swap"]');
  check(`${label}：保存`, (await get()) === "board-column,swap-idea", await get());
  const motions = await page.locator('[data-ui="gestures"] .menu-line').allInnerTexts();
  check(`${label}：入れ替えると一覧の向きも変わる`, /左へ払う/.test(motions[1]) && /右へ払う/.test(motions[2]), motions.slice(1, 3).join(" / "));
  if (phone) {
    // 読み直さずに、看板に効くか（欄を閉じて払う）。
    await page.keyboard.press("Escape");
    await page.waitForTimeout(400);
    const before = await column(page);
    await swipe(page, '[data-ui="works-board"]', -90, 0);
    check("切るとすぐ看板に効く", (await column(page)) === before);
  }
  await page.reload();
  await page.waitForSelector('[data-ui="works-board"]', { state: "attached" });
  await page.waitForTimeout(1000);
  await reveal();
  const again = await page.locator('[data-ui="gestures"] input').evaluateAll((l) => l.map((i) => i.checked));
  check(`${label}：読み直しても残る`, again.join() === "false,true,true,true,true", again.join());
  await page.click('[data-ui="gesture"][data-ui-key="board-column"]');
  await page.click('[data-ui="gesture-swap"]');
  check(`${label}：戻すと既定`, (await get()) === "", JSON.stringify(await get()));
  if (phone) {
    await page.keyboard.press("Escape");
    await page.waitForTimeout(400);
    const before = await column(page);
    await swipe(page, '[data-ui="works-board"]', -90, 0);
    check("入れると戻る", (await column(page)) !== before);
  }
  // 保存できない端末でも、ページを開いている間は効く。
  await page.evaluate(() => { Storage.prototype.setItem = () => { throw new DOMException("full", "QuotaExceededError"); }; });
  if (phone) { await page.reload().catch(() => {}); }
  check(`${label}：エラーなし`, page.errors.length === 0, page.errors.join());
  await page.context().close();
}
console.log(failed ? `NG ${failed} 件` : "全部 OK");
await browser.close();
server.closeAllConnections();
server.close();
process.exit(failed ? 1 : 0);
