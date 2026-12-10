//! 入口を本物の TCP で動かし、版の切り替えと、切り替えの間の待たせを確かめる。

use std::path::Path;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// 受けた接続に自分の名前を返す、版の代わり。
async fn version(name: &'static str, listener: TcpListener) {
    loop {
        let (mut stream, _) = listener.accept().await.unwrap();
        tokio::spawn(async move {
            let mut buf = [0u8; 4];
            stream.read_exact(&mut buf).await.unwrap();
            stream.write_all(name.as_bytes()).await.unwrap();
        });
    }
}

fn write_active(file: &Path, version: &str, api: std::net::SocketAddr) {
    // 書き換えの途中を読ませないよう、道具と同じく別のファイルに書いてから置き換える。
    let tmp = file.with_extension("tmp");
    std::fs::write(
        &tmp,
        format!(r#"{{"version": "{version}", "targets": {{"api": "{api}"}}}}"#),
    )
    .unwrap();
    std::fs::rename(tmp, file).unwrap();
}

async fn ask(entry: std::net::SocketAddr) -> String {
    let mut stream = TcpStream::connect(entry).await.unwrap();
    stream.write_all(b"ping").await.unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    answer
}

#[tokio::test]
async fn switching_the_active_file_moves_new_connections() {
    let dir = tempfile::tempdir().unwrap();
    let active = dir.path().join("active.json");
    let blue = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let green = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (blue_addr, green_addr) = (blue.local_addr().unwrap(), green.local_addr().unwrap());
    tokio::spawn(version("blue", blue));
    tokio::spawn(version("gren", green));

    let entry = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let entry_addr = entry.local_addr().unwrap();
    write_active(&active, "v1", blue_addr);
    tokio::spawn(deck_entry::serve(
        entry,
        "api".into(),
        active.clone(),
        Duration::from_secs(5),
    ));

    assert_eq!(ask(entry_addr).await, "blue");
    write_active(&active, "v2", green_addr);
    assert_eq!(ask(entry_addr).await, "gren");
    // 戻すのも同じ。
    write_active(&active, "v1", blue_addr);
    assert_eq!(ask(entry_addr).await, "blue");
}

#[tokio::test]
async fn connections_wait_while_the_new_version_starts() {
    let dir = tempfile::tempdir().unwrap();
    let active = dir.path().join("active.json");
    // 新しい版の場所だけ決めて、まだ待ち受けていない（前の版は止めた）。
    let reserved = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = reserved.local_addr().unwrap();
    drop(reserved);
    write_active(&active, "v2", addr);

    let entry = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let entry_addr = entry.local_addr().unwrap();
    tokio::spawn(deck_entry::serve(
        entry,
        "api".into(),
        active.clone(),
        Duration::from_secs(10),
    ));

    let asking = tokio::spawn(ask(entry_addr));
    tokio::time::sleep(Duration::from_millis(600)).await;
    let started = TcpListener::bind(addr).await.unwrap();
    tokio::spawn(version("v2..", started));
    assert_eq!(asking.await.unwrap(), "v2..");
}

#[tokio::test]
async fn connections_are_dropped_after_the_hold() {
    let dir = tempfile::tempdir().unwrap();
    let active = dir.path().join("missing.json");
    let entry = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let entry_addr = entry.local_addr().unwrap();
    tokio::spawn(deck_entry::serve(
        entry,
        "api".into(),
        active,
        Duration::from_millis(300),
    ));
    let mut stream = TcpStream::connect(entry_addr).await.unwrap();
    let mut buf = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut buf)).await;
    assert!(matches!(read, Ok(Ok(0))), "{read:?}");
}
