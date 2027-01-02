// チェックポイントからの差分の画面（#100）を、headless Chrome で通す。review-head.mjs が、自分の検査のあとに
// 続けて回す（CI の段とブラウザは review-head.mjs のものを使う）。一覧と差分の応答はここで答える。
//
// 見ること：「差分を見る」と「一覧へ戻る」を繰り返してもページのエラーが出ず、焦点が行き来すること。選んでいた比べる先が
// 一覧から消えたら今の作業フォルダと比べ直して知らせること。ほかのチェックポイントの増減では選択が変わらないこと。
// 消えた比べる先の遅れた答えと失敗を出さないこと。どれも PC とスマホの幅で見て、横にはみ出さないことも見る。
// 画面の写真は、呼び元の写真の置き場に checkpoint-*.png で残す。

import assert from "node:assert/strict";
import path from "node:path";

const SESSION = "5a3e1c20-0000-4000-8000-000000000012";
const AT = "2026-12-24T00:00:00Z";
const checkpoint = (number, label) => ({
  number,
  commit: `c0ffee${number}`,
  head: "7eccc75a1b2c",
  label,
  kind: "manual",
  created_at: AT,
});
// 長い名前とパスは、狭い幅で折り返すかを見るため。
const FIRST = checkpoint(1, "テストが通った");
const SECOND = checkpoint(2, "色を直した");
const THIRD = checkpoint(3, "送料を足す前に合計を出していた所の順番を入れ替えて、クーポンの扱いも見直す前");
const FOURTH = checkpoint(4, "試しにもう1つ");
const LONG_PATH = "crates/cart/src/very/long/directory/name/for/narrow/screens/shipping_and_coupon_total.rs";
const GONE = /比べる先に選んでいたチェックポイントが一覧から消えた/;

const file = (filePath) => ({
  path: filePath,
  status: "modified",
  binary: false,
  additions: 1,
  deletions: 1,
  truncated: false,
  hunks: [
    {
      header: "@@ -10,2 +10,2 @@ fn total(cart: &Cart) -> Yen {",
      old_start: 10,
      old_lines: 2,
      new_start: 10,
      new_lines: 2,
      lines: [
        { kind: "removed", old_line: 10, text: "    items" },
        { kind: "added", new_line: 10, text: "    items + shipping_for(items) - coupon_for(items, cart.coupons.iter().filter(Coupon::usable))" },
        { kind: "context", old_line: 11, new_line: 11, text: "}" },
      ],
    },
  ],
});
// 比べる先ごとに違うファイルを返し、どの比較が出ているかを見分ける。
const targetPath = (to) => (to ? `src/compared_with_${to}.rs` : LONG_PATH);
const diffOf = (to, filePath = targetPath(to)) => ({
  generated_at: AT,
  session: SESSION,
  from: FIRST,
  to: to ? [FIRST, SECOND, THIRD, FOURTH].find((c) => c.number === to) : undefined,
  files: [file(filePath)],
  omitted_files: 0,
  truncated: false,
});

const WIDTHS = [
  { name: "desktop", mobile: false, theme: "dark", viewport: { width: 1280, height: 1000 } },
  { name: "mobile", mobile: true, theme: "light", viewport: { width: 390, height: 844 } },
];

export function checkpointDiffChecks({ browser, base, shots }) {
  /// 作業の会話を開き、「チェックポイント」へ切り替える。
  async function open(width) {
    // 途中で変えられる一覧。`hold` の番号を比べる先にした要求は、`held` に溜めて答えを待たせる。
    const now = { list: [THIRD, SECOND, FIRST], hold: null, held: [] };
    const context = await browser.newContext({
      viewport: width.viewport,
      isMobile: width.mobile,
      hasTouch: width.mobile,
      reducedMotion: "reduce",
      locale: "ja-JP",
      timezoneId: "Asia/Tokyo",
    });
    const page = await context.newPage();
    page.setDefaultTimeout(30_000);
    const errors = [];
    page.on("pageerror", (error) => errors.push(String(error)));
    const own = (session) => Object.assign(session, { ownership: { kind: "owned", data: { pid: 1 } }, role: "work", state: "idle" });
    await page.route(/\/v2\/state(\?|$)/, async (route) => {
      const response = await route.fetch();
      const snapshot = await response.json();
      snapshot.sessions.filter(({ id }) => id === SESSION).forEach(own);
      await route.fulfill({ response, json: snapshot });
    });
    await page.route(new RegExp(`/v2/sessions/${SESSION}$`), async (route) => {
      const response = await route.fetch();
      const body = await response.json();
      own(body.session);
      await route.fulfill({ response, json: body });
    });
    await page.route(new RegExp(`/v2/sessions/${SESSION}/queue`), (route) => route.fulfill({ json: { messages: [] } }));
    await page.route(new RegExp(`/v2/sessions/${SESSION}/messages(\\?|$)`), (route) =>
      route.fulfill({ json: { session: SESSION, messages: [], has_more: false } }),
    );
    await page.route(new RegExp(`/v2/sessions/${SESSION}/checkpoints(\\?|$)`), (route) =>
      route.fulfill({ json: { generated_at: AT, session: SESSION, checkpoints: now.list, max_checkpoints: 50 } }),
    );
    await page.route(new RegExp(`/v2/sessions/${SESSION}/checkpoints/\\d+/diff(\\?|$)`), (route) => {
      const to = Number(new URL(route.request().url()).searchParams.get("to")) || null;
      if (to && to === now.hold) {
        now.held.push(route);
        return;
      }
      if (to && !now.list.some((c) => c.number === to)) return route.fulfill({ status: 404, body: "no checkpoint" });
      return route.fulfill({ json: diffOf(to) });
    });
    await page.goto(`${base}/web/?theme=${width.theme}#/sessions/${SESSION}`);
    const tab = (name) => page.getByRole("button", { name, exact: true });
    await tab("チェックポイント").click();
    const diff = page.getByRole("region", { name: "チェックポイントからの差分" });
    const opener = page.getByRole("button", { name: `「${FIRST.label}」からの差分を見る` });
    await opener.waitFor();
    return {
      page,
      errors,
      now,
      diff,
      opener,
      select: diff.getByRole("combobox"),
      summary: diff.locator(".diff-summary"),
      back: page.getByRole("button", { name: "一覧へ戻る" }),
      /// 一覧を差し替えて、画面に取り直させる。差分を出している間は一覧の「取り直す」が隠れるので、タブを往復する。
      async relist(list) {
        now.list = list;
        await tab("会話").click();
        await tab("チェックポイント").click();
      },
      shows: (filePath) => diff.getByText(filePath).first().waitFor(),
    };
  }

  const focused = (page, selector) => page.waitForFunction((s) => document.activeElement?.matches(s), selector);
  async function fits(page, what) {
    const wide = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    assert.ok(wide <= 1, `${what}：横に ${wide}px はみ出す`);
  }
  const photo = (page, name) => page.screenshot({ path: path.join(shots, `checkpoint-${name}.png`), fullPage: true });

  return {
    async "差分を開いて一覧へ戻るを3回くり返しても落ちず、焦点が行き来する"() {
      for (const width of WIDTHS) {
        const at = await open(width);
        await fits(at.page, `${width.name}：一覧`);
        for (let round = 1; round <= 3; round += 1) {
          await at.opener.click();
          await focused(at.page, ".checkpoint-back");
          await at.shows(targetPath(null));
          if (round === 1) {
            await fits(at.page, `${width.name}：差分`);
            await photo(at.page, `diff-${width.name}`);
          }
          await at.back.click();
          await focused(at.page, `[data-diff-from="${FIRST.number}"]`);
          assert.deepEqual(at.errors, [], `${width.name}：${round}回目`);
        }
      }
    },
    async "比べる先が一覧から消えると今の作業フォルダと比べ直して知らせ、ほかの増減では選択が変わらない"() {
      for (const width of WIDTHS) {
        const at = await open(width);
        await at.opener.click();
        await at.select.selectOption(String(THIRD.number));
        await at.shows(targetPath(THIRD.number));

        // 選んでいないものが増え、別の選んでいないものが消える。
        await at.relist([FOURTH, THIRD, FIRST]);
        await at.select.locator(`option[value="${FOURTH.number}"]`).waitFor({ state: "attached" });
        await at.select.locator(`option[value="${SECOND.number}"]`).waitFor({ state: "detached" });
        await at.diff.getByRole("button", { name: "取り直す" }).waitFor();
        assert.equal(await at.select.inputValue(), String(THIRD.number), `${width.name}：選択が変わった`);
        await at.shows(targetPath(THIRD.number));
        assert.equal(await at.diff.getByText(GONE).count(), 0);

        await at.relist([FOURTH, FIRST]);
        await at.diff.getByText(GONE).waitFor();
        await at.shows(targetPath(null));
        assert.equal(await at.select.inputValue(), "", `${width.name}：選択欄が今の作業フォルダでない`);
        assert.match(await at.summary.textContent(), /から今の作業フォルダまで/);
        assert.equal(await at.diff.getByText(targetPath(THIRD.number)).count(), 0);
        await fits(at.page, `${width.name}：消えた知らせ`);
        await photo(at.page, `gone-${width.name}`);

        await at.select.selectOption(String(FOURTH.number));
        await at.shows(targetPath(FOURTH.number));
        assert.equal(await at.diff.getByText(GONE).count(), 0, `${width.name}：選び直しても知らせが残った`);
        assert.deepEqual(at.errors, []);
      }
    },
    async "取得中に比べる先が消えたら、遅れて届いた前の結果もエラーも出さない"() {
      for (const width of WIDTHS) {
        for (const late of ["結果", "エラー"]) {
          const what = `${width.name}・遅れた${late}`;
          const at = await open(width);
          await at.opener.click();
          await at.shows(targetPath(null));
          at.now.hold = THIRD.number;
          await at.select.selectOption(String(THIRD.number));
          await at.diff.getByRole("button", { name: "取得中…" }).waitFor();

          await at.relist([SECOND, FIRST]);
          await at.diff.getByText(GONE).waitFor();
          await at.shows(targetPath(null));
          assert.ok(at.now.held.length > 0, `${what}：待たせた要求がない`);
          for (const route of at.now.held) {
            const arrived = route.request().response().then((response) => response.finished());
            if (late === "結果") await route.fulfill({ json: diffOf(THIRD.number, "src/stale.rs") });
            else await route.fulfill({ status: 500, body: "stale failure" });
            await arrived;
          }
          // 届いた答えを画面が受け取る間を置く。
          await at.page.waitForTimeout(500);
          assert.equal(await at.diff.getByText("src/stale.rs").count(), 0, `${what}：前の結果が出た`);
          assert.equal(await at.diff.getByText(/差分を取得できません/).count(), 0, `${what}：前のエラーが出た`);
          assert.ok((await at.diff.getByText(targetPath(null)).count()) > 0, `${what}：今の比較が消えた`);
          assert.match(await at.summary.textContent(), /から今の作業フォルダまで/, what);
          assert.equal(await at.select.inputValue(), "", what);
          assert.deepEqual(at.errors, [], what);
        }
      }
    },
  };
}
