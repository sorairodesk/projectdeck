// deck-web をブラウザで開き、axe-core で主な画面を検査する（#220）。
//
// 使い方: node run.mjs <deck-web の出力先> <API のオリジン>
//   例: node run.mjs ../../../target/a11y-web http://127.0.0.1:18767
// 出力先は crates/deck-web/build.sh --dev が作るもの。API は deck-service の見本のサーバー
// （cargo run -p deck-service --example dev_server）。この台本が同じオリジンで両方を配る小さな
// サーバーを立て、/web/ を出力先から、それ以外を API へ中継する（サービスの本番の配り方と同じ形）。
//
// ブラウザは CHROME_PATH の Chrome を使う（CI の ubuntu-latest には入っている）。
// 前からある違反は ../a11y-browser-baseline.txt に「規則・画面の見え方・道のり」で並べる。表にない
// 違反が出たら失敗する。直って表から消せる行は、知らせるだけで失敗にしない（ほかの区画の直しで
// develop が赤くならないように）。DECK_A11Y_UPDATE=1 で表を書き直す。

import fs from "node:fs";
import http from "node:http";
import path from "node:path";
import zlib from "node:zlib";
import { createRequire } from "node:module";
import { fileURLToPath, pathToFileURL } from "node:url";
import { chromium } from "playwright-core";

const here = path.dirname(fileURLToPath(import.meta.url));
const require = createRequire(import.meta.url);
const axeSource = fs.readFileSync(require.resolve("axe-core/axe.min.js"), "utf8");
const baselinePath = path.join(here, "..", "a11y-browser-baseline.txt");
const reportPath = path.join(here, "report.txt");

// WCAG 2.2 の A と AA。best-practice は入れない（規則の数が多く、意見の分かれるものがある）。
const TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];

// 回る画面。after は、開いたあとに操作して出す状態（その他の欄など）。
const ROUTES = [
  { route: "#/" },
  { route: "#/reading" },
  { route: "#/attention" },
  { route: "#/agents" },
  { route: "#/ideas" },
  { route: "#/ideas/new" },
  { route: "#/timeline" },
  { route: "#/models" },
  { route: "#/load" },
  { route: "#/notifications" },
  { route: "#/search" },
  { route: "#/quick-replies" },
  { route: "#/perf" },
  { route: "#/search-stats" },
  { route: "#/new-project" },
  { route: "#/", label: "#/ その他の欄", mobileOnly: true, after: '[data-ui="tab-item"][data-ui-key="more"]' },
];

// 看板・bot の欄・判断待ちの3つが並んでいること（#1018）。どれも見えている間だけ当てはまる。
const THREE_PANES = [
  '.works-split.three-panes .works-center [data-ui="works-head"]',
  '.works-split.three-panes [data-ui="bot-pane"]',
  '.works-split.three-panes [data-ui="asks-pane"] .rail-section',
];

// 画面の見え方。routes があれば、ROUTES の代わりにそれだけを回る。配色は ?theme= で選ぶ（deck-web がこの端末の設定より先に従う）。
const VIEWS = [
  { name: "desktop-dark", viewport: { width: 1280, height: 900 }, theme: "dark" },
  { name: "desktop-light", viewport: { width: 1280, height: 900 }, theme: "light" },
  { name: "mobile-dark", viewport: { width: 390, height: 844 }, theme: "dark", mobile: true },
  // 高いコントラスト（#265）。色の差の約束はダークより強いので、広い画面で1通り見る
  { name: "desktop-contrast", viewport: { width: 1280, height: 900 }, theme: "contrast" },
  // 看板・bot の欄・判断待ちを横に並べる広い画面（#384）。並ぶのは看板だけなので、ほかの画面は見ない
  { name: "wide-dark", viewport: { width: 1760, height: 1000 }, theme: "dark", routes: [{ route: "#/projects/sample", ready: THREE_PANES }] },
];

const TYPES = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".wasm": "application/wasm",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json",
  ".webmanifest": "application/json",
  ".png": "image/png",
  ".svg": "image/svg+xml",
};

// gzip で配るもの。サービスも、配る物は gzip（https なら brotli）で返す（crates/deck-service/src/web.rs）。
const COMPRESSED = new Set([".html", ".js", ".wasm", ".css", ".json", ".webmanifest", ".svg"]);

/// /web/ を webDir から、それ以外を api へ中継して配る。gzip を真にすると、ブラウザが受け取ると
/// 言ったときに gzip -9 で返す（起動の速さの測り、startup.mjs が使う。本番の配り方に近づける）。
export function serve(webDir, api, { gzip = false } = {}) {
  const root = path.resolve(webDir);
  const upstream = new URL(api);
  const gzipped = new Map(); // ファイル → 圧縮した本文
  return http.createServer((req, res) => {
    const url = new URL(req.url, "http://localhost");
    if (url.pathname === "/web" || url.pathname.startsWith("/web/")) {
      let rel = decodeURIComponent(url.pathname.slice("/web".length)).replace(/^\/+/, "");
      if (rel === "" || rel.endsWith("/")) rel += "index.html";
      const file = path.resolve(root, rel);
      if (!file.startsWith(root + path.sep) || !fs.existsSync(file)) {
        res.writeHead(404).end();
        return;
      }
      const type = TYPES[path.extname(file)] ?? "application/octet-stream";
      if (gzip && COMPRESSED.has(path.extname(file)) && /\bgzip\b/.test(req.headers["accept-encoding"] ?? "")) {
        if (!gzipped.has(file)) gzipped.set(file, zlib.gzipSync(fs.readFileSync(file), { level: 9 }));
        const body = gzipped.get(file);
        res.writeHead(200, { "content-type": type, "content-encoding": "gzip", "content-length": body.length });
        res.end(body);
        return;
      }
      res.writeHead(200, { "content-type": type });
      fs.createReadStream(file).pipe(res);
      return;
    }
    const forward = http.request(
      {
        host: upstream.hostname,
        port: upstream.port,
        method: req.method,
        path: req.url,
        // 画面と API は、この台本の上では同じオリジン。サービスは Origin と Host が合わない書き込みを
        // 断るので、この台本のオリジンから来た書き込みは、サービスのオリジンから来たものとして渡す。
        headers: {
          ...req.headers,
          host: upstream.host,
          ...(req.headers.origin === `http://${req.headers.host}` ? { origin: upstream.origin } : {}),
        },
      },
      (answer) => {
        res.writeHead(answer.statusCode ?? 502, answer.headers);
        // 出来事のストリームは、最初の出来事が来る前に「つながった」と分かるよう、見出しをすぐ送る。
        res.flushHeaders();
        answer.pipe(res);
      },
    );
    forward.on("error", () => res.writeHead(502).end());
    req.pipe(forward);
  });
}

function readBaseline() {
  if (!fs.existsSync(baselinePath)) return new Set();
  return new Set(
    fs
      .readFileSync(baselinePath, "utf8")
      .split("\n")
      .filter((line) => line.trim() !== "" && !line.startsWith("#")),
  );
}

const BASELINE_HEAD = `# ブラウザで見つけた、前からあるアクセシビリティの違反（#220）。a11y-browser/run.mjs が見る。
# 1行に1件、axe-core の規則・画面の見え方・道のりをタブで区切る。
# 直したら、その行を消す（DECK_A11Y_UPDATE=1 で書き直せる）。新しい違反は、ここに足さずに直す。
`;

/// 約束が ms のうちに済まなければ、何をしていたかを添えて失敗にする。
function within(ms, what, promise) {
  let timer;
  const timeout = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error(`${what} が ${ms / 1000} 秒で終わらなかった`)), ms);
  });
  return Promise.race([promise, timeout]).finally(() => clearTimeout(timer));
}

async function main() {
  const [webDir, api] = process.argv.slice(2);
  if (!webDir || !api) {
    console.error("使い方: node run.mjs <deck-web の出力先> <API のオリジン>");
    process.exit(2);
  }
  const server = serve(webDir, api);
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const base = `http://127.0.0.1:${server.address().port}`;
  const browser = await chromium.launch({
    executablePath: process.env.CHROME_PATH || undefined,
    args: ["--no-sandbox"],
  });

  const found = new Map(); // key → 詳しい中身
  const report = [];
  let checked = 0;
  try {
    for (const view of VIEWS) {
      const context = await browser.newContext({
        viewport: view.viewport,
        isMobile: !!view.mobile,
        hasTouch: !!view.mobile,
        reducedMotion: "reduce",
        colorScheme: view.theme === "light" ? "light" : "dark",
      });
      for (const step of view.routes ?? ROUTES) {
        if (step.mobileOnly && !view.mobile) continue;
        const label = step.label ?? step.route;
        const started = Date.now();
        const page = await context.newPage();
        page.setDefaultTimeout(60_000);
        const errors = [];
        page.on("pageerror", (error) => errors.push(String(error)));
        await page.goto(`${base}/web/?theme=${view.theme}${step.route}`, { waitUntil: "load" });
        // 画面の部品が出て、読み込みが落ち着くまで待つ（SSE がつながったままなので networkidle は使えない）。
        await page.waitForSelector("[data-ui]", { state: "attached", timeout: 60_000 });
        // 見たい並びが出なければ、その画面を見たことにせず失敗にする。
        for (const selector of step.ready ?? []) await page.waitForSelector(selector, { timeout: 60_000 });
        await page.waitForTimeout(1500);
        if (step.after) {
          await page.click(step.after);
          await page.waitForTimeout(500);
        }
        await page.addScriptTag({ content: axeSource });
        const result = await within(
          120_000,
          `${view.name} ${label} の検査`,
          page.evaluate(
            (tags) => window.axe.run(document, { runOnly: { type: "tag", values: tags }, resultTypes: ["violations"] }),
            TAGS,
          ),
        );
        checked += 1;
        for (const violation of result.violations) {
          const key = `${violation.id}\t${view.name}\t${label}`;
          const nodes = violation.nodes
            .slice(0, 5)
            .map((node) => `      ${node.target.join(" ")}\n        ${(node.failureSummary ?? "").split("\n").join("\n        ")}`);
          found.set(key, `  ${violation.id}（${violation.impact}）${view.name} ${label}: ${violation.help}（${violation.nodes.length} か所）\n${nodes.join("\n")}`);
        }
        console.log(`${view.name} ${label}: 違反 ${result.violations.length} 種類（${Date.now() - started} ms）`);
        if (errors.length) report.push(`  ${view.name} ${label} でページのエラー: ${errors.join(" / ")}`);
        await page.close();
      }
      await context.close();
    }
  } finally {
    await browser.close();
    // 中継した SSE のつながりが残ると、node が終わらない。
    server.closeAllConnections();
    server.close();
  }

  if (checked === 0) {
    console.error("画面を1つも検査できなかった");
    process.exit(1);
  }
  if (process.env.DECK_A11Y_UPDATE) {
    fs.writeFileSync(baselinePath, BASELINE_HEAD + [...found.keys()].sort().map((k) => `${k}\n`).join(""));
    console.log(`${baselinePath} を書き直した（${found.size} 件）`);
    return;
  }
  const known = readBaseline();
  const added = [...found.keys()].filter((key) => !known.has(key)).sort();
  const fixed = [...known].filter((key) => !found.has(key)).sort();
  const lines = [`${checked} 画面を検査した。違反 ${found.size} 件（表にないもの ${added.length} 件）。`];
  if (added.length) {
    lines.push("新しい違反（直す。表には足さない）:");
    for (const key of added) lines.push(found.get(key));
  }
  if (fixed.length) {
    lines.push("直った違反（a11y-browser-baseline.txt から消せる）:");
    for (const key of fixed) lines.push(`  ${key.replaceAll("\t", " ")}`);
  }
  lines.push(...report);
  if (added.length) {
    // 表を作り直すときに写せるように、見つけた違反の鍵をすべて出す。
    lines.push("見つけた違反の鍵（すべて）:", ...[...found.keys()].sort().map((k) => `= ${k}`));
  }
  const text = lines.join("\n");
  fs.writeFileSync(reportPath, `${text}\n`);
  console.log(text);
  if (added.length) process.exit(1);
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
