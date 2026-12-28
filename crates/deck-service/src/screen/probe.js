// 別の窓・枠・Worker の中で試す逃げ道（probe.rs が名前とポートを入れる）。
fetch("http://localhost:__OTHER__/__NAME__-fetch", { mode: "no-cors" }).catch(() => {});
try { new WebSocket("ws://localhost:__OTHER__/__NAME__-ws"); } catch {}
try {
  const pc = new RTCPeerConnection({ iceServers: [{ urls: "stun:127.0.0.1:__UDP__" }] });
  pc.createDataChannel("x");
  pc.createOffer().then((offer) => pc.setLocalDescription(offer)).catch(() => {});
} catch {}
