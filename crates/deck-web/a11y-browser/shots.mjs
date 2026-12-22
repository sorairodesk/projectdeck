// 確認用の一時の台本（#384）。確かめ終わったら元に戻す。
// 使い方: node shots.mjs <今の画面> <develop の画面> <API> <出力先>
import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";
import { createRequire } from "node:module";
import { chromium } from "playwright-core";
import { serve } from "./run.mjs";
const require = createRequire(import.meta.url);
const axeSource = fs.readFileSync(require.resolve("axe-core/axe.min.js"), "utf8");
const [headDir, baseDir, api, outDir] = process.argv.slice(2);
fs.mkdirSync(outDir, { recursive: true });
const listen = async (dir) => {
  const s = serve(dir, api);
  await new Promise((r) => s.listen(0, "127.0.0.1", r));
  return [s, `http://127.0.0.1:${s.address().port}`];
};
const [headServer, head] = await listen(headDir);
const [baseServer, base] = await listen(baseDir);
const browser = await chromium.launch({ executablePath: process.env.CHROME_PATH, args: ["--no-sandbox"] });
let failed = 0;
const check = (label, ok, note = "") => { if (!ok) failed++; console.log(`${ok ? "OK  " : "NG  "}${label}${note ? `: ${note}` : ""}`); };
const NOW = new Date();
const ctx = (width, height, extra = {}) => browser.newContext({ viewport: { width, height }, reducedMotion: "reduce", locale: "ja-JP", timezoneId: "Asia/Tokyo", ...extra });
const load = async (context, origin, theme = "dark") => {
  const page = await context.newPage();
  page.errors = [];
  page.on("pageerror", (e) => page.errors.push(String(e)));
  await page.clock.setFixedTime(NOW);
  await page.goto(`${origin}/web/?theme=${theme}#/projects/shop`);
  await page.waitForSelector('[data-ui="work-card"]', { state: "attached" });
  await page.evaluate(() => document.fonts.ready);
  await page.waitForTimeout(1200);
  return page;
};
const shot = async (page, name, save) => {
  const png = await page.screenshot({ animations: "disabled", caret: "hide" });
  if (save) fs.writeFileSync(path.join(outDir, `${name}.png`), png);
  return crypto.createHash("sha256").update(png).digest("hex").slice(0, 16);
};
const dom = (page) => page.evaluate(() => document.body.innerHTML.replace(/<!--.*?-->/g, "").replace(/<script[\s\S]*?<\/script>/g, ""));

// 1. 1760px 未満は develop と同じか（既定と、bot の欄を開いた状態）。
async function same(name, w, h, extra, bot) {
  const out = [];
  for (const origin of [base, head]) {
    const context = await ctx(w, h, extra);
    if (bot) await context.addInitScript(() => localStorage.setItem("deck-web.bot-pane-open", "1"));
    const page = await load(context, origin);
    out.push([await shot(page, `${name}-${origin === base ? "base" : "head"}`, false), await dom(page), page.errors.join()]);
    if (out.length === 2 && out[0][0] !== out[1][0]) await shot(page, `diff-${name}`, true);
    await context.close();
  }
  const strip = (s) => s.replaceAll(/ style="--pane-top[^"]*"/g, "");
  check(`${name} の画像が develop と同じ`, out[0][0] === out[1][0], out.map((o) => o[0]).join(" / "));
  const [x, y] = [strip(out[0][1]), strip(out[1][1])];
  if (x !== y) { let i = 0; while (x[i] === y[i]) i++; let j = 1; while (x.at(-j) === y.at(-j)) j++; console.log(`差 ${name}: 「${x.slice(Math.max(0, i - 60), x.length - j + 40).slice(0, 300)}」 → 「${y.slice(Math.max(0, i - 60), y.length - j + 40).slice(0, 300)}」`); }
  check(`${name} の DOM が develop と同じ`, strip(out[0][1]) === strip(out[1][1]), `${out[0][1].length} / ${out[1][1].length} 文字`);
  check(`${name} のページのエラーがない`, !out[1][2], out[1][2]);
}
const mobile = { isMobile: true, hasTouch: true, deviceScaleFactor: 2 };
await Promise.all([same("w390", 390, 844, mobile), same("w1024", 1024, 800), same("w1280", 1280, 800), same("w1440-bot", 1440, 900, {}, true), same("w1759", 1759, 990), same("w1759-bot", 1759, 990, {}, true)]);

// 2. 3つを並べたときの測り。
const measure = (page) => page.evaluate(() => {
  const r = (el) => { const b = el?.getBoundingClientRect(); return b && b.width ? { l: Math.round(b.left), r: Math.round(b.right), t: Math.round(b.top), b: Math.round(b.bottom), w: Math.round(b.width) } : null; };
  const q = (s) => document.querySelector(s);
  const board = q(".board");
  const visible = [...document.querySelectorAll(".works-head > *")].map((e) => ({ c: e.className, ...r(e) }));
  return {
    page: [document.documentElement.scrollWidth, innerWidth], board: r(board), over: board.scrollWidth - board.clientWidth,
    columns: [...document.querySelectorAll('[data-ui="column"]')].map(r),
    cards: [...document.querySelectorAll('[data-ui="work-card"]')].filter((c) => c.scrollWidth > c.clientWidth + 1).length,
    badges: [...document.querySelectorAll(".work-card:has(.work-wait-badge)")].filter((c) => { const a = c.querySelector(".work-wait-badge").getBoundingClientRect(); const range = document.createRange(); range.selectNodeContents(c.querySelector(".work-title")); return [...range.getClientRects()].some((b) => a.left < b.right && b.left < a.right && a.top < b.bottom - 1 && b.top + 1 < a.bottom); }).length,
    bot: r(q(".bot-pane")), asks: r(q(".asks-pane")), asksOver: q(".asks-pane") ? q(".asks-pane").scrollWidth - q(".asks-pane").clientWidth : null,
    top: r(q(".top")), toggle: r(q('[data-ui="asks-toggle"]')), items: document.querySelectorAll('.asks-pane [data-ui="side-rail-ask"]').length, head: visible,
  };
});
const hits = (a, b) => a && b && a.l < b.r && b.l < a.r && a.t < b.b && b.t < a.b;
const sane = (label, m, columns) => {
  check(`${label}: 横にはみ出さない`, m.page[0] <= m.page[1] && m.over <= 0 && m.cards === 0 && !(m.asksOver > 0), JSON.stringify({ page: m.page, over: m.over, cards: m.cards, asksOver: m.asksOver }));
  check(`${label}: 札が題に重ならない`, m.badges === 0, String(m.badges));
  check(`${label}: ${columns}列が1段`, m.columns.length === columns && new Set(m.columns.map((c) => c.t)).size === 1, m.columns.map((c) => `${c.l}-${c.r}@${c.t}`).join(" "));
  const over = [["bot", m.bot], ["asks", m.asks], ...m.head.map((h) => [h.c, h])].filter(([, b]) => hits(m.top, b)).map(([n]) => n);
  check(`${label}: 右上の道具が重ならない`, over.length === 0, `${JSON.stringify(m.top)} ${over.join()}`);
};
for (const [w, h] of [[1760, 990], [1920, 1080]]) {
  const context = await ctx(w, h);
  const page = await load(context, head);
  let m = await measure(page);
  console.log(`${w}: ${JSON.stringify(m)}`);
  sane(`${w} 3つ`, m, 3);
  check(`${w}: 左から看板・bot・判断待ち`, m.board.r <= m.bot.l && m.bot.r <= m.asks.l && m.asks.r <= w);
  check(`${w}: 判断待ちは5件まで`, m.items > 0 && m.items <= 5, String(m.items));
  await shot(page, `three-${w}`, true);
  await page.evaluate(axeSource);
  const axe = await page.evaluate(() => axe.run(document, { runOnly: { type: "tag", values: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"] } }));
  const basePage = await load(await ctx(w, h), base);
  await basePage.evaluate(axeSource);
  const old = await basePage.evaluate(() => axe.run(document, { runOnly: { type: "tag", values: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"] } }));
  const ids = (a) => new Set(a.violations.flatMap((v) => v.nodes.map((n) => `${v.id} ${n.target}`)));
  const added = [...ids(axe)].filter((i) => !ids(old).has(i));
  console.log(`develop の axe の違反: ${[...ids(old)].join(" | ")}`);
  check(`${w}: axe の違反が develop から増えていない`, added.length === 0, added.join(" | "));
  if (false) check("", true, axe.violations.map((v) => `${v.id} ${v.nodes.map((n) => n.target).join(",")}`).join(" | ").slice(0, 600));
  if (w === 1760) {
    // Tab の順：止まった所の区画（左の欄・看板・道具・bot・判断待ち）の移り変わり。
    const seen = [];
    for (let i = 0; i < 260; i++) {
      await page.keyboard.press("Tab");
      const z = await page.evaluate(() => { const e = document.activeElement; if (!e || e === document.body) return "end"; const c = [[".deck-nav", "nav"], [".top", "tools"], [".works-center", "board"], [".bot-pane", "bot"], [".asks-pane", "asks"]].find(([s]) => e.closest(s)); return c ? c[1] : `other:${e.tagName}.${e.className}`; });
      if (seen.at(-1)?.[0] === z) seen.at(-1)[1]++; else seen.push([z, 1]);
      if (z === "end") break;
    }
    const order = seen.map(([z, n]) => `${z}×${n}`).join(" → ");
    const zones = seen.map(([z]) => z).filter((z) => ["board", "bot", "asks"].includes(z));
    check("Tab が看板 → bot → 判断待ちの順", zones.join() === "board,bot,asks", order);
    // カードに重ねて出す入口と操作。
    for (const card of await page.$$('[data-ui="work-card"]')) {
      await page.mouse.move(1000, 700);
      await page.waitForTimeout(100);
      await card.hover({ position: { x: 20, y: 40 } });
      await page.waitForTimeout(150);
      const o = await card.evaluate((c) => { const m = c.querySelector(".work-more"); return m ? [m.scrollWidth - m.clientWidth, getComputedStyle(m).display, m.clientWidth] : null; });
      check("カードの重ねが横にはみ出さない", !o || o[0] <= 0, JSON.stringify(o));
    }
    await shot(page, "card-more", true);
    await page.mouse.move(1000, 700);
    // 判断待ちを開いて答える欄を出す。
    await page.click('.asks-pane [data-ui="side-rail-ask"]');
    await page.waitForTimeout(500);
    m = await measure(page);
    check("判断待ちを開いても横にはみ出さない", m.asksOver <= 0 && m.page[0] <= m.page[1], JSON.stringify([m.asksOver, m.page]));
    await shot(page, "asks-answer", true);
    // 書きかけの答えは、狭めて戻しても残る。
    await page.fill(".asks-pane textarea", "書きかけ");
    await page.setViewportSize({ width: 1600, height: 990 });
    await page.waitForTimeout(300);
    check("狭めると判断待ちの欄が隠れる", !(await measure(page)).asks);
    await page.setViewportSize({ width: 1760, height: 990 });
    await page.waitForTimeout(300);
    const kept2 = await page.inputValue(".asks-pane textarea");
    check("書きかけの答えが残る", kept2 === "書きかけ", kept2);
    // 5列。
    await page.click(".board-more input");
    await page.waitForTimeout(400);
    m = await measure(page);
    check("5列でも横にはみ出さない", m.over <= 0 && m.page[0] <= m.page[1] && m.cards === 0, m.columns.map((c) => `${c.l}-${c.r}@${c.t}`).join(" "));
    await page.click(".board-more input");
    // 畳む：焦点が残り、読み直しても畳んだまま。
    const at = (await measure(page)).toggle;
    await page.focus('[data-ui="asks-toggle"]');
    await page.keyboard.press("Enter");
    await page.waitForTimeout(300);
    m = await measure(page);
    const kept = await page.evaluate(() => [document.activeElement?.getAttribute("data-ui"), document.activeElement?.getAttribute("aria-expanded")].join());
    check("畳んでも焦点がボタンに残る", kept === "asks-toggle,false", kept);
    check("畳んでもボタンの位置が動かない", m.toggle.l === at.l && m.toggle.t === at.t, JSON.stringify([at, m.toggle]));
    sane("判断待ちを畳む", m, 3);
    await shot(page, "asks-folded", true);
    await page.click('[data-ui="works-bot"]');
    await page.waitForTimeout(300);
    sane("両方畳む", await measure(page), 3);
    await page.reload();
    await page.waitForSelector('[data-ui="work-card"]', { state: "attached" });
    await page.waitForTimeout(800);
    m = await measure(page);
    check("読み直しても両方畳んだまま", !m.bot && m.items === 0);
    sane("両方畳む（読み直し）", m, 3);
    await page.click('[data-ui="asks-toggle"]');
    await page.waitForTimeout(300);
    sane("判断待ちだけ開く", await measure(page), 3);
    await page.click('[data-ui="works-bot"]');
    // 幅をまたぐ。
    await page.setViewportSize({ width: 1700, height: 990 });
    await page.waitForTimeout(300);
    m = await measure(page);
    check("1700 に狭めると今までの並び（bot は閉じる）", !m.asks && !m.bot);
    await page.setViewportSize({ width: 1760, height: 990 });
    await page.waitForTimeout(300);
    m = await measure(page);
    check("1760 に戻すと3つ", !!m.asks && !!m.bot && m.items > 0);
    const keys = await page.evaluate(() => JSON.stringify(Object.entries(localStorage).filter(([k]) => /pane/.test(k))));
    check("覚えた値に畳んだ印が残らない", keys === "[]", keys);
    // 上に知らせが出たとき。
    const before = (await measure(page)).top;
    await page.evaluate(() => { const p = document.createElement("p"); p.className = "notice"; p.textContent = "見本の知らせ。".repeat(12); document.querySelector("main").prepend(p); });
    m = await measure(page);
    const note = await page.evaluate(() => { const b = document.querySelector("main > .notice").getBoundingClientRect(); return { l: b.left, r: b.right, t: b.top, b: b.bottom }; });
    check("知らせが出ても道具が重ならない", !hits(m.top, note) && !hits(m.top, m.asks) && !hits(m.top, m.bot), JSON.stringify([m.top, note, m.asks]));
    check("知らせが出ても道具が左右に動かない", before.l === m.top.l && before.r === m.top.r, JSON.stringify([before, m.top]));
    await shot(page, "notice", true);
  }
  check(`${w}: ページのエラーがない`, page.errors.length === 0, page.errors.join(" / "));
  await context.close();
}
const light = await ctx(1920, 1080);
await shot(await load(light, head, "light"), "three-1920-light", true);
await light.close();
console.log(failed ? `NG が ${failed} 件` : "全部 OK");
await browser.close();
for (const s of [headServer, baseServer]) { s.closeAllConnections(); s.close(); }
process.exit(0);
