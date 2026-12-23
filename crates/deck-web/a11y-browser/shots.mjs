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
  { name: "board-dark", route: "#/projects/shop", theme: "dark" },
  { name: "board-light", route: "#/projects/shop", theme: "light" },
  { name: "home-dark", route: "#/", theme: "dark" },
  { name: "reading-dark", route: "#/reading", theme: "dark" },
  { name: "mobile-dark", route: "#/projects/shop", theme: "dark", mobile: true },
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
      await page.goto(`${base}/web/?theme=${shot.theme}${shot.route}`);
      await page.waitForSelector("[data-ui]", { state: "attached" });
      // 状態と字体の読み込みを待つ。出来事のつながり（EventSource）が開いたままなので、
      // 通信が静かになるのは待てない。
      await page.evaluate(() => document.fonts.ready);
      await page.waitForTimeout(3000);
      const file = path.join(outDir, `${shot.name}.png`);
      await page.screenshot({ path: file });
      console.log(`${shot.name}: ${file}（${fs.statSync(file).size} バイト）`);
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
