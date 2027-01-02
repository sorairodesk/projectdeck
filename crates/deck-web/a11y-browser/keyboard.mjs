// キーボードだけで、判断・似た判断待ち・スレッドへの返信・看板を最後まで通せるかを確かめる（#220、#718）。
// 判断待ちのキー（#383）と、判断待ちを開いたときの「見た」（#237・#254）も見る。
// 判断待ちの続きのセッションの行と、入口の数の印（#482）も見る。
// 広い画面の3つ並び（#384）と、UI pick の欄を開いたときの並び（#895）も見る。
// Idea の提案の画面（#203）は、同じ見本のサーバーで suggestions.mjs が見る（キーボードの表とは別で、1つでも落ちれば失敗）。
// 同じ流れで、焦点が移るたびに読み上げで聞こえるもの（役割・名前・状態）を記録し、読み上げで通せるかも見る。
//
// 使い方: node keyboard.mjs <deck-web の出力先> <API のオリジン>
//   例: node keyboard.mjs ../../../target/a11y-web http://127.0.0.1:18769
// API は見本のデータを入れた見本のサーバー（cargo run -p deck-service --example dev_server -- --sample）。
// 配り方は run.mjs と同じ（serve を使う）。
//
// 押すのは Tab・Shift+Tab・Enter・Space・Esc・矢印と、文を書く文字だけ。マウスも、要素を直接押す・
// 焦点を当てる操作も使わない（「見た」「判断のキー」とその残り、「右の欄の権限の確認」「片付ける順」「UI pick の欄」は、場面を作るためにマウスなども使う）。焦点のある要素は、Chrome が読み上げに使う名前と役割（DevTools の
// アクセシビリティの木）で見る。各段で、焦点の当たった要素に名前があるかも確かめる。
//
// 通せなかったところ（たどり着けない・名前がない・答えが届かない など）は、
// ../a11y-keyboard-baseline.txt に「種類・流れ・段」をタブで区切って並べる（run.mjs の表と同じ形）。
// 表にない欠けが出たら失敗する。直って表から消せる行は、知らせるだけで失敗にしない。
// DECK_A11Y_UPDATE=1 で表を書き直す。GITHUB_STEP_SUMMARY があれば、流れごとの結果を表で書く。
//
// 読み上げ（#220）：焦点の止まった所ごとに、Chrome のアクセシビリティの木（読み上げソフトが読むもの）の
// 役割・名前・状態を記録し、speech.txt に流れごとの聞こえ方を書く。次を欠けに数える（名前が空は上の unnamed）。
//   no-role      役割がない（generic・none など）。何を押すものか読み上げで分からない。
//   vague-name   名前が「ボタン」「リンク」「ここ」など、中身を言わない言葉だけ。
//   symbol-name  名前が記号だけ（「×」「…」など）。読み上げでは意味が伝わらない。
//   no-state     切り替え・タブ・畳む欄なのに、入っているか・選ばれているか・開いているかが読まれない。
// 欠けの表は ../a11y-speech-baseline.txt（キーボードの表とは別、形は同じ）。

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { chromium } from "playwright-core";
import { serve } from "./run.mjs";
import { suggestionChecks } from "./suggestions.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));
const baselinePath = path.join(here, "..", "a11y-keyboard-baseline.txt");
const reportPath = path.join(here, "keyboard.txt");
const speechBaselinePath = path.join(here, "..", "a11y-speech-baseline.txt");
const speechPath = path.join(here, "speech.txt");

/// 1つの目当てを探して押す Tab の上限。主な画面は焦点の止まる所がこれより少ない。
const MAX_TABS = 200;

/// 見本のデータ（crates/deck-service/examples/support/sample.rs）。
const DECISION = { id: "sample-att-2", ask: "並べ替えの既定", option: "人気の順" };
/// 似た判断待ちの組（#718）。PAIR.from に答え、切り替えで PAIR.to にも同じ答えを送る。選択肢の並びは2件で
/// 逆なので、送る答えは選択肢の文で突き合わせ直される（attention_merge.rs の forwarded）。
const PAIR = { from: "sample-att-3", to: "sample-att-4", option: "発送のとき" };
/// 見本の判断待ち。
const SAMPLES = ["sample-att-1", "sample-att-2", "sample-att-3", "sample-att-4"];
/// キーで回す判断待ち：推す案のあるもの、推す案も選択肢もなくセッションの会話があるもの、権限の確認に見せかけるもの。
const KEYED = { recommended: "sample-att-3", option: "注文の直後", plain: "sample-att-1", permission: "sample-att-4" };
/// 判断待ちの続きに出すセッション（#482）。見本のサーバーには Deck が持つセッションがないので、画面に届く応答に足す。
const QUEUE = { unread: "queue-unread", working: "queue-working", idle: "queue-idle" };
/// 右の欄が並ぶ画面（セッションの会話）。
const SESSION = "5a3e1c20-0000-4000-8000-000000000012";
const BOARD_PROJECT = "shop";
const REPLY_TEXT = "キーボードだけで書いた返信";

const BASELINE_HEAD = `# キーボードだけで通せなかったところ（#220）。a11y-browser/keyboard.mjs が見る。
# 1行に1件、種類・流れ・段をタブで区切る。種類は unreachable（たどり着けない）、unnamed（焦点の要素に
# 名前がない）、not-applied（押しても効かない）、not-delivered（送ったものが届かない）、focus-lost（焦点が
# 文書の頭に戻った）。直したら、その行を消す（DECK_A11Y_UPDATE=1 で書き直せる）。新しい欠けは直す。
`;

const SPEECH_BASELINE_HEAD = `# 読み上げで通せなかったところ（#220）。a11y-browser/keyboard.mjs が見る（キーボードの表とは別）。
# 1行に1件、種類・流れ・要素をタブで区切る。種類は no-role（役割がない）、vague-name（名前が中身を言わない
# 言葉だけ）、symbol-name（名前が記号だけ）、no-state（切り替えなどの状態が読まれない）。直したら、その行を
# 消す（DECK_A11Y_UPDATE=1 で書き直せる）。新しい欠けは直す。
`;

/// 役割として読まれないもの。
const NO_ROLES = new Set(["", "generic", "none", "presentation", "GenericContainer", "Unknown"]);
/// 中身を言わない名前（小文字にして比べる）。
const VAGUE_NAMES = new Set(["ボタン", "button", "リンク", "link", "ここ", "こちら", "here", "クリック", "click", "アイコン", "icon", "画像", "image", "more", "もっと"]);
/// 状態が読まれるべき役割と、その状態。
const STATE_OF = { checkbox: "checked", switch: "checked", radio: "checked", menuitemcheckbox: "checked", tab: "selected", DisclosureTriangle: "expanded" };

/// 焦点の当たっている要素。名前と役割と状態は Chrome のアクセシビリティの木から読む。
async function focused(page, cdp) {
  const dom = await page.evaluate(() => {
    const el = document.activeElement;
    if (!el || el === document.body || el === document.documentElement) return null;
    const ui = el.closest("[data-ui]");
    const column = el.closest('[data-ui="column"]');
    const card = el.closest('[data-ui="work-card"]');
    return {
      tag: el.tagName.toLowerCase(),
      ownUi: el.getAttribute("data-ui") ?? "",
      ui: ui?.getAttribute("data-ui") ?? "",
      key: el.getAttribute("data-ui-key") ?? ui?.getAttribute("data-ui-key") ?? "",
      column: column?.getAttribute("data-ui-key") ?? "",
      card: card?.getAttribute("data-ui-key") ?? "",
      text: (el.innerText ?? el.value ?? "").replace(/\s+/g, " ").trim().slice(0, 60),
      cls: (typeof el.className === "string" ? el.className : "").split(" ")[0] ?? "",
    };
  });
  if (!dom) return null;
  const { result } = await cdp.send("Runtime.evaluate", { expression: "document.activeElement", objectGroup: "kb" });
  let role = "";
  let name = "";
  const states = {};
  if (result.objectId) {
    const tree = await cdp.send("Accessibility.getPartialAXTree", { objectId: result.objectId, fetchRelatives: false });
    const node = tree.nodes.find((n) => !n.ignored) ?? tree.nodes[0];
    role = node?.role?.value ?? "";
    name = String(node?.name?.value ?? "").trim();
    for (const prop of node?.properties ?? []) {
      if (["checked", "pressed", "expanded", "selected", "disabled"].includes(prop.name)) states[prop.name] = String(prop.value?.value);
    }
  }
  await cdp.send("Runtime.releaseObjectGroup", { objectGroup: "kb" });
  return { ...dom, role, name, states };
}

/// 表に載せる要素の見分け。毎回の描き直しで変わらないもの（役割と data-ui か、タグと class）。
function describe(info) {
  const mark = info.ownUi || info.ui || info.cls || "-";
  return `${info.role || info.tag} ${mark}`;
}

function short(info) {
  if (!info) return "（文書の頭）";
  return `${info.role || info.tag}「${info.name || info.text}」${info.ownUi ? ` [${info.ownUi}]` : ""}`;
}

/// 読み上げの欠け（key → 詳しい中身）。流れをまたいで1つ。
const speechFound = new Map();

/// 読み上げで聞こえる1行：役割「名前」（状態）。
export function heard(info) {
  if (!info) return "（文書の頭）";
  const words = { checked: ["入", "切"], pressed: ["押されている", "押されていない"], expanded: ["開いている", "閉じている"], selected: ["選ばれている", ""] };
  const states = Object.entries(info.states ?? {})
    .map(([key, value]) => (key === "disabled" ? (value === "true" ? "使えない" : "") : words[key]?.[value === "true" ? 0 : 1] ?? ""))
    .filter(Boolean);
  return `${info.role || "（役割なし）"}「${info.name}」${states.length ? `（${states.join("・")}）` : ""}`;
}

/// 読み上げの欠け。名前が空は、キーボードの unnamed で数える。
export function speechGaps(info) {
  const found = [];
  if (!info) return found;
  if (NO_ROLES.has(info.role)) found.push(["no-role", `役割が「${info.role || "なし"}」`]);
  const name = info.name.trim();
  if (name) {
    if (VAGUE_NAMES.has(name.toLowerCase())) found.push(["vague-name", `名前「${name}」`]);
    else if (!/[\p{L}\p{N}]/u.test(name)) found.push(["symbol-name", `名前「${name}」`]);
  }
  const state = STATE_OF[info.role];
  if (state && !(state in (info.states ?? {}))) found.push(["no-state", `${info.role} に ${state} がない`]);
  return found;
}

/// 1つの流れ。段ごとの結果と、見つけた欠け、焦点の止まった所の聞こえ方を持つ。
class Flow {
  constructor(name, page, cdp, gaps) {
    Object.assign(this, { name, page, cdp, gaps, speech: speechFound, steps: [], heard: [], infos: [] });
  }

  /// 焦点の止まった所を、読み上げで聞こえる形で記録し、読み上げの欠けを数える。
  listen(key, info) {
    this.heard.push(`${key} → ${heard(info)}`);
    if (info) this.infos.push(info);
    for (const [kind, detail] of speechGaps(info)) {
      const id = `${kind}\t${this.name}\t${describe(info)}`;
      if (!this.speech.has(id)) this.speech.set(id, `  ${kind} ${this.name} ${describe(info)}: ${detail}（${short(info)}）`);
    }
  }

  gap(kind, step, detail) {
    const key = `${kind}\t${this.name}\t${step}`;
    if (!this.gaps.has(key)) this.gaps.set(key, `  ${kind} ${this.name} ${step}${detail ? `: ${detail}` : ""}`);
  }

  step(label, ok, note = "") {
    this.steps.push({ label, ok, note });
    console.log(`  ${ok ? "○" : "×"} ${this.name} ${label}${note ? `（${note}）` : ""}`);
    return ok;
  }

  async now() {
    return focused(this.page, this.cdp);
  }

  /// 名前のない焦点を欠けに数える。
  check(info) {
    if (info && !info.name) this.gap("unnamed", describe(info), info.text ? `見えている文「${info.text}」` : "");
  }

  async press(key) {
    await this.page.keyboard.press(key);
    await this.page.waitForTimeout(80);
    const info = await this.now();
    this.check(info);
    this.listen(key, info);
    return info;
  }

  /// Tab（back なら Shift+Tab）を押して、want に合う要素まで焦点を進める。止まった所は名前を確かめる。
  async tabTo(label, want, { back = false, max = MAX_TABS } = {}) {
    const trail = [];
    for (let i = 0; i < max; i += 1) {
      const info = await this.press(back ? "Shift+Tab" : "Tab");
      if (trail.length < 12) trail.push(short(info));
      if (info && want(info)) return info;
    }
    this.gap("unreachable", label, `${max} 回の Tab で届かない。最初に止まった所: ${trail.join(" → ")}`);
    this.step(label, false, "Tab で届かない");
    return null;
  }
}

/// 待つ。cond が真になるか、ms が過ぎるまで。
async function until(ms, cond) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (await cond()) return true;
    await new Promise((r) => setTimeout(r, 300));
  }
  return false;
}

async function getJson(api, route) {
  const res = await fetch(new URL(route, api));
  if (!res.ok) throw new Error(`${route} が ${res.status}`);
  return res.json();
}

async function open(context, base, route, ready) {
  const page = await context.newPage();
  page.setDefaultTimeout(60_000);
  const errors = [];
  page.on("pageerror", (error) => errors.push(String(error)));
  page.on("console", (message) => {
    if (message.type() === "error") errors.push(`console: ${message.text().slice(0, 200)}`);
  });
  // 書き込み（GET 以外）の要求と答え。届かなかったときの手がかりに出す。
  const writes = [];
  page.on("requestfinished", async (request) => {
    if (request.method() === "GET") return;
    const response = await request.response();
    writes.push(`${request.method()} ${new URL(request.url()).pathname} → ${response?.status() ?? "?"}`);
  });
  page.on("requestfailed", (request) => {
    if (request.method() !== "GET") writes.push(`${request.method()} ${new URL(request.url()).pathname} → 失敗 ${request.failure()?.errorText ?? ""}`);
  });
  await page.goto(`${base}/web/?theme=dark${route}`, { waitUntil: "load" });
  await page.waitForSelector(ready, { state: "attached", timeout: 60_000 });
  await page.waitForTimeout(1000);
  const cdp = await context.newCDPSession(page);
  await cdp.send("DOM.enable");
  await cdp.send("Accessibility.enable");
  return { page, cdp, errors, writes };
}

/// 届かなかったときの手がかり：書き込みの要求と、画面の知らせ（role="alert"・"status"）。
async function clues(page, writes) {
  const notes = await page.evaluate(() =>
    [...document.querySelectorAll('[role="alert"], [role="status"]')]
      .map((el) => el.innerText.replace(/\s+/g, " ").trim())
      .filter(Boolean)
      .slice(0, 3),
  );
  return [`書き込み: ${writes.join(", ") || "なし"}`, ...notes.map((n) => `知らせ: ${n.slice(0, 120)}`)].join(" / ");
}

/// 送った要求のうち、id の判断待ちへの name（seen・answer）の数。`calibration:…` のような id は、道のりでは
/// 記号を `%3A` に直して送られる（`route::api_path`）。
function countCalls(writes, name, id) {
  return writes.filter((w) => w.includes(`/v2/attention/${encodeURIComponent(id)}/${name}`)).length;
}

const rowOf = (id) => `[data-ui="attention-item"][data-ui-key="${id}"]`;

/// 見た（#237・#254）：開いて中身が出たときだけ、1回送るか。
async function seenOnce({ desktop, mobile, fresh }, base, gaps) {
  const { page, cdp, errors, writes } = await open(desktop, base, "#/attention", '[data-ui="attention-item"]');
  const flow = new Flow("見た", page, cdp, gaps);
  // 画面は開いて 500ms（`DWELL_MS`）たってから送り、そのあと往復がある。CI が重いと遅れるので、望みの数が届くまで
  // 待つ（#1570）。届いてからも決まった時間を待ち、余計に送らないことを見る。
  const expect = async (label, list, id, want) => {
    const count = () => (id ? countCalls(list, "seen", id) : list.filter((w) => w.includes("/seen")).length);
    await until(10_000, async () => count() >= want);
    await new Promise((r) => setTimeout(r, 700));
    const got = count();
    if (!flow.step(label, got === want, `${got} 回（望み ${want} 回）`)) flow.gap("not-applied", label, list.join(", "));
  };
  await expect("開いただけで操作がなければ送らない", writes, "", 0);
  const auto = await page.getAttribute('[data-ui="attention-item"][aria-pressed="true"]', "data-ui-key");
  await page.mouse.move(600, 500);
  await page.mouse.move(610, 510);
  await expect("操作したら、開いている先頭の1件を送る", writes, auto, 1);
  await expect("一覧に並んだだけのものは送らない", writes, "", 1);
  const [first, second, third] = SAMPLES.filter((id) => id !== auto);
  await page.click(rowOf(first));
  await expect("押して開いた1件を送る", writes, first, 1);
  await page.click(rowOf(second));
  await page.click(rowOf(first));
  await expect("開き直しても、すぐには送らない", writes, first, 1);
  await page.evaluate(() => Object.defineProperty(document, "hidden", { configurable: true, get: () => true }));
  await page.click(rowOf(third));
  await expect("裏のタブでは送らない", writes, third, 0);
  await page.evaluate(() => {
    delete document.hidden;
    document.dispatchEvent(new Event("visibilitychange", { bubbles: true }));
  });
  await expect("前に戻ったら送る", writes, third, 1);
  if (errors.length) flow.step("ページのエラーがない", false, errors.join(" / "));
  await page.close();

  // 右の欄：行を開くと送る。欄は幅 1440 以上でだけ出る。
  const wide = await fresh({ width: 1600, height: 900 });
  const side = await open(wide, base, `#/sessions/${SESSION}`, '[data-ui="side-rail-ask"]');
  await expect("右の欄に並んだだけでは送らない", side.writes, "", 0);
  await side.page.click(`[data-ui="side-rail-ask"][data-ui-key="${first}"]`);
  await expect("右の欄で開いた1件を送る", side.writes, first, 1);
  // 右の欄の中では、判断待ちの画面と同じキーで移れる（#383）。
  const openAsks = () => side.page.$$eval('[data-ui="side-rail-ask"][aria-expanded="true"]', (rows) => rows.map((row) => row.getAttribute("data-ui-key")));
  const asks = await side.page.$$eval('[data-ui="side-rail-ask"]', (rows) => rows.map((row) => row.getAttribute("data-ui-key")));
  const key = asks.indexOf(first) + 1 < asks.length ? "ArrowDown" : "ArrowUp";
  const next = asks[asks.indexOf(first) + (key === "ArrowDown" ? 1 : -1)];
  await side.page.keyboard.press(key);
  await expect("右の欄で矢印で移った1件を送る", side.writes, next, 1);
  const moved = (await openAsks()).join(",");
  if (!flow.step("右の欄で、矢印で隣の1件だけを開く", moved === next, moved)) flow.gap("not-applied", "右の欄の矢印");
  await side.page.keyboard.press("Escape");
  const asked = asks.find((id) => id === KEYED.recommended);
  if (asked) {
    await side.page.click(`[data-ui="side-rail-ask"][data-ui-key="${asked}"]`);
    await side.page.keyboard.press("a");
    await side.page.waitForSelector(".side-rail .answer-hold");
    await side.page.waitForTimeout(200);
    await side.page.keyboard.press("Enter");
    await side.page.waitForTimeout(200);
    const at = await side.page.evaluate(() => document.activeElement?.getAttribute("data-ui-key") ?? "");
    const undone = (await side.page.$(".side-rail .answer-hold")) === null;
    if (!flow.step("右の欄で、A を取り消すと行へ戻る", undone && at === asked, at)) flow.gap("not-applied", "右の欄の A と取り消し");
    await side.page.keyboard.press("Escape");
  }
  if (!flow.step("右の欄で、Esc で閉じる", (await openAsks()).length === 0)) flow.gap("not-applied", "右の欄の Esc");
  await wide.close();

  // 狭い画面：中身は一覧の下に出る。そこまで送ってから数える。
  const small = await open(mobile, base, "#/attention", '[data-ui="attention-item"]');
  await small.page.mouse.move(200, 300);
  await small.page.mouse.move(210, 310);
  await expect("狭い画面で、中身が画面の下にある間は送らない", small.writes, "", 0);
  await small.page.evaluate(() => document.querySelector(".attention-detail .attention-ask").scrollIntoView());
  await expect("狭い画面で、中身まで動かしたら送る", small.writes, "", 1);
  await small.page.close();

  // 正式パック：提示版が届くまでと、取れなかったときは、問いを読めていない。
  const context = await fresh();
  let enrolled = false;
  await patchAttention(context, SAMPLES[0], (item) => ({ ...item, display: { ...item.display, explained: true } }));
  await context.route("**/presentation", async (route) => {
    await new Promise((r) => setTimeout(r, 1500));
    await route.fulfill(
      enrolled
        ? { status: 409, json: { kind: "conflict", message: "decision_not_enrolled: 見本" } }
        : { status: 500, json: { kind: "internal", message: "失敗の見本" } },
    );
  });
  const pack = await open(context, base, `#/attention/${SAMPLES[0]}`, ".attention-detail .notice-error");
  await pack.page.mouse.move(600, 500);
  await expect("提示版を取れなかった間は送らない", pack.writes, SAMPLES[0], 0);
  enrolled = true;
  await pack.page.click(".attention-detail .attention-card button");
  await expect("提示版を取り直している間は送らない", pack.writes, SAMPLES[0], 0);
  await pack.page.waitForSelector(".attention-detail .attention-card .attention-ask");
  await expect("中身が出たら送る", pack.writes, SAMPLES[0], 1);
  await context.close();
  return flow;
}

/// 画面に届く状態のうち、id の判断待ちだけを書き換える（見本のサーバーのデータは変えない）。
async function patchAttention(context, id, change) {
  await context.route("**/v2/state**", async (route) => {
    const response = await route.fetch();
    const body = await response.json();
    body.attention = (body.attention ?? []).map((item) => (item.id === id ? change(item) : item));
    await route.fulfill({ response, json: body });
  });
}

/// 判断待ちを、権限の確認に見せかける。
function asPermission(item) {
  return {
    ...item,
    kind: "permission",
    options: ["許可", "拒否"],
    recommended: 0,
    permission: { request_id: "sample-request", tool_name: "Bash", input_preview: "ls" },
    display: { ...item.display, one_tap: true },
  };
}

/// 判断のキー（#383）：矢印で移り、A で推す案、R で理由の欄、Enter で会話、Esc で一覧へ。
async function decisionKeys({ fresh }, base, api, gaps) {
  const context = await fresh();
  // 1件を権限の確認に見せかける（見本のサーバーは、CLI のない権限の確認を起動のときに閉じる）。
  await patchAttention(context, KEYED.permission, asPermission);
  const { page, cdp, errors, writes } = await open(context, base, "#/attention", '[data-ui="attention-item"]');
  const flow = new Flow("判断のキー", page, cdp, gaps);
  const say = (label, ok, note = "") => {
    if (!flow.step(label, ok, note)) flow.gap("not-applied", label, note);
    return ok;
  };
  const opened = () => page.evaluate(() => document.querySelector('.attention-items [data-ui="attention-item"][aria-pressed="true"]')?.getAttribute("data-ui-key") ?? "");
  const order = await page.$$eval('[data-ui="attention-item"]', (rows) => rows.map((row) => row.getAttribute("data-ui-key")));
  const answers = () => writes.filter((w) => w.includes("/answer")).length;
  const held = () => page.$(".attention-detail .answer-hold");
  /// 矢印で id まで移る。
  const goTo = async (id) => {
    for (let i = 0; i < order.length; i += 1) await flow.press("ArrowUp");
    for (let i = 0; i < order.indexOf(id); i += 1) await flow.press("ArrowDown");
    return (await opened()) === id;
  };

  /// 入力欄の中ではキーが効かないので、Shift+Tab で欄の外へ出る。
  const leaveField = () => flow.tabTo("欄の外", (i) => i.tag !== "textarea" && i.tag !== "input", { back: true });

  // 左の欄のリンクから入ると、焦点はそのリンクに残る。そのままでもキーが効く。
  await page.click('.deck-nav a[href="#/ideas"]');
  await page.click('.deck-nav a[href="#/attention"]');
  await page.waitForSelector('[data-ui="attention-item"][aria-pressed="true"]');
  await flow.press("ArrowDown");
  let now = await flow.now();
  say("↓ で次を開き、その行へ焦点が移る", (await opened()) === order[1] && now?.key === order[1], short(now));
  await flow.press("ArrowLeft");
  say("← で前へ戻る", (await opened()) === order[0]);
  await flow.press("ArrowUp");
  say("先頭で ↑ を押しても先頭のまま", (await opened()) === order[0]);
  for (let i = 0; i <= order.length; i += 1) await flow.press("ArrowRight");
  say("→ で最後まで移って止まる", (await opened()) === order.at(-1));

  if (say("推す案のある判断を開く", await goTo(KEYED.recommended))) {
    await flow.press("Control+a");
    await flow.press("Shift+A");
    say("修飾キーと一緒の A は効かない", !(await held()));
    await flow.press("a");
    const text = (await (await held())?.innerText()) ?? "";
    say("A で推す案を選び、取り消せる間に入る", text.includes(KEYED.option), text.replace(/\s+/g, " "));
    now = await flow.now();
    say("「取り消す」へ焦点が移る", now?.name === "取り消す", short(now));
    await flow.press("Enter");
    now = await flow.now();
    say("取り消せて、その行へ焦点が戻る", !(await held()) && now?.key === KEYED.recommended, short(now));
    // 開いていない行に焦点があるときは、開いている1件に答えない。
    const other = await flow.tabTo("開いていない行", (i) => i.ownUi === "attention-item" && i.key !== KEYED.recommended);
    if (other) {
      await flow.press("a");
      say("開いていない行に焦点があると A は効かない", !(await held()));
    }
    // コマンドパレットの後ろの判断待ちには答えない（焦点が欄から落ちていても）。
    await goTo(KEYED.recommended);
    await page.keyboard.press("Control+k");
    await page.waitForSelector(".palette");
    await page.evaluate(() => document.activeElement?.blur());
    await page.keyboard.press("a");
    await page.waitForTimeout(300);
    say("コマンドパレットが出ている間は A が効かない", !(await held()));
    await page.keyboard.press("Control+k");
    await page.waitForSelector(".palette", { state: "detached" });
  }
  if (say("推す案のない問いを開く", await goTo(KEYED.plain))) {
    await flow.press("a");
    say("推す案のない問いでは A が効かない", !(await held()));
    const box = await flow.tabTo("文章の欄", (i) => i.tag === "textarea" && i.name.includes("文章で答える"));
    if (box) {
      await page.keyboard.type("arA");
      await flow.press("ArrowUp");
      const value = await page.evaluate(() => document.activeElement?.value ?? "");
      say("入力欄の中では、ただの文字になる", value === "arA" && (await opened()) === KEYED.plain, value);
      await leaveField();
      await flow.press("ArrowDown");
      await flow.press("ArrowUp");
      await flow.press("ArrowUp");
      const kept = await page.inputValue('.attention-detail textarea[aria-label="文章で答える"]');
      say("書きかけの答えがある間は、矢印で移らない", (await opened()) === KEYED.plain && kept === "arA", kept);
      await page.fill('.attention-detail textarea[aria-label="文章で答える"]', "");
    }
  }
  await leaveField();
  if (say("権限の確認を開く", await goTo(KEYED.permission))) {
    await flow.press("a");
    await new Promise((r) => setTimeout(r, 5_000));
    say("権限の確認では A が効かない", !(await held()) && answers() === 0, writes.join(", "));
    now = await flow.press("r");
    const value = await page.evaluate(() => document.activeElement?.value ?? "");
    say("R で拒否の理由の欄へ移り、文字は入らない", now?.name === "拒否する理由" && value === "", short(now));
    say("R では送らない", answers() === 0);
    await page.keyboard.type("x");
    now = await flow.press("Tab");
    say("理由の欄から Tab で「拒否」へ移る（「許可」ではない）", now?.name === "拒否", short(now));
    await page.fill('.attention-detail textarea[aria-label="拒否する理由"]', "");
  }
  await leaveField();
  if (say("会話のある判断を開く", await goTo(KEYED.plain))) {
    // 焦点を中身のボタンへ移してから、Esc で行へ戻る。
    await flow.tabTo("中身のボタン", (i) => i.role === "button" && i.name.includes("取り下げ"));
    now = await flow.press("Escape");
    say("Esc で一覧の行へ戻る", now?.key === KEYED.plain && now?.ownUi === "attention-item", short(now));
    await flow.press("Enter");
    const hash = await page.evaluate(() => location.hash);
    say("Enter で元の会話を開く", hash.startsWith("#/sessions/"), hash);
  }
  say("キーを試す間に答えを送っていない", answers() === 0, writes.join(", "));
  if (errors.length) flow.step("ページのエラーがない", false, errors.join(" / "));
  await context.close();
  return flow;
}

/// 判断のキーの残り（#876）：戻せない判断が送り先に混ざるとき、答えを送っている間、変えた選択があるとき、
/// 畳んだ「あとで見る」の1件を開いているとき、右上の道具に焦点があるとき。
async function decisionKeysRest({ fresh }, base, gaps) {
  const context = await fresh();
  // 似た判断待ちの片方を戻せない判断にし、もう片方は会話のあるもの（KEYED.plain と同じ）にする。
  await context.route("**/v2/state**", async (route) => {
    const response = await route.fetch();
    if (!response.ok()) return route.fulfill({ response });
    const body = await response.json();
    const session = body.attention.find((item) => item.id === KEYED.plain)?.session;
    const change = {
      [PAIR.from]: { session, display: { ...body.attention.find((item) => item.id === PAIR.from)?.display, can_edit: true } },
      [PAIR.to]: { risk: "irreversible" },
      [DECISION.id]: { multi_select: true },
    };
    body.attention = body.attention.map((item) => ({ ...item, ...change[item.id] }));
    return route.fulfill({ response, json: body });
  });
  // 答えは見本のサーバーへ渡さず、送っている間のままにする（後の流れが同じ判断待ちを使う）。
  const sent = [];
  await context.route("**/v2/attention/*/answer", (route) => void sent.push(route.request().url()));
  const { page, cdp, errors } = await open(context, base, "#/attention", '[data-ui="attention-item"]');
  const flow = new Flow("判断のキーの残り", page, cdp, gaps);
  const say = (label, ok, note = "") => {
    if (!flow.step(label, ok, note)) flow.gap("not-applied", label, note);
    return ok;
  };
  const opened = () => page.evaluate(() => document.querySelector('.attention-items [data-ui="attention-item"][aria-pressed="true"]')?.getAttribute("data-ui-key") ?? "");
  const hash = () => page.evaluate(() => location.hash);
  const held = () => page.$(".attention-detail .answer-hold");
  const order = await page.$$eval('[data-ui="attention-item"]', (rows) => rows.map((row) => row.getAttribute("data-ui-key")));

  // 右上の道具に焦点が残っていても、左の欄と同じく矢印で移れて、答えはしない。
  await page.click(rowOf(order[0]));
  await flow.tabTo("右上の道具", (i) => i.ownUi === "top-refresh", { back: true });
  await flow.press("ArrowDown");
  let now = await flow.now();
  say("右上の道具に焦点があっても、↓ で次を開く", (await opened()) === order[1] && now?.key === order[1], short(now));
  await page.click(rowOf(PAIR.from));
  if (await flow.tabTo("右上の道具（A）", (i) => i.ownUi === "top-refresh", { back: true })) {
    await flow.press("a");
    say("右上の道具に焦点があるときは、A で答えない", !(await held()));
  }

  // 送り先に戻せない判断が混ざるときは、A が効かない。切り替えを外すと効く。
  await page.click(rowOf(PAIR.from));
  const forward = '[data-ui="merge-forward"] input';
  await page.check(forward);
  await page.focus(rowOf(PAIR.from));
  await flow.press("a");
  say("戻せない判断にも同じ答えを送るときは、A が効かない", !(await held()));
  await page.uncheck(forward);
  await page.focus(rowOf(PAIR.from));
  await flow.press("a");
  if (say("同じ答えを送らなければ、A が効く", !!(await held()))) {
    await flow.press("Enter");
    say("取り消せる", !(await held()));
  }
  // 切り替えを入れたまま「あとで見る」に回すと、切り替えは見えなくなり、送り先の覚えも消える。A はその1件にだけ効く。
  await page.check(forward);
  await page.click('.attention-detail [data-ui="snooze-open"]');
  await page.click('.attention-detail [data-ui="snooze-choice"]');
  await page.waitForSelector(forward, { state: "detached" });
  await page.click('[data-ui="attention-snoozed"] > summary');
  await page.click(`[data-ui="attention-snoozed-item"][data-ui-key="${PAIR.from}"]`);
  await page.evaluate(() => document.activeElement?.blur());
  await flow.press("a");
  if (say("切り替えを入れたまま「あとで見る」に回しても、戻せない判断へは送らないので、A が効く", !!(await held()))) {
    await flow.press("Enter");
    say("「あとで見る」の1件でも取り消せる", !(await held()));
  }
  await page.click(`[data-ui="attention-snoozed-item"][data-ui-key="${PAIR.from}"] ~ [data-ui="snooze-wake"]`);
  await page.waitForSelector(rowOf(PAIR.from));

  // 変えた選択があるときは、矢印で移らない。
  await page.click(rowOf(DECISION.id));
  const check = page.locator('.attention-detail .option[role="checkbox"]').last();
  await check.click();
  await flow.press("ArrowDown");
  await flow.press("ArrowUp");
  await flow.press("ArrowUp");
  say("変えた選択があるときは、矢印で移らない", (await opened()) === DECISION.id && (await check.getAttribute("aria-checked")) === "true");
  await check.click();
  await flow.press(order.indexOf(DECISION.id) === 0 ? "ArrowDown" : "ArrowUp");
  say("選択を元に戻すと、矢印で移れる", (await opened()) !== DECISION.id, await opened());

  // 「修正して承認する」の「直す案」だけを選び直したときも、移らない（#1018）。
  await page.click(rowOf(PAIR.from));
  await page.click('.attention-detail [data-ui="answer-edit"] > summary');
  const repick = page.locator('.attention-detail [data-ui="answer-edit"] select');
  const [firstPick, otherPick] = [await repick.inputValue(), PAIR.option];
  await repick.selectOption({ label: otherPick });
  await page.focus(rowOf(PAIR.from));
  await flow.press("ArrowDown");
  await flow.press("ArrowUp");
  await flow.press("ArrowUp");
  say("選び直した「直す案」があるときは、矢印で移らない", (await opened()) === PAIR.from && (await repick.inputValue()) !== firstPick, await opened());
  await repick.selectOption(firstPick);
  await page.focus(rowOf(PAIR.from));
  await flow.press(order.indexOf(PAIR.from) === 0 ? "ArrowDown" : "ArrowUp");
  say("「直す案」を元に戻すと、矢印で移れる", (await opened()) !== PAIR.from, await opened());

  // 畳んだ「あとで見る」の1件を開いているとき、Esc で見えている行へ戻る。
  await page.click(rowOf(KEYED.permission));
  await page.click('.attention-detail [data-ui="snooze-open"]');
  await page.click('.attention-detail [data-ui="snooze-choice"]');
  await page.waitForSelector('[data-ui="attention-snoozed"]');
  await page.click('[data-ui="attention-snoozed"] > summary');
  await page.click(`[data-ui="attention-snoozed-item"][data-ui-key="${KEYED.permission}"]`);
  await page.click('[data-ui="attention-snoozed"] > summary');
  await flow.tabTo("開いた1件の中身", (i) => i.ownUi === "snooze-wake");
  now = await flow.press("Escape");
  const visible = await page.evaluate(() => document.activeElement?.closest("details:not([open])") === null);
  say("畳んだ「あとで見る」の1件からも、Esc で見えている行へ戻る", now?.ownUi === "attention-item" && visible, short(now));

  // 答えを送っている間は、Enter で会話を開かない。送る前なら開く（空回りしていないか）。
  await page.click(rowOf(PAIR.from));
  await flow.press("Enter");
  if (say("答える前は、Enter で会話を開く", (await hash()).startsWith("#/sessions/"), await hash())) {
    await page.goBack();
    await page.waitForSelector(rowOf(PAIR.from));
    await page.click(rowOf(PAIR.from));
    await flow.press("a");
    const sending = await until(10_000, async () => sent.length > 0 && !(await held()));
    say("取り消せる数秒が過ぎると、答えを送り始める", sending, sent.join(", "));
    now = await flow.press("Enter");
    say("答えを送っている間は、Enter で会話を開かない", (await hash()).startsWith("#/attention"), `${await hash()} ${short(now)}`);
  }
  if (errors.length) flow.step("ページのエラーがない", false, errors.join(" / "));
  // 止めてある答えは、止めるのをやめると見本のサーバーへ届いてしまうので、止めたまま閉じる。
  await context.unroute("**/v2/state**");
  await context.close();
  return flow;
}

/// 取り直しの合図（gap）を、つながっている流れに入れられるようにする。
async function hookStream(context) {
  await context.addInitScript(() => {
    const Real = window.EventSource;
    window.EventSource = class extends Real {
      constructor(...args) {
        super(...args);
        window.deckStream = this;
      }
    };
  });
}

/// 画面に、全体を取り直させる。
async function askRefetch(page) {
  await page.evaluate(() => {
    const event = { kind: "gap", data: { since: 0, reason: "検査" } };
    window.deckStream.dispatchEvent(new MessageEvent("message", { data: JSON.stringify({ rev: 1_000_000, at: new Date().toISOString(), event }) }));
  });
}

/// 動きのマップと進捗（#1462）：開いている間に取り直しても、マップの焦点が同じ項目に残るか。進捗で、題を隠した
/// 報告の上に別の行が入ったら、題が出るか。看板の「main に入れる」の帯で、画面の外で頼んだ材料集めの失敗が、
/// 開いたときと開いている間に出るか。
async function refetched({ fresh }, base, gaps) {
  const context = await fresh();
  await hookStream(context);
  const at = (minute) => `2026-12-01T09:${String(minute).padStart(2, "0")}:00Z`;
  const work = (issue) => ({ project: BOARD_PROJECT, repo: { owner: "example", name: BOARD_PROJECT }, issue });
  /// 出来事が1件の項目。版は時刻と同じ順にする。
  const item = (issue, minute) => ({
    kind: "issue",
    label: `#${issue}`,
    work: work(issue),
    entries: [{ rev: minute, at: at(minute), kind: "column_changed", summary: `#${issue} を動かした`, work: work(issue) }],
  });
  let items = [item(2, 2), item(1, 1)];
  await context.route("**/v2/projects/*/activity**", (route) =>
    route.fulfill({
      json: { generated_at: at(30), project: BOARD_PROJECT, name: BOARD_PROJECT, branches: [{ kind: "project", label: "企画", items }], has_more: false },
    }),
  );
  const post = (id, thread, minute) => ({ at: at(minute), content: { kind: "post", data: { id, thread, pos: minute, body: `${id} の中身`, posted_at: at(minute) } } });
  // 文字だけの報告は、題を頭に付けた1行で届く。
  const line = (text, thread, minute) => ({ at: at(minute), content: { kind: "line", data: { kind: "post", text: `「${thread}」${text}`, thread } } });
  const threads = ["thread-b", "thread-c"].map((id) => ({
    id, project: BOARD_PROJECT, title: id, post_count: 2, created_at: at(0), last_post_at: at(9), latest_post_id: "p", anchor: { channel: { kind: "project", data: BOARD_PROJECT } },
  }));
  let posts = [post("report-2", "thread-a", 9), post("report-1", "thread-a", 7), line("続き", "thread-c", 5), line("はじめ", "thread-c", 3)];
  await context.route("**/v2/projects/*/history**", (route) =>
    route.fulfill({ json: { generated_at: at(30), project: BOARD_PROJECT, items: posts, threads, has_more: false } }),
  );
  const row = '[data-ui="activity-item"]';
  const { page, cdp, errors } = await open(context, base, `#/projects/${BOARD_PROJECT}/activity`, row);
  const flow = new Flow("取り直したあとの焦点と題", page, cdp, gaps);
  const say = (label, ok, note = "") => {
    if (!flow.step(label, ok, note)) flow.gap("not-applied", label, note);
  };
  const focused = () => page.evaluate(() => ({ text: document.activeElement?.innerText.trim() ?? "", top: document.activeElement?.style.top ?? "" }));
  const refetch = async (count, text) => {
    await askRefetch(page);
    return until(8_000, async () => (await page.$$(row)).length === count && (await page.innerText(`${row} >> nth=0`)).includes(text));
  };
  await page.focus(`${row}:has-text("#1")`);
  const before = await focused();
  items = [item(3, 3), ...items];
  const added = await refetch(3, "#3");
  await page.waitForTimeout(300);
  let now = await focused();
  say("上に項目が増えても、焦点が同じ項目に残る", added && now.text === before.text && now.top !== before.top, `${JSON.stringify(before)} → ${JSON.stringify(now)}`);
  items = [item(1, 4), item(3, 3), item(2, 2)];
  const moved = await refetch(3, "#1");
  await page.waitForTimeout(300);
  now = await focused();
  say("その項目が新しくなって先頭へ動いても、焦点が残る", moved && now.text === before.text, JSON.stringify(now));

  await page.evaluate((project) => (location.hash = `#/projects/${project}/history`), BOARD_PROJECT);
  const titled = (id) => page.$(`[data-ui="history-post"][data-ui-key="${id}"] .meta a`);
  await page.waitForSelector('[data-ui="history-post"]');
  say("同じスレッドの報告が続くと、下の行の題を隠す", (await titled("report-2")) !== null && (await titled("report-1")) === null);
  const texts = () => page.$$eval(".history-text", (all) => all.map((el) => el.innerText));
  say("文字だけの報告でも、下の行の題を外す", (await texts()).join("／") === "「thread-c」続き／はじめ", (await texts()).join("／"));
  posts = [posts[0], post("other-1", "thread-b", 8), posts[1], posts[2], post("other-2", "thread-b", 4), posts[3]];
  await askRefetch(page);
  const came = await until(8_000, async () => (await page.$$('[data-ui="history-post"]')).length === 4);
  say("間に別の行が入ると、隠した題が出る", came && (await titled("report-1")) !== null);
  say("文字だけの報告でも、外した題が戻る", (await texts()).join("／") === "「thread-c」続き／「thread-c」はじめ", (await texts()).join("／"));

  let run;
  await context.route("**/v2/release-candidates?**", (route) =>
    route.fulfill({ json: { project: BOARD_PROJECT, repos: [{ repo: { owner: "example", name: BOARD_PROJECT }, head: "develop", run }] } }),
  );
  const fails = (error) => (run = { started_at: at(1), finished_at: at(2), error });
  await page.evaluate((project) => (location.hash = `#/projects/${project}`), BOARD_PROJECT);
  const band = '[data-ui="releases"]';
  await page.waitForSelector(band);
  const shows = (text, ms) => until(ms, async () => (await page.innerText(band)).includes(text));
  fails("1回目の理由");
  await page.click(`${band} .queue-band-head`);
  say("帯を開くと、集められなかった理由が出る", await shows("1回目の理由", 8_000));
  fails("2回目の理由");
  say("帯を開いたままでも、新しい理由に替わる", await shows("2回目の理由", 30_000));
  // 20秒の待ちの途中で集め始めても、集めている間の短い間隔で取り直す。
  await context.route("**/v2/release-candidates", async (route) => {
    run = { started_at: at(3) };
    await route.fulfill({ json: { project: BOARD_PROJECT, repos: [{ repo: { owner: "example", name: BOARD_PROJECT }, head: "develop", run }] } });
  });
  await page.click(`${band} button:has-text("材料を作る")`);
  const started = await shows("集めています", 8_000);
  // 集め始めた直後の取り直しが済むのを待つ。
  await page.waitForTimeout(1_000);
  fails("3回目の理由");
  say("開いたまま集め始めると、終わったことがすぐ出る", started && (await shows("3回目の理由", 8_000)));
  if (errors.length) flow.step("ページのエラーがない", false, errors.join(" / "));
  await context.close();
  return flow;
}

/// 似た判断待ちへの送り先（#1018）：切り替えが見えている所で答えたときだけ、そのとき見えていた似た判断待ちにも送るか。
/// 「あとで見る」に回したり、答えて画面を移り、右の欄で取り消したりしたあとに答え直したときは、その1件にだけ送るか。
/// 答えてから届くまでの間に来たものには送らないか。
async function forwardTargets({ fresh }, base, gaps) {
  const forward = '[data-ui="merge-forward"] input';
  const late = "forward-late";
  const flows = [];
  /// 1つの道筋。答えは見本のサーバーへ渡さず、届いたことにする（後の流れが同じ判断待ちを使う）。
  const run = async (name, want, steps, first = (items) => items) => {
    const context = await fresh({ width: 1600, height: 900 });
    await hookStream(context);
    let view = first;
    let items = [];
    await context.route("**/v2/state**", async (route) => {
      const response = await route.fetch();
      if (!response.ok()) return route.fulfill({ response });
      const body = await response.json();
      items = body.attention = view(body.attention);
      return route.fulfill({ response, json: body });
    });
    const sent = [];
    let gate = Promise.resolve();
    // 次の答えを、サービスの中の失敗（500）にする。
    let failNext = false;
    let failed = false;
    // サービスにつながらないことにする。
    let offline = false;
    let cut = false;
    await context.route("**/v2/attention/*/answer", async (route) => {
      const id = decodeURIComponent(new URL(route.request().url()).pathname.split("/").at(-2));
      const item = items.find((a) => a.id === id);
      const opened = gate;
      if (offline) {
        cut = true;
        return route.abort();
      }
      if (failNext) {
        [failNext, failed] = [false, true];
        await opened;
        return route.fulfill({ status: 500, json: { kind: "internal", message: "検査で断った" } });
      }
      sent.push(id);
      await opened;
      await route.fulfill({ json: { ...item, status: "answered", answer: route.request().postDataJSON().answer, resolved_at: item.created_at } });
    });
    // 提示版（正式パック）。送った案を、見本の選択肢の番号に直して返す。
    await context.route("**/v2/attention/*/presentation", (route) => {
      const item = items.find((a) => a.id === PAIR.from);
      const options = item.options.map((label, index) => ({ key: `opt-${index}`, label }));
      return route.fulfill({
        json: {
          presentation_id: "presentation-1",
          judgment_id: item.id,
          project_id: BOARD_PROJECT,
          scope: "ordinary_answer_attention",
          presented_at: item.created_at,
          snapshot: { model_version: 1, ask: item.ask, options, multi_select: false },
          redaction: { ruleset_id: "sample", ruleset_version: 1 },
        },
      });
    });
    await context.route("**/v2/attention/*/explained-answer", (route) => {
      const item = items.find((a) => a.id === PAIR.from);
      sent.push(item.id);
      return route.fulfill({ json: { ...item, status: "answered", answer: { kind: "choice", data: { indexes: [item.options.indexOf(PAIR.option)] } }, resolved_at: item.created_at } });
    });
    await context.route("**/v2/attention/groups", (route) => (route.request().method() === "POST" ? route.fulfill({ json: {} }) : route.continue()));
    const { page, cdp, errors } = await open(context, base, "#/attention", rowOf(PAIR.from));
    const flow = new Flow(`似た判断待ちへの送り先（${name}）`, page, cdp, gaps);
    flows.push(flow);
    const say = (label, ok, note = "") => {
      if (!flow.step(label, ok, note)) flow.gap("not-applied", label, note);
      return ok;
    };
    /// 欄の肢を押す。送る待ちに入ったか。
    const answer = async (panel) => {
      await page.locator(`${panel} .answer .choice`, { hasText: PAIR.option }).click();
      return !!(await page.waitForSelector(`${panel} .answer-hold`, { timeout: 5_000 }).catch(() => null));
    };
    /// 開いている判断待ちを変えて、画面に取り直させる。
    const change = async (next) => {
      view = next;
      await askRefetch(page);
    };
    /// 似た判断待ちを1つ増やす。画面に出るまで、答えは届かないままにする。
    const addLate = async (next = (all) => all) => {
      await change((all) => next([...first(all), { ...first(all).find((item) => item.id === PAIR.to), id: late }]));
      return !!(await page.waitForSelector(rowOf(late), { timeout: 10_000 }).catch(() => null));
    };
    const holdAnswers = () => {
      let release;
      gate = new Promise((resolve) => (release = resolve));
      return release;
    };
    const fail = () => (failNext = true);
    const setOffline = (next) => (offline = next);
    /// 会話の画面へ移る。右の欄に、同じ判断待ちが出る。
    const leave = async () => {
      await page.evaluate((session) => (location.hash = `#/sessions/${session}`), SESSION);
      await page.waitForSelector(`[data-ui="side-rail-ask"][data-ui-key="${PAIR.from}"]`);
    };
    const openInRail = () => page.click(`[data-ui="side-rail-ask"][data-ui-key="${PAIR.from}"]`);
    await page.click(rowOf(PAIR.from));
    await page.check(forward);
    if (say("切り替えを入れて答えるまで進む", await steps({ page, say, answer, change, addLate, holdAnswers, fail, setOffline, leave, openInRail }))) {
      await until(8_000, async () => sent.length > 0);
      // 似た判断待ちへは、1件目が届いたあとに送る。
      await page.waitForTimeout(1_500);
      say(want.length > 1 ? "見えていた似た判断待ちにも送る" : "答えた1件にだけ送る", [...sent].sort().join() === want.join(), `送った先: ${sent.join(", ") || "なし"}`);
    }
    // わざと断った答えと、つながらないことにした答えは、ブラウザもエラーに数える。
    const real = errors.filter((error) => !(failed && error.includes("status of 500")) && !(cut && error.includes("net::ERR_FAILED")));
    if (real.length) flow.step("ページのエラーがない", false, real.join(" / "));
    await context.close();
  };

  await run("切り替えが見えている", [PAIR.from, PAIR.to], ({ answer }) => answer(".attention-detail"));
  await run("「あとで見る」に回した", [PAIR.from], async ({ page, answer }) => {
    await page.click('.attention-detail [data-ui="snooze-open"]');
    await page.click('.attention-detail [data-ui="snooze-choice"]');
    await page.waitForSelector(forward, { state: "detached" });
    await page.click('[data-ui="attention-snoozed"] > summary');
    await page.click(`[data-ui="attention-snoozed-item"][data-ui-key="${PAIR.from}"]`);
    return answer(".attention-detail");
  });
  await run("答えて、届く前に画面を離れた", [PAIR.from, PAIR.to], async ({ answer, leave }) => {
    if (!(await answer(".attention-detail"))) return false;
    await leave();
    return true;
  });
  await run("右の欄で取り消した", [PAIR.from], async ({ page, say, answer, leave, openInRail }) => {
    if (!(await answer(".attention-detail"))) return false;
    await leave();
    await openInRail();
    await page.locator(".side-rail .answer-hold button", { hasText: "取り消す" }).click();
    say("右の欄で取り消せる", (await page.$(".side-rail .answer-hold")) === null);
    return answer(".side-rail");
  });
  await run("送れなかったあとに入れて、右の欄で送り直した", [PAIR.from], async ({ page, answer, fail, leave, openInRail }) => {
    await page.uncheck(forward);
    fail();
    if (!(await answer(".attention-detail"))) return false;
    await page.waitForSelector(".attention-detail .answer-failed", { timeout: 10_000 });
    await page.check(forward);
    await leave();
    await openInRail();
    await page.locator(".side-rail .answer-failed button", { hasText: "もう一度送る" }).click();
    return true;
  });
  await run("似たものが消えたあとに答え、届く前に別の似たものが来た", [PAIR.from], async ({ page, say, answer, change, addLate, holdAnswers }) => {
    const without = (all) => all.filter((item) => item.id !== PAIR.to);
    await change(without);
    await page.waitForSelector(forward, { state: "detached" });
    const release = holdAnswers();
    if (!(await answer(".attention-detail"))) return false;
    const came = await addLate(without);
    await page.waitForSelector(forward);
    say("あとから来たものの切り替えは、切から始まる", !(await page.isChecked(forward)));
    release();
    return came;
  });
  // 戻せない判断の2度押し・複数選択・提示版でも、切り替えを入れれば送る。
  const both = (change) => (all) => all.map((item) => ([PAIR.from, PAIR.to].includes(item.id) ? { ...item, ...change(item) } : item));
  await run(
    "戻せない判断を2度押しで答えた",
    [PAIR.from, PAIR.to],
    async ({ page, say }) => {
      await page.locator(".attention-detail .answer .choice", { hasText: PAIR.option }).click();
      const confirm = page.locator('.attention-detail [data-ui="answer-second-press"] button.primary');
      await confirm.waitFor();
      say("1度押しただけでは送る待ちに入らない", (await page.$(".attention-detail .answer-hold")) === null);
      await confirm.click();
      return !!(await page.waitForSelector(".attention-detail .answer-hold", { timeout: 5_000 }).catch(() => null));
    },
    both(() => ({ risk: "irreversible", reversal: { reversibility: "irreversible", how: "送り直しの知らせを出す" } })),
  );
  await run(
    "複数選択で答えた",
    [PAIR.from, PAIR.to],
    async ({ page }) => {
      for (const option of await page.locator('.attention-detail .answer .option[role="checkbox"]').all()) {
        const want = (await option.innerText()).includes(PAIR.option);
        if ((await option.getAttribute("aria-checked")) !== String(want)) await option.click();
      }
      await page.locator(".attention-detail .answer").getByRole("button", { name: "回答する", exact: true }).click();
      return true;
    },
    both(() => ({ multi_select: true })),
  );
  await run(
    "提示版で答えた",
    [PAIR.from, PAIR.to],
    async ({ page }) => {
      await page.locator(".attention-detail .answer-explained .choice", { hasText: PAIR.option }).click();
      await page.locator(".attention-detail .answer-explained").getByRole("button", { name: "この案で回答する" }).click();
      return true;
    },
    (all) => all.map((item) => (item.id === PAIR.from ? { ...item, display: { ...item.display, explained: true } } : item)),
  );
  // コマンドパレットは後ろの切り替えを覆うので、その1件にだけ送る。届くまで、切り替えは切に見せる（#1443）。
  await run("コマンドパレットで答えた", [PAIR.from], async ({ page, say, holdAnswers }) => {
    const release = holdAnswers();
    await page.keyboard.press("Control+k");
    await page.waitForSelector(".palette input");
    await page.keyboard.type("注文の確認メール");
    await page.waitForTimeout(500);
    await page.keyboard.press("ArrowRight");
    await page.waitForTimeout(300);
    await page.keyboard.press("2");
    await page.waitForTimeout(300);
    await page.keyboard.press("Control+k");
    await page.waitForSelector(".palette", { state: "detached" });
    const held = !!(await page.$(".attention-detail .answer-hold"));
    const label = await page.innerText('[data-ui="merge-forward"]');
    say("届くまで、切り替えは切に見え、0件とは出ない", !(await page.isChecked(forward)) && label.includes("似た 1 件"), label);
    release();
    return held;
  });
  await run("つながらない間に開き直し、入れ直した", [PAIR.from, PAIR.to], async ({ page, say, answer, setOffline }) => {
    setOffline(true);
    if (!(await answer(".attention-detail"))) return false;
    await page.waitForSelector('.attention-detail [data-ui="answer-queued"]', { timeout: 10_000 });
    await page.reload({ waitUntil: "load" });
    await page.click(rowOf(PAIR.from));
    await page.waitForSelector('.attention-detail [data-ui="answer-queued"]', { timeout: 10_000 });
    say("開き直すと、切り替えは切から始まる", !(await page.isChecked(forward)));
    await page.check(forward);
    setOffline(false);
    await page.evaluate(() => window.dispatchEvent(new Event("online")));
    return true;
  });
  // 権限の確認は、取り消せる間がなく、すぐ送る。まとめて答えられるのは、中身も問いの文も同じものだけ（#1894）。
  const permissions = both((item) => ({ ...asPermission(item), ask: "Bash の実行を許可しますか", risk: undefined }));
  await run(
    "権限の確認を送っている間に、別の似たものが来た",
    [PAIR.from, PAIR.to],
    async ({ page, addLate, holdAnswers }) => {
      const release = holdAnswers();
      await page.click('.attention-detail [data-ui="answer-deny"]');
      const came = await addLate();
      release();
      return came;
    },
    permissions,
  );
  // 送れなければ、札は新しく来たものも数え直し、答え直すとその数だけ送る。
  await run(
    "権限の確認を送れず、その間に来た分も数え直して答え直した",
    [late, PAIR.from, PAIR.to],
    async ({ page, say, addLate, holdAnswers, fail }) => {
      const label = (count) => page.waitForSelector(`[data-ui="merge-forward"]:has-text("似た ${count} 件")`, { timeout: 10_000 }).then(() => true, () => false);
      const release = holdAnswers();
      fail();
      await page.click('.attention-detail [data-ui="answer-deny"]');
      const came = await addLate();
      say("送っている間は、答えたときの1件のまま", await label(1));
      release();
      say("送れなかったら、2件に数え直す", await label(2));
      await page.click('.attention-detail [data-ui="answer-deny"]');
      return came;
    },
    permissions,
  );
  return flows;
}

/// 右の欄での権限の確認（#876）：A が効かず、R で理由の欄へ移り、そこから Tab で「拒否」へ移る。
async function sidePermission({ fresh }, base, gaps) {
  const context = await fresh({ width: 1600, height: 900 });
  await patchAttention(context, KEYED.permission, asPermission);
  const row = `[data-ui="side-rail-ask"][data-ui-key="${KEYED.permission}"]`;
  const { page, cdp, errors, writes } = await open(context, base, `#/sessions/${SESSION}`, row);
  const flow = new Flow("右の欄の権限の確認", page, cdp, gaps);
  const say = (label, ok, note = "") => {
    if (!flow.step(label, ok, note)) flow.gap("not-applied", label, note);
  };
  await page.click(row);
  await page.waitForSelector('.side-rail [data-ui="answer-deny"]');
  await flow.press("a");
  // 効いてしまえば、取り消せる数秒のあとで答えが届く。
  await new Promise((r) => setTimeout(r, 5_000));
  const answers = () => writes.filter((w) => w.includes("/answer")).length;
  say("右の欄の権限の確認では A が効かない", (await page.$(".side-rail .answer-hold")) === null && answers() === 0, writes.join(", "));
  let now = await flow.press("r");
  const value = await page.evaluate(() => document.activeElement?.value ?? "");
  say("右の欄でも、R で拒否の理由の欄へ移り、文字は入らない", now?.name === "拒否する理由" && value === "", short(now));
  await page.keyboard.type("x");
  now = await flow.press("Tab");
  say("右の欄でも、理由の欄から Tab で「拒否」へ移る（「許可」ではない）", now?.name === "拒否", short(now));
  say("右の欄で、キーを試す間に答えを送っていない", answers() === 0, writes.join(", "));
  if (errors.length) flow.step("ページのエラーがない", false, errors.join(" / "));
  await context.close();
  return flow;
}

/// 画面に届く応答に、Deck が持つセッションを3つ足す：終わって未読、作業中、待機。既読の位置は、昔から数え始めた
/// ことにして、足した発言を未読にする。KEYED.permission は権限の確認に見せかける（「拒否する理由」の欄を出す）。
async function addQueue(context) {
  await context.addInitScript(() => localStorage.setItem("deck-web.read-marks", JSON.stringify({ v: 1, floor: 1, items: {} })));
  await context.route("**/v2/state**", async (route) => {
    const response = await route.fetch();
    if (!response.ok()) return route.fulfill({ response });
    const body = await response.json();
    const own = (id, state, freshness) => ({
      ...body.sessions[0],
      id,
      state,
      freshness,
      name: id,
      ownership: { kind: "owned", data: { pid: 1 } },
    });
    // 終わったプロセスの観測は、5分で古くなる。
    body.sessions = [...body.sessions, own(QUEUE.unread, "done", "stale"), own(QUEUE.working, "working", "fresh"), own(QUEUE.idle, "idle", "fresh")];
    body.attention = body.attention.map((item) => (item.id === KEYED.permission ? asPermission(item) : item));
    body.said = [...(body.said ?? []), { session: QUEUE.unread, seq: 1, at: body.generated_at }];
    return route.fulfill({ response, json: body });
  });
  await context.route("**/v2/agents**", async (route) => {
    const response = await route.fetch();
    if (!response.ok()) return route.fulfill({ response });
    const body = await response.json();
    const row = (id, state) => ({ session: id, title: id, state, role: "work" });
    // サービスの区分の並び（deck-service の agents.rs）。待機は作業中と同じ区分で届く。
    body.sections = [
      ...body.sections,
      { kind: "active", rows: [row(QUEUE.idle, "idle"), row(QUEUE.working, "working")] },
      { kind: "others", rows: [row(QUEUE.unread, "unknown")] },
    ];
    return route.fulfill({ response, json: body });
  });
}

/// 片付ける順（#482）：判断待ちの続きに、終わって未読・動いている・待機が並ぶか。その行で押したキーが、選んである
/// 判断待ちに効かないか。入口の数の印から、1件を直接開けるか。
async function waitingQueue({ fresh }, base, gaps) {
  const restRow = '[data-ui="attention-rest"] [data-ui="agent-row"]';
  const jump = (key) => `[data-ui="nav-jump"][data-ui-key="${key}"]`;
  const context = await fresh();
  await addQueue(context);
  const { page, cdp, errors, writes } = await open(context, base, "#/attention", restRow);
  const flow = new Flow("片付ける順", page, cdp, gaps);
  const say = (label, ok, note = "") => {
    if (!flow.step(label, ok, note)) flow.gap("not-applied", label, note);
    return ok;
  };
  const opened = (on = page) => on.evaluate(() => document.querySelector('.attention-items [data-ui="attention-item"][aria-pressed="true"]')?.getAttribute("data-ui-key") ?? "");
  const hash = (on = page) => on.evaluate(() => location.hash);
  const held = () => page.$(".attention-detail .answer-hold");
  /// 続きの組の名前と、中の行。上にあるものから。
  const groups = (on) =>
    on.$$eval('[data-ui="attention-rest"] [data-ui="agent-group"]', (list) =>
      list
        .map((el) => ({ top: el.getBoundingClientRect().top, text: `${el.getAttribute("data-ui-key")} ${[...el.querySelectorAll('[data-ui="agent-row"]')].map((row) => row.getAttribute("data-ui-key")).join(",")}` }))
        .sort((a, b) => a.top - b.top)
        .map((el) => el.text)
        .join(" / "),
    );
  const wanted = `終わって未読 ${QUEUE.unread} / 動いている ${QUEUE.working} / 待機 ${QUEUE.idle}`;
  const shown = await groups(page);
  say("続きに、終わって未読・動いている・待機がこの順で並ぶ", shown === wanted, shown);

  // 続きの行で押したキーは、選んである判断待ちに効かない。
  await page.click(rowOf(KEYED.recommended));
  const onRow = await flow.tabTo("動いている行", (i) => i.ownUi === "agent-row" && i.key === QUEUE.working);
  if (onRow) {
    let now = await flow.press("a");
    say("続きの行で A を押しても、選んである判断待ちに答えない", !(await held()), short(now));
    now = await flow.press("ArrowDown");
    say("続きの行で ↓ を押しても、選んである判断待ちが替わらない", (await opened()) === KEYED.recommended && now?.key === QUEUE.working, short(now));
    // 行が別の組へ移ると、焦点は文書の頭へ落ちる。それと同じ様子にする。
    await page.evaluate(() => document.activeElement?.blur());
    // A が効いてしまうと、次の Enter が「取り消す」を押して跡が消えるので、1つずつ見る。
    await flow.press("a");
    say("続きの行から焦点が落ちたあとも、A が効かない", !(await held()));
    await flow.press("Enter");
    say("続きの行から焦点が落ちたあとも、Enter が効かない", (await hash()) === "#/attention", await hash());
  }
  // R は「拒否する理由」の欄がある1件（権限の確認）を選んだときに見る。
  await page.click(rowOf(KEYED.permission));
  await page.waitForSelector('.attention-detail textarea[aria-label="拒否する理由"]');
  const denyRow = await flow.tabTo("動いている行（権限の確認を選んだとき）", (i) => i.ownUi === "agent-row" && i.key === QUEUE.working);
  if (denyRow) {
    const now = await flow.press("r");
    say("続きの行で R を押しても、拒否の理由の欄へ移らない", now?.key === QUEUE.working, short(now));
  }
  // 効かないのは続きの行のときだけ（上の確かめが空回りしていないか）。
  await page.click(rowOf(KEYED.recommended));
  await flow.press("a");
  if (say("判断待ちの行へ戻ると A が効く", !!(await held()))) {
    await flow.press("Enter");
    say("取り消せる", !(await held()));
  }

  // 判断待ちの数の印：いちばん上の1件を開く。
  const order = await page.$$eval('[data-ui="attention-item"]', (rows) => rows.map((row) => row.getAttribute("data-ui-key")));
  await page.click('.deck-nav a[href="#/ideas"]');
  await page.waitForSelector('[data-ui="attention-rest"]', { state: "detached" });
  const top = `#/attention/${encodeURIComponent(order[0])}`;
  const badge = await flow.tabTo("判断待ちの数の印", (i) => i.ownUi === "nav-jump" && i.key === "attention");
  if (badge) {
    say("判断待ちの数の印は、件数と行き先を名前に持つ", badge.name === `判断待ち ${order.length} 件。いちばん上の1件を開く`, short(badge));
    await flow.press("Enter");
    await page.waitForSelector('[data-ui="attention-item"][aria-pressed="true"]');
    say("印を Enter で押すと、いちばん上の1件が開く", (await opened()) === order[0] && (await hash()) === top, `${await opened()} ${await hash()}`);
    // 行き先が今と同じでも、別の1件か「回答済み」を見ていれば戻す。
    await page.click(rowOf(order[1]));
    await page.click(jump("attention"));
    say("別の1件を見ているときに印を押すと、いちばん上へ戻る", await until(3_000, async () => (await opened()) === order[0]), await opened());
    await page.click('.attention-list .tab:not([data-ui="attention-open-tab"])');
    await page.waitForSelector('[data-ui="attention-item"]', { state: "detached" });
    await page.click(jump("attention"));
    const back = await until(3_000, async () => (await opened()) === order[0]);
    say("「回答済み」を見ているときに印を押すと、いちばん上へ戻る", back, await opened());
  }

  // 終わって未読の数の印：その会話を開く。
  const colors = await page.$$eval(".deck-nav .nav-jump .nav-count", (list) => list.map((el) => getComputedStyle(el).color));
  say("終わって未読の印は、判断待ちの印と色が違う", colors.length === 2 && colors[0] !== colors[1], colors.join(" / "));
  say("答えを送っていない", !writes.some((w) => w.includes("/answer")), writes.join(", "));
  if (errors.length) flow.step("ページのエラーがない", false, errors.join(" / "));
  // ここから先は、見本のサーバーにないセッションを開く。行き先だけを見て、中身とエラーは見ない。
  const working = await flow.tabTo("動いている行（会話を開く）", (i) => i.ownUi === "agent-row" && i.key === QUEUE.working);
  if (working) {
    await flow.press("Enter");
    say("続きの行で Enter を押すと、その行の会話が開く", (await hash()) === `#/sessions/${QUEUE.working}`, await hash());
  }
  const unread = await flow.tabTo("終わって未読の数の印", (i) => i.ownUi === "nav-jump" && i.key === "agents");
  if (unread) {
    say("終わって未読の数の印は、件数と行き先を名前に持つ", unread.name === "終わって未読 1 件。いちばん新しい1件を開く", short(unread));
    await flow.press("Enter");
    say("印を Enter で押すと、その会話が開く", (await hash()) === `#/sessions/${QUEUE.unread}`, await hash());
  }
  await context.unrouteAll({ behavior: "ignoreErrors" });
  await context.close();

  // 狭い画面：並びは同じ。下のタブの印を押すと1件が、タブの名前を押すと一覧が開く。
  const phone = await fresh({ width: 390, height: 844 });
  await addQueue(phone);
  const small = await open(phone, base, "#/attention", restRow);
  const narrow = await groups(small.page);
  const below = await small.page.evaluate(() => {
    const top = (selector) => document.querySelector(selector).getBoundingClientRect().top;
    return top(".attention-items") < top('[data-ui="attention-rest"]');
  });
  say("狭い画面でも、判断待ちのあとに同じ順で並ぶ", narrow === wanted && below, narrow);
  const tab = small.page.locator('.tab-bar [data-ui="tab-item"][data-ui-key="attention"]');
  await small.page.click('.tab-bar [data-ui="tab-item"][data-ui-key="ideas"]');
  await small.page.waitForSelector('[data-ui="attention-rest"]', { state: "detached" });
  await small.page.click(`.tab-bar ${jump("attention")}`);
  await small.page.waitForSelector('[data-ui="attention-item"][aria-pressed="true"]');
  // `#/attention` を開いただけでも先頭は選ばれるので、行き先と、中身が一覧より先に出ることも見る。
  const detailFirst = await small.page.evaluate(() => {
    const at = (selector) => document.querySelector(selector).getBoundingClientRect().top;
    return at(".attention-detail") < at(".attention-items");
  });
  say(
    "下のタブの印を押すと、いちばん上の1件が開く",
    (await opened(small.page)) === order[0] && (await hash(small.page)) === top && detailFirst,
    `${await opened(small.page)} ${await hash(small.page)} ${detailFirst ? "中身が先" : "一覧が先"}`,
  );
  await tab.locator(".tab-label").click();
  say("下のタブの名前を押すと、一覧が開く", await until(3_000, async () => (await hash(small.page)) === "#/attention"), await hash(small.page));
  await small.page.click(`.tab-bar ${jump("agents")}`);
  say("下のタブの終わって未読の印を押すと、その会話が開く", await until(3_000, async () => (await hash(small.page)) === `#/sessions/${QUEUE.unread}`), await hash(small.page));
  await phone.unrouteAll({ behavior: "ignoreErrors" });
  await phone.close();
  return flow;
}

/// 判断：判断待ちの一覧から1件を開き、肢を1つ選んで答え、見本のサーバーに届いたかを見る。
async function decision(context, base, api, gaps) {
  const { page, cdp, errors, writes } = await open(context, base, "#/attention", '[data-ui="attention-item"]');
  const flow = new Flow("判断", page, cdp, gaps);
  const row = await flow.tabTo("一覧の1件", (i) => i.ownUi === "attention-item" && i.key === DECISION.id);
  if (row) {
    await flow.press("Enter");
    const picked = await page.getAttribute(`[data-ui="attention-item"][data-ui-key="${DECISION.id}"]`, "aria-pressed");
    if (!flow.step("一覧の1件を開く", picked === "true", `Enter のあと aria-pressed=${picked}`)) {
      flow.gap("not-applied", "一覧の1件を開く", "Enter で選ばれない");
    }
    const option = await flow.tabTo("肢", (i) => i.role === "button" && i.name.includes(DECISION.option));
    if (option) {
      flow.step("肢にたどり着く", true, short(option));
      const after = await flow.press("Enter");
      flow.step("肢を Enter で押す", true, `押した直後の焦点: ${short(after)}`);
      const done = async () => {
        const state = await getJson(api, "/v2/state");
        const item = state.attention.find((a) => a.id === DECISION.id);
        return !item || item.status !== "open";
      };
      // 1つ選択は端末の中で数秒持ってから送る。戻せない判断は、もう一度押すと送る待ちに入るので、
      // 焦点が残っていれば（同じ肢か確かめの押し所）もう一度 Enter を押す。
      let delivered = await until(12_000, done);
      if (!delivered && after) {
        const again = await flow.press("Enter");
        flow.step("もう一度 Enter を押す", true, `焦点: ${short(again)}`);
        delivered = await until(12_000, done);
      }
      if (!flow.step("答えが見本のサーバーに届く", delivered, delivered ? "" : await clues(page, writes))) {
        flow.gap("not-delivered", "答え");
      }
      if (delivered) {
        // 次の判断待ちを自動で開かない（#383）。次が権限の確認だったときの二度押しを防ぐ。
        await until(3_000, async () => (await page.$(`[data-ui="attention-item"][data-ui-key="${DECISION.id}"]`)) === null);
        const opened = await page.$('.attention-items [aria-pressed="true"]');
        if (!flow.step("答えたあと、次の判断待ちを自動で開かない", opened === null)) flow.gap("not-applied", "答えたあと、次の判断待ちを自動で開かない");
      }
      const last = await flow.now();
      if (!last) flow.gap("focus-lost", "答えたあと", `押した直後の焦点: ${short(after)}`);
      flow.step("答えたあとの焦点", !!last, short(last));
    }
  }
  if (errors.length) flow.step("ページのエラーがない", false, errors.join(" / "));
  await page.close();
  return flow;
}

/// 似た判断待ち：組の欄で「この組から外す」を押せるかを見てから、開き直して組の1件を開き、「似た N 件にも
/// 同じ答えを送る」を入れて答え、見本のサーバーに2件とも同じ答えが届いたかを見る。
async function similarDecisions(context, base, api, gaps) {
  const ready = '[data-ui="merge-candidates"]';
  // 組から外す：押すと組がなくなり、押した所も消える。焦点が文書の頭へ落ちないかを見る。
  const first = await open(context, base, "#/attention", ready);
  const flow = new Flow("似た判断待ち", first.page, first.cdp, gaps);
  const leave = await flow.tabTo("「この組から外す」", (i) => i.ownUi === "merge-leave" && i.key === PAIR.to);
  if (leave) {
    flow.step("「この組から外す」にたどり着く", true, short(leave));
    const after = await flow.press("Enter");
    const gone = await until(3_000, async () => (await first.page.$(ready)) === null);
    if (!flow.step("Enter で組から外す", gone, "組が2件なので、外すと組の欄が消える")) {
      flow.gap("not-applied", "「この組から外す」", "Enter で外れない");
    }
    if (!after) flow.gap("focus-lost", "組から外したあと");
    flow.step("外したあとの焦点", !!after, short(after));
  }
  if (first.errors.length) flow.step("ページのエラーがない", false, first.errors.join(" / "));
  await first.page.close();

  // 同じ答えを送る：外したのはその画面のあいだだけなので、開き直すと組は戻る。
  const { page, cdp, errors, writes } = await open(context, base, "#/attention", ready);
  Object.assign(flow, { page, cdp });
  const member = await flow.tabTo("組の1件", (i) => i.ownUi === "merge-member" && i.key === PAIR.from);
  if (member) {
    await flow.press("Enter");
    const picked = await page.getAttribute(`[data-ui="merge-member"][data-ui-key="${PAIR.from}"]`, "aria-pressed");
    if (!flow.step("組の1件を開く", picked === "true", `Enter のあと aria-pressed=${picked}`)) {
      flow.gap("not-applied", "組の1件を開く", "Enter で選ばれない");
    }
    const toggle = await flow.tabTo("「似た N 件にも同じ答えを送る」", (i) => i.role === "checkbox" && i.name.includes("同じ答えを送る"));
    if (toggle) {
      await flow.press("Space");
      const checked = await page.evaluate(() => document.activeElement?.checked === true);
      if (!flow.step("切り替えを Space で入れる", checked, short(toggle))) flow.gap("not-applied", "「似た N 件にも同じ答えを送る」", "Space で入らない");
      // 肢は切り替えより前（判断待ちの中身の欄）にある。組の1件のボタンも問いの文を名前に持つので除く。
      const option = await flow.tabTo(
        "肢",
        (i) => i.role === "button" && !i.ownUi.startsWith("merge-") && i.name.includes(PAIR.option),
        { back: true },
      );
      if (option) {
        flow.step("肢にたどり着く（Shift+Tab）", true, short(option));
        const after = await flow.press("Enter");
        flow.step("肢を Enter で押す", true, `押した直後の焦点: ${short(after)}`);
        const answers = async () => {
          const state = await getJson(api, "/v2/state");
          return [PAIR.from, PAIR.to].map((id) => state.attention.find((a) => a.id === id && a.status === "open"));
        };
        const done = async () => (await answers()).every((item) => !item);
        let delivered = await until(15_000, done);
        if (!delivered && after) {
          const again = await flow.press("Enter");
          flow.step("もう一度 Enter を押す", true, `焦点: ${short(again)}`);
          delivered = await until(15_000, done);
        }
        const left = (await answers()).map((item, i) => (item ? [PAIR.from, PAIR.to][i] : "")).filter(Boolean);
        if (!flow.step("2件とも答えが見本のサーバーに届く", delivered, delivered ? "" : `開いたまま: ${left.join(", ")} / ${await clues(page, writes)}`)) {
          flow.gap("not-delivered", "似た判断待ちへの答え");
        }
        if (delivered) {
          // 2件とも同じ案（選択肢の文）を選んだ答えになっているか。並びが逆なので、添字は違ってよい。
          const { items } = await getJson(api, "/v2/attention/resolved");
          const chosen = [PAIR.from, PAIR.to].map((id) => {
            const item = items.find((a) => a.id === id);
            const indexes = item?.answer?.kind === "choice" ? item.answer.data.indexes : [];
            return indexes.map((n) => item.options[n]).join("・") || "（選択でない答え）";
          });
          const same = chosen.every((text) => text === PAIR.option);
          if (!flow.step("2件とも同じ案を選んだ答え", same, chosen.join(" / "))) flow.gap("not-delivered", "似た判断待ちへの同じ答え");
        }
        const last = await flow.now();
        if (!last) flow.gap("focus-lost", "似た判断待ちに答えたあと", `押した直後の焦点: ${short(after)}`);
        flow.step("答えたあとの焦点", !!last, short(last));
      }
    }
  }
  if (errors.length) flow.step("ページのエラーがない", false, errors.join(" / "));
  await page.close();
  return flow;
}

/// スレッドへの返信：スレッドを開き、「返信だけ残す」に切り替え、返信を書いて送る。
async function threadReply(context, base, api, gaps) {
  const res = await fetch(new URL(`/v2/projects/${BOARD_PROJECT}/threads`, api), {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ idempotency_key: `keyboard-${Date.now()}`, title: "キーボードの確かめ", body: "返信の欄を試す" }),
  });
  if (!res.ok) throw new Error(`スレッドを作れない: ${res.status}`);
  const { thread } = await res.json();
  const { page, cdp, errors, writes } = await open(context, base, `#/threads/${encodeURIComponent(thread)}`, ".thread-modes");
  const flow = new Flow("スレッド返信", page, cdp, gaps);
  const mode = await flow.tabTo("書き方「返信だけ残す」", (i) => i.role === "button" && i.name.includes("返信だけ残す"));
  if (mode) {
    await flow.press("Space");
    const on = await until(3_000, async () => (await page.$(".thread-reply textarea")) !== null);
    if (!flow.step("書き方を切り替える", on, "Space")) flow.gap("not-applied", "書き方「返信だけ残す」", "Space で切り替わらない");
    if (on) {
      const box = await flow.tabTo("返信の欄", (i) => i.tag === "textarea" && i.name.includes("返信"));
      if (box) {
        await page.keyboard.type(REPLY_TEXT);
        flow.step("返信を書く", true, short(box));
        const send = await flow.tabTo("「返信する」", (i) => i.role === "button" && i.name.includes("返信する"), { max: 10 });
        if (send) {
          const after = await flow.press("Enter");
          flow.step("「返信する」を Enter で押す", true, `押した直後の焦点: ${short(after)}`);
          const delivered = await until(10_000, async () => {
            const data = await getJson(api, `/v2/threads/${encodeURIComponent(thread)}`);
            return JSON.stringify(data).includes(REPLY_TEXT);
          });
          if (!flow.step("返信が見本のサーバーに届く", delivered, delivered ? "" : await clues(page, writes))) {
            flow.gap("not-delivered", "返信");
          }
          const last = await flow.now();
          if (!last) flow.gap("focus-lost", "返信したあと");
          flow.step("返信したあとの焦点", !!last, short(last));
        }
      }
    }
  }
  if (errors.length) flow.step("ページのエラーがない", false, errors.join(" / "));
  await page.close();
  return flow;
}

/// 看板の並び：列の上の端と左右の端、本文の中に収まっているか、ページの横のはみ出し。
async function boardLayout(page) {
  return page.evaluate(() => {
    const box = (el) => el.getBoundingClientRect();
    const columns = [...document.querySelectorAll('.works-center [data-ui="column"]')].map(box);
    const center = box(document.querySelector(".works-center"));
    return {
      columns: columns.length,
      oneRow: columns.every((c, i) => Math.abs(c.top - columns[0].top) < 1 && (i === 0 || c.left >= columns[i - 1].right - 1)),
      inside: columns.every((c) => c.left >= center.left - 1 && c.right <= center.right + 1),
      over: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      width: Math.round(center.width),
    };
  });
}

/// 3つ並び（#384、#896）：1760px で、看板の3列が1段に並ぶか。Tab が看板 → bot の欄 → 判断待ちの順に進むか。
/// 判断待ちの欄を畳んでも焦点が残り、読み直しても畳んだままか。
async function threePanes({ fresh }, base, gaps) {
  const context = await fresh({ width: 1760, height: 1000 });
  const { page, cdp, errors } = await open(context, base, `#/projects/${BOARD_PROJECT}`, '[data-ui="work-card"]');
  const flow = new Flow("3つ並び", page, cdp, gaps);
  const say = (label, ok, note = "") => {
    if (!flow.step(label, ok, note)) flow.gap("not-applied", label, note);
    return ok;
  };
  const shape = await boardLayout(page);
  say("看板・bot の欄・判断待ちが並ぶ", (await page.isVisible('[data-ui="bot-pane"]')) && (await page.isVisible('[data-ui="asks-pane"] .rail-section')));
  say("看板の3列が1段に並び、横にはみ出さない", shape.columns === 3 && shape.oneRow && shape.inside && shape.over <= 0, JSON.stringify(shape));

  // 焦点の止まった欄を、替わったときだけ並べる。
  const pane = () => page.evaluate(() => document.activeElement?.closest(".works-center, .bot-pane, .asks-pane")?.classList[0] ?? "");
  const trail = [];
  for (let i = 0; i < MAX_TABS && !(trail.length > 0 && (await pane()) === ""); i += 1) {
    await flow.press("Tab");
    const at = await pane();
    if (at && at !== trail.at(-1)) trail.push(at);
  }
  say("Tab が、看板 → bot の欄 → 判断待ちの順に進む", trail.join(" ") === "works-center bot-pane asks-pane", trail.join(" → "));

  const toggle = '[data-ui="asks-toggle"]';
  const button = await flow.tabTo("判断待ちの欄を畳むボタン", (i) => i.ownUi === "asks-toggle", { back: true });
  if (button) {
    const now = await flow.press("Enter");
    const folded = async () => (await page.getAttribute(toggle, "aria-expanded")) === "false" && (await page.$(".asks-pane .rail-section")) === null;
    say("判断待ちの欄を畳んでも、焦点がボタンに残る", (await folded()) && now?.ownUi === "asks-toggle" && now.states.expanded === "false", short(now));
    await page.reload({ waitUntil: "load" });
    await page.waitForSelector(toggle);
    say("読み直しても畳んだまま", await folded());
  }
  if (errors.length) flow.step("ページのエラーがない", false, errors.join(" / "));
  await context.close();
  return flow;
}

/// UI pick の欄を開いたとき（#895）：右上の道具が、ほかのボタンや文字に重ならないか。1760px 以上では、看板の3列が
/// 1段のままか。上に知らせが出ているときも見る。知らせが消えたあとと、UI pick の欄を閉じた
/// あとも、bot の欄が画面の下まであるか（#1018）。
async function pickPanel({ fresh }, base, gaps) {
  const flows = [];
  // few は、カードを1枚にして、ページが画面より短いとき。知らせが消えてもページの高さが変わらず、bot の欄の高さを決め直す
  // きっかけがいちばん少ない。
  for (const [width, bot, few] of [[960, false], [1100, false], [1279, false], [1280, false], [1280, true], [1760, true], [1760, true, true], [1920, true]]) {
    const context = await fresh({ width, height: 900 });
    if (few) {
      await context.route("**/v2/state**", async (route) => {
        const response = await route.fetch();
        if (!response.ok()) return route.fulfill({ response });
        const body = await response.json();
        const one = body.works.find((item) => item.work.repo.name === BOARD_PROJECT);
        return route.fulfill({ response, json: { ...body, works: [one] } });
      });
    }
    // 見本のサーバーには UI pick の設定がないので、使える画面だと答える。
    await context.route("**/v2/ui-pick/context**", (route) => route.fulfill({ json: { project: BOARD_PROJECT, destinations: [] } }));
    const { page, cdp, errors } = await open(context, base, `#/projects/${BOARD_PROJECT}`, '[data-ui="work-card"]');
    const flow = new Flow(`UI pick の欄（${width}px・bot の欄${bot ? "あり" : "なし"}${few ? "・カード1枚" : ""}）`, page, cdp, gaps);
    flows.push(flow);
    const say = (label, ok, note = "") => {
      if (!flow.step(label, ok, note)) flow.gap("not-applied", label, note);
      return ok;
    };
    if ((await page.getAttribute('[data-ui="works-bot"]', "aria-expanded")) !== String(bot)) await page.click('[data-ui="works-bot"]');
    // bot の欄の下の端から、画面の下までの幅。
    const below = () => page.evaluate(() => Math.round(innerHeight - document.querySelector('[data-ui="bot-pane"]').getBoundingClientRect().bottom));
    const tall = () => page.evaluate(() => Math.round(document.body.getBoundingClientRect().height));
    await page.waitForTimeout(300);
    const before = bot ? await below() : 0;
    // 上の知らせ。見本では出ないので、同じ形のものを本文の先頭に置く。
    const showNotice = () => page.evaluate(() => {
      const el = document.createElement("p");
      el.className = "notice notice-amber";
      el.textContent = "GitHub から取り直せませんでした。つながったら、もう一度取り直してください。";
      document.querySelector("main").prepend(el);
      return Math.round(el.getBoundingClientRect().width);
    });
    const hideNotice = () => page.evaluate(() => document.querySelector("main > .notice").remove());
    /// 知らせが出て消えたあとも、bot の欄が画面の下まであるか。
    const refits = async (label) => {
      await showNotice();
      await page.waitForTimeout(500);
      const shown = await below();
      await hideNotice();
      await page.waitForTimeout(500);
      const gone = await below();
      say(label, Math.abs(shown - before) <= 1 && Math.abs(gone - before) <= 1, `下のあき はじめ ${before}px・知らせが出ている間 ${shown}px・消えたあと ${gone}px`);
    };
    if (bot) await refits("上の知らせが出て消えても、bot の欄が画面の下まである");
    if (few) say("ページが画面より長くない", (await tall()) <= 900, `${await tall()}px`);
    await page.keyboard.press("Alt+Shift+KeyP");
    await page.click(".works-name");
    const shown = await page.waitForSelector("html.up-with-panel", { timeout: 5_000 }).catch(() => null);
    if (say("UI pick の欄を開く", !!shown && (await page.isVisible(".up-panel")))) {
      // 欄の見た目の決まりが shadow DOM の中で読まれていないと、欄がページの下に崩れて出て、その分ページが長くなる（#1443）。
      const fixed = await page.waitForFunction(() => {
        const panel = document.querySelector(".up-host")?.shadowRoot?.querySelector(".up-panel");
        return panel && getComputedStyle(panel).position === "fixed";
      }, null, { timeout: 5_000 }).catch(() => null);
      say("UI pick の欄が、画面の右に固定される", !!fixed);
      const covered = await toolsOverlap(page);
      say("道具が、ほかのボタンや文字に重ならない", covered.length === 0, covered.join(" / "));
      const shape = await boardLayout(page);
      say("看板が、並べた欄や画面の外へはみ出さない", shape.inside && shape.over <= 0, JSON.stringify(shape));
      if (width >= 1760) {
        say("看板の3列が1段で読める", shape.columns === 3 && shape.oneRow && shape.inside && shape.over <= 0, JSON.stringify(shape));
      }
      const notice = await showNotice();
      await page.waitForTimeout(300);
      const over = await toolsOverlap(page);
      say("上に知らせが出ても、道具が重ならず、知らせが細くならない", over.length === 0 && notice >= 280, `知らせの幅 ${notice}px ${over.join(" / ")}`);
      if (bot) {
        await hideNotice();
        await page.waitForTimeout(500);
        if (few) say("UI pick の欄を開いても、ページが長くならない", (await tall()) <= 900, `${await tall()}px`);
        await refits("UI pick の欄を開いている間も、知らせが出て消えたあと、bot の欄が画面の下まである");
        await page.click('.up-panel [data-act="close"]');
        await page.waitForSelector("html:not(.up-with-panel)");
        await page.waitForTimeout(500);
        const after = await below();
        say("UI pick の欄を閉じると、bot の欄が画面の下まで戻る", Math.abs(after - before) <= 1, `下のあき 開く前 ${before}px・閉じたあと ${after}px`);
      }
    }
    if (errors.length) flow.step("ページのエラーがない", false, errors.join(" / "));
    await context.close();
  }
  return flows;
}

/// 狭い画面の UI pick の欄（#1462）：欄の「閉じる」と下のボタンが、右上の道具や下のタブに覆われず、押せるか。
async function narrowPick({ fresh }, base, gaps) {
  const flows = [];
  for (const width of [900, 390]) {
    const context = await fresh({ width, height: 844 });
    await context.route("**/v2/ui-pick/context**", (route) => route.fulfill({ json: { project: BOARD_PROJECT, destinations: [] } }));
    const { page, cdp, errors } = await open(context, base, `#/projects/${BOARD_PROJECT}`, '[data-ui="work-card"]');
    const flow = new Flow(`UI pick の欄（${width}px）`, page, cdp, gaps);
    flows.push(flow);
    const say = (label, ok, note = "") => {
      if (!flow.step(label, ok, note)) flow.gap("not-applied", label, note);
    };
    await page.keyboard.press("Alt+Shift+KeyP");
    await page.click(".works-name");
    await page.waitForSelector("html.up-with-panel");
    await page.waitForFunction(() => getComputedStyle(document.querySelector(".up-host").shadowRoot.querySelector(".up-panel")).position === "fixed");
    /// 欄のボタンの数と、まんなかにほかのものが重なっているボタン。
    const { count, covered } = await page.evaluate(() => {
      const host = document.querySelector(".up-host");
      const buttons = [...host.shadowRoot.querySelectorAll(".up-panel-head button, .up-foot button")].filter((el) => el.checkVisibility());
      const covered = buttons
        .filter((el) => {
          const box = el.getBoundingClientRect();
          return document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2) !== host;
        })
        .map((el) => el.getAttribute("aria-label") ?? el.innerText.trim());
      return { count: buttons.length, covered };
    });
    say("欄のボタンが、ほかのものに覆われない", count >= 2 && covered.length === 0, `${count} 個 ${covered.join("・")}`);
    await page.click('.up-panel [data-act="close"]');
    await page.waitForSelector("html:not(.up-with-panel)");
    say("閉じると、右上の道具が戻る", await page.isVisible('[data-ui="top-refresh"]'));
    if (errors.length) flow.step("ページのエラーがない", false, errors.join(" / "));
    await context.close();
  }
  return flows;
}

/// 右上の道具と重なっている、見えているボタン・リンク・文字。
async function toolsOverlap(page) {
  return page.evaluate(() => {
    const cross = (a, b) => ({ left: Math.max(a.left, b.left), top: Math.max(a.top, b.top), right: Math.min(a.right, b.right), bottom: Math.min(a.bottom, b.bottom) });
    const real = (r) => r.right - r.left > 1 && r.bottom - r.top > 1;
    /// 見えている範囲。中で送る枠や、はみ出しを隠す枠の外は除く。
    const seen = (el, rect) => {
      let shown = rect;
      for (let up = el; up; up = up.parentElement) {
        if (getComputedStyle(up).overflowX !== "visible" || getComputedStyle(up).overflowY !== "visible") shown = cross(shown, up.getBoundingClientRect());
      }
      return shown;
    };
    const tools = [...document.querySelectorAll(".top button, .top a")].filter((el) => el.checkVisibility()).map((el) => el.getBoundingClientRect());
    // 道具を見つけられなければ、確かめたことにしない。
    const found = new Set(tools.length ? [] : ["右上の道具が見つからない"]);
    const look = (el, rect, name) => {
      const shown = seen(el, rect);
      if (real(shown) && tools.some((tool) => real(cross(tool, shown)))) found.add(name.replace(/\s+/g, " ").trim().slice(0, 40));
    };
    const pick = document.querySelector(".up-host")?.shadowRoot?.querySelector(".up-panel");
    if (pick) look(pick, pick.getBoundingClientRect(), "UI pick の欄");
    for (const el of document.querySelectorAll("main button, main a, main input, main summary, main textarea, main .notice")) {
      if (el.checkVisibility()) look(el, el.getBoundingClientRect(), el.getAttribute("aria-label") ?? el.innerText);
    }
    const texts = document.createTreeWalker(document.querySelector("main"), NodeFilter.SHOW_TEXT);
    while (texts.nextNode()) {
      const text = texts.currentNode;
      if (!text.data.trim() || !text.parentElement.checkVisibility()) continue;
      const range = document.createRange();
      range.selectNodeContents(text);
      for (const rect of range.getClientRects()) look(text.parentElement, rect, text.data);
    }
    return [...found];
  });
}

/// 看板：列とカードを Tab で移り、カードの畳んだ欄を Enter で開いて閉じる。狭い画面では、列ごとの
/// 折りたたみ（details／summary）の見出しに Tab で届き、Enter・Space で開け閉めして、中のカードへ移る。
async function board(contexts, base, gaps) {
  const { desktop, mobile } = contexts;
  const { page, cdp, errors } = await open(desktop, base, `#/projects/${BOARD_PROJECT}`, '[data-ui="work-card"]');
  const flow = new Flow("看板", page, cdp, gaps);
  const first = await flow.tabTo("列のカード", (i) => i.card !== "" && i.column !== "");
  if (first) {
    flow.step("最初の列のカードに入る", true, `${first.column} ${short(first)}`);
    const next = await flow.tabTo("次の列のカード", (i) => i.card !== "" && i.column !== "" && i.column !== first.column);
    if (next) flow.step("次の列のカードへ移る", true, `${next.column} ${short(next)}`);
    const back = await flow.tabTo("前の列へ戻る", (i) => i.column === first.column, { back: true });
    if (back) flow.step("Shift+Tab で前の列へ戻る", true, short(back));
    const fold = await flow.tabTo("カードの畳んだ欄", (i) => i.tag === "summary" && i.card !== "");
    if (fold) {
      const isOpen = () =>
        page.evaluate(() => document.activeElement?.parentElement?.hasAttribute("open") ?? false);
      await flow.press("Enter");
      const opened = await isOpen();
      if (!flow.step("カードの欄を開く", opened, `Enter ${short(fold)}`)) flow.gap("not-applied", "カードの欄を開く", "Enter で開かない");
      await flow.press("Enter");
      const closed = !(await isOpen());
      if (!flow.step("カードの欄を閉じる", closed, "Enter")) flow.gap("not-applied", "カードの欄を閉じる", "Enter で閉じない");
    }
  }
  if (errors.length) flow.step("ページのエラーがない", false, errors.join(" / "));
  await page.close();

  // 狭い画面：列は1つずつ開く折りたたみ。開いたときは WIP が開いていて、手前の Todo は畳まれている。
  const narrow = await open(mobile, base, `#/projects/${BOARD_PROJECT}`, 'details[data-ui="column"] > summary');
  const small = new Flow("看板（狭い画面）", narrow.page, narrow.cdp, gaps);
  const isHead = (i) => i.tag === "summary" && i.card === "" && i.column !== "";
  // 列が開いているか。画面（open）と読み上げ（expanded）の両方がそろっているときだけ、そのとおりと見る。
  const shows = async (column, want) => {
    const dom = await narrow.page.evaluate(
      (key) => document.querySelector(`details[data-ui="column"][data-ui-key="${key}"]`)?.open ?? null,
      column,
    );
    const now = await small.now();
    return dom === want && !!now && isHead(now) && now.column === column && now.states.expanded === String(want);
  };
  const toggle = async (head, key, want) => {
    const info = await small.press(key);
    const ok = await until(2_000, () => shows(head.column, want));
    const label = `${key} で列を${want ? "開く" : "畳む"}`;
    if (!small.step(label, ok, `${head.column} ${short(info)}`)) small.gap("not-applied", label);
    return ok;
  };
  const head = await small.tabTo("畳まれた列の見出し", (i) => isHead(i) && i.states.expanded === "false");
  if (head) {
    small.step("畳まれた列の見出しに入る", true, `${head.column} ${short(head)}`);
    await toggle(head, "Enter", true);
    const card = await small.tabTo("開いた列のカード", (i) => i.card !== "" && i.column === head.column, { max: 5 });
    if (card) small.step("開いた列のカードへ移る", true, `${card.column} ${short(card)}`);
    const back = await small.tabTo("列の見出しへ戻る", (i) => isHead(i) && i.column === head.column, { back: true, max: 5 });
    if (back) {
      small.step("Shift+Tab で列の見出しへ戻る", true, short(back));
      await toggle(head, "Space", false);
      // 畳んだ列のカードには止まらず、次の列の見出しへ進む。
      const next = await small.press("Tab");
      const skipped = !!next && isHead(next) && next.column !== head.column;
      if (!small.step("畳んだ列を飛ばして次の見出しへ移る", skipped, `${next?.column ?? ""} ${short(next)}`)) {
        small.gap("unreachable", "次の列の見出し", "畳んだ列の次の Tab が、次の列の見出しに止まらない");
      }
      if (skipped) {
        await toggle(next, "Space", true);
        const other = await small.tabTo("別の列のカード", (i) => i.card !== "" && i.column === next.column, { max: 5 });
        if (other) small.step("別の列のカードへ移る", true, `${other.column} ${short(other)}`);
      }
    }
  }
  if (narrow.errors.length) small.step("ページのエラーがない", false, narrow.errors.join(" / "));
  await narrow.page.close();
  return [flow, small];
}

function readBaseline(file = baselinePath) {
  if (!fs.existsSync(file)) return new Set();
  return new Set(
    fs
      .readFileSync(file, "utf8")
      .split("\n")
      .filter((line) => line.trim() !== "" && !line.startsWith("#")),
  );
}

function escapeCell(text) {
  return String(text).replaceAll("|", "\\|").replaceAll("\n", " ");
}

/// 実行の要約（GitHub Actions）に、流れごとの段と、表にない欠け・直った欠けを書く。
function writeSummary(flows, added, fixed, known) {
  const file = process.env.GITHUB_STEP_SUMMARY;
  if (!file) return;
  const lines = ["## キーボードだけで通す", "", "| 流れ | 段 | 結果 | 焦点・中身 |", "|---|---|---|---|"];
  for (const flow of flows) {
    for (const step of flow.steps) {
      lines.push(`| ${flow.name} | ${escapeCell(step.label)} | ${step.ok ? "通った" : "通せない"} | ${escapeCell(step.note)} |`);
    }
  }
  lines.push("", `欠け ${known + added.length} 件（表にあるもの ${known} 件、表にないもの ${added.length} 件、直ったもの ${fixed.length} 件）`);
  if (added.length) {
    lines.push("", "### 表にない欠け", "", "| 種類 | 流れ | 段 |", "|---|---|---|");
    for (const key of added) lines.push(`| ${key.split("\t").map(escapeCell).join(" | ")} |`);
  }
  if (fixed.length) {
    lines.push("", "### 直った欠け（a11y-keyboard-baseline.txt から消せる）", "", "| 種類 | 流れ | 段 |", "|---|---|---|");
    for (const key of fixed) lines.push(`| ${key.split("\t").map(escapeCell).join(" | ")} |`);
  }
  fs.appendFileSync(file, `${lines.join("\n")}\n`);
}

/// 実行の要約に、読み上げの欠けと、流れごとの聞こえ方（畳んで）を書く。
function writeSpeechSummary(flows, added, fixed, known) {
  const file = process.env.GITHUB_STEP_SUMMARY;
  if (!file) return;
  const lines = ["## 読み上げで通す", "", `欠け ${known + added.length} 件（表にあるもの ${known} 件、表にないもの ${added.length} 件、直ったもの ${fixed.length} 件）`];
  for (const [title, keys] of [["表にない欠け", added], ["直った欠け（a11y-speech-baseline.txt から消せる）", fixed]]) {
    if (!keys.length) continue;
    lines.push("", `### ${title}`, "", "| 種類 | 流れ | 要素 |", "|---|---|---|");
    for (const key of keys) lines.push(`| ${key.split("\t").map(escapeCell).join(" | ")} |`);
  }
  for (const flow of flows) {
    if (!flow.heard.length) continue;
    lines.push("", `<details><summary>${escapeCell(flow.name)}：聞こえ方（${flow.heard.length} か所）</summary>`, "", "```text", ...flow.heard, "```", "", "</details>");
  }
  fs.appendFileSync(file, `${lines.join("\n")}\n`);
}

async function main() {
  const [webDir, api] = process.argv.slice(2);
  if (!webDir || !api) {
    console.error("使い方: node keyboard.mjs <deck-web の出力先> <API のオリジン>");
    process.exit(2);
  }
  const server = serve(webDir, api);
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const base = `http://127.0.0.1:${server.address().port}`;
  const browser = await chromium.launch({
    executablePath: process.env.CHROME_PATH || undefined,
    args: ["--no-sandbox"],
  });
  const gaps = new Map(); // key → 詳しい中身
  const flows = [];
  try {
    const desktop = await browser.newContext({ viewport: { width: 1280, height: 900 }, reducedMotion: "reduce", colorScheme: "dark" });
    const mobile = await browser.newContext({ viewport: { width: 390, height: 844 }, reducedMotion: "reduce", colorScheme: "dark" });
    // 前の流れの保存（localStorage の状態など）を持たない、新しいブラウザの場。
    const fresh = (viewport = { width: 1280, height: 900 }) => browser.newContext({ viewport, reducedMotion: "reduce", colorScheme: "dark" });
    // 流れごとに失敗を閉じ込める（1つが投げても、ほかの流れは確かめる）。
    const runs = [
      ["見た", () => seenOnce({ desktop, mobile, fresh }, base, gaps)],
      ["判断のキー", () => decisionKeys({ fresh }, base, api, gaps)],
      ["判断のキーの残り", () => decisionKeysRest({ fresh }, base, gaps)],
      ["似た判断待ちへの送り先", () => forwardTargets({ fresh }, base, gaps)],
      ["取り直したあとの焦点と題", () => refetched({ fresh }, base, gaps)],
      ["右の欄の権限の確認", () => sidePermission({ fresh }, base, gaps)],
      ["片付ける順", () => waitingQueue({ fresh }, base, gaps)],
      ["判断", () => decision(desktop, base, api, gaps)],
      ["似た判断待ち", () => similarDecisions(desktop, base, api, gaps)],
      ["スレッド返信", () => threadReply(desktop, base, api, gaps)],
      ["看板", () => board({ desktop, mobile }, base, gaps)],
      ["3つ並び", () => threePanes({ fresh }, base, gaps)],
      ["UI pick の欄", () => pickPanel({ fresh }, base, gaps)],
      ["狭い画面の UI pick の欄", () => narrowPick({ fresh }, base, gaps)],
    ];
    for (const [name, run] of runs) {
      console.log(`${name}:`);
      try {
        flows.push(...[await run()].flat());
      } catch (error) {
        console.error(error);
        const flow = new Flow(name, null, null, gaps);
        flow.step("流れを最後まで回す", false, String(error).slice(0, 300));
        flow.gap("unreachable", "流れの途中", String(error).split("\n")[0].slice(0, 200));
        flows.push(flow);
      }
    }
    await desktop.close();
    await mobile.close();
    // 下の早い戻りでも失敗が残るように、終了の値に入れる。
    if (await suggestionChecks(browser, base)) process.exitCode = 1;
  } finally {
    await browser.close();
    server.closeAllConnections();
    server.close();
  }

  // 読み上げの聞こえ方（流れごと）。欠けがなくても残し、読み上げの通しの記録にする。
  fs.writeFileSync(
    speechPath,
    flows.map((flow) => [`## ${flow.name}`, ...flow.heard].join("\n")).join("\n\n") + "\n",
  );
  if (process.env.DECK_A11Y_UPDATE) {
    fs.writeFileSync(baselinePath, BASELINE_HEAD + [...gaps.keys()].sort().map((k) => `${k}\n`).join(""));
    fs.writeFileSync(speechBaselinePath, SPEECH_BASELINE_HEAD + [...speechFound.keys()].sort().map((k) => `${k}\n`).join(""));
    console.log(`${baselinePath} と ${speechBaselinePath} を書き直した（${gaps.size} 件・${speechFound.size} 件）`);
    return;
  }
  const known = readBaseline();
  const added = [...gaps.keys()].filter((key) => !known.has(key)).sort();
  const fixed = [...known].filter((key) => !gaps.has(key)).sort();
  const steps = flows.reduce((n, f) => n + f.steps.length, 0);
  const lines = [`${flows.length} の流れ・${steps} 段を確かめた。欠け ${gaps.size} 件（表にないもの ${added.length} 件）。`];
  if (added.length) {
    lines.push("表にない欠け（直す。直せないときは理由を Issue に書いて表に足す）:");
    for (const key of added) lines.push(gaps.get(key));
    lines.push("見つけた欠けの鍵（すべて）:", ...[...gaps.keys()].sort().map((k) => `= ${k}`));
  }
  if (fixed.length) {
    lines.push("直った欠け（a11y-keyboard-baseline.txt から消せる）:");
    for (const key of fixed) lines.push(`  ${key.replaceAll("\t", " ")}`);
  }
  const knownSpeech = readBaseline(speechBaselinePath);
  const addedSpeech = [...speechFound.keys()].filter((key) => !knownSpeech.has(key)).sort();
  const fixedSpeech = [...knownSpeech].filter((key) => !speechFound.has(key)).sort();
  const stops = flows.reduce((n, f) => n + f.heard.length, 0);
  lines.push(`読み上げ：焦点の止まった所 ${stops} か所を聞いた。欠け ${speechFound.size} 件（表にないもの ${addedSpeech.length} 件）。聞こえ方は speech.txt。`);
  // 何を聞いたか（役割と、読まれた状態の種類ごとの数）。検査が空回りしていないかの目安。
  const kinds = new Map();
  for (const info of flows.flatMap((f) => f.infos)) {
    const key = `${info.role || "（役割なし）"}${Object.keys(info.states).length ? `（${Object.keys(info.states).sort().join("・")}）` : ""}`;
    kinds.set(key, (kinds.get(key) ?? 0) + 1);
  }
  lines.push(`聞いた役割: ${[...kinds].sort((a, b) => b[1] - a[1]).map(([k, n]) => `${k} ${n}`).join("、")}`);
  if (addedSpeech.length) {
    lines.push("読み上げの表にない欠け（直す。直せないときは理由を Issue に書いて表に足す）:");
    for (const key of addedSpeech) lines.push(speechFound.get(key));
    lines.push("読み上げの欠けの鍵（すべて）:", ...[...speechFound.keys()].sort().map((k) => `= ${k}`));
  }
  if (fixedSpeech.length) {
    lines.push("直った読み上げの欠け（a11y-speech-baseline.txt から消せる）:");
    for (const key of fixedSpeech) lines.push(`  ${key.replaceAll("\t", " ")}`);
  }
  const text = lines.join("\n");
  fs.writeFileSync(reportPath, `${text}\n`);
  console.log(text);
  writeSummary(flows, added, fixed, gaps.size - added.length);
  writeSpeechSummary(flows, addedSpeech, fixedSpeech, speechFound.size - addedSpeech.length);
  if (added.length || addedSpeech.length) process.exit(1);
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
