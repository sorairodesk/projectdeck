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

/// 切り替えと切り戻しで、保存先を読めない版を起こさない（#773）。
#[test]
fn deckctl_switch() {
    run("switch.sh");
}

/// 切り替える前に、作業を操作の切れ目で一時停止する（#1237）。
#[test]
fn deckctl_switch_pauses_work() {
    run("switch-pause.sh");
}

/// 一時停止を使わないときと、止まらない作業に割り込まないとき（#1237）。
#[test]
fn deckctl_switch_holds_back() {
    run("switch-pause-held.sh");
}

/// deckctl が版と一緒に書いておく、読める保存先の版。
#[test]
fn the_service_says_which_stores_it_can_read() {
    let output = Command::new(env!("CARGO_BIN_EXE_deck-service"))
        .arg("--features")
        .output()
        .unwrap();
    let lines = String::from_utf8(output.stdout).unwrap();
    let expected = format!("store-v{}", deck_store::SUPPORTED_SCHEMA);
    assert!(lines.lines().any(|line| line == expected), "{lines}");
}
