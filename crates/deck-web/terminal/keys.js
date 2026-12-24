// 指で触る画面のための、鍵の列（Esc・Ctrl・矢印など、iPhone の鍵盤にないもの）。

/// 並べる鍵。`key` は KeyboardEvent.key の名前、`text` はそのまま打つ文字、`hold` は次の1文字に掛ける鍵。
export const KEYS = [
  { label: "Esc", name: "Escape", key: "Escape" },
  { label: "Tab", name: "Tab", key: "Tab" },
  { label: "Ctrl", name: "Ctrl（次の1文字に掛ける）", hold: "ctrlKey" },
  { label: "Alt", name: "Alt（次の1文字に掛ける）", hold: "altKey" },
  { label: "^C", name: "Ctrl と C（止める）", key: "c", ctrlKey: true },
  { label: "←", name: "左", key: "ArrowLeft" },
  { label: "↓", name: "下", key: "ArrowDown" },
  { label: "↑", name: "上", key: "ArrowUp" },
  { label: "→", name: "右", key: "ArrowRight" },
  { label: "|", name: "縦棒", text: "|" },
  { label: "/", name: "スラッシュ", text: "/" },
  { label: "-", name: "ハイフン", text: "-" },
  { label: "~", name: "チルダ", text: "~" },
];

/// 鍵の列の中身。押したままの Ctrl・Alt を覚え、次に打った1文字に掛ける。
export class Keys {
  /// `keyText(key)` は鍵を端末に送る形にする。`send(text)` は送る。`changed()` は、押したままの鍵が変わった。
  constructor({ keyText, send, changed }) {
    Object.assign(this, { keyText, send, changed });
    this.held = { ctrlKey: false, altKey: false };
  }

  holding() {
    return this.held.ctrlKey || this.held.altKey;
  }

  release() {
    const held = this.held;
    this.held = { ctrlKey: false, altKey: false };
    this.changed();
    return held;
  }

  press(key) {
    if (key.hold) {
      this.held = { ...this.held, [key.hold]: !this.held[key.hold] };
      this.changed();
      return;
    }
    const held = this.holding() ? this.release() : {};
    const wanted = { key: key.key ?? key.text, ctrlKey: key.ctrlKey ?? false, ...pressed(held) };
    const text = key.text && !wanted.ctrlKey && !wanted.altKey ? key.text : this.keyText(wanted);
    if (text) this.send(text);
  }

  /// 鍵盤で打った文字に、押したままの鍵を掛ける。1文字でなければ（変換した日本語など）、掛けずに放す。
  apply(text) {
    if (!this.holding()) return text;
    const held = this.release();
    if ([...text].length !== 1 || text < " ") return text;
    return this.keyText({ key: text, ...pressed(held) }) ?? text;
  }
}

/// 押している鍵だけを残す。
function pressed(held) {
  return Object.fromEntries(Object.entries(held).filter(([, on]) => on));
}
