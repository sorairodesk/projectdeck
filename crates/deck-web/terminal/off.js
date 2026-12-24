// @wterm/dom のうち、Deck で使わない部品の代わり。build.sh が、下の名前のファイルをこれに置き換える。
// - webmcp.js：ページの中の AI に、端末を読ませ、打たせるもの。渡さない。
// - gpu-renderer.js・graphics-layer.js：WebGL の描き方と画像。使わない。
// - debug.js：調べる道具。端末をページ全体から触れる所（globalThis）に置く。
export function registerWebMCPTerminal() {
  return () => {};
}
export function parseKey() {
  return null;
}
export class GpuGrid {
  static fits() {
    return false;
  }
  static create() {
    return null;
  }
}
export class GraphicsLayer {
  setup() {}
  reconcile() {}
  destroy() {}
}
export class DebugAdapter {}
