// 回線が切れてつながり直したあと、スレッドまわりの表示が古いまま・失敗したまま残らないか（#925）を、
// headless Chrome で確かめる。
//
// 使い方: node reconnect.mjs <deck-web の出力先> <API のオリジン>
// API は見本のサーバー（dev_server --sample）。ブラウザとの間に、切ったりつないだりできる中継を1つ置く。切れている
// 間にほかの端末がしたこと（スレッドを作るなど）は、中継を通さず API へ直接送る。
//
// つながり直し方は2通りある。続きの出来事を受け直せるとき（ブラウザがつなぎ直す）と、受け直せず全体を取り直すとき
// （`since` の続きが残っていないとき。ここではストリームの答えを1度だけ 503 にして起こす）。
//
// 見ること：
// - 全体を取り直したあと、切れている間に作ったスレッドが、一覧と発言の下に出る。
// - 切れている間に開いて失敗した画面と一覧が、つながり直すと開き直さずに出る。
// - 切れている間は取りに行かず、1回のつながり直しで同じ取得を2度しない。取れているものは取り直さない。
// - 省通信の間は、発言の下のための一覧を読まない。
// - 切れている間に届いた看板の取り直しの返事は入れず、手元の版から開き直して、間の出来事を受け直す（#2372）。
// - 全体を取ったあとに届いた出来事も、ブラウザに残る。つながらないまま開き直しても、当てた状態が出る（#746）。

import assert from "node:assert/strict";
import net from "node:net";
import { pathToFileURL } from "node:url";
import { chromium } from "playwright-core";
import { serve } from "./run.mjs";

const PROJECT = "shop";
const SESSION = "5a3e1c20-0000-4000-8000-000000000012";
/// 画面が落ち着くまでの間（ミリ秒）。つながってから読み直しを頼むまで（0.5秒）より十分長く待つ。
const CALM_MS = 3_000;

/// ブラウザと `port` の間の中継。`cut` で今のつながりを全部切り、`join` までは新しいつながりもすぐ切る。
export async function wire(port) {
  let joined = true;
  const open = new Set();
  const server = net.createServer((near) => {
    if (!joined) return near.destroy();
    const far = net.connect(port, "127.0.0.1");
    for (const [socket, other] of [[near, far], [far, near]]) {
      open.add(socket);
      socket.on("error", () => {});
      socket.on("close", () => {
        open.delete(socket);
        other.destroy();
      });
      socket.pipe(other);
    }
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  return {
    port: server.address().port,
    cut() {
      joined = false;
      for (const socket of open) socket.destroy();
    },
    join() {
      joined = true;
    },
    close: () => server.close(),
  };
}

async function main() {
  const [webDir, api] = process.argv.slice(2);
  if (!webDir || !api) {
    console.error("使い方: node reconnect.mjs <deck-web の出力先> <API のオリジン>");
    process.exit(2);
  }
  const web = serve(webDir, api);
  await new Promise((done) => web.listen(0, "127.0.0.1", done));
  const line = await wire(web.address().port);
  const base = `http://127.0.0.1:${line.port}`;
  const browser = await chromium.launch({ executablePath: process.env.CHROME_PATH || undefined, args: ["--no-sandbox"] });

  let made = 0;
  /// ほかの端末がスレッドを作る。
  async function thread(title) {
    made += 1;
    const res = await fetch(new URL(`/v2/projects/${PROJECT}/threads`, api), {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ idempotency_key: `reconnect-${Date.now()}-${made}`, title, body: `${title}の本文` }),
    });
    if (!res.ok) throw new Error(`スレッドを作れない: ${res.status}`);
    return (await res.json()).thread;
  }

  /// 出来事のストリームがつながった回数。
  const opened = (page) => page.evaluate(() => window.streamsOpened);

  /// `route` の画面を開いて、つながるまで待つ。`gets` に、届いた取得のパスを順に残す。
  async function open(route, { saver = false } = {}) {
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, reducedMotion: "reduce", locale: "ja-JP" });
    if (saver) await context.addInitScript(() => localStorage.setItem("deck-web.data-mode", "saver"));
    // つながった（`open`）回数を数える。要求を出しただけでは、つながったとは限らない。
    await context.addInitScript(() => {
      window.streamsOpened = 0;
      window.EventSource = class extends window.EventSource {
        constructor(...args) {
          super(...args);
          this.addEventListener("open", () => (window.streamsOpened += 1));
        }
      };
    });
    const page = await context.newPage();
    page.setDefaultTimeout(30_000);
    const errors = [];
    const gets = [];
    const now = { refuse: 0, anchored: null };
    page.on("pageerror", (error) => errors.push(String(error)));
    page.on("request", (request) => {
      if (request.method() === "GET") gets.push(new URL(request.url()).pathname);
    });
    await page.route(/\/v2\/events\?/, (at) => {
      if (now.refuse > 0) {
        now.refuse -= 1;
        return at.fulfill({ status: 503, body: "" });
      }
      return at.continue();
    });
    // 見本の会話には発言がないので、起点にする発言を1つ置く。
    await page.route(new RegExp(`/v2/sessions/${SESSION}/messages\\?`), (at) =>
      at.fulfill({
        json: {
          session: SESSION,
          messages: [{ session: SESSION, seq: 7, role: "assistant", blocks: [{ kind: "text", data: { text: "合計の順番を直しました" } }], at: "2026-12-24T00:00:00Z" }],
          has_more: false,
        },
      }),
    );
    // `anchored` のスレッドは、その発言から作ったことにする。
    await page.route(new RegExp(`/v2/projects/${PROJECT}/threads(\\?|$)`), async (at) => {
      if (at.request().method() !== "GET") return at.fallback();
      const response = await at.fetch().catch(() => null);
      if (!response) return at.abort("connectionreset");
      const list = await response.json();
      for (const item of list.threads) {
        if (item.id === now.anchored) item.anchor.message = { session: SESSION, seq: 7 };
      }
      return at.fulfill({ response, json: list });
    });
    await page.goto(`${base}/web/?theme=dark${route}`);
    await page.locator("[data-ui]").first().waitFor({ state: "attached" });
    await until(async () => (await opened(page)) > 0, "つながった");
    await page.waitForTimeout(CALM_MS);
    return { page, context, errors, gets, now };
  }

  const list = `/v2/projects/${PROJECT}/threads`;
  const count = (at, pathname) => at.gets.filter((got) => got === pathname).length;

  async function until(done, what) {
    const end = Date.now() + 45_000;
    while (!(await done())) {
      if (Date.now() > end) throw new Error(`${what}、にならなかった`);
      await new Promise((next) => setTimeout(next, 100));
    }
  }

  /// 切って、`meanwhile` をして、つなぐ。`gap` なら、つないだあとの続きを受け直せず、全体を取り直させる。
  /// 切れている間に `at.gets` に足された数を返し、数え直すために空にする。
  async function drop(at, gap, meanwhile) {
    at.gets.length = 0;
    at.now.refuse = gap ? 1 : 0;
    line.cut();
    const result = await meanwhile();
    await at.page.waitForTimeout(1_500);
    const during = at.gets.slice();
    at.gets.length = 0;
    const before = await opened(at.page);
    line.join();
    await until(async () => (await opened(at.page)) > before, "つながり直した");
    return { during, result };
  }

  async function finish(at) {
    assert.deepEqual(at.errors, [], "例外");
    await at.context.close();
  }

  const checks = {
    async "全体を取り直したら、切れている間に作ったスレッドが一覧に出る"() {
      const at = await open(`#/projects/${PROJECT}/threads`);
      const { during } = await drop(at, true, () => thread("切れている間の相談"));
      await at.page.locator('[data-ui="thread-list"]', { hasText: "切れている間の相談" }).waitFor();
      await at.page.waitForTimeout(CALM_MS);
      assert.equal(during.filter((got) => got === list).length, 0, "切れている間に取りに行った");
      assert.equal(count(at, list), 1, "1回のつながり直しで、一覧を1度だけ取り直す");
      await finish(at);
    },
    async "全体を取り直したら、切れている間に作ったスレッドが発言の下に出る"() {
      const at = await open(`#/sessions/${SESSION}`);
      await at.page.locator(".start-thread").first().waitFor();
      assert.equal(await at.page.locator('[data-ui="post-threads"]').count(), 0);
      await drop(at, true, async () => {
        at.now.anchored = await thread("この発言の相談");
      });
      await at.page.locator('[data-ui="post-threads"]', { hasText: "スレッド 1件" }).waitFor();
      await at.page.waitForTimeout(CALM_MS);
      assert.equal(count(at, list), 1, "1回のつながり直しで、一覧を1度だけ取り直す");
      await finish(at);
    },
    async "省通信の間は、つながり直しても発言の下のための一覧を読まない"() {
      const at = await open(`#/sessions/${SESSION}`, { saver: true });
      assert.equal(count(at, list), 0, "省通信なのに読んだ");
      await drop(at, true, () => thread("省通信の間の相談"));
      await at.page.waitForTimeout(CALM_MS);
      assert.equal(count(at, list), 0, "省通信なのに読んだ");
      await finish(at);
    },
    async "切れている間に開いたスレッドは、つながり直すと開き直さずに出る"() {
      const id = await thread("前からの相談");
      const path = `/v2/threads/${encodeURIComponent(id)}`;
      const at = await open(`#/projects/${PROJECT}/threads`);
      await drop(at, false, async () => {
        await at.page.evaluate((hash) => (location.hash = hash), `#/threads/${encodeURIComponent(id)}`);
        await at.page.locator("main .notice-error").first().waitFor();
      });
      await at.page.locator("h1.thread-title", { hasText: "前からの相談" }).waitFor();
      await at.page.getByText("前からの相談の本文").waitFor();
      // 本文のあとに、会話の欄も出る。
      await at.page.locator('[data-ui="thread-handoff"]').waitFor();
      await at.page.waitForTimeout(CALM_MS);
      assert.equal(await at.page.locator("main .notice-error").count(), 0, "失敗の知らせが残った");
      assert.equal(count(at, path), 1, "1回のつながり直しで、スレッドを1度だけ取り直す");
      assert.equal(count(at, "/v2/coordinators"), 1, "bot の一覧も1度だけ読む");
      await finish(at);
    },
    async "切れている間に開いた一覧は、つながり直すと出る"() {
      await thread("一覧に出る相談");
      const at = await open(`#/projects/${PROJECT}`);
      await drop(at, true, async () => {
        await at.page.evaluate((hash) => (location.hash = hash), `#/projects/${PROJECT}/threads`);
        await at.page.locator("main .notice-error").first().waitFor();
      });
      await at.page.locator('[data-ui="thread-list"]', { hasText: "一覧に出る相談" }).waitFor();
      await at.page.waitForTimeout(CALM_MS);
      assert.equal(await at.page.locator("main .notice-error").count(), 0, "失敗の知らせが残った");
      assert.equal(count(at, list), 1, "1回のつながり直しで、一覧を1度だけ取り直す");
      await finish(at);
    },
    async "続きの出来事を受け直せたら、何件届いても1度だけ取り直す"() {
      const at = await open(`#/projects/${PROJECT}/threads`);
      await drop(at, false, async () => {
        for (const n of [1, 2, 3, 4]) await thread(`続けて作った相談 ${n}`);
      });
      await at.page.locator('[data-ui="thread-list"]', { hasText: "続けて作った相談 4" }).waitFor();
      await at.page.waitForTimeout(CALM_MS);
      assert.equal(count(at, list), 1, "1回のつながり直しで、一覧を1度だけ取り直す");
      await finish(at);
    },
    async "続きの出来事を受け直せて、取れているものは、取り直さない"() {
      const at = await open(`#/projects/${PROJECT}/threads`);
      await drop(at, false, async () => {});
      await at.page.waitForTimeout(CALM_MS);
      assert.equal(count(at, list), 0, "取れているのに取り直した");
      await finish(at);
    },
    async "切れている間に届いた全体の応答は入れず、つながり直すと間の出来事が届く"() {
      const at = await open(`#/projects/${PROJECT}/threads`);
      const since = [];
      at.page.on("request", (request) => {
        const url = new URL(request.url());
        if (url.pathname === "/v2/events") since.push(Number(url.searchParams.get("since")));
      });
      // 看板の取り直しの最初の1回だけ、返事を止めておく。
      let held;
      await at.page.route(/\/v2\/state$/, (route) => {
        if (held) return route.continue();
        held = route;
      });
      const made = await fetch(new URL("/v2/tracks", api), {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ project: PROJECT, title: "切れている間の版の確かめ", column: "todo", idempotency_key: `reconnect-rev-${Date.now()}` }),
      });
      assert.ok(made.ok, `/v2/tracks が ${made.status}`);
      await until(() => held, "看板を取り直し始めた");
      line.cut();
      const offline = at.page.locator("main > .notice", { hasText: "オフライン：サービスに届きません。" });
      await offline.waitFor();
      await thread("版が進むと届かない相談");
      // 切れている間の出来事まで入った全体を、止めていた取り直しの返事にする。
      const fresh = await (await fetch(new URL("/v2/state", api))).json();
      await held.fulfill({ json: fresh });
      await at.page.waitForTimeout(1_500);
      // ブラウザ任せのつなぎ直しは前の URL を使うので、画面に手元の版から開き直させる。
      since.length = 0;
      await offline.getByRole("button", { name: "今すぐつなぐ" }).click();
      await until(() => since.length > 0, "開き直した");
      assert.ok(since[0] < fresh.rev, `手元の版が進んだ（since=${since[0]}、捨てる応答の版=${fresh.rev}）`);
      at.gets.length = 0;
      line.join();
      await at.page.locator('[data-ui="thread-list"]', { hasText: "版が進むと届かない相談" }).waitFor();
      await at.page.waitForTimeout(CALM_MS);
      assert.equal(count(at, list), 1, "1回のつながり直しで、一覧を1度だけ取り直す");
      // 捨てた看板は取り直し終えていて、それ以上は取りに行かない。
      assert.ok(count(at, "/v2/state") > 0, "看板を取り直していない");
      at.gets.length = 0;
      await at.page.waitForTimeout(CALM_MS);
      assert.equal(count(at, "/v2/state"), 0, "看板を取り直し続けている");
      await finish(at);
    },
    async "つながらないまま開き直しても、あとから届いた出来事まで当てた状態が出る"() {
      const post = async (pathname, body) => {
        const res = await fetch(new URL(pathname, api), {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify(body),
        });
        if (!res.ok) throw new Error(`${pathname} が ${res.status}`);
      };
      const active = (value) => post(`/v2/projects/${PROJECT}/active`, { active: value });
      const at = await open(`#/projects/${PROJECT}/settings`);
      const shown = (text) => at.page.locator(".actions > span").getByText(text, { exact: true });
      /// 画面が隠れるときと同じく書かせて、残した全体と、出来事の列の行を読む。
      const kept = async () => {
        const [state, events] = await at.page.evaluate(() => {
          window.dispatchEvent(new Event("pagehide"));
          return ["deck-web.snapshot.v1", "deck-web.snapshot-events.v1"].map((name) => localStorage.getItem(name));
        });
        const [head, ...lines] = events.split("\n");
        return { state: JSON.parse(state), head: head.split(" ").map(Number), kinds: lines.map((line) => JSON.parse(line).event.kind) };
      };
      await shown("Active").waitFor();
      try {
        // 計算した欄に効かない出来事なので、全体は取り直されず、出来事として残る。
        at.gets.length = 0;
        await active(false);
        await shown("非アクティブ").waitFor();
        await at.page.waitForTimeout(CALM_MS);
        assert.equal(count(at, "/v2/state"), 0, "全体を取り直した");
        const first = await kept();
        assert.equal(first.state.projects.find((p) => p.id === PROJECT).active, true, "全体は届いたときのまま残す");
        assert.deepEqual(first.kinds, ["project_updated"]);
        // 計算した欄に効く出来事なら、全体が取り直され、それまでの出来事は捨てられる。
        await post("/v2/tracks", { project: PROJECT, title: "残し方の確かめ", column: "todo", idempotency_key: `reconnect-track-${Date.now()}` });
        await until(async () => count(at, "/v2/state") > 0, "全体を取り直した");
        await at.page.waitForTimeout(CALM_MS);
        await active(true);
        await shown("Active").waitFor();
        const second = await kept();
        assert.ok(second.head[0] > first.head[0], "取り直した全体の版になる");
        assert.equal(second.state.projects.find((p) => p.id === PROJECT).active, false);
        assert.deepEqual(second.kinds, ["project_updated"]);
        await at.page.route(/\/v2\/(state|events)(\?|$)/, (request) => request.abort());
        await at.page.reload();
        await shown("Active").waitFor();
      } finally {
        await active(true);
      }
      await finish(at);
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
    } finally {
      line.join();
    }
  }
  await browser.close();
  line.close();
  web.closeAllConnections();
  web.close();
  process.exit(failed ? 1 : 0);
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  main().catch((error) => {
    console.error(error);
    process.exit(1);
  });
}
