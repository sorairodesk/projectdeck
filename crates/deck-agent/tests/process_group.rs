//! #90 Astra P1-3：直接の子が終わっても、子孫（同じプロセスグループ）が残るあいだは終了を確認しない。
//! 実プロセス（シェルスクリプト）で、背景に子孫を残して親だけが終わる状況を作る。外部通信なし。

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use deck_agent::{CliLauncher, CliWriter, LaunchSpec, ProcessCliLauncher};

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("pg-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn alive(pid: &str) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
        && !std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| s.contains(") Z "))
}

#[test]
fn a_descendant_left_after_the_direct_child_exits_is_detected_and_killed() {
    let dir = scratch("desc");
    let pidfile = dir.join("pid");
    let script = dir.join("fake-cli.sh");
    // 孫を背景に残し、親は孫の pid を書いてすぐ終わる。
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nsleep 300 &\necho $! > '{}'\nexit 0\n",
            pidfile.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let launcher = ProcessCliLauncher::default().with_program(&script);
    let mut spec = LaunchSpec::work(&dir);
    spec.prompt = Some("x".into());
    spec.session_id = Some(deck_api::SessionId(
        "11111111-1111-4111-8111-111111111111".into(),
    ));
    let mut child = launcher.launch(&spec).expect("起動できる");
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.stdin.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "親が終わらない");
        std::thread::sleep(Duration::from_millis(10));
    }
    while !pidfile.exists() || std::fs::read_to_string(&pidfile).unwrap().trim().is_empty() {
        assert!(Instant::now() < deadline, "pid が書かれない");
        std::thread::sleep(Duration::from_millis(10));
    }
    let grandchild = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .to_string();

    // 直接の子は終わっているが、子孫が残っているので「停止を確認」とは言わない。
    assert!(alive(&grandchild), "孫が生きている");
    assert!(
        !child.stdin.descendants_gone(),
        "子孫が残っているのに、停止と判定した"
    );

    // グループごと止めると、確認できる。
    child.stdin.kill_descendants().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !child.stdin.descendants_gone() {
        assert!(Instant::now() < deadline, "子孫を止められない");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!alive(&grandchild), "孫が止まった");
}
