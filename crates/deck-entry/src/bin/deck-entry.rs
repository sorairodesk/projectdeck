//! Deck の入口。使い方: `deck-entry <entry.json>`（欄は `deck_entry::EntryConfig`）

use std::error::Error;
use std::path::Path;

use tokio::signal::unix::{SignalKind, signal};

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [path] = args.as_slice() else {
        return Err("使い方: deck-entry <entry.json>".into());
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
