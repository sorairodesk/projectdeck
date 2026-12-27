// 作業場所で開くターミナル（#170）を、本物のシェルにつないで、ブラウザから使ってみる。
//
// 使い方: node terminal.mjs <サーバーのオリジン> [chromium|webkit]
//   先に: cargo run -p deck-service --example dev_server -- --terminal <deck-web の出力先> 127.0.0.1:18772
//   CHROME_PATH は chromium のときの実行ファイル（なければ playwright の置き場所）。
//   SHOTS は写真を置くフォルダ（なければ撮らない）。ONLY は、名前にこの文を含む項目だけにする。
//
// PC と、iPhone の大きさ（指で触る画面）の両方で見る。webkit は Safari に近いが、本物の iPhone の鍵盤と日本語の
// 変換は、実機で見る（docs/security.md の「作業場所で開くターミナル」）。
//
// 見ること：開くまで部品を読まない・スイッチ・打つ・打つ行が隠れない・終わる・ほかの画面に取られる・切れて
// つなぎ直す・離れたら切れる・流し直しの間に何も送らない・改行のある貼り付けとリンクの確かめ・出力の中の仕掛けが
// 効かない・キーボードだけで入って出る・パレットで打った文字が届かない・鍵の列・横にはみ出さない・axe。

import assert from "node:assert/strict";
import fs from "node:fs";
import { createRequire } from "node:module";
import net from "node:net";
import * as playwright from "playwright-core";

const SESSION = "5a3e1c20-0000-4000-8000-000000000012";
const TOKEN = "sample-terminal-token-0123456789abcdef0123456789abcdef0123456789";
const AXE = fs.readFileSync(createRequire(import.meta.url).resolve("axe-core/axe.min.js"), "utf8");
const PHONE = { viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true, deviceScaleFactor: 3 };
const PC = { viewport: { width: 1280, height: 900 } };

/// 端末の画面の文を、比べられる形にする。行の右の空きと、空の行は落とす。
const plain = (text) =>
  text
    .replaceAll("\u00a0", " ")
    .split("\n")
    .map((row) => row.trimEnd())
    .filter(Boolean)
    .join("\n");

/// 途中で切れる回線。`cut()` で、つながっているものを全部切る。
async function line(upstream) {
  const open = new Set();
  let down = false;
  const server = net.createServer((client) => {
    if (down) return client.destroy();
    const service = net.connect(upstream.port, upstream.hostname);
    for (const [from, to] of [[client, service], [service, client]]) {
      open.add(from);
      from.on("error", () => {});
      from.on("close", () => {
        open.delete(from);
        to.destroy();
      });
      from.pipe(to);
    }
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  return {
    origin: `http://127.0.0.1:${server.address().port}`,
    cut: (stay = false) => {
      down = stay;
      for (const socket of open) socket.destroy();
    },
    mend: () => (down = false),
    close: () => {
      server.close();
      for (const socket of open) socket.destroy();
    },
  };
}

async function main() {
  const [api, engine = "chromium"] = process.argv.slice(2);
  if (!api || !["chromium", "webkit"].includes(engine)) {
    console.error("使い方: node terminal.mjs <サーバーのオリジン> [chromium|webkit]");
    process.exit(2);
  }
  const wire = await line(new URL(api));
  const base = wire.origin;
  const chromium = engine === "chromium";
  const browser = await playwright[engine].launch(
    chromium ? { executablePath: process.env.CHROME_PATH || undefined, args: ["--no-sandbox"] } : {},
  );

  const call = (method, path, body) =>
    fetch(`${base}${path}`, {
      method,
      headers: {
        cookie: `deck_token=${TOKEN}`,
        "x-deck-screen": "terminal",
        origin: base,
        ...(body ? { "content-type": "application/json" } : {}),
      },
      body: body && JSON.stringify(body),
    });
  const settings = (enabled) => call("PUT", "/v2/terminals/settings", { enabled, agents: true });

  /// 画面を開く。`errors` はページの例外、`asked` は頼んだファイル。
  async function visit(device, hash = `#/sessions/${SESSION}/terminal`) {
    const context = await browser.newContext({ ...device, reducedMotion: "reduce" });
    await context.addCookies([{ name: "deck_token", value: TOKEN, url: base }]);
    // 端末の部品が、ページの中の AI の口（WebMCP）と、クリップボードに触らないことを見る。
    await context.addInitScript(() => {
      window.touched = [];
      const note = (what) => () => {
        window.touched.push(what);
        return Promise.resolve();
      };
      const agent = { registerTool: note("webmcp"), provideContext: note("webmcp") };
      for (const owner of [navigator, document]) {
        Object.defineProperty(owner, "modelContext", { value: agent, configurable: true });
      }
      Object.defineProperty(navigator, "clipboard", {
        value: { writeText: note("clipboard"), write: note("clipboard"), readText: note("clipboard") },
        configurable: true,
      });
    });
    const page = await context.newPage();
    page.setDefaultTimeout(20_000);
    const errors = [];
    const asked = [];
    page.on("pageerror", (error) => errors.push(String(error)));
    page.on("request", (request) => asked.push(new URL(request.url()).pathname));
    await page.goto(`${base}/web/${hash}`);
    const at = { context, page, errors, asked };
    at.panel = page.getByRole("region", { name: "ターミナル", exact: true });
    at.screen = page.locator(".terminal-screen");
    return at;
  }
  const state = (at, text) => at.panel.getByRole("status").filter({ hasText: text }).waitFor();
  const shows = (at, text) => at.screen.locator(".term-row", { hasText: text }).first().waitFor();
  const shown = (at) => at.screen.locator(".term-row").allInnerTexts().then((rows) => rows.join("\n"));
  /// 端末の画面の文が `ok` に合うまで待って、返す。合わなければ、`why` と画面の文を出して落とす。
  async function settled(at, ok, why) {
    let text = "";
    for (let n = 0; n < 100; n += 1) {
      text = plain(await shown(at));
      if (ok(text)) return text;
      await at.page.waitForTimeout(100);
    }
    assert.fail(`${why}\n${text}`);
  }
  const type = (at, text) => at.page.keyboard.type(text);
  const run = async (at, command) => {
    await type(at, command);
    await at.page.keyboard.press("Enter");
  };
  /// `command` を動かし、始まるまで待つ。押した Enter は、まだシェルに届いていないことがある。そこで回線を切ると
  /// Enter ごと失われ、続けて打つと、コマンドの前の行に入る。
  const start = async (at, command) => {
    await run(at, `echo beg''un; ${command}`);
    await shows(at, "begun");
  };
  async function open(device) {
    const at = await visit(device);
    await at.panel.getByRole("button", { name: "新しく開く" }).click();
    await state(at, "つながっています");
    await at.screen.locator("textarea").focus();
    // 試した人のシェルの履歴に残さない。
    await run(at, "unset HISTFILE; PS1='$ '; clear; echo rea''dy");
    await shows(at, "ready");
    return at;
  }
  const paste = (at, text) =>
    at.screen.locator("textarea").evaluate((area, value) => {
      const data = new DataTransfer();
      data.setData("text/plain", value);
      area.dispatchEvent(new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true }));
    }, text);

  const shots = process.env.SHOTS;
  if (shots) fs.mkdirSync(shots, { recursive: true });
  async function shot(at, name) {
    if (!shots) return;
    const where = at.page.viewportSize().width < 600 ? "iphone" : "pc";
    await at.page.screenshot({ path: `${shots}/${engine}-${where}-${name}.png` });
  }

  // このブラウザでは見られないもの。○ の行に添える。
  let missed = [];
  const unseen = (what) => missed.push(what);

  const checks = [
    [
      "開くまで部品を読まず、スイッチを入れると使える",
      async (device) => {
        await settings(false);
        const at = await visit(device);
        const box = at.panel.getByRole("checkbox", { name: "作業場所のターミナルを使う" });
        await box.waitFor();
        assert.equal(await box.isChecked(), false);
        assert.equal(await at.panel.getByRole("button", { name: "新しく開く" }).count(), 0);
        assert.deepEqual(at.asked.filter((path) => path.startsWith("/web/terminal/")), []);
        await shot(at, "1-switch-off");
        // 変えられなければ、印は元のまま。
        await at.page.route("**/v2/terminals/settings", (route) => route.abort());
        await box.click();
        await at.panel.getByText("切り替えられません").waitFor();
        assert.equal(await box.isChecked(), false);
        await at.page.unroute("**/v2/terminals/settings");
        await box.click();
        await at.panel.getByRole("button", { name: "新しく開く" }).waitFor();
        await at.page.waitForFunction(() => document.activeElement?.matches(".terminal-panel"));
        await at.panel.getByRole("button", { name: "新しく開く" }).click();
        await state(at, "つながっています");
        assert.ok(at.asked.includes("/web/terminal/wterm/wterm.wasm"));
        return at;
      },
    ],
    [
      "打って、終わったわけを読む",
      async (device) => {
        const at = await open(device);
        await run(at, "echo he''llo 日本語");
        await shows(at, "hello 日本語");
        await run(at, "ls -la --color=always; git status");
        await shows(at, "On branch");
        await shot(at, "2-open");
        // 画面が埋まっても、打つ行は何にも隠れない。
        await run(at, "seq 100; echo fu''ll");
        await shows(at, "full");
        const covered = await at.screen.locator(".term-cursor").evaluate((cursor) => {
          const box = cursor.getBoundingClientRect();
          const top = document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2);
          return top?.closest(".terminal-screen") ? null : `${JSON.stringify(box)} ${top?.outerHTML.slice(0, 200)}`;
        });
        assert.equal(covered, null);
        await shot(at, "2-full");
        // 窓の大きさが、シェルに届いている。
        await run(at, 'echo "cols=$(tput cols)"');
        await at.page.waitForFunction(() => /cols=\d+/.test(document.querySelector(".terminal-screen").innerText));
        const cols = Number((await shown(at)).match(/cols=(\d+)/)[1]);
        assert.ok(device === PHONE ? cols > 30 && cols < 60 : cols > 80, `cols=${cols}`);
        await run(at, "exit 3");
        await state(at, "終了コード 3");
        await shot(at, "3-ended");
        assert.equal(await at.panel.getByRole("button", { name: "つなぎ直す" }).count(), 0);
        return at;
      },
    ],
    [
      "別の画面が取り、押すと取り返す",
      async (device) => {
        const at = await open(device);
        const other = await visit(device);
        await other.panel.getByRole("button", { name: /^つなぐ：/ }).last().click();
        await state(other, "つながっています");
        await shows(other, "ready");
        await state(at, "ほかの画面");
        await shot(at, "4-taken");
        await at.panel.getByRole("button", { name: "つなぎ直す" }).click();
        await state(at, "つながっています");
        await state(other, "ほかの画面");
        assert.deepEqual(other.errors, []);
        await other.context.close();
        return at;
      },
    ],
    [
      "切れても続きからつながり、溜めた問い合わせに返事をしない",
      async (device) => {
        const at = await open(device);
        await start(at, "sleep 3; printf '\\033[6n\\033[c\\033]11;?\\007'; echo aft''er");
        wire.cut(true);
        await state(at, "切れました");
        // 続きは、切れている間に出る。
        assert.doesNotMatch(await shown(at), /after/);
        await at.page.waitForTimeout(4_500);
        wire.mend();
        await state(at, "つながっています");
        await shows(at, "after");
        await shows(at, "ready");
        await run(at, "echo en''d");
        await shows(at, "end");
        const text = await shown(at);
        assert.doesNotMatch(text, /;\d+R|\[\?\d|rgb:/, text);
        // 別の画面へ移ると、切れる。
        const connected = async () => (await (await call("GET", "/v2/terminals")).json()).terminals.map((t) => t.connected);
        assert.deepEqual(await connected(), [true]);
        await at.page.evaluate(() => (location.hash = "#/agents"));
        for (let n = 0; n < 50 && (await connected())[0]; n += 1) await at.page.waitForTimeout(100);
        assert.deepEqual(await connected(), [false]);
        return at;
      },
    ],
    [
      "改行のある貼り付けは、中身を見せてから送る",
      async (device) => {
        const at = await open(device);
        const ask = at.panel.getByRole("group", { name: "確かめ" });
        await paste(at, "echo on''e\necho tw''o\x1b[201~\n");
        await ask.waitFor();
        await shot(at, "5-paste");
        assert.match(await ask.innerText(), /2 行/);
        assert.match(await ask.getByLabel("中身").innerText(), /tw''o\[201~/);
        await ask.getByRole("button", { name: "やめる" }).click();
        await ask.waitFor({ state: "hidden" });
        await paste(at, "echo sing''le");
        await shows(at, "echo sing''le");
        assert.doesNotMatch(await shown(at), /on''e/);
        await at.page.keyboard.press("Enter");
        await shows(at, "single");
        await paste(at, "echo on''e\necho tw''o\n");
        await ask.getByRole("button", { name: "送る" }).click();
        await shows(at, "echo tw''o");
        await at.page.keyboard.press("Enter");
        await shows(at, "two");
        return at;
      },
    ],
    [
      "出力の中の仕掛けが効かない",
      async (device) => {
        const at = await open(device);
        await run(at, "printf '\\033]52;c;eHl6\\007<img src=x onerror=\"window.pwned=1\">\\n'; echo do''ne");
        await shows(at, "done");
        await shows(at, "<img src=x");
        assert.equal(await at.screen.locator("img, script, iframe").count(), 0);
        assert.equal(await at.page.evaluate(() => window.pwned), undefined);
        assert.deepEqual(await at.page.evaluate(() => window.touched), []);
        // リンクは、行き先を見せてから開く。http(s) のほかは、リンクにしない。
        const linked = (href, text) => `\\033]8;;${href}\\033\\\\${text}\\033]8;;\\033\\\\ `;
        await run(at, `printf '${linked("https://example.com/shown", "he%sre")}${linked("javascript:alert(1)", "ba%sd")}\\n' '' ''`);
        await shows(at, "here bad");
        const link = at.screen.locator("a[href]", { hasText: "here" });
        assert.equal(await at.screen.locator('a[href^="javascript"]').count(), 0);
        if (device === PHONE) await link.tap();
        else await link.click({ modifiers: ["ControlOrMeta"] });
        const ask = at.panel.getByRole("group", { name: "確かめ" });
        await ask.waitFor();
        assert.equal(await ask.getByLabel("中身").innerText(), "https://example.com/shown");
        assert.equal(await ask.getByRole("link", { name: "開く" }).getAttribute("href"), "https://example.com/shown");
        await shot(at, "5-link");
        assert.equal(at.context.pages().length, 1);
        // 外へは出ずに、別のページで開くことだけを見る。
        await at.context.route("https://example.com/**", (route) => route.fulfill({ body: "opened" }));
        const opened = at.context.waitForEvent("page");
        await ask.getByRole("link", { name: "開く" }).click();
        await (await opened).waitForURL("https://example.com/shown");
        await ask.waitFor({ state: "hidden" });
        // 色の問い合わせ（OSC）への返事は、シェルに届かない。
        await run(at, "printf '\\033]11;?\\007'; read -t 1 -n 1 got; echo \"got=[$got]\"");
        await shows(at, "got=[]");
        return at;
      },
    ],
    [
      "キーボードだけで入って出る。Alt+] は届く",
      async (device) => {
        const at = await open(device);
        if (!chromium) unseen("Alt+]");
        else {
          await start(at, "cat -v");
          await at.page.keyboard.press("Alt+]");
          await at.page.keyboard.press("Enter");
          await shows(at, "^[]");
          await at.page.keyboard.press("Control+c");
        }
        const inside = () => at.page.evaluate(() => Boolean(document.activeElement?.closest(".terminal-screen")));
        assert.ok(await inside());
        await at.page.keyboard.press("Tab");
        assert.ok(await inside(), "Tab はシェルに渡す");
        await at.page.keyboard.press("Escape");
        await at.page.keyboard.press("Tab");
        assert.ok(!(await inside()), "Esc のあとの Tab で出る");
        await at.page.keyboard.press("Shift+Tab");
        assert.ok(await inside(), "Shift+Tab で戻る");
        // 出るときの Esc はシェルにも届き、次の1文字と組になる。その1文字に Enter を使い、もう1度で行を改める。
        await at.page.keyboard.press("Enter");
        await at.page.keyboard.press("Enter");
        await run(at, "echo ba''ck");
        await shows(at, "back");
        return at;
      },
    ],
    [
      "Cmd+K のパレットから、シェルに何も打ち込まない",
      async (device) => {
        const words = "ありがとう";
        const search = async (page) => {
          await page.keyboard.press("Meta+k");
          // `fill` は鍵を打たないので、打った文字が端末に漏れる壊れ方が見えない。人と同じに、欄に移ってから打つ。
          await page.locator(".palette-input:focus").waitFor();
          // 日本語は鍵の出来事を起こさないので、英字も1つ打つ。消すのは鍵でなく値で（鍵で消すと、両方が漏れたときに
          // シェルの行が元に戻り、漏れが見えない）。
          await page.keyboard.press("x");
          await page.locator(".palette-input").fill("");
          await page.keyboard.type(words);
        };
        const found = (page) => page.locator(".palette").getByRole("option", { name: words });
        const at = await open(device);
        const before = await settled(at, (text) => text.endsWith("\n$"), "シェルが打つのを待っていない");
        await search(at.page);
        await found(at.page).or(at.page.locator(".palette-empty", { hasText: "見つかりません" })).first().waitFor();
        const offered = await found(at.page).count();
        await shot(at, "7-palette");
        // 並んでいれば選ぶ。シェルに届くかまで見る。
        await at.page.keyboard.press("Enter");
        if (offered === 0) await at.page.keyboard.press("Escape");
        await at.page.locator(".palette").waitFor({ state: "detached" });
        // ここから打つ分だけが、前の画面に足される。定型文のほかの文字（開く鍵の k、欄に打つ字、Esc、Enter）が漏れても、
        // 画面の文が変わる。行が改まるのを待たずに続けて打つと、打った文字が2度出ることがある。
        const leaked = "パレットで打った文字がシェルに届いた";
        await at.page.keyboard.press("Enter");
        await settled(at, (text) => text === `${before}\n$`, leaked);
        await run(at, "echo af''ter");
        await settled(at, (text) => text === `${before}\n$ echo af''ter\nafter\n$`, leaked);
        assert.equal(offered, 0);
        // 会話の入力欄には、今までどおり差し込める。
        await at.page.getByRole("button", { name: "会話", exact: true }).click();
        const field = at.page.getByRole("textbox", { name: "Claude に送る文" });
        await field.focus();
        await search(at.page);
        await found(at.page).waitFor();
        await at.page.keyboard.press("Enter");
        await at.page.waitForFunction((text) => document.activeElement?.value === text, words);
        return at;
      },
    ],
    [
      "鍵の列で止め、横にはみ出さない",
      async (device) => {
        const at = await open(device);
        const keys = at.panel.getByRole("group", { name: "鍵" });
        const wide = await at.page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
        assert.ok(wide <= 0, `横に ${wide}px はみ出す`);
        if (device === PC) {
          assert.ok(!(await keys.isVisible()));
          return at;
        }
        // 鍵は、下のタブに隠れない。
        await at.page.waitForTimeout(500);
        const last = await keys.getByRole("button").last().boundingBox();
        const tabs = await at.page.locator(".tab-bar").boundingBox();
        assert.ok(last.y + last.height <= tabs.y, `鍵の下 ${last.y + last.height}、タブの上 ${tabs.y}`);
        for (const button of await keys.getByRole("button").all()) {
          const box = await button.boundingBox();
          assert.ok(box.width >= 44 && box.height >= 44, `${await button.innerText()}: ${box.width}x${box.height}`);
        }
        const size = await at.screen.locator("textarea").evaluate((area) => parseFloat(getComputedStyle(area).fontSize));
        assert.ok(size >= 16, `入力の文字が ${size}px`);
        const press = (name) => keys.getByRole("button", { name, exact: true }).tap();
        await start(at, "sleep 60");
        await press("Ctrl と C（止める）");
        await run(at, "echo st''opped");
        await shows(at, "stopped");
        assert.ok(
          await at.page.evaluate(() => Boolean(document.activeElement?.closest(".terminal-screen"))),
          "鍵を押しても、鍵盤を閉じない",
        );
        // 次の1文字に掛かる Ctrl：行を消す（Ctrl+U）。
        await type(at, "echo wrong");
        await press("Ctrl（次の1文字に掛ける）");
        await type(at, "u");
        await run(at, "echo ri''ght");
        await shows(at, "right");
        await press("上");
        // 前に打った行のほかに、もう1つ出る。
        await at.screen.locator(".term-row", { hasText: "echo ri''ght" }).nth(1).waitFor();
        await press("Ctrl と C（止める）");
        return at;
      },
    ],
    [
      "日本語の変換の途中は送らない",
      async (device) => {
        const at = await open(device);
        if (!chromium) {
          unseen("変換の途中（実機で見る）");
          return at;
        }
        const cdp = await at.context.newCDPSession(at.page);
        await type(at, "echo ");
        await cdp.send("Input.imeSetComposition", { text: "にほん", selectionStart: 3, selectionEnd: 3 });
        await at.page.waitForTimeout(300);
        assert.doesNotMatch(await shown(at), /にほん/);
        await cdp.send("Input.insertText", { text: "日本" });
        await at.page.keyboard.press("Enter");
        await at.page.waitForFunction(
          () => document.querySelector(".terminal-screen").innerText.match(/日本/g)?.length === 2,
        );
        return at;
      },
    ],
    [
      "axe に違反がなく、メニューから全部閉じられる",
      async (device) => {
        const at = await open(device);
        await at.page.evaluate(AXE);
        const found = await at.page.evaluate(async () => {
          const { violations } = await window.axe.run(".terminal-panel", { resultTypes: ["violations"] });
          return violations.map(({ id, nodes }) => `${id}: ${nodes.map((node) => node.html.slice(0, 120)).join(" / ")}`);
        });
        assert.deepEqual(found, []);
        const menu = at.page.locator('[data-ui="terminal-menu"]:visible');
        if ((await menu.count()) === 0) await at.page.getByRole("button", { name: "その他" }).last().click();
        await menu.getByRole("list").getByRole("link").waitFor();
        await menu.scrollIntoViewIfNeeded();
        await shot(at, "6-menu");
        // ほかのタブを見ていても、一覧の行からターミナルへ戻れる。
        if (device === PHONE) await at.page.getByRole("button", { name: "その他を閉じる" }).click();
        await at.page.getByRole("button", { name: "会話", exact: true }).click();
        await at.panel.waitFor({ state: "hidden" });
        if (device === PHONE) await at.page.getByRole("button", { name: "その他" }).last().click();
        await menu.getByRole("list").getByRole("link").click();
        await at.panel.waitFor();
        if (device === PHONE) await at.page.getByRole("button", { name: "その他" }).last().click();
        await menu.getByRole("button", { name: "全部閉じる" }).click();
        await state(at, "全部閉じる操作で閉じました");
        return at;
      },
    ],
  ];

  const chosen = checks.filter(([name]) => name.includes(process.env.ONLY ?? ""));
  assert.ok(chosen.length > 0, "ONLY に当たる項目がない");
  let failed = 0;
  try {
    for (const [device, where] of [
      [PC, "PC"],
      [PHONE, "iPhone の大きさ"],
    ]) {
      for (const [name, check] of chosen) {
        await settings(true);
        await call("POST", "/v2/terminals/close-all");
        missed = [];
        try {
          const at = await check(device);
          assert.deepEqual(at.errors, []);
          console.log(`○ ${where}：${name}${missed.length ? `（見ていない：${missed.join("・")}）` : ""}`);
        } catch (error) {
          failed += 1;
          console.log(`× ${where}：${name}\n${String(error?.stack ?? error).split("\n").slice(0, 12).join("\n")}`);
          for (const [n, page] of browser.contexts().flatMap((context) => context.pages()).entries()) {
            const wrong = checks.findIndex(([other]) => other === name) + 1;
            await shot({ page }, `failed-${wrong}-${n + 1}`).catch(() => {});
            const text = await page.locator("main").innerText().catch(() => "（読めない）");
            console.log(`--- 画面 ${n + 1}\n${text.slice(-1500)}`);
          }
        }
        wire.mend();
        for (const context of browser.contexts()) await context.close();
      }
    }
  } finally {
    await call("POST", "/v2/terminals/close-all").catch(() => {});
    await browser.close();
    wire.close();
  }
  console.log(failed === 0 ? "全部通った" : `${failed} 件が通らない`);
  process.exit(failed === 0 ? 0 : 1);
}

await main();
