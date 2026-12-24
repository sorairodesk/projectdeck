// 企画の設定の「予定」（#843）を、headless Chrome で、本物のサービスの受け口につないで通す。
//
// 使い方: node schedules.mjs <deck-web の出力先> <API のオリジン> <API のトークン>
// API は見本のサーバーに、トークンを設定したもの（dev_server --sample --token …）。予定に書けるのは、トークンの
// ある Deck の画面を開いている人だけなので、ログインしたのと同じ Cookie で開く。
//
// 見ること：作る・直す・試す・有効の切り替え・全部止める・消す、書き間違いの知らせ、画面の印のない要求は
// 断られること、書けない相手には押すものを出さないこと、狭い画面ではみ出さないこと、axe の違反がないこと。
// 画面の写真を schedules/ に残す（見た目の確かめに使う）。

import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright-core";
import { serve } from "./run.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));
const axeSource = fs.readFileSync(createRequire(import.meta.url).resolve("axe-core/axe.min.js"), "utf8");
const TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];
const SHOTS = path.join(here, "schedules");
const PROJECT = "shop";

async function main() {
  const [webDir, api, token] = process.argv.slice(2);
  if (!webDir || !api || !token) {
    console.error("使い方: node schedules.mjs <deck-web の出力先> <API のオリジン> <API のトークン>");
    process.exit(2);
  }
  fs.mkdirSync(SHOTS, { recursive: true });
  const web = serve(webDir, api);
  await new Promise((done) => web.listen(0, "127.0.0.1", done));
  const base = `http://127.0.0.1:${web.address().port}`;
  const browser = await chromium.launch({ executablePath: process.env.CHROME_PATH || undefined, args: ["--no-sandbox"] });

  /// 企画の設定を開き、「予定」の欄が読み終わるまで待つ。
  async function open({ mobile = false, theme = "dark", change } = {}) {
    const context = await browser.newContext({
      viewport: mobile ? { width: 390, height: 844 } : { width: 1280, height: 900 },
      isMobile: mobile,
      hasTouch: mobile,
      reducedMotion: "reduce",
      locale: "ja-JP",
      timezoneId: "Asia/Tokyo",
    });
    await context.addCookies([{ name: "deck_token", value: token, url: base }]);
    const page = await context.newPage();
    page.setDefaultTimeout(30_000);
    const errors = [];
    page.on("pageerror", (error) => errors.push(String(error)));
    if (change) {
      await page.route(/\/v2\/schedules\?/, async (route) => {
        const response = await route.fetch();
        await route.fulfill({ response, json: change(await response.json()) });
      });
    }
    const read = page.waitForResponse((response) => response.url().includes("/v2/schedules?"));
    await page.goto(`${base}/web/?theme=${theme}#/projects/${PROJECT}/settings`);
    await read;
    const panel = page.locator('[data-ui="schedules-panel"]');
    await panel.waitFor();
    return { page, panel, errors };
  }

  const button = (at, name) => at.getByRole("button", { name, exact: true });
  const row = ({ panel }, name) => panel.locator(".schedule").filter({ has: panel.page().getByText(name, { exact: true }) });

  /// 欄の中の axe の違反と、横のはみ出しがないことを見る。
  async function sound({ page, panel }, what) {
    const wide = await panel.evaluate((el) => el.scrollWidth - el.clientWidth);
    assert.ok(wide <= 1, `${what}：横に ${wide}px はみ出す`);
    await page.addScriptTag({ content: axeSource });
    const violations = await page.evaluate(
      async (tags) =>
        (await window.axe.run(document.querySelector('[data-ui="schedules-panel"]'), { runOnly: { type: "tag", values: tags } }))
          .violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join("、")}`),
      TAGS,
    );
    assert.deepEqual(violations, [], what);
  }

  /// 2回押して消す。ダブルクリックでは消えない。
  async function remove(at, made) {
    await button(made, "消す").dblclick();
    await made.getByRole("button", { name: /^もう一度押すと消します/ }).click();
    await made.waitFor({ state: "detached" });
  }

  const shot = ({ panel }, name) => panel.screenshot({ path: path.join(SHOTS, `${name}.png`) });

  const checks = {
    async "作って、試して、直して、消す"() {
      const at = await open();
      const { page, panel } = at;
      await button(panel, "予定を足す").click();
      const form = panel.getByRole("group", { name: "予定を足す" });
      await page.waitForFunction(() => document.activeElement?.classList.contains("schedule-form"));
      // 書き間違いは、送る前に言う。
      await button(form, "保存").click();
      await panel.getByText("予定の名前を書いてください").waitFor();
      await form.getByLabel("名前").fill("依存の更新");
      // 書き直したら、前のわけは消える。
      await panel.getByText("予定の名前を書いてください").waitFor({ state: "detached" });
      await form.getByLabel("作る Track の題").fill("依存を上げる");
      await form.getByLabel("頼みの文").fill("上げられるものを調べて、まとめて上げる");
      await form.getByLabel("木", { exact: true }).check();
      await form.getByLabel("時刻").fill("07:30");
      await form.getByLabel("リポジトリ").selectOption({ index: 1 });
      await form.getByLabel("確かめのコマンド").fill('echo "$DECK_PROJECT に <b>古い依存</b> が2つ"; echo 途中の知らせ >&2');
      await form.getByLabel("作ったあと、bot に下調べを頼む").check();
      await sound(at, "作る欄");
      await shot(at, "form-dark");
      await button(form, "保存").click();
      const made = row(at, "依存の更新");
      await made.getByText("毎週 月・木 07:30").waitFor();
      await made.getByText("bot に頼む", { exact: true }).waitFor();
      await made.getByText(/^次は \d+\/\d+（[月木]）07:30$/).waitFor();
      await panel.getByText("保存しました").waitFor();
      assert.equal(await form.count(), 0);

      await button(made, "コマンドを試す").click();
      await made.getByText(/^何か出ました/).waitFor();
      // 出力は文字のまま出し、HTML にしない。
      await made.getByText(`${PROJECT} に <b>古い依存</b> が2つ`).waitFor();
      await made.getByText("途中の知らせ", { exact: true }).waitFor();
      await sound(at, "一覧");
      await shot(at, "list-dark");

      await button(made, "直す").click();
      const edit = panel.getByRole("group", { name: "「依存の更新」を直す" });
      assert.equal(await edit.getByLabel("時刻").inputValue(), "07:30");
      assert.ok(await edit.getByLabel("木", { exact: true }).isChecked());
      const bot = edit.getByLabel("作ったあと、bot に下調べを頼む");
      assert.ok(await bot.isChecked());
      await bot.uncheck();
      await edit.getByLabel("いつ").selectOption("month");
      await edit.getByLabel("毎月の日").fill("31");
      await edit.getByLabel("確かめのコマンド").fill("");
      await button(edit, "保存").click();
      await made.getByText("毎月 31日 07:30").waitFor();
      assert.equal(await made.getByText("bot に頼む", { exact: true }).count(), 0);
      assert.equal(await button(made, "コマンドを試す").count(), 0);

      await button(made, "無効にする").click();
      await made.getByText("無効", { exact: true }).waitFor();
      await button(made, "有効にする").click();
      await made.getByText("有効", { exact: true }).waitFor();
      await button(panel, "この企画の予定を全部止める").click();
      await button(panel, "止めた予定を戻す").click();
      await button(panel, "この企画の予定を全部止める").waitFor();

      await made.getByText(/^次は /).waitFor();
      await remove(at, made);
      await panel.getByText("保存しました").waitFor();
      assert.deepEqual(at.errors, []);
    },
    async "出来事で動く予定も、作って直せる"() {
      const at = await open();
      const { panel } = at;
      await button(panel, "予定を足す").click();
      const form = panel.getByRole("group", { name: "予定を足す" });
      await form.getByLabel("名前").fill("赤い CI");
      await form.getByLabel("作る Track の題").fill("CI を直す");
      assert.equal(await form.getByLabel("CI を見るブランチ").isVisible(), false);
      await form.getByLabel("いつ").selectOption("red");
      assert.equal(await form.getByLabel("時刻").isVisible(), false);
      await form.getByLabel("CI を見るブランチ").fill("develop");
      await form.getByLabel("赤と数えない job").fill("audit\ncoverage");
      await button(form, "保存").click();
      await panel.getByText("見るリポジトリを選んでください").waitFor();
      await form.getByLabel("リポジトリ").selectOption({ index: 1 });
      await sound(at, "出来事の作る欄");
      await shot(at, "form-event-dark");
      await button(form, "保存").click();
      const made = row(at, "赤い CI");
      await made.getByText("develop の CI が赤くなったとき").waitFor();

      await button(made, "直す").click();
      const edit = panel.getByRole("group", { name: "「赤い CI」を直す" });
      assert.equal(await edit.getByLabel("赤と数えない job").inputValue(), "audit\ncoverage");
      await edit.getByLabel("いつ").selectOption("pr");
      assert.equal(await edit.getByLabel("CI を見るブランチ").isVisible(), false);
      await button(edit, "保存").click();
      await made.getByText("PR が開いたとき", { exact: true }).waitFor();
      await remove(at, made);
      assert.deepEqual(at.errors, []);
    },
    async "狭い画面でも、はみ出さずに作れる"() {
      const at = await open({ mobile: true, theme: "light" });
      const { panel } = at;
      await button(panel, "予定を足す").tap();
      const form = panel.getByRole("group", { name: "予定を足す" });
      await form.getByLabel("名前").fill("とても長い名前の予定で、折り返しても横に出ないか");
      await form.getByLabel("作る Track の題").fill("見回る");
      await form.getByLabel("確かめのコマンド").fill(`echo ${"x".repeat(300)}`);
      await sound(at, "狭い画面の作る欄");
      await shot(at, "form-mobile-light");
      await button(form, "保存").tap();
      const made = row(at, "とても長い名前の予定で、折り返しても横に出ないか");
      await button(made, "コマンドを試す").tap();
      await made.getByText(/^何か出ました/).waitFor();
      await sound(at, "狭い画面の一覧");
      await shot(at, "list-mobile-light");
      await remove(at, made);
      assert.deepEqual(at.errors, []);
    },
    async "試している間も操作でき、直したら前の結果は残らない"() {
      const at = await open();
      const { page, panel } = at;
      const go = path.join(os.tmpdir(), `schedules-go-${process.pid}`);
      const slow = `while [ ! -e '${go}' ]; do sleep 0.1; done; echo 前の結果`;
      await button(panel, "予定を足す").click();
      const form = panel.getByRole("group", { name: "予定を足す" });
      await form.getByLabel("名前").fill("長い確かめ");
      await form.getByLabel("作る Track の題").fill("見回る");
      await form.getByLabel("確かめのコマンド").fill(slow);
      await button(form, "保存").click();
      const made = row(at, "長い確かめ");
      await button(made, "コマンドを試す").click();
      await made.getByText("確かめのコマンドを動かしています…").waitFor();
      assert.ok(await button(panel, "この企画の予定を全部止める").isEnabled());
      fs.writeFileSync(go, "");
      await made.getByText("前の結果", { exact: true }).waitFor();
      fs.rmSync(go);

      // 欄を開いている間は、書きかけを失う操作を押せない。
      await button(made, "直す").click();
      const edit = panel.getByRole("group", { name: "「長い確かめ」を直す" });
      for (const name of ["直す", "無効にする", "消す"]) assert.ok(await button(made, name).isDisabled(), name);
      await edit.getByLabel("確かめのコマンド").fill("true");
      await button(edit, "保存").click();
      await edit.waitFor({ state: "detached" });
      assert.equal(await made.getByText("前の結果", { exact: true }).count(), 0);

      // 試している間に直しても、あとから届いた前のコマンドの結果を出さない。
      await button(made, "直す").click();
      await edit.getByLabel("確かめのコマンド").fill(slow);
      await button(edit, "保存").click();
      await edit.waitFor({ state: "detached" });
      const ended = page.waitForResponse((response) => response.url().endsWith("/v2/schedules/check"));
      await button(made, "コマンドを試す").click();
      await made.getByText("確かめのコマンドを動かしています…").waitFor();
      await button(made, "直す").click();
      await edit.getByLabel("確かめのコマンド").fill("echo 後のコマンド");
      await button(edit, "保存").click();
      await edit.waitFor({ state: "detached" });
      await made.getByText("直す前のコマンドがまだ動いています。終わると、また試せます。").waitFor();
      fs.writeFileSync(go, "");
      await (await ended).finished();
      await page.waitForTimeout(300);
      assert.equal(await made.getByText("前の結果", { exact: true }).count(), 0);
      await button(made, "コマンドを試す").click();
      await made.locator("pre").getByText("後のコマンド", { exact: true }).waitFor();
      fs.rmSync(go);
      await remove(at, made);
      assert.deepEqual(at.errors, []);
    },
    async "ほかの画面が先に変えていたら、書いた文を残して知らせ、読み直した一覧から直せる"() {
      const at = await open();
      const { panel } = at;
      await button(panel, "予定を足す").click();
      const form = panel.getByRole("group", { name: "予定を足す" });
      await form.getByLabel("名前").fill("ぶつかる");
      await form.getByLabel("作る Track の題").fill("前の題");
      await button(form, "保存").click();
      const made = row(at, "ぶつかる");
      await button(made, "直す").click();
      const edit = panel.getByRole("group", { name: "「ぶつかる」を直す" });
      await edit.getByLabel("作る Track の題").fill("書きかけの題");

      const other = await open();
      await button(row(other, "ぶつかる"), "無効にする").click();
      await row(other, "ぶつかる").getByText("無効", { exact: true }).waitFor();

      await button(edit, "保存").click();
      await edit.getByText(/^保存できませんでした/).waitFor();
      assert.equal(await edit.getByLabel("作る Track の題").inputValue(), "書きかけの題");
      // 30秒の取り直しを待たずに、今の一覧になる。
      await made.getByText("無効", { exact: true }).waitFor({ timeout: 10_000 });
      await button(edit, "やめる").click();
      await button(made, "直す").click();
      await edit.getByLabel("作る Track の題").fill("後の題");
      await button(edit, "保存").click();
      await made.getByText("作る Track：後の題").waitFor();
      await remove(at, made);
      assert.deepEqual([...at.errors, ...other.errors], []);
    },
    async "画面の印のない要求では、変えられない"() {
      const { page } = await open();
      const status = await page.evaluate(
        async (project) =>
          (
            await fetch("/v2/schedules/stop", {
              method: "POST",
              headers: { "content-type": "application/json" },
              body: JSON.stringify({ project, stopped: true }),
            })
          ).status,
        PROJECT,
      );
      assert.equal(status, 403);
    },
    async "書けない相手と、写した予定と、動かせない予定の見せ方"() {
      const old = {
        project: PROJECT,
        schedules: [
          {
            id: "s1", generation: 1, name: "見回り", enabled: true, trigger: { kind: "daily", time: "09:00" },
            title: "見回る", body: "", has_check: true, wake_bot: false, running: false,
            waiting: "別の場所から写した", last_track: "t1",
            runs: [
              { at: "2026-12-24T00:00:05Z", slot: "2026-12-24T09:00", merged: 3, outcome: "made", track: "t1", check_secs: 2 },
              { at: "2026-12-23T00:00:05Z", slot: "2026-12-23T09:00", merged: 1, outcome: "failed", note: "終了コード 4\n認証が切れた" },
            ],
          },
        ],
        unknown: [{ id: "u1", name: "先の版の予定" }],
        stopped: false, moved: true, now: "2026-12-24T15:00", zone: "+09:00",
      };
      const reader = await open({ change: () => ({ ...old, read_only: "この画面からは変えられない" }) });
      await reader.panel.getByText("この画面からは変えられない").waitFor();
      await reader.panel.getByText("確かめのコマンドがあります。").waitFor();
      const names = await reader.panel.getByRole("button").allTextContents();
      assert.deepEqual(names, ["作った Track を開く"]);

      const person = await open({ change: () => old });
      await button(person.panel, "この Deck で動かす").waitFor();
      await person.panel.getByText("12/24（木）09:00：Track を作った（3 回分をまとめた、確かめに 2 秒）").waitFor();
      await person.panel.getByText("前の記録").click();
      await person.panel.getByText("認証が切れた").waitFor();
      assert.deepEqual(await row(person, "先の版の予定").getByRole("button").allTextContents(), ["消す"]);
      await sound(person, "写した予定");
      await shot(person, "moved-dark");
      assert.deepEqual([...reader.errors, ...person.errors], []);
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
    }
  }
  await browser.close();
  web.closeAllConnections();
  web.close();
  process.exit(failed ? 1 : 0);
}

main().catch((error) => {
  console.error(error);
  process.exit(1);
});
