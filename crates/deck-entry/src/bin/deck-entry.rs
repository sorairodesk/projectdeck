//! Deck の入口。使い方: `deck-entry <entry.json>`（欄は `deck_entry::EntryConfig`）、
//! `deck-entry --features`（この入口が読める形の名前を出す。deckctl が使う）

use std::error::Error;
use std::path::Path;

use tokio::signal::unix::{SignalKind, signal};

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    // deckctl が、active.json に proxy_targets を書いてよいかを見る（#148）。古い入口はこの引数を設定の
    // ファイルの名前として読み、読めずに 0 以外で終わる。
    if args.len() == 1 && args[0] == "--features" {
        println!("{}", deck_entry::PROXY_V1_FEATURE);
        return Ok(());
    }
    let [path] = args.as_slice() else {
        return Err("使い方: deck-entry <entry.json>、deck-entry --features".into());
    };
    let config = deck_entry::EntryConfig::load(Path::new(path))?;
    let hold = config.hold();
    let listeners = deck_entry::bind_all(&config).await?;
    for (listen, listener) in listeners {
        println!("deck-entry: {} → {}", listen.bind, listen.target);
        tokio::spawn(deck_entry::serve(
            listener,
            listen.target,
            config.active_file.clone(),
            hold,
        ));
    }
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    tokio::select! {
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }
    println!("deck-entry: 止める");
    Ok(())
}
