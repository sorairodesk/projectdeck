// deck-web の起動の速さを headless Chrome で測り、表にして出す（W1、#243 と並べて見る）。
//
// 使い方: node startup.mjs <deck-web の出力先> <API のオリジン> [回数]
//   例: node startup.mjs ../../../target/startup-web http://127.0.0.1:18767 5
// 出力先は本番と同じ crates/deck-web/build.sh（release、画面ごとに分けた WASM）で作ったもの。API は
// deck-service の見本のサーバー（cargo run -p deck-service --example dev_server）。配り方は run.mjs と
// 同じ小さなサーバーで、本番のサービスと同じく gzip で返す。
//
// 見本のデータの #/ を、毎回まっさらな状態（キャッシュなし）で開き、次を測る。
// - 画面が出た: 画面が自分で測って送る「起動」（`/v2/perf` の startup、#243）。ページを読み込み始めてから、
//   最初の画面の「読み込み中…」が全部消えて描かれるまで。本番の #/perf と同じ測り方。
// - 最初の描画: ブラウザの first-contentful-paint。
// - 部品が出た: data-ui の付いた部品が最初に DOM に入った時。
// - WASM を読み終えた: 最初に読む deck_web_bg.wasm を受け取り終えた時。
// - 読んだ量: 「画面が出た」までに受け取った WASM と JS（gzip のまま）の合計と、WASM の数。
// 見え方は2つ。広い画面は絞らない。狭い画面は、Lighthouse の携帯の標準（遅延 150ms、下り 1.6Mbps、
// 上り 750Kbps、CPU 4倍遅く）を Chrome の DevTools の絞りで掛ける
// （https://github.com/GoogleChrome/lighthouse/blob/main/docs/throttling.md）。要求ごとの絞りなので、
// 実際の回線より少し速く出る。
//
// 必須の検査ではない。数を出すだけで、遅くても失敗にしない（測れなかった時だけ失敗する）。
// 結果は startup.txt に書き、GITHUB_STEP_SUMMARY があればそこにも表を足す。

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { chromium } from "playwright-core";
import { serve } from "./run.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));
const reportPath = path.join(here, "startup.txt");

const VIEWS = [
  { name: "広い画面（絞りなし）", viewport: { width: 1280, height: 900 } },
  {
    name: "狭い画面（携帯の回線と CPU）",
    viewport: { width: 390, height: 844 },
    mobile: true,
    network: { latency: 150, downloadThroughput: (1.6 * 1024 * 1024) / 8, uploadThroughput: (750 * 1024) / 8 },
    cpu: 4,
  },
];

// ページを開く前に入れる。部品が DOM に入った時を記録する。
function watchMount() {
  const mark = () => {
    if (window.__deckMounted === undefined && document.querySelector("[data-ui]")) {
      window.__deckMounted = performance.now();
      return true;
    }
    return window.__deckMounted !== undefined;
  };
  new MutationObserver((_, observer) => {
    if (mark()) observer.disconnect();
  }).observe(document, { childList: true, subtree: true });
}

async function measure(browser, base, view) {
  const context = await browser.newContext({
    viewport: view.viewport,
    isMobile: !!view.mobile,
    hasTouch: !!view.mobile,
    reducedMotion: "reduce",
  });
  const page = await context.newPage();
  page.setDefaultTimeout(90_000);
  const cdp = await context.newCDPSession(page);
  await cdp.send("Network.enable");
  await cdp.send("Network.setCacheDisabled", { cacheDisabled: true });
  if (view.network) {
    await cdp.send("Network.emulateNetworkConditions", { offline: false, ...view.network });
  }
  if (view.cpu) await cdp.send("Emulation.setCPUThrottlingRate", { rate: view.cpu });
  await page.addInitScript(watchMount);

  // 画面が送る記録を受け取って、見本のサーバーには流さない。
  let startup;
  const sent = new Promise((resolve) => {
    page.route("**/v2/perf", async (route) => {
      const request = route.request();
      if (request.method() !== "POST") return route.continue();
      try {
        const sample = JSON.parse(request.postData() ?? "{}").samples?.find((s) => s.op === "startup");
        if (sample) {
          startup = sample.ms;
          resolve();
        }
      } finally {
        await route.fulfill({ status: 204 });
      }
    });
  });

  const errors = [];
  page.on("pageerror", (error) => errors.push(String(error)));
  page.on("console", (message) => {
    if (message.type() === "error") errors.push(`console: ${message.text()}`);
  });
  page.on("requestfailed", (request) => errors.push(`読めなかった: ${request.url()} ${request.failure()?.errorText ?? ""}`));
  page.on("response", (response) => {
    if (response.status() >= 400) errors.push(`${response.status()}: ${response.url()}`);
  });
  await page.goto(`${base}/web/#/`, { waitUntil: "load" });
  try {
    await page.waitForFunction(() => window.__deckMounted !== undefined, null, { timeout: 90_000 });
  } catch (error) {
    const body = await page.evaluate(() => document.body?.innerHTML.slice(0, 500) ?? "").catch(() => "");
    throw new Error(`${view.name}: 画面の部品が出なかった（${errors.join(" / ") || "エラーなし"}）\n${body}`, { cause: error });
  }
  // 画面は記録を1分ためてから送るので、隠れた時と同じ合図（pagehide）で今すぐ送らせる。合図は測りを
  // 止めもするので、「読み込み中…」が全部消えて少し経ち、「起動」を記録し終えてから1回だけ送る。
  await page.waitForFunction(
    () => ![...document.querySelectorAll("p")].some((p) => p.textContent?.trim() === "読み込み中…"),
    null,
    { timeout: 60_000, polling: "raf" },
  );
  await page.waitForTimeout(500);
  await page.evaluate(() => window.dispatchEvent(new Event("pagehide")));
  await Promise.race([sent, page.waitForTimeout(10_000)]);
  const timing = await page.evaluate(() => {
    const paint = performance.getEntriesByName("first-contentful-paint")[0];
    const resources = performance.getEntriesByType("resource");
    const first = resources.find((r) => /\/deck_web_bg\.wasm/.test(r.name));
    return {
      fcp: paint?.startTime,
      mounted: window.__deckMounted,
      wasmEnd: first?.responseEnd,
      resources: resources.map((r) => ({ name: r.name, end: r.responseEnd, size: r.encodedBodySize })),
    };
  });
  await context.close();
  if (startup === undefined) {
    throw new Error(`${view.name}: 画面が「起動」の記録を送らなかった${errors.length ? `（${errors.join(" / ")}）` : ""}`);
  }
  const loaded = timing.resources.filter((r) => r.end <= startup && /\.(wasm|js)(\?|$)/.test(r.name));
  return {
    startup,
    fcp: timing.fcp,
    mounted: timing.mounted,
    wasmEnd: timing.wasmEnd,
    bytes: loaded.reduce((sum, r) => sum + r.size, 0),
    wasmCount: loaded.filter((r) => /\.wasm(\?|$)/.test(r.name)).length,
    errors,
  };
}

const median = (values) => {
  const sorted = values.filter((v) => typeof v === "number").sort((a, b) => a - b);
  if (sorted.length === 0) return undefined;
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
};
const ms = (v) => (v === undefined ? "-" : `${Math.round(v).toLocaleString("en-US")} ms`);
const range = (values) => {
  const sorted = values.filter((v) => typeof v === "number").sort((a, b) => a - b);
  return sorted.length ? `${Math.round(sorted[0])}〜${Math.round(sorted.at(-1))}` : "-";
};

async function main() {
  const [webDir, api, timesArg] = process.argv.slice(2);
  if (!webDir || !api) {
    console.error("使い方: node startup.mjs <deck-web の出力先> <API のオリジン> [回数]");
    process.exit(2);
  }
  const times = Number(timesArg ?? 5);
  const server = serve(webDir, api, { gzip: true });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const base = `http://127.0.0.1:${server.address().port}`;
  const browser = await chromium.launch({
    executablePath: process.env.CHROME_PATH || undefined,
    args: ["--no-sandbox"],
  });
  const rows = [];
  try {
    for (const view of VIEWS) {
      const runs = [];
      for (let i = 0; i < times; i += 1) {
        const run = await measure(browser, base, view);
        console.log(
          `${view.name} ${i + 1}回目: 画面が出た ${ms(run.startup)}、最初の描画 ${ms(run.fcp)}、` +
            `部品が出た ${ms(run.mounted)}、WASM を読み終えた ${ms(run.wasmEnd)}、` +
            `読んだ量 ${run.bytes.toLocaleString("en-US")} バイト（WASM ${run.wasmCount} 個）`,
        );
        for (const error of run.errors) console.log(`  ページのエラー: ${error}`);
        runs.push(run);
      }
      rows.push({ view, runs });
    }
  } finally {
    await browser.close();
    server.closeAllConnections();
    server.close();
  }

  const lines = [
    `deck-web の起動の速さ（見本のデータの #/、キャッシュなし、${times} 回の中央値。かっこは最小〜最大）`,
    "",
    "| 見え方 | 画面が出た | 最初の描画 | 部品が出た | WASM を読み終えた | 読んだ量（gzip） | WASM の数 |",
    "|---|---|---|---|---|---|---|",
  ];
  for (const { view, runs } of rows) {
    const pick = (key) => runs.map((run) => run[key]);
    lines.push(
      `| ${view.name} | ${ms(median(pick("startup")))}（${range(pick("startup"))}） | ${ms(median(pick("fcp")))} | ` +
        `${ms(median(pick("mounted")))} | ${ms(median(pick("wasmEnd")))} | ` +
        `${Math.round(median(pick("bytes"))).toLocaleString("en-US")} バイト | ${median(pick("wasmCount"))} |`,
    );
  }
  lines.push(
    "",
    "画面が出た = 画面が自分で測る「起動」（本番の #/perf の startup と同じ）。必須の検査ではない。",
  );
  const text = lines.join("\n");
  fs.writeFileSync(reportPath, `${text}\n`);
  console.log(text);
  if (process.env.GITHUB_STEP_SUMMARY) fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, `${text}\n`);
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  main().then(
    () => process.exit(process.exitCode ?? 0),
    (error) => {
      console.error(error);
      process.exit(1);
    },
  );
}
