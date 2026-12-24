// 作業場所で開くターミナル（#170）の画面を、開いたときにだけ `/web/terminal/` から読む。
// このファイルは最初に読む分に入るので、ここには読み込みだけを置く。

export function terminalUrl(id) {
  const url = new URL(`/v2/terminals/${encodeURIComponent(id)}/io`, location.href);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  return url.href;
}

// 端末がもう無いか。サービスに届かなければ失敗にする（つなぎ直しを続ける）。
async function gone(id) {
  const response = await fetch("/v2/terminals", { headers: { "x-deck-screen": "terminal" } });
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  const { terminals } = await response.json();
  return !terminals.some((terminal) => terminal.id === id);
}

export async function mountTerminal(host, id, label, maxBytes, notify, notice) {
  const { mount } = await import(new URL("./terminal/index.js", document.baseURI).href);
  return mount(host, {
    url: terminalUrl(id),
    label,
    maxBytes: maxBytes ?? null,
    notify: ({ kind, reason, code }) => notify(kind, reason ?? "", code ?? undefined),
    notice: ({ reason, seconds }) => notice(reason, seconds),
    gone: () => gone(id),
  });
}
