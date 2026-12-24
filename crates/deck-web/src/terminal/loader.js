// 作業場所で開くターミナル（#170）の画面を、開いたときにだけ `/web/terminal/` から読む。
// このファイルは最初に読む分に入るので、ここには読み込みだけを置く。

export function terminalUrl(id) {
  const url = new URL(`/v2/terminals/${encodeURIComponent(id)}/io`, location.href);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  return url.href;
}

// 端末が残っているか、画面がつながっているか。サービスに届かなければ失敗にする（つなぎ直しを続ける）。
async function look(id) {
  const response = await fetch("/v2/terminals", {
    headers: { "x-deck-screen": "terminal" },
    signal: AbortSignal.timeout(10_000),
  });
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  const { terminals } = await response.json();
  const found = terminals.find((terminal) => terminal.id === id);
  return { gone: !found, connected: found?.connected ?? false };
}

export async function mountTerminal(host, id, label, maxBytes, notify, notice) {
  const { mount } = await import(new URL("./terminal/index.js", document.baseURI).href);
  return mount(host, {
    url: terminalUrl(id),
    label,
    maxBytes: maxBytes ?? null,
    notify: ({ kind, reason, code }) => notify(kind, reason ?? "", code ?? undefined),
    notice: ({ reason, seconds }) => notice(reason, seconds),
    look: () => look(id),
  });
}
