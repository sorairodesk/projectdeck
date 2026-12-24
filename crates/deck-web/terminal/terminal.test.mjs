// 端末の画面（#170）の、ブラウザのいらない部分の試験：`node --test crates/deck-web/terminal/terminal.test.mjs`。
// 部品（@wterm/dom）を通した分は a11y-browser/terminal.mjs で見る。
import assert from "node:assert/strict";
import test, { mock } from "node:test";

import { Connection, INPUT_MAX, INPUT_WAITING, inputPieces, isStringReply } from "./connection.js";
import { KEYS, Keys } from "./keys.js";

const settle = async () => {
  for (let n = 0; n < 10; n += 1) await Promise.resolve();
};

/// 偽物の WebSocket と画面でつないだもの。
function setup({ gone = async () => false, maxBytes = null } = {}) {
  const sockets = [];
  class Socket {
    readyState = 0;
    bufferedAmount = 0;
    sent = [];
    constructor(url) {
      this.url = url;
      sockets.push(this);
    }
    send(data) {
      this.sent.push(typeof data === "string" ? JSON.parse(data) : new TextDecoder().decode(data));
    }
    close() {
      this.readyState = 3;
      this.closed = true;
    }
    open() {
      this.readyState = 1;
      this.onopen({});
    }
    say(message) {
      this.onmessage({ data: JSON.stringify(message) });
    }
    output(at, text) {
      const bytes = new TextEncoder().encode(text);
      const data = new ArrayBuffer(8 + bytes.length);
      new DataView(data).setBigUint64(0, BigInt(at));
      new Uint8Array(data, 8).set(bytes);
      this.onmessage({ data });
    }
    lose() {
      this.readyState = 3;
      this.onclose({});
    }
    async replayed(position = 0, restart = true) {
      this.open();
      this.say({ type: "ready", terminal: {} });
      this.say({ type: "replay_start", position, restart });
      this.say({ type: "replay_end" });
      await settle();
    }
  }
  const screen = {
    shown: "",
    resets: 0,
    cols: 100,
    rows: 30,
    write: (bytes) => (screen.shown += new TextDecoder().decode(bytes)),
    reset: () => {
      screen.resets += 1;
      screen.shown = "";
    },
    settled: () => Promise.resolve(),
    size: () => ({ cols: screen.cols, rows: screen.rows }),
  };
  const states = [];
  const notices = [];
  const connection = new Connection({
    url: "ws://deck/io",
    screen,
    notify: (state) => states.push(state),
    notice: (notice) => notices.push(notice),
    gone,
    maxBytes,
    WebSocket: Socket,
  });
  return { connection, screen, sockets, states, notices, kinds: () => states.map(({ kind }) => kind) };
}

test("文字の途中で分けない", () => {
  const text = "あ".repeat(INPUT_MAX);
  const pieces = inputPieces(text);
  assert.ok(pieces.every((piece) => piece.length <= INPUT_MAX && piece.length % 3 === 0));
  assert.equal(pieces.map((piece) => new TextDecoder().decode(piece)).join(""), text);
  assert.deepEqual(inputPieces(""), []);
});

test("文字列を含みうる自動の返事だけを捨てる", () => {
  for (const reply of ["\x1b]11;rgb:00/00/00\x07", "\x1bP1$r0m\x1b\\", "\x1b_x\x1b\\", "\x1b^x\x1b\\", "\x1bXx\x1b\\"]) {
    assert.ok(isStringReply(reply), JSON.stringify(reply));
  }
  for (const typed of ["\x1b]", "\x1bP", "\x1b[A", "\x1b[1;1R", "\x1b", "a", "あい", "\x1b[200~]\x1b[201~"]) {
    assert.ok(!isStringReply(typed), JSON.stringify(typed));
  }
});

test("初めてつなぐと、溜めた分のあとに大きさを送って、打てるようになる", async () => {
  const { connection, sockets, screen, kinds } = setup({ maxBytes: 32768 });
  connection.connect();
  const [socket] = sockets;
  assert.equal(socket.binaryType, "arraybuffer");
  socket.open();
  assert.deepEqual(socket.sent, [{ type: "attach", max_bytes: 32768 }]);
  socket.say({ type: "ready", terminal: {} });
  socket.say({ type: "replay_start", position: 40, restart: true });
  socket.output(40, "$ ");
  assert.equal(connection.type("x"), false);
  assert.equal(connection.fromScreen("\x1b[1;1R"), false);
  connection.sendSize();
  socket.say({ type: "replay_end" });
  // 描き終わるまでは、まだ打てない。
  assert.equal(connection.type("x"), false);
  assert.deepEqual(kinds(), ["connecting"]);
  await settle();
  assert.deepEqual(kinds(), ["connecting", "live"]);
  assert.equal(screen.shown, "$ ");
  assert.equal(screen.resets, 0);
  assert.ok(connection.type("ls\r"));
  assert.deepEqual(socket.sent.slice(1), [{ type: "ack", position: 42 }, { type: "resize", cols: 100, rows: 30 }, "ls\r"]);
  connection.dispose();
  assert.ok(socket.closed);
});

test("打った文字は送り、文字列の返事は送らない", async () => {
  const { connection, sockets } = setup();
  connection.connect();
  await sockets[0].replayed();
  sockets[0].sent = [];
  assert.ok(connection.fromScreen("\x1b[1;1R"));
  assert.ok(connection.fromScreen("\x1b]"));
  assert.ok(!connection.fromScreen("\x1b]11;rgb:0/0/0\x07"));
  assert.deepEqual(sockets[0].sent, ["\x1b[1;1R", "\x1b]"]);
  // 溜まりすぎていれば受けない。
  sockets[0].bufferedAmount = INPUT_WAITING;
  assert.equal(connection.type("a"), false);
  assert.equal(sockets[0].sent.length, 2);
  connection.dispose();
});

test("受け取った返事をまとめ、多ければ待たない", async () => {
  mock.timers.enable({ apis: ["setTimeout"] });
  try {
    const { connection, sockets } = setup();
    connection.connect();
    const [socket] = sockets;
    await socket.replayed();
    socket.sent = [];
    socket.output(0, "a");
    socket.output(1, "b");
    assert.deepEqual(socket.sent, []);
    mock.timers.tick(50);
    assert.deepEqual(socket.sent, [{ type: "ack", position: 2 }]);
    socket.output(2, "c".repeat(64 * 1024));
    assert.deepEqual(socket.sent.at(-1), { type: "ack", position: 2 + 64 * 1024 });
    connection.dispose();
  } finally {
    mock.timers.reset();
  }
});

test("大きさの変更はまとめ、同じなら送らない", async () => {
  mock.timers.enable({ apis: ["setTimeout"] });
  try {
    const { connection, sockets, screen } = setup();
    connection.connect();
    const [socket] = sockets;
    await socket.replayed();
    socket.sent = [];
    connection.resized();
    mock.timers.tick(100);
    assert.deepEqual(socket.sent, []);
    screen.cols = 50;
    connection.resized();
    screen.cols = 40;
    connection.resized();
    mock.timers.tick(100);
    assert.deepEqual(socket.sent, [{ type: "resize", cols: 40, rows: 30 }]);
    connection.dispose();
  } finally {
    mock.timers.reset();
  }
});

test("切れたら続きからつなぎ直し、続かなければ消して描き直す", async () => {
  mock.timers.enable({ apis: ["setTimeout"] });
  try {
    const { connection, sockets, screen, kinds } = setup();
    connection.connect();
    await sockets[0].replayed();
    sockets[0].output(0, "one");
    sockets[0].lose();
    await settle();
    assert.equal(connection.type("x"), false);
    mock.timers.tick(499);
    assert.equal(sockets.length, 1);
    mock.timers.tick(1);
    assert.equal(sockets.length, 2);
    sockets[1].open();
    assert.deepEqual(sockets[1].sent, [{ type: "attach", after: 3 }]);
    sockets[1].say({ type: "replay_start", position: 3, restart: false });
    sockets[1].output(3, " two");
    sockets[1].say({ type: "replay_end" });
    await settle();
    assert.equal(screen.shown, "one two");
    assert.deepEqual(kinds(), ["connecting", "live", "waiting", "connecting", "live"]);
    // つなぎ直すたびに、大きさを送り直す。
    assert.deepEqual(sockets[1].sent.at(-1), { type: "resize", cols: 100, rows: 30 });
    sockets[1].lose();
    await settle();
    mock.timers.tick(500);
    await sockets[2].replayed(900, true);
    assert.equal(screen.resets, 1);
    assert.equal(connection.position, 900);
    connection.dispose();
  } finally {
    mock.timers.reset();
  }
});

test("続けて失敗したら間をあけ、見えたらすぐつなぐ", async () => {
  mock.timers.enable({ apis: ["setTimeout"] });
  try {
    const { connection, sockets } = setup({ gone: async () => Promise.reject(new Error("届かない")) });
    connection.connect();
    const waits = [500, 1000, 2000, 4000, 8000, 8000];
    for (const [n, wait] of waits.entries()) {
      sockets[n].lose();
      await settle();
      mock.timers.tick(wait - 1);
      assert.equal(sockets.length, n + 1);
      mock.timers.tick(1);
      assert.equal(sockets.length, n + 2);
    }
    sockets.at(-1).lose();
    await settle();
    connection.wake();
    assert.equal(sockets.length, waits.length + 2);
    connection.wake();
    assert.equal(sockets.length, waits.length + 2);
    connection.dispose();
  } finally {
    mock.timers.reset();
  }
});

test("もう無い端末には、つなぎ直さない", async () => {
  const { connection, sockets, states } = setup({ gone: async () => true });
  connection.connect();
  sockets[0].lose();
  await settle();
  assert.deepEqual(states.at(-1), { kind: "closed", reason: "gone", code: null });
  connection.connect();
  assert.equal(sockets.length, 1);
});

test("ほかの画面に取られたら、押すまでつなぎ直さない", async () => {
  mock.timers.enable({ apis: ["setTimeout"] });
  try {
    const { connection, sockets, kinds } = setup();
    connection.connect();
    await sockets[0].replayed();
    sockets[0].say({ type: "taken" });
    sockets[0].lose();
    await settle();
    mock.timers.tick(60_000);
    connection.wake();
    assert.equal(sockets.length, 1);
    assert.deepEqual(kinds(), ["connecting", "live", "taken"]);
    connection.connect();
    assert.equal(sockets.length, 2);
    connection.dispose();
  } finally {
    mock.timers.reset();
  }
});

test("閉じたわけと知らせを渡し、知らない文は読み飛ばす", async () => {
  const { connection, sockets, states, notices } = setup();
  connection.connect();
  await sockets[0].replayed();
  sockets[0].say({ type: "later" });
  sockets[0].say({ type: "notice", reason: "idle", seconds: 120 });
  sockets[0].say({ type: "closed", reason: "shell", code: 3 });
  sockets[0].lose();
  await settle();
  assert.deepEqual(notices, [{ reason: "idle", seconds: 120 }]);
  assert.deepEqual(states.at(-1), { kind: "closed", reason: "shell", code: 3 });
  assert.equal(sockets.length, 1);
});

test("押したままの Ctrl は、次の1文字だけに掛かる", () => {
  const sent = [];
  let changes = 0;
  const keys = new Keys({
    keyText: (key) => `<${key.ctrlKey ? "C-" : ""}${key.altKey ? "A-" : ""}${key.key}>`,
    send: (text) => sent.push(text),
    changed: () => (changes += 1),
  });
  const key = (label) => KEYS.find((one) => one.label === label);
  assert.equal(keys.apply("a"), "a");
  keys.press(key("Ctrl"));
  assert.ok(keys.holding());
  assert.equal(keys.apply("r"), "<C-r>");
  assert.equal(keys.apply("r"), "r");
  // もう1度押すと放す。
  keys.press(key("Alt"));
  keys.press(key("Alt"));
  assert.ok(!keys.holding());
  // 変換した日本語と改行には掛けない。
  keys.press(key("Ctrl"));
  assert.equal(keys.apply("日本"), "日本");
  keys.press(key("Ctrl"));
  assert.equal(keys.apply("\r"), "\r");
  assert.ok(!keys.holding());
  keys.press(key("Alt"));
  keys.press(key("←"));
  keys.press(key("^C"));
  keys.press(key("|"));
  keys.press(key("Ctrl"));
  keys.press(key("/"));
  assert.deepEqual(sent, ["<A-ArrowLeft>", "<C-c>", "|", "<C-/>"]);
  assert.ok(changes > 0);
});
