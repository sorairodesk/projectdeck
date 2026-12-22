// README の画面のスクリーンショットを撮る（#21）。
//
// 使い方: node shots.mjs <deck-web の出力先> <API のオリジン> <書き出す先のフォルダ>
//   例: node shots.mjs ../../../target/a11y-web http://127.0.0.1:18767 ../../../docs/images
// API は見本のサーバーを作りもののデータで動かしたもの（dev_server --sample）。配り方は run.mjs と同じ。
// 日本語の字は、ブラウザの PC に入っている字体で描く（CI では fonts-noto-cjk を入れる）。

import fs from "node:fs";
import path from "node:path";
import { chromium } from "playwright-core";
import { serve } from "./run.mjs";

// 撮る画面。名前は README から指すファイルの名前になる。
const SHOTS = [
  { name: "ext-dark", route: "#/projects/shop", theme: "dark" },
  { name: "ext-confirm-light", route: "#/projects/shop", theme: "light", ask: 1 },
  { name: "ext-fork-confirm-mobile", route: "#/projects/shop", theme: "dark", mobile: true, ask: 0 },
  { name: "ext-error", route: "#/projects/shop", theme: "light", broken: true },
  { name: "ext-none", route: "#/projects/shop", theme: "light", none: true },
];
const pr = (number, over) => ({ number, title: `題 ${number}`, author: "sorairodesk", url: "https://example.com/x", state: "open", base: "develop", head_branch: "x", head_sha: "h", from_fork: false, auto_merge: false, reason: "Track につながっていない PR", ...over });
const PRS = [
  pr(341, { title: "Fix typo in README <b>bold</b> **md** https://evil.example/ and a rather long title that keeps going to see how it wraps on a narrow screen", author: "someone-outside", base: "main", from_fork: true, reason: "fork から出た PR" }),
  pr(338, { title: "日本語の題の PR", auto_merge: true }),
  pr(335, { title: "Bump rustls from 0.23.1 to 0.23.2", author: "dependabot[bot]", state: "draft" }),
];

const DESKTOP = { width: 1280, height: 800 };
const MOBILE = { width: 390, height: 844 };

async function main() {
  const [webDir, api, outDir] = process.argv.slice(2);
  if (!webDir || !api || !outDir) {
    console.error("使い方: node shots.mjs <deck-web の出力先> <API のオリジン> <書き出す先のフォルダ>");
    process.exit(2);
  }
  fs.mkdirSync(outDir, { recursive: true });
  const server = serve(webDir, api);
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const base = `http://127.0.0.1:${server.address().port}`;
  const browser = await chromium.launch({
    executablePath: process.env.CHROME_PATH || undefined,
    args: ["--no-sandbox"],
  });
  try {
    for (const shot of SHOTS) {
      const context = await browser.newContext({
        viewport: shot.mobile ? MOBILE : DESKTOP,
        deviceScaleFactor: shot.mobile ? 2 : 1,
        isMobile: Boolean(shot.mobile),
        hasTouch: Boolean(shot.mobile),
        colorScheme: shot.theme,
        reducedMotion: "reduce",
        locale: "ja-JP",
        timezoneId: "Asia/Tokyo",
      });
      const page = await context.newPage();
      page.setDefaultTimeout(60_000);
      const calls = [];
      page.on("request", (r) => { if (r.method() === "POST") calls.push(`${r.url()} ${r.postData()}`); });
      await page.route("**/v2/external-prs*", (route) => route.fulfill({ json: { repos: [{
        project: "shop", repo: { owner: "example", name: "shop" }, queue_base: "develop", fetched_at: "2026-12-22T00:00:00Z",
        prs: shot.broken || shot.none ? [] : PRS, more: false, ...(shot.broken ? { error: "gh api: HTTP 502" } : {}),
      }] } }));
      await page.goto(`${base}/web/?theme=${shot.theme}${shot.route}`);
      await page.waitForSelector("[data-ui]", { state: "attached" });
      // 状態と字体の読み込みを待つ。出来事のつながり（EventSource）が開いたままなので、
      // 通信が静かになるのは待てない。
      await page.evaluate(() => document.fonts.ready);
      await page.waitForTimeout(3000);
      const band = page.locator('[data-ui="external-prs"]');
      if (shot.none) {
        console.log(`none: 帯の数 ${await band.count()}`);
      } else {
        await band.locator(".queue-band-head").click();
        if (shot.ask !== undefined) {
          const row = band.locator('[data-ui="external-pr"]').nth(shot.ask);
          const focused = () => page.evaluate(() => document.activeElement?.textContent ?? "");
          await row.locator("button").last().click();
          await page.waitForTimeout(200);
          const asked = await focused();
          await row.locator("button").last().click();
          await page.waitForTimeout(200);
          console.log(`${shot.name} 焦点: 聞いたとき「${asked}」やめたあと「${await focused()}」`);
          await row.locator("button").last().click();
        }
        console.log(`${shot.name} HTML: ${await band.innerHTML()}`);
        if (shot.ask !== undefined) {
          await page.waitForTimeout(300);
        }
        await band.scrollIntoViewIfNeeded();
      }
      const file = path.join(outDir, `${shot.name}.png`);
      await page.screenshot({ path: file });
      console.log(`${shot.name}: ${file}（${fs.statSync(file).size} バイト）`);
      if (shot.ask !== undefined) {
        const go = () => band.locator(".outside-confirm + .actions button").first().click();
        const active = () => page.evaluate(() => document.activeElement?.outerHTML.slice(0, 200) ?? "");
        const row = band.locator('[data-ui="external-pr"]').nth(shot.ask);
        if (shot.ask === 0) {
          // 1回目は届かず、2回目は出来事が応答より先に届く。
          let n = 0;
          await page.route("**/v2/tracks", async (route) => {
            n += 1;
            if (n === 1) return route.abort();
            const response = await route.fetch();
            await new Promise((done) => setTimeout(done, 1500));
            return route.fulfill({ response });
          });
          await go();
          await page.waitForTimeout(1000);
          console.log(`${shot.name} 失敗後の焦点: ${await active()}`);
          await row.locator("button").last().click();
          await page.waitForTimeout(200);
        }
        if (shot.ask === 1) {
          await page.route("**/v2/merge-queue", async (route) => {
            await new Promise((done) => setTimeout(done, 1500));
            return route.continue();
          });
        }
        await go();
        if (shot.ask === 1) await band.locator(".queue-band-head").focus();
        await page.waitForTimeout(1000);
        console.log(`${shot.name} 送信中の行: ${(await row.innerText()).replaceAll("\n", " / ")}`);
        await page.waitForTimeout(2000);
        const keys = calls.filter((c) => c.includes("/v2/tracks")).map((c) => c.match(/idempotency_key":"([^"]+)/)?.[1]);
        console.log(`${shot.name} 鍵: ${keys.length} 回、${new Set(keys).size} 種類 ${JSON.stringify(calls)}`);
        console.log(`${shot.name} 後の焦点: ${await page.evaluate(() => document.activeElement?.outerHTML.slice(0, 160) ?? "")}`);
        console.log(`${shot.name} 後: ${(await band.innerText()).replaceAll("\n", " / ")}`);
      }
      await context.close();
    }
  } finally {
    await browser.close();
    server.closeAllConnections();
    server.close();
  }
}

main().then(
  () => process.exit(0),
  (error) => {
    console.error(error);
    process.exit(1);
  },
);
