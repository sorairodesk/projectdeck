// 書類の編集欄。VS Code と同じ編集部品の Monaco Editor を `/web/monaco/vs/` から読み、
// 読めないとき（build.sh で取れなかった、通信が切れた）と、スマホで簡易の編集欄を選んだときは
// textarea にする。書類ごとに model（textarea では本文）を持ち、タブを切り替えると前に出す。
//
// 呼ぶ側（view/vault.rs）とのやりとり：
//   mountDocEditor(host, prefer, onChange(path, text), onSave(), onKind(kind)) → editor
//   editor.open(path, text, language, readonly) / replace(path, text) / close(path) / dispose()
//   prefer は "monaco"・"plain"・"auto"。kind は "loading"・"monaco"・"plain"。

const LOAD_TIMEOUT_MS = 20000;
let monacoPromise = null;

function monacoBase() {
  return new URL("./monaco/vs", document.baseURI).href;
}

// Monaco を1度だけ読む。AMD の読み込み口（loader.js）を足し、editor.main を読む。
function loadMonaco() {
  if (window.monaco && window.monaco.editor) {
    return Promise.resolve(window.monaco);
  }
  if (monacoPromise) {
    return monacoPromise;
  }
  monacoPromise = new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("Monaco の読み込みが時間切れ")), LOAD_TIMEOUT_MS);
    const done = (error, value) => {
      clearTimeout(timer);
      if (error) {
        reject(error);
      } else {
        resolve(value);
      }
    };
    const script = document.createElement("script");
    script.src = monacoBase() + "/loader.js";
    script.onerror = () => done(new Error("Monaco の loader.js を読めない"));
    script.onload = () => {
      try {
        const amd = window.require;
        amd.config({ paths: { vs: monacoBase() } });
        window.MonacoEnvironment = window.MonacoEnvironment || {};
        amd(["vs/editor/editor.main"], () => done(null, window.monaco), (error) => done(error));
      } catch (error) {
        done(error);
      }
    };
    document.head.appendChild(script);
  }).catch((error) => {
    // 次に開いたときにもう一度試せるようにする。
    monacoPromise = null;
    throw error;
  });
  return monacoPromise;
}

// iPhone などの、指で操作する狭い画面か。Monaco は公式にはスマホのブラウザに対応していない。
function isPhone() {
  return window.matchMedia("(pointer: coarse)").matches && !window.matchMedia("(min-width: 900px)").matches;
}

// 書類のエディタの配色（#168）。色は書かず、tokens.css の値を読んで Monaco の配色にする。
// Monaco は `#rrggbb`（`#rrggbbaa`）しか読まないので、`rgb(r g b / a)` は直す。
function cssColor(name) {
  const value = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  if (/^#([0-9a-f]{6}|[0-9a-f]{8})$/i.test(value)) {
    return value;
  }
  const rgb = value.match(/^rgba?\(\s*([\d.]+)[\s,]+([\d.]+)[\s,]+([\d.]+)(?:\s*[,/]\s*([\d.]+)(%?))?\s*\)$/);
  if (!rgb) {
    return null;
  }
  const byte = (n) => Math.round(Math.min(255, Math.max(0, n))).toString(16).padStart(2, "0");
  const alpha = rgb[4] === undefined ? 1 : parseFloat(rgb[4]) / (rgb[5] === "%" ? 100 : 1);
  return "#" + byte(+rgb[1]) + byte(+rgb[2]) + byte(+rgb[3]) + (alpha < 1 ? byte(alpha * 255) : "");
}

// 今の配色（<html data-theme>）の Monaco の配色を作り、その名前を返す。
function deckTheme(monaco) {
  const light = document.documentElement.dataset.theme === "light";
  const name = light ? "deck-light" : "deck-dark";
  const colors = {};
  const put = (key, token) => {
    const color = cssColor(token);
    if (color) {
      colors[key] = color;
    }
  };
  // 簡易の編集欄（.vault-plain）と同じく、カードの面に書く。
  put("editor.background", "--surface-card");
  put("editor.foreground", "--ink");
  put("editorCursor.foreground", "--ink");
  put("editorLineNumber.foreground", "--ink-subtle");
  put("editorLineNumber.activeForeground", "--ink-muted");
  put("editor.lineHighlightBackground", "--surface-control");
  put("editor.lineHighlightBorder", "--surface-control");
  put("editor.selectionBackground", "--accent-line");
  put("editor.inactiveSelectionBackground", "--accent-fill");
  put("editorIndentGuide.background1", "--line");
  put("editorWidget.background", "--surface-side");
  put("editorWidget.border", "--line-strong");
  put("focusBorder", "--accent-line");
  monaco.editor.defineTheme(name, { base: light ? "vs" : "vs-dark", inherit: true, rules: [], colors });
  return name;
}

// 配色を切り替えたら（その他 › この端末の設定 › 配色）、開いているエディタにも当てる。Monaco の配色は
// ページ全体で1つなので、見張りも1つにする。
let themeWatched = false;
function watchTheme(monaco) {
  if (themeWatched) {
    return;
  }
  themeWatched = true;
  new MutationObserver(() => monaco.editor.setTheme(deckTheme(monaco))).observe(document.documentElement, {
    attributes: true,
    attributeFilter: ["data-theme"],
  });
}

// textarea の編集欄。Monaco と同じ口を持つ。
function plainEditor(host, onChange, onSave) {
  const area = document.createElement("textarea");
  area.className = "vault-plain";
  area.spellcheck = false;
  area.setAttribute("autocapitalize", "off");
  area.setAttribute("autocomplete", "off");
  area.setAttribute("aria-label", "書類の本文");
  host.appendChild(area);
  const texts = new Map();
  let current = null;
  area.addEventListener("input", () => {
    if (current !== null) {
      texts.set(current, area.value);
      onChange(current, area.value);
    }
  });
  area.addEventListener("keydown", (event) => {
    if ((event.metaKey || event.ctrlKey) && event.key === "s") {
      event.preventDefault();
      onSave();
    }
  });
  return {
    kind: "plain",
    open(path, text, _language, readonly) {
      if (!texts.has(path)) {
        texts.set(path, text);
      }
      current = path;
      area.value = texts.get(path);
      area.readOnly = readonly;
    },
    replace(path, text) {
      texts.set(path, text);
      if (current === path) {
        area.value = text;
      }
    },
    close(path) {
      texts.delete(path);
      if (current === path) {
        current = null;
        area.value = "";
      }
    },
    dispose() {
      area.remove();
    },
  };
}

function monacoEditor(monaco, host, onChange, onSave) {
  const editor = monaco.editor.create(host, {
    automaticLayout: true,
    theme: deckTheme(monaco),
    wordWrap: "on",
    minimap: { enabled: false },
    // 指で触る広い画面（iPad など）では、入力欄の文字（tokens.css の --text-input）と同じ 16px にする。
    // 16px より小さいと、iOS の Safari が焦点を置いたときに画面を拡大する
    fontSize: window.matchMedia("(pointer: coarse)").matches ? 16 : 14,
    unicodeHighlight: { ambiguousCharacters: false },
    scrollBeyondLastLine: false,
  });
  watchTheme(monaco);
  editor.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyS, () => onSave());
  const models = new Map();
  const views = new Map();
  let current = null;
  let quiet = false;
  editor.onDidChangeModelContent(() => {
    if (current !== null && !quiet) {
      onChange(current, editor.getValue());
    }
  });
  return {
    kind: "monaco",
    open(path, text, language, readonly) {
      if (current !== null) {
        views.set(current, editor.saveViewState());
      }
      let model = models.get(path);
      if (!model) {
        model = monaco.editor.createModel(text, language);
        models.set(path, model);
      }
      current = path;
      quiet = true;
      editor.setModel(model);
      quiet = false;
      editor.updateOptions({ readOnly: readonly });
      const view = views.get(path);
      if (view) {
        editor.restoreViewState(view);
      }
      editor.focus();
    },
    replace(path, text) {
      const model = models.get(path);
      if (model && model.getValue() !== text) {
        quiet = current === path;
        model.setValue(text);
        quiet = false;
      }
    },
    close(path) {
      const model = models.get(path);
      if (current === path) {
        current = null;
        editor.setModel(null);
      }
      if (model) {
        model.dispose();
      }
      models.delete(path);
      views.delete(path);
    },
    dispose() {
      editor.dispose();
      for (const model of models.values()) {
        model.dispose();
      }
      models.clear();
    },
  };
}

export function mountDocEditor(host, prefer, onChange, onSave, onKind) {
  // 読み込みのあいだの操作は覚えておき、編集欄ができたら同じ順に流す。
  const pending = [];
  let inner = null;
  let disposed = false;
  const call = (op, args) => {
    if (disposed) {
      return;
    }
    if (inner) {
      inner[op](...args);
    } else {
      pending.push([op, args]);
    }
  };
  const settle = (made) => {
    if (disposed) {
      made.dispose();
      return;
    }
    inner = made;
    for (const [op, args] of pending) {
      inner[op](...args);
    }
    pending.length = 0;
    onKind(inner.kind);
  };
  const usePlain = prefer === "plain" || (prefer !== "monaco" && isPhone());
  onKind("loading");
  if (usePlain) {
    settle(plainEditor(host, onChange, onSave));
  } else {
    const frame = document.createElement("div");
    frame.className = "vault-monaco";
    host.appendChild(frame);
    loadMonaco()
      // 作るところで失敗しても（古いブラウザなど）、簡易の編集欄に落とす。
      .then((monaco) => settle(monacoEditor(monaco, frame, onChange, onSave)))
      .catch((error) => {
        if (inner || disposed) {
          return;
        }
        console.warn("書類の編集欄：Monaco を読めないので簡易の編集欄にする", error);
        frame.remove();
        settle(plainEditor(host, onChange, onSave));
      });
  }
  return {
    open(path, text, language, readonly) {
      call("open", [path, text, language, readonly]);
    },
    replace(path, text) {
      call("replace", [path, text]);
    },
    close(path) {
      call("close", [path]);
    },
    dispose() {
      if (inner) {
        inner.dispose();
      }
      disposed = true;
      pending.length = 0;
    },
  };
}
