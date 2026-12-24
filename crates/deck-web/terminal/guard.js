// ターミナル（#170）で、貼り付けとリンクをそのまま通してよいかを決める。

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
