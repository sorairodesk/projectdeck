//! Deck 自身のプレビュー（#1225）。`.deck/hooks.json` の `preview` が、作業の worktree で起こす。
//!
//! 画面（deck-web）は WASM なので、組み立て直さないとソースの直しが画面に出ない。ここがそこまで受け持つ。
//!
//! - 先に `127.0.0.1:$PORT` で待ち受け、最初の組み立てが済むまでは「組み立て中」の画面を返す（Deck は
//!   3 分でポートが開かないと止める）。
//! - 画面かサーバーのソースが変わったら、debug のビルドで組み立て直して差し替える。失敗したら、
//!   `/web/` にエラーを出す。
//! - `/web/` は組み立てた物を配り、ほかは別のポートの見本のサーバー（deck-service の `dev_server --sample`）へ
//!   中継する。データは作りもので、GitHub にも本物の保存先にも触らない。
//! - いま配っている画面がどの組み立てのものかを [`http::BUILD_PATH`] で返す。
//!
//! 手で動かすとき: `PORT=18790 cargo run -p deck-web --example preview`（`http://127.0.0.1:18790/`）。
//! この道具そのものを直したときは、止めて始め直す。
//!
//! deck-service の example に置くと、待ち受ける前に deck-service の全部を組み立てることになり、3 分に
//! 収まらないので、依存の少ない deck-web に置く。

#[cfg(not(target_arch = "wasm32"))]
mod build;
#[cfg(not(target_arch = "wasm32"))]
mod http;
#[cfg(not(target_arch = "wasm32"))]
mod sources;

#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let port: u16 = std::env::var("PORT")
        .map_err(|_| "PORT（待ち受けるポート）がない")?
        .parse()?;
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))?;
    println!("http://127.0.0.1:{port}/ で待ち受けた。画面を組み立てる");
    let builder = std::sync::Arc::new(build::Builder::new(build::Plan::here()?));
    let working = std::sync::Arc::clone(&builder);
    std::thread::spawn(move || working.run(|| true));
    http::serve(&listener, &builder);
    Ok(())
}

/// WASM 向けの検査（`--all-targets`）で組まれるときの形。動かさない。
#[cfg(target_arch = "wasm32")]
fn main() {}
