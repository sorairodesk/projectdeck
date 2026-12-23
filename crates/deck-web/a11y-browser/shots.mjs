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
const ID = "5a3e1c20-0000-4000-8000-000000000012";
const SHOTS = [
  { name: "board-dark", route: "#/projects/shop", theme: "dark" },
  { name: "board-mobile", route: "#/projects/shop", theme: "light", mobile: true },
  { name: "session-closed-dark", route: `#/sessions/${ID}`, theme: "dark" },
  { name: "session-open-dark", route: `#/sessions/${ID}`, theme: "dark", open: true },
  { name: "session-closed-mobile", route: `#/sessions/${ID}`, theme: "light", mobile: true },
  { name: "session-open-mobile", route: `#/sessions/${ID}`, theme: "light", mobile: true, open: true },
];
const STEPS = [
  ["合計の計算の試験を書く", "completed"], ["送料を足す順番を直す", "completed"],
  ["割引と送料が重なるときの合計を、画面と注文の確認メールの両方で同じにする", "in_progress"],
  ["注文の画面の見本を撮り直す", "pending"], ["説明書を直す", "pending"],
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
      let extra = 0;
      await page.route("**/v2/state*", async (route) => {
        const headers = { ...route.request().headers() };
        delete headers["if-none-match"];
        const response = await route.fetch({ headers });
        const state = await response.json();
        const steps = STEPS.map(([text, st]) => ({ text, state: st }));
        for (let i = 0; i < extra; i++) steps.push({ text: `あとから足した手順 ${i}`, state: "pending" });
        state.steps = [{ session: ID, done: 2, total: steps.length, steps }];
        await route.fulfill({ response, json: state });
      });
      if (shot.open) {
        // 1回目の接続は8秒で切れてつなぎ直し、2回目は断られる。画面は全体を取り直す。
        let connects = 0;
        await page.route("**/v2/events*", async (route) => {
          connects += 1;
          if (connects === 1) await route.fulfill({ status: 200, contentType: "text/event-stream", body: "retry: 8000\n\n" });
          else if (connects === 2) await route.fulfill({ status: 500, body: "" });
          else await route.continue();
        });
      }
      await page.goto(`${base}/web/?theme=${shot.theme}${shot.route}`);
      await page.waitForSelector("[data-ui]", { state: "attached" });
      // 状態と字体の読み込みを待つ。出来事のつながり（EventSource）が開いたままなので、
      // 通信が静かになるのは待てない。
      await page.evaluate(() => document.fonts.ready);
      await page.waitForTimeout(3000);
      const summary = page.locator('[data-ui="session-steps"] summary');
      console.log(shot.name, "summary:", await summary.count(), "card:", await page.locator('[data-ui="work-steps"]').allInnerTexts());
      if (shot.open) {
        await summary.click();
        await page.waitForTimeout(300);
      }
      const file = path.join(outDir, `${shot.name}.png`);
      await page.screenshot({ path: file });
      console.log(`${shot.name}: ${file}（${fs.statSync(file).size} バイト）`);
      if (shot.open) {
        // 手順が増えても、開いた一覧が閉じないか。
        extra = 2;
        const before = await page.locator(".step").count();
        await page.waitForTimeout(12000);
        console.log(shot.name, "steps", before, "->", await page.locator(".step").count(), "open:", await page.locator('[data-ui="session-steps"]').evaluate((e) => e.open));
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
