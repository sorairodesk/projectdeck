// 作業場所で開くターミナル（#170）の画面。開いたときにだけ読む（src/terminal/loader.js）。
//
//   mount(host, { url, label, maxBytes, notify, notice, gone }) → { connect(), focus(), dispose() }
//
// `host` の中に、端末・鍵の列・確かめの欄を作る。文と一覧とスイッチは view/terminal.rs が持つ。
import { Connection } from "./connection.js";
import { KEYS, Keys } from "./keys.js";
import { openScreen } from "./screen.js";

let styled = null;
/// 端末の部品の見た目を1度だけ読む。
function loadStyle() {
  styled ??= new Promise((done, failed) => {
    const link = document.createElement("link");
    link.rel = "stylesheet";
    link.href = new URL("./wterm/terminal.css", import.meta.url).href;
    link.onload = done;
    link.onerror = () => {
      link.remove();
      styled = null;
      failed(new Error("ターミナルの見た目を読めない"));
    };
    // 画面の色と文字（style.css）で上書きできるように、前に置く。
    document.head.prepend(link);
  });
  return styled;
}

function element(tag, attributes = {}, ...children) {
  const node = document.createElement(tag);
  for (const [name, value] of Object.entries(attributes)) node.setAttribute(name, value);
  node.append(...children);
  return node;
}

/// 貼り付ける前に、中身を見せて確かめるか。最後の改行も、押したとたんに動くので数える。
export function needsConfirm(text) {
  return /[\r\n]/.test(text);
}

/// 貼り付ける文から、端末を操作する記号を除く。改行とタブは残す。
export function cleanPaste(text) {
  return text.replace(/\r\n/g, "\n").replace(/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f-\u009f]/g, "");
}

/// 開いてよいリンクか。
export function openable(href) {
  try {
    return ["http:", "https:"].includes(new URL(href).protocol);
  } catch {
    return false;
  }
}

export async function mount(host, { url, label, maxBytes, notify, notice, gone }) {
  await loadStyle();
  const box = element("div", { class: "terminal-screen", role: "group", "aria-label": label });
  const ask = element("div", { class: "terminal-ask", role: "group", "aria-label": "確かめ", hidden: "" });
  const row = element("div", { class: "terminal-keys", role: "group", "aria-label": "鍵" });
  host.replaceChildren(box, ask, row);

  // 部品の持つ明るい配色を、Deck の配色に合わせて付け外しする（面と文字の色は style.css で決める）。
  const theme = () => box.classList.toggle("theme-light", document.documentElement.dataset.theme === "light");
  const themes = new MutationObserver(theme);
  themes.observe(document.documentElement, { attributeFilter: ["data-theme"] });
  theme();

  let connection = null;
  let keys = null;
  const screen = await openScreen(box, {
    // 自動の返事には、押したままの鍵を掛けない。
    onData: (text) => {
      const typed = keys?.holding() && !text.startsWith("\x1b") ? keys.apply(text) : text;
      connection?.fromScreen(typed);
    },
    onResize: () => connection?.resized(),
  });
  connection = new Connection({ url, screen, notify, notice, gone, maxBytes });

  const buttons = new Map();
  keys = new Keys({
    keyText: screen.keyText,
    send: (text) => connection.type(text),
    changed: () => {
      for (const [key, button] of buttons) {
        if (key.hold) button.setAttribute("aria-pressed", String(keys.held[key.hold]));
      }
    },
  });
  for (const key of KEYS) {
    const button = element("button", { type: "button", "aria-label": key.name }, key.label);
    if (key.hold) button.setAttribute("aria-pressed", "false");
    // 焦点を端末から動かさない（動くと、iPhone の鍵盤が閉じる）。
    button.addEventListener("pointerdown", (event) => event.preventDefault());
    button.addEventListener("click", () => keys.press(key));
    buttons.set(key, button);
    row.append(button);
  }

  /// 中身を見せて確かめる。`act` は「送る」「開く」で動かす。
  const confirm = (question, shown, go) => {
    const back = () => {
      ask.hidden = true;
      ask.replaceChildren();
      screen.focus();
    };
    go.addEventListener("click", back);
    const cancel = element("button", { type: "button" }, "やめる");
    cancel.addEventListener("click", back);
    ask.onkeydown = (event) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      back();
    };
    ask.replaceChildren(
      element("p", {}, question),
      element("pre", { tabindex: "0", "aria-label": "中身" }, shown),
      element("div", { class: "actions" }, go, cancel),
    );
    ask.hidden = false;
    go.focus();
  };

  const paste = (raw) => {
    const text = cleanPaste(raw);
    if (text === "") return;
    if (!needsConfirm(text)) {
      screen.paste(text);
      return;
    }
    const lines = text.replace(/\n$/, "").split("\n").length;
    const go = element("button", { type: "button", class: "primary" }, "送る");
    go.addEventListener("click", () => screen.paste(text));
    confirm(`改行のある文を貼り付けます（${lines} 行）。改行のところでコマンドが動くことがあります。`, text, go);
  };
  // 端末の部品より先に受ける。
  const take = (event, text) => {
    event.preventDefault();
    event.stopImmediatePropagation();
    if (text) paste(text);
  };
  box.addEventListener("paste", (event) => take(event, event.clipboardData?.getData("text/plain")), true);
  box.addEventListener("drop", (event) => take(event, event.dataTransfer?.getData("text/plain")), true);
  box.addEventListener(
    "beforeinput",
    (event) => {
      if (event.inputType === "insertFromPaste" || event.inputType === "insertFromDrop") {
        take(event, event.data ?? event.dataTransfer?.getData("text/plain"));
      }
    },
    true,
  );
  // リンクは、行き先を見せてから開く。ふつうに押したときは、端末の部品に任せる（開かない）。
  const link = (event) => {
    const anchor = event.target instanceof Element ? event.target.closest("a[href]") : null;
    if (!anchor || !(event.ctrlKey || event.metaKey || event.detail === 0 || event.button === 1)) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    if (!openable(anchor.href)) return;
    const go = element(
      "a",
      { class: "button primary", href: anchor.href, target: "_blank", rel: "noopener noreferrer" },
      "開く",
    );
    confirm("ターミナルに出たリンクを開きます。", anchor.href, go);
  };
  box.addEventListener("click", link, true);
  box.addEventListener("auxclick", link, true);

  const wake = () => {
    if (document.visibilityState === "visible") connection.wake();
  };
  const wakes = [
    [document, "visibilitychange"],
    [window, "online"],
    [window, "pageshow"],
  ];
  for (const [target, name] of wakes) target.addEventListener(name, wake);

  connection.connect();
  return {
    connect: () => connection.connect(),
    focus: () => screen.focus(),
    dispose: () => {
      for (const [target, name] of wakes) target.removeEventListener(name, wake);
      themes.disconnect();
      connection.dispose();
      screen.dispose();
      host.replaceChildren();
    },
  };
}
