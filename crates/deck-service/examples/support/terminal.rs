//! `dev_server --terminal`：作業場所で開くターミナル（#170）を、本物のシェルでブラウザから試す。
//! `a11y-browser/terminal.mjs` が使う。
//!
//! 見本のセッションの1つを Deck が起動したものにし、作業フォルダを一時フォルダの中の空のリポジトリにする。
//! 入るためのトークンは決まった値なので、127.0.0.1 のほかでは待ち受けない（`check_bind`）。

use std::error::Error;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use deck_api::{AgentSession, DeckEvent, OwnedProcess, Ownership, SessionState};
use deck_service::{DiffPlaces, Service};
use deck_sources::Exclusions;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};

/// ブラウザの Cookie（`deck_token`）に入れる値（`--token` で替えられる）。
pub const TOKEN: &str = "sample-terminal-token-0123456789abcdef0123456789abcdef0123456789";

fn worktree(root: &Path) -> std::path::PathBuf {
    root.join("worktrees").join("shop")
}

/// 最初のセッションを、Deck が起動した作業のセッションにする。取得元からは外す。
pub fn own(
    sessions: &mut Vec<AgentSession>,
    root: &Path,
) -> Result<Vec<DeckEvent>, Box<dyn Error>> {
    let dir = worktree(root);
    std::fs::create_dir_all(&dir)?;
    let made = Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["init", "-q", "-b", "main"])
        .status()?;
    if !made.success() {
        return Err("git init に失敗した".into());
    }
    let mut session = sessions.remove(0);
    session.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    session.state = SessionState::Idle;
    session.cwd = Some(dir.display().to_string());
    Ok(vec![DeckEvent::SessionUpdated(session)])
}

/// 画面と API を配る。`web` は `build.sh` の出力先で、`/web/` で開く。
pub async fn serve(
    service: Arc<Service>,
    listener: TcpListener,
    root: &Path,
    web: &Path,
) -> Result<(), Box<dyn Error>> {
    service.enable_session_diff(DiffPlaces {
        roots: vec![root.join("worktrees")],
        bases: Default::default(),
    })?;
    // スイッチと記録の置き場所。
    let data = root.join("terminal");
    std::fs::create_dir_all(&data)?;
    service.enable_terminals(&data, Exclusions::for_home(root))?;
    let site = root.join("site");
    std::fs::create_dir_all(&site)?;
    std::os::unix::fs::symlink(std::path::absolute(web)?, site.join("web"))?;
    // 裏で（`&` で）起動すると、SIGINT を無視する印が子まで届き、シェルの中で Ctrl+C が効かない。受け取り手を
    // 置くと、子では既定に戻る（本物のサービスも置いている）。
    let mut interrupt = signal(SignalKind::interrupt())?;
    tokio::select! {
        served = axum::serve(listener, deck_service::router_with_web(service, Some(site))) => Ok(served?),
        _ = interrupt.recv() => Ok(()),
    }
}
