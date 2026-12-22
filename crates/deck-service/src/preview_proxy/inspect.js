// 作っているアプリのページで、押した要素とそのソースの場所を Deck の画面へ知らせる（#102）。
//
// プレビューの入口（preview_proxy/inject.rs）が、HTML のページの頭に入れる。アプリのリポジトリには何も
// 足さない。Deck から「選ぶ」と言われるまでは何もせず、自分の要素も消す。
//
// - 話す相手は、枠の親（Deck の画面）だけ。JSON の文字列でやり取りする（受ける側は crates/deck-web の
//   preview.rs）。Deck から来るのは start と stop だけで、ソースの中身や鍵はここへは来ない。
// - アプリのほかのコードも同じページで動くので、ここから送るものを Deck は信じない。
// - 選んでいるあいだは、押したことをアプリに渡さない。受け手は1回だけ付けて外さない（外して付け直すと、
//   あとから付いたアプリの受け手が先に動く）。
// - アプリの CSP や Trusted Types で止まらないように、見た目は CSSOM（el.style.x = …）だけで付ける。
//
// ソースの場所は、開発用のビルドが残すものから読む。公開の約束ではないものもあるので、どれも読めなければ
// あきらめて次へ進む。
//
// 試験：crates/deck-service/tests/inspect/ の sources.test.mjs（読み方）と browser.mjs（ブラウザ）。window の
// ない所で動かすと、読み方の関数を返す。
(() => {
  "use strict";

  const MAX_SOURCES = 8;
  const MAX_FILE = 512;
  const MAX_TEXT = 200;
  const MAX_SELECTOR = 500;
  const MAX_NAME = 80;
  /// 外側へたどる段数の上限。
  const MAX_DEPTH = 200;
  /// 押してから離すまでに、これより動いたら選ばない（画面を送ろうとした）。CSS の px。
  const MOVED = 10;
  /// 選んだあとに続けて届く click などを、アプリに渡さない長さ。
  const SWALLOW_MS = 500;
  /// 選んだ要素の枠を残す長さ。
  const SHOWN_MS = 1200;

  const clip = (text, max) => Array.from(String(text).slice(0, max * 2)).slice(0, max).join("");
  const attempt = (run, otherwise) => {
    try {
      return run();
    } catch {
      return otherwise;
    }
  };

  // ---- ソースの場所の読み方 ----

  /// ビルドのときに要素へ場所を書く道具の属性。値はどれも「パス:行」に、列やタグ名が続く。
  const ATTRIBUTES = [
    "data-tsd-source",
    "data-insp-path",
    "data-locatorjs",
    "data-v-inspector",
    "data-carbon8r",
    "data-loc",
  ];

  function readAttribute(value) {
    const found = /^(.+?):(\d+)(?::(\d+))?(?::[\w.-]+)?$/.exec(value);
    if (!found || !/[./]/.test(found[1])) return null;
    return { file: found[1], line: Number(found[2]) };
  }

  /// スタックの1行の URL（Chrome は「at 名前 (url:行:列)」、Safari と Firefox は「名前@url:行:列」）。
  function frameUrl(row) {
    const found = /((?:https?|file|webpack-internal):\/\/.+?):\d+:\d+\)?$/.exec(row.trim());
    return found ? found[1] : null;
  }

  /// ページのオリジンの URL を、ソースのファイルのパスにする。アプリの書いたファイルでなければ null。
  function fileOfUrl(url, origin) {
    let path;
    if (url.startsWith("webpack-internal:///")) {
      path = url.slice("webpack-internal:///".length).replace(/\?.*$/, "").replace(/^\([^)]*\)\//, "").replace(/^\.\//, "");
    } else if (url.startsWith("file://")) {
      path = attempt(() => decodeURIComponent(new URL(url).pathname), null);
    } else {
      const parsed = attempt(() => new URL(url), null);
      if (!parsed || parsed.origin !== origin) return null;
      path = attempt(() => decodeURIComponent(parsed.pathname), null);
      // Vite が、根のフォルダの外のファイルを配るときの頭。後ろは絶対パス。
      if (path?.startsWith("/@fs/")) path = path.slice("/@fs".length);
      // まとめたファイルと、開発の道具のもの。元のファイルを指さない。
      else if (path && /^\/(@|_next\/|\.vite\/|\.deck-preview\/)/.test(path)) return null;
    }
    if (!path || /(^|\/)(node_modules|\.vite|\.next)\//.test(path)) return null;
    return /\.(?:[cm]?[jt]sx?|vue|svelte|astro|mdx?|html?)$/i.test(path) ? path : null;
  }

  /// React 19 の、要素を作った所のスタックから、アプリのファイル。行は変換したあとのものなので返さない。
  function fileOfStack(stack, origin) {
    for (const row of String(stack).split("\n")) {
      // ここから下は React が部品を呼んだ所で、この要素を作った所ではない。
      if (/react[-_]stack[-_]bottom[-_]frame/.test(row)) return null;
      const url = frameUrl(row);
      const file = url && fileOfUrl(url, origin);
      if (file) return file;
    }
    return null;
  }

  const nameOf = (type) =>
    typeof type === "function"
      ? type.displayName || type.name || ""
      : type && typeof type === "object"
        ? type.displayName || nameOf(type.render ?? type.type)
        : "";

  /// React：要素を作った所と、それを作った部品を使った所を、内側から外側へ。
  function reactSources(element, origin) {
    const key = Object.keys(element).find(
      (name) => name.startsWith("__reactFiber$") || name.startsWith("__reactInternalInstance$"),
    );
    const out = [];
    let at = key && element[key];
    for (let depth = 0; at && depth < MAX_DEPTH && out.length < MAX_SOURCES; depth += 1) {
      // サーバーの部品の情報（fiber ではない）は、名前だけが違う。
      const owner = at._debugOwner ?? at.owner ?? null;
      const name = owner ? nameOf(owner.type) || (typeof owner.name === "string" ? owner.name : "") : "";
      const made = at._debugSource;
      if (typeof made?.fileName === "string") {
        out.push({ file: made.fileName, line: made.lineNumber, name });
      } else {
        const stack = (at._debugStack ?? at.debugStack)?.stack;
        const file = stack ? fileOfStack(stack, origin) : null;
        // どこで作ったか分からなければ、部品の名前だけを知らせる。
        if (file || name) out.push({ file, name });
      }
      at = owner;
    }
    return out;
  }

  /// Vue 3：要素を持つ部品のファイルを、内側から外側へ。行は残らない。
  function vueSources(element) {
    const out = [];
    let at = element.__vueParentComponent;
    for (let depth = 0; at && depth < MAX_DEPTH && out.length < MAX_SOURCES; depth += 1) {
      const type = at.type ?? {};
      const file = typeof type.__file === "string" ? type.__file : null;
      const name = type.name || type.__name || "";
      if (file && !/(^|\/)node_modules\//.test(file)) out.push({ file, name });
      at = at.parent;
    }
    return out;
  }

  function svelteSource(element) {
    const loc = element.__svelte_meta?.loc;
    if (typeof loc?.file !== "string") return null;
    // char のある前の版（4 まで）は行の数え方が違うので、ファイルだけにする。
    return { file: loc.file, line: "char" in loc ? undefined : loc.line };
  }

  function attributeSource(element) {
    for (const name of ATTRIBUTES) {
      const value = element.getAttribute(name);
      const found = value && readAttribute(value);
      if (found) return found;
    }
    return null;
  }

  /// `element` から外側へたどって `read` が読めたもの。同じファイルが続くあいだは、一番内側だけにする。
  function outward(element, read) {
    const out = [];
    for (let at = element, depth = 0; at && depth < MAX_DEPTH && out.length < MAX_SOURCES; depth += 1) {
      const here = at;
      const found = attempt(() => read(here), null);
      if (found && found.file !== out.at(-1)?.file) out.push(found);
      at = parentOf(at);
    }
    return out;
  }

  /// shadow root の中なら、それを持つ要素。
  const parentOf = (element) => element.parentElement ?? element.getRootNode?.()?.host ?? null;

  /// `element` から外側へ、`read` が1つでも返した最初の要素の答え。
  function nearest(element, read) {
    for (let at = element, depth = 0; at && depth < MAX_DEPTH; depth += 1) {
      const here = at;
      const found = attempt(() => read(here), []);
      if (found.length) return found;
      at = parentOf(at);
    }
    return [];
  }

  /// 選んだ要素のソースの候補を、内側から外側へ。
  function sourcesOf(element, origin) {
    const ways = [
      () => outward(element, attributeSource),
      () => outward(element, svelteSource),
      () => nearest(element, (at) => reactSources(at, origin)),
      () => nearest(element, vueSources),
    ];
    for (const way of ways) {
      const seen = new Set();
      const found = [];
      for (const { file, line, name } of way()) {
        if (file && file.length > MAX_FILE) continue;
        const source = {};
        if (file) source.file = file;
        if (file && Number.isInteger(line) && line > 0) source.line = line;
        if (name) source.name = clip(name, MAX_NAME);
        const key = JSON.stringify(source);
        if (!seen.has(key)) found.push(source);
        seen.add(key);
      }
      if (found.length) return found;
    }
    return [];
  }

  if (typeof window === "undefined") {
    return { readAttribute, frameUrl, fileOfUrl, fileOfStack, sourcesOf };
  }

  // ---- ページの中での動き ----

  document.currentScript?.remove();
  const mark = Symbol.for("deck.preview.inspect");
  // 新しいタブで開いたとき、アプリの中の iframe、同じページで2度動いたときは、何もしない。
  if (window.parent === window || window.parent !== window.top || window[mark]) return;
  window[mark] = true;

  /// 選んでいる。
  let picking = false;
  /// 選び終えたが、同じ押しの続き（click など）がまだ届く。
  let swallowing = 0;
  /// 押し始めた所。
  let pressed = null;
  /// 「選ぶ」と言ってきた相手のオリジン。
  let asker = null;
  let box = null;
  let hiding = 0;
  /// 選んでいる間、中の枠（iframe）に押したことが届かないようにする決まり。要素には手を入れない。
  const shield = attempt(() => {
    const sheet = new CSSStyleSheet();
    sheet.replaceSync("iframe, frame, object, embed { pointer-events: none !important; }");
    return sheet;
  }, null);

  function cover(on) {
    attempt(() => {
      // アプリが前の並びを戻して、これがまた入っても、効かないようにしておく。
      shield.disabled = !on;
      const others = document.adoptedStyleSheets.filter((sheet) => sheet !== shield);
      document.adoptedStyleSheets = on && shield ? [...others, shield] : others;
    });
  }

  /// 片割れのサロゲート（絵文字の半分）は、受ける側が全部を読めなくなるので替える。
  const whole = (text) => Array.from(text, (c) => (/^[\ud800-\udfff]$/.test(c) ? "\ufffd" : c)).join("");
  const post = (message, origin) => {
    const text = JSON.stringify(message, (_, value) => (typeof value === "string" ? whole(value) : value));
    window.parent.postMessage(text, origin);
  };

  function hide() {
    clearTimeout(hiding);
    hiding = 0;
    box?.remove();
    box = null;
  }

  /// `element` を枠で囲む。アプリの要素には手を入れない。
  function outline(element) {
    const rect = element.getBoundingClientRect();
    if (!box) {
      box = document.createElement("div");
      box.setAttribute("aria-hidden", "true");
      const { style } = box;
      style.position = "fixed";
      style.inset = "auto";
      style.margin = "0";
      style.padding = "0";
      style.boxSizing = "border-box";
      style.border = "2px solid #4f8cff";
      style.background = "rgba(79, 140, 255, 0.15)";
      style.pointerEvents = "none";
      style.zIndex = "2147483647";
      style.maxWidth = style.maxHeight = "none";
      document.documentElement.append(box);
      // モーダルの上にも出す。
      attempt(() => {
        box.popover = "manual";
        box.showPopover();
      });
    }
    box.style.left = `${rect.left}px`;
    box.style.top = `${rect.top}px`;
    box.style.width = `${rect.width}px`;
    box.style.height = `${rect.height}px`;
  }

  /// 同じ押しの続き（click など）を、しばらくアプリに渡さない。
  function swallow() {
    clearTimeout(swallowing);
    swallowing = setTimeout(swallowed, SWALLOW_MS);
  }

  function swallowed() {
    clearTimeout(swallowing);
    swallowing = 0;
    if (!picking) cover(false);
  }

  /// 画面のその場所にある、一番内側の要素。
  function elementAt(x, y) {
    // 中の枠そのものは選べるようにする。
    const before = shield?.disabled;
    if (shield) shield.disabled = true;
    try {
      return innermostAt(x, y);
    } finally {
      if (shield) shield.disabled = before;
    }
  }

  function innermostAt(x, y) {
    let found = document.elementFromPoint(x, y);
    for (let depth = 0; found?.shadowRoot && depth < MAX_DEPTH; depth += 1) {
      const inner = found.shadowRoot.elementFromPoint(x, y);
      if (!inner || inner === found) break;
      found = inner;
    }
    return found;
  }

  const FIELDS = "input, textarea, select, [contenteditable], script, style, noscript, template";

  /// 見えている文字。入力欄に書いたものは含めない。
  function textOf(element) {
    if (element.isContentEditable || element.closest(FIELDS)) return "";
    let text = "";
    if (element.querySelector(FIELDS)) {
      const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT);
      while (text.length < MAX_TEXT * 2 && walker.nextNode()) {
        if (!walker.currentNode.parentElement?.closest(FIELDS)) text += ` ${walker.currentNode.data}`;
      }
    } else {
      text = element.innerText ?? element.textContent ?? "";
    }
    return clip(text.slice(0, MAX_TEXT * 8).replace(/\s+/g, " ").trim(), MAX_TEXT);
  }

  /// `element` を指すセレクタ。1つに決まった所で止める。
  function selectorOf(element) {
    const root = element.getRootNode();
    let out = "";
    for (let at = element, depth = 0; at && depth < MAX_DEPTH; at = at.parentElement, depth += 1) {
      const tag = at.localName;
      let part = CSS.escape(tag);
      // フォームの at.id は、名前が id の欄になることがある。
      const id = at.getAttribute("id");
      if (id) {
        part = `#${CSS.escape(id)}`;
      } else if (at.parentElement) {
        const same = Array.from(at.parentElement.children).filter((other) => other.localName === tag);
        if (same.length > 1) part += `:nth-of-type(${same.indexOf(at) + 1})`;
      }
      const next = out ? `${part} > ${out}` : part;
      if (next.length > MAX_SELECTOR) break;
      out = next;
      if (attempt(() => root.querySelectorAll(next).length === 1, false)) break;
    }
    return out;
  }

  function choose(x, y) {
    const element = elementAt(x, y);
    if (!element) return;
    picking = false;
    swallow();
    outline(element);
    hiding = setTimeout(hide, SHOWN_MS);
    post(
      {
        deck_inspect: "picked",
        page: { path: clip(location.pathname, MAX_FILE), title: clip(document.title, MAX_TEXT) },
        element: {
          tag: clip(element.localName, MAX_NAME),
          text: attempt(() => textOf(element), ""),
          selector: attempt(() => selectorOf(element), ""),
        },
        sources: attempt(() => sourcesOf(element, location.origin), []),
      },
      asker,
    );
  }

  function stop() {
    // 押している途中なら、その続きも渡さない。選び終えた押しの続きを飲み込むのも、途中でやめない。
    if (pressed) swallow();
    picking = false;
    pressed = null;
    if (!swallowing) cover(false);
    // 選び終えた枠は、時間がたつと消える。
    if (!hiding) hide();
  }

  function guard(event) {
    if (!picking && !swallowing) return;
    event.stopImmediatePropagation();
    // 触り始めを取り消すと、画面を送れなくなる。離したときだけ取り消して、続く click を起こさない。
    if (event.type !== "touchstart" && event.type !== "touchmove" && event.cancelable) event.preventDefault();
    if (!picking) {
      if (event.type === "click") swallowed();
      return;
    }
    switch (event.type) {
      case "pointerdown":
        pressed = event.isPrimary && event.button === 0 ? { x: event.clientX, y: event.clientY } : null;
        break;
      case "pointercancel":
        pressed = null;
        break;
      case "pointermove":
        if (event.pointerType === "mouse") {
          const under = elementAt(event.clientX, event.clientY);
          if (under) outline(under);
        }
        break;
      case "pointerup": {
        const from = pressed;
        pressed = null;
        if (from && Math.hypot(event.clientX - from.x, event.clientY - from.y) <= MOVED) {
          choose(event.clientX, event.clientY);
        }
        break;
      }
    }
  }

  const PASSIVE = ["touchstart", "touchmove"];
  const HELD = [
    "pointerdown", "pointermove", "pointerup", "pointercancel", "pointerover", "pointerout", "pointerenter", "pointerleave",
    "mousedown", "mousemove", "mouseup", "mouseover", "mouseout", "mouseenter", "mouseleave",
    "touchend", "touchcancel", "click", "dblclick", "auxclick", "contextmenu", "submit", "dragstart",
  ];
  for (const name of PASSIVE) window.addEventListener(name, guard, { capture: true, passive: true });
  for (const name of HELD) window.addEventListener(name, guard, { capture: true, passive: false });
  window.addEventListener("scroll", () => picking && hide(), { capture: true, passive: true });
  window.addEventListener(
    "keydown",
    (event) => {
      if (!picking || event.key !== "Escape" || event.isComposing) return;
      event.preventDefault();
      event.stopImmediatePropagation();
      stop();
      post({ deck_inspect: "picking", on: false }, asker);
    },
    true,
  );
  window.addEventListener(
    "message",
    (event) => {
      if (event.source !== window.parent || typeof event.data !== "string") return;
      const asked = attempt(() => JSON.parse(event.data)?.deck_inspect, null);
      if (asked !== "start" && asked !== "stop") return;
      event.stopImmediatePropagation();
      asker = event.origin;
      if (asked === "start") {
        hide();
        pressed = null;
        picking = true;
        cover(true);
      } else {
        stop();
      }
      post({ deck_inspect: "picking", on: picking }, asker);
    },
    true,
  );
  // 読み込むたびに知らせる（Deck は、選んでいる途中なら start を送り直す）。相手はまだ分からないが、中身はない。
  const ready = () => post({ deck_inspect: "ready" }, "*");
  window.addEventListener("pageshow", (event) => event.persisted && ready());
  ready();
})();
