// 作業場所で開くターミナル（#170）の、サービスとのやりとり。画面の部品（screen.js）とは決めた口だけで話す。
// 文の形は crates/deck-api/src/terminal.rs、決まりは docs/security.md の「作業場所で開くターミナル」。
//
// screen：write(bytes)（描く。同期）/ reset()（消す）/ settled()（描き終わりを待つ Promise）/ size()（{cols, rows}）
// notify(state)：state.kind は次のどれか。
//   "connecting"（つないでいる）・"live"（つながった）・"waiting"（切れた。自動でつなぎ直す）・
//   "taken"（ほかの画面がつないだ。押すまでつなぎ直さない）・"closed"（reason・code。もう使えない）
// notice({reason, seconds})：もうすぐ閉じる。

/// 1回に送れる、打った文字の量（TERMINAL_INPUT_MAX_BYTES）。
export const INPUT_MAX = 64 * 1024;
/// まだ送れていない文字が、これより多ければ受けない。サービスは 1MB で切る。
export const INPUT_WAITING = 512 * 1024;
/// 受け取った返事をまとめる間と、待たずに返す量。返事が遅れると、サービスは出力を止める。
const ACK_MS = 50;
const ACK_BYTES = 64 * 1024;
/// 窓の大きさの変更をまとめる間。
const RESIZE_MS = 100;
/// つなぎ直すまで。続けて失敗したら、間をあける。
const RETRY_MS = [500, 1000, 2000, 4000, 8000];
/// つなぎ終わる前に、届く文がこの間なければ、切れたとみなす。つないだあとは、サービスの ping がブラウザの JS
/// からは見えないので、使わない。
const CONNECT_MS = 15_000;
/// これより長く離れていた（PC が眠っていた、通信がなかった）あとは、ほかの画面が使っていれば取り返さない。
/// サービスは、返事のない画面を45秒で切るので、自分の古いつながりを見間違えることもない。
const AWAY_MS = 90_000;
/// 起きているかを見る間隔。隠れた画面のタイマーは、ブラウザが1分に1回まで遅らせる。
const BEAT_MS = 10_000;

const encoder = new TextEncoder();

/// 端末の部品が自動で返す返事のうち、シェルに打ち込まれると困る、文字列を含みうるもの（OSC・DCS など）か。
/// 2文字だけのものは、Alt+] と Alt+Shift+P などの、打った文字。
export function isStringReply(text) {
  return text.length > 2 && text[0] === "\x1b" && "]P_^X".includes(text[1]);
}

/// `text` を UTF-8 で、1回に送れる量ごとに分ける。文字の途中では分けない。
export function inputPieces(text, max = INPUT_MAX) {
  const bytes = encoder.encode(text);
  const pieces = [];
  for (let start = 0; start < bytes.length; ) {
    let end = Math.min(start + max, bytes.length);
    // 0b10…… は文字の続き。
    while (end < bytes.length && end > start + 1 && (bytes[end] & 0xc0) === 0x80) end -= 1;
    pieces.push(bytes.subarray(start, end));
    start = end;
  }
  return pieces;
}

export class Connection {
  /// `look()` は、端末がもう無いか（`gone`）、どれかの画面がつながっているか（`connected`）の Promise を返す
  /// （つなげなかったわけは、WebSocket からは分からないため）。
  constructor({ url, screen, notify, notice, look, maxBytes = null, WebSocket = globalThis.WebSocket }) {
    Object.assign(this, { url, screen, notify, notice, look, maxBytes, WebSocket });
    this.socket = null;
    this.state = "idle";
    /// 描いた出力の次の位置。まだ何も描いていなければ null。
    this.position = null;
    this.acked = 0;
    this.ackTimer = null;
    this.resizeTimer = null;
    this.retryTimer = null;
    this.connectTimer = null;
    this.failures = 0;
    /// 長く離れていて、こちらから切ったところ。
    this.leaving = false;
    /// 流し直しの間は、画面から何も送らない。
    this.replaying = false;
    /// 流し直しの番号。描き終わりを待つ間に、次の流し直しが始まったかを見る。
    this.replay = 0;
    this.sent = null;
    this.disposed = false;
    /// 使えていた最後の時刻。間があいたら、つながり直すまで進めない。
    this.aliveAt = Date.now();
    this.beat = setInterval(() => {
      if (this.state === "live" && !this.away()) this.aliveAt = Date.now();
    }, BEAT_MS);
  }

  away() {
    return Date.now() - this.aliveAt >= AWAY_MS;
  }

  set(kind, more = {}) {
    this.state = kind;
    this.notify({ kind, ...more });
  }

  /// つなぐ。切れたあと・ほかの画面に取られたあとに、押して呼んでもよい。
  connect() {
    if (this.disposed || this.state === "closed" || this.socket) return;
    clearTimeout(this.retryTimer);
    this.retryTimer = null;
    this.leaving = false;
    this.set("connecting");
    this.replaying = true;
    const socket = new this.WebSocket(this.url);
    this.socket = socket;
    socket.binaryType = "arraybuffer";
    const ours = (act) => (event) => {
      if (this.socket === socket) act(event);
    };
    this.waitToConnect(socket);
    socket.onopen = ours(() => {
      const attach = { type: "attach" };
      if (this.position !== null) attach.after = this.position;
      if (this.maxBytes !== null) attach.max_bytes = this.maxBytes;
      this.say(attach);
    });
    socket.onmessage = ours(({ data }) => {
      if (this.connectTimer !== null) this.waitToConnect(socket);
      // 眠る前の分があとから届いても、生きていたとみなす（取り返しても、相手は押せば戻せる）。
      this.aliveAt = Date.now();
      if (typeof data === "string") this.hear(JSON.parse(data));
      else this.output(data);
    });
    socket.onclose = ours(() => this.lost());
  }

  /// 固まったら切る。閉じる手続きも届かないことがあるので、閉じ終わるのは待たない。
  waitToConnect(socket) {
    clearTimeout(this.connectTimer);
    this.connectTimer = setTimeout(() => {
      if (this.socket === socket) this.lost();
    }, CONNECT_MS);
  }

  say(message) {
    if (this.socket?.readyState === 1) this.socket.send(JSON.stringify(message));
  }

  hear(message) {
    switch (message.type) {
      case "replay_start":
        this.replaying = true;
        if (message.restart && this.position !== null) this.screen.reset();
        this.position = message.position;
        break;
      case "replay_end": {
        const replay = ++this.replay;
        const socket = this.socket;
        clearTimeout(this.connectTimer);
        this.connectTimer = null;
        this.failures = 0;
        this.ack();
        // 溜めてあった問い合わせへの返事は、描き終わるまで出てくることがある。
        this.screen.settled().then(() => {
          if (this.replay !== replay || this.socket !== socket) return;
          this.replaying = false;
          this.sent = null;
          this.sendSize();
          this.aliveAt = Date.now();
          this.set("live");
        });
        break;
      }
      case "notice":
        this.notice({ reason: message.reason, seconds: message.seconds });
        break;
      case "taken":
        this.drop();
        this.set("taken");
        break;
      case "closed":
        this.drop();
        this.set("closed", { reason: message.reason, code: message.code ?? null });
        break;
      default:
      // 知らない文は読み飛ばす（新しい版のサービス）。
    }
  }

  output(data) {
    const at = Number(new DataView(data).getBigUint64(0));
    const bytes = new Uint8Array(data, 8);
    this.position = at + bytes.length;
    this.screen.write(bytes);
    if (this.position - this.acked >= ACK_BYTES) this.ack();
    else this.ackTimer ??= setTimeout(() => this.ack(), ACK_MS);
  }

  ack() {
    clearTimeout(this.ackTimer);
    this.ackTimer = null;
    if (this.position === null) return;
    this.acked = this.position;
    this.say({ type: "ack", position: this.position });
  }

  /// 打つ。つながっていないか、流し直しの間なら捨てて `false`。
  type(text) {
    if (this.state !== "live" || this.replaying || text === "") return false;
    const pieces = inputPieces(text);
    const size = pieces.reduce((sum, piece) => sum + piece.length, 0);
    if (this.socket.bufferedAmount + size > INPUT_WAITING) return false;
    for (const piece of pieces) this.socket.send(piece);
    return true;
  }

  /// 端末の部品が出したもの（打った文字か、自動の返事）。
  fromScreen(text) {
    return isStringReply(text) ? false : this.type(text);
  }

  resized() {
    this.resizeTimer ??= setTimeout(() => {
      this.resizeTimer = null;
      this.sendSize();
    }, RESIZE_MS);
  }

  sendSize() {
    if (this.replaying) return;
    const { cols, rows } = this.screen.size();
    const size = `${cols}x${rows}`;
    if (size === this.sent) return;
    this.sent = size;
    this.say({ type: "resize", cols, rows });
  }

  /// 切れた。間をあけて、つなぎ直す。
  lost() {
    this.drop();
    this.set("waiting");
    const delay = RETRY_MS[Math.min(this.failures, RETRY_MS.length - 1)];
    this.failures += 1;
    this.retryTimer = setTimeout(() => this.retry(), delay);
  }

  /// 端末が残っていて、ほかの画面から取ることにならなければ、つなぎ直す。
  async retry() {
    clearTimeout(this.retryTimer);
    this.retryTimer = null;
    this.leaving = false;
    let found = { gone: false, connected: false };
    try {
      found = await this.look();
    } catch {
      // サービスに届かないだけなら、つなぎ直しを続ける。
    }
    if (this.disposed || this.state !== "waiting") return;
    if (found.gone) this.set("closed", { reason: "gone", code: null });
    else if (found.connected && this.away()) this.set("taken");
    else this.connect();
  }

  /// 画面が見えた・通信が戻った。待っていれば、すぐつなぐ。長く離れていたら、つながって見えても切れている
  /// ことがあるので、続きからつなぎ直す。
  wake() {
    if (this.state === "live" && this.away()) {
      // 切ったことがサービスに届くのを待ってから確かめる（自分のつながりを、ほかの画面と見間違えない）。
      // 戻った知らせは続けて来るので、この待ちは縮めない。
      this.lost();
      this.leaving = true;
      return;
    }
    if (this.state !== "waiting" || this.retryTimer === null || this.leaving) return;
    this.failures = 0;
    this.retry();
  }

  drop() {
    for (const timer of ["ackTimer", "resizeTimer", "retryTimer", "connectTimer"]) {
      clearTimeout(this[timer]);
      this[timer] = null;
    }
    const socket = this.socket;
    this.socket = null;
    this.replaying = true;
    socket?.close();
  }

  dispose() {
    this.disposed = true;
    clearInterval(this.beat);
    this.drop();
  }
}
