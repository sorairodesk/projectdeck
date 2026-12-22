// 本番と同じビルド（release、画面ごとに分けた WASM、wasm-opt をかけたもの）で、遅れて読む画面の部品が
// 読めて、画面が描けるかを headless Chrome で確かめる（#520 の部品を wasm-opt で変えても壊れないか）。
//
// 使い方: node lazy.mjs <deck-web の出力先> <API のオリジン>
//   例: node lazy.mjs ../../../target/startup-web http://127.0.0.1:18770
// API は見本のデータのサーバー（cargo run -p deck-service --example dev_server -- --sample 127.0.0.1:18770）。
// 配り方は run.mjs と同じ小さなサーバー。
//
// 画面ごとに、まっさらな状態で直接開き、次を見る。
// - 画面の部品が出て、「読み込み中…」が消える（分けた部品を読み終えて、画面を描いた）。
// - ページのエラー（例外）と、読み込みの失敗（400 以上の答え）がない。
// - 画面の中身（main）に文字がある。
// どれかの画面が通らなければ失敗する。結果は lazy.txt に書き、GITHUB_STEP_SUMMARY があれば表を足す。

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { chromium } from "playwright-core";
import { serve } from "./run.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));
const reportPath = path.join(here, "lazy.txt");

async function getJson(api, route, init) {
  const response = await fetch(`${api}${route}`, init);
  if (!response.ok) throw new Error(`${route}: ${response.status}`);
  return response.json();
}

/// 開く画面。見本のデータの企画とセッション、作ったスレッドを使う。
async function routes(api) {
  const state = await getJson(api, "/v2/state");
  const project = state.projects[0]?.id ?? "shop";
  const session = state.sessions[0]?.id;
  const created = await getJson(api, `/v2/projects/${encodeURIComponent(project)}/threads`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ idempotency_key: `lazy-${Date.now()}`, title: "部品の読み込みの確かめ", body: "確かめの投稿" }),
  });
  const p = encodeURIComponent(project);
  return [
    ["作業の看板", `#/projects/${p}`],
    ["スレッドの一覧", `#/projects/${p}/threads`],
    ["スレッド", `#/threads/${encodeURIComponent(created.thread)}`],
    ...(session ? [["セッション", `#/sessions/${encodeURIComponent(session)}`]] : []),
    ["企画の設定", `#/projects/${p}/settings`],
    ["bot", `#/projects/${p}/dot`],
    ["動き", `#/projects/${p}/activity`],
    ["履歴", `#/projects/${p}/history`],
    ["書類", `#/projects/${p}/docs`],
    ["読む", "#/reading"],
    ["Agent", "#/agents"],
    ["Idea", "#/ideas"],
    ["全体の流れ", "#/timeline"],
    ["モデル", "#/models"],
    ["負荷", "#/load"],
    ["通知", "#/notifications"],
    ["検索", "#/search"],
    ["定型の返信", "#/quick-replies"],
    ["速さの目標", "#/perf"],
    ["検索の質", "#/search-stats"],
  ];
}

async function check(browser, base, name, route) {
  const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
  const page = await context.newPage();
  const errors = [];
  const apiErrors = [];
  const parts = new Set();
  page.on("pageerror", (error) => errors.push(`例外: ${String(error).slice(0, 200)}`));
  page.on("response", (response) => {
    const url = new URL(response.url());
    // 配り物（/web/ の WASM と JS）の失敗は失敗にする。API の失敗は見本のデータの都合なので、書くだけにする。
    if (response.status() >= 400) {
      (url.pathname.startsWith("/web/") ? errors : apiErrors).push(`${response.status()}: ${url.pathname}`);
    }
    const file = url.pathname.split("/").pop() ?? "";
    if (/^(split|chunk)_.*\.wasm$/.test(file)) parts.add(file.replace(/_\d{6,}\.wasm$/, ".wasm"));
  });
  let note = "";
  try {
    await page.goto(`${base}/web/?theme=dark${route}`, { waitUntil: "load" });
    // 画面の部品（data-ui の付いた要素）が出るまで。
    await page.waitForSelector("[data-ui]", { state: "attached", timeout: 60_000 });
    // 画面の「読み込み中…」（分けた部品を読むあいだの Suspense の代わり）が消えるまで。画面の中の欄が自分の
    // データを待つ「読み込み中…」は、data-ui の付いた部品の中にあるので数えない。
    await page.waitForFunction(
      () =>
        document.querySelector("main") !== null &&
        ![...document.querySelectorAll("main p")].some(
          (p) => p.textContent?.trim() === "読み込み中…" && p.parentElement?.closest("main [data-ui]") === null,
        ),
      null,
      { timeout: 30_000, polling: 100 },
    ).catch((error) => {
      throw new Error(`「読み込み中…」が 30 秒で消えなかった（${String(error.message ?? error).split("\n")[0].slice(0, 80)}）`);
    });
    await page.waitForTimeout(800);
    const text = await page.evaluate(() => document.querySelector("main")?.innerText.trim().length ?? 0);
    if (text === 0) note = "main に文字がない";
  } catch (error) {
    note = `描けなかった: ${String(error.message ?? error).split("\n")[0].slice(0, 160)}`;
  }
  await context.close();
  const ok = note === "" && errors.length === 0;
  const detail = [note, ...errors, ...apiErrors.map((e) => `API ${e}（数えない）`)].filter(Boolean).join(" / ");
  return { name, route, ok, parts: [...parts].sort(), detail };
}

/// 確認用（あとで消す）：パレットの部品を読んでいる間、後ろの判断待ちのキーが止まるか（#876 の7）。
async function paletteProbe(browser, base) {
  const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
  const page = await context.newPage();
  const notes = [];
  const errors = [];
  page.on("pageerror", (error) => errors.push(`例外: ${String(error).slice(0, 200)}`));
  const row = '[data-ui="attention-item"][data-ui-key="sample-att-3"]';
  const held = async () => (await page.$(".attention-detail .answer-hold")) !== null;
  const say = (label, ok) => {
    notes.push(`${ok ? "○" : "×"}${label}`);
    if (!ok) errors.push(label);
  };
  try {
    await page.goto(`${base}/web/?theme=dark#/attention`, { waitUntil: "load" });
    await page.waitForSelector(row);
    await page.waitForTimeout(3000);
    let release;
    const gate = new Promise((resolve) => (release = resolve));
    const waited = [];
    await context.route(/\.wasm(\?|$)/, async (route) => {
      waited.push(route.request().url().split("/").pop());
      await gate;
      await route.continue();
    });
    await page.click(row);
    await page.keyboard.press("Control+k");
    await page.waitForSelector('[data-ui="palette-loading"]', { timeout: 5000 });
    say(`読み込み中の枠が出る（待たせた部品 ${waited.length}）`, waited.length > 0);
    const at = () => page.evaluate(() => `${document.activeElement?.tagName}.${document.activeElement?.className}[${document.activeElement?.getAttribute("data-ui")}] 枠 ${document.querySelectorAll('[data-ui="palette-loading"]').length}`);
    notes.push(`すぐ: ${await at()}`);
    await page.waitForTimeout(300);
    notes.push(`300ms: ${await at()}`);
    await page.waitForTimeout(700);
    notes.push(`1s: ${await at()}`);
    say("焦点が枠へ移る", await page.evaluate(() => document.activeElement?.getAttribute("data-ui") === "palette-loading"));
    await page.keyboard.press("a");
    await page.evaluate(() => document.activeElement?.blur());
    await page.keyboard.press("a");
    await page.waitForTimeout(500);
    say("読み込み中は A が効かない", !(await held()));
    await page.focus('[data-ui="palette-loading"]');
    await page.keyboard.press("Escape");
    await page.waitForTimeout(300);
    say("Esc で閉じ、焦点が行へ戻る", (await page.$('[data-ui="palette-loading"]')) === null && (await page.evaluate(() => document.activeElement?.getAttribute("data-ui-key"))) === "sample-att-3");
    await page.keyboard.press("Control+k");
    release();
    await page.waitForSelector('[data-ui="palette"]', { timeout: 15_000 });
    await page.waitForTimeout(300);
    say("読み終わると、入力欄に焦点が入る", await page.evaluate(() => document.activeElement?.getAttribute("data-ui") === "palette-input"));
    await page.keyboard.press("Escape");
    await page.waitForTimeout(300);
    say("閉じると行へ戻る", (await page.evaluate(() => document.activeElement?.getAttribute("data-ui-key"))) === "sample-att-3");
    await page.keyboard.press("a");
    await page.waitForTimeout(300);
    say("閉じたあとは A が効く（空回りしていない）", await held());
    await page.keyboard.press("Enter");
  } catch (error) {
    errors.push(String(error).slice(0, 300));
  }
  await context.close();
  console.log(`パレットの確認: ${notes.join(" / ")}`);
  return { name: "パレットの読み込み中（確認用）", route: "#/attention", ok: errors.length === 0, parts: [], detail: [...notes, ...errors].join(" / ") };
}

async function main() {
  const [webDir, api] = process.argv.slice(2);
  if (!webDir || !api) {
    console.error("使い方: node lazy.mjs <deck-web の出力先> <API のオリジン>");
    process.exit(2);
  }
  const server = serve(webDir, api, { gzip: true });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const base = `http://127.0.0.1:${server.address().port}`;
  const browser = await chromium.launch({ executablePath: process.env.CHROME_PATH, args: ["--no-sandbox"] });
  const results = [];
  try {
    results.push(await paletteProbe(browser, base));
    for (const [name, route] of await routes(api)) {
      const result = await check(browser, base, name, route);
      results.push(result);
      console.log(`${result.ok ? "○" : "×"} ${name} ${route}（部品 ${result.parts.length}）${result.detail ? `: ${result.detail}` : ""}`);
    }
  } finally {
    await browser.close();
    server.closeAllConnections();
    server.close();
  }
  const failed = results.filter((r) => !r.ok);
  const lines = [
    `遅れて読む画面の部品（${results.length} 画面、通らなかったもの ${failed.length}）`,
    ...results.map((r) => `${r.ok ? "○" : "×"}\t${r.name}\t${r.route}\t${r.parts.join(" ")}\t${r.detail}`),
  ];
  fs.writeFileSync(reportPath, `${lines.join("\n")}\n`);
  if (process.env.GITHUB_STEP_SUMMARY) {
    const cell = (text) => String(text).replace(/\|/g, "\\|");
    const table = [
      "## 遅れて読む画面の部品",
      "",
      `本番と同じビルドで ${results.length} 画面を直接開いた。通らなかったもの ${failed.length}。`,
      "",
      "| 画面 | 結果 | 読んだ部品 | 中身 |",
      "|---|---|---|---|",
      ...results.map((r) => `| ${cell(r.name)} | ${r.ok ? "○" : "×"} | ${r.parts.length} | ${cell(r.detail || "-")} |`),
      "",
    ];
    fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, `${table.join("\n")}\n`);
  }
  if (failed.length > 0) process.exitCode = 1;
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  // 見本のサーバーへの keep-alive の接続が残って終わらないので、startup.mjs と同じく明示して終える。
  main().then(
    () => process.exit(process.exitCode ?? 0),
    (error) => {
      console.error(error);
      process.exit(1);
    },
  );
}
