//! `deploy/` の道具の試験を cargo test から呼ぶ（試験の中身は `deploy/tests/` のシェル）。

use std::path::Path;
use std::process::Command;

/// 試験が使う道具がそろっているか。そろっていない PC（flock のない macOS など）では飛ばす。
fn tools_ready() -> bool {
    ["bash", "curl", "git", "python3", "flock", "tar", "timeout"]
        .iter()
        .all(|tool| {
            Command::new("sh")
                .args(["-c", &format!("command -v {tool} >/dev/null")])
                .status()
                .is_ok_and(|status| status.success())
        })
}

#[test]
fn deckctl_agent_sync() {
    run("agent-sync.sh");
}

#[test]
fn deckctl_preview_ports() {
    run("preview-ports.sh");
}

fn run(script: &str) {
    if !tools_ready() {
        eprintln!("bash・curl・git・python3・flock・tar・timeout のどれかがないので飛ばす");
        return;
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../deploy/tests")
        .join(script);
    // ハーネスの確かめ（`--harness-check`）には、この試験で作った deck-service を使う。
    let output = Command::new("bash")
        .arg(&script)
        .env("DECK_AGENT_SERVICE", env!("CARGO_BIN_EXE_deck-service"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
