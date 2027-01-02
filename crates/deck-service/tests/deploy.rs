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

/// 毎日のバックアップの失敗を知らせ、最後の結果を status に出す（#1519）。
#[test]
fn deckctl_tells_a_failed_backup() {
    run("backup.sh");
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

/// 手で切り替えるときも、作業を一時停止する（#1237）。
#[test]
fn deckctl_switch_by_hand_pauses_work() {
    run("switch-pause-by-hand.sh");
}

/// 止まらない作業に割り込まずに見送るとき（#1237）。
#[test]
fn deckctl_switch_holds_back() {
    run("switch-pause-held.sh");
}

/// 設定や版のために、一時停止を使わないとき（#1237）。
#[test]
fn deckctl_switch_without_a_pause() {
    run("switch-pause-off.sh");
}

/// 待っている間に手で替えた版を、上書きしない（#1550）。
#[test]
fn deckctl_switch_keeps_the_version_chosen_by_hand() {
    run("switch-pause-moved.sh");
}

/// 設定の隣のファイルを、切り替えた版でも読めるようにする（#866）。
#[test]
fn deckctl_copies_the_files_beside_the_config() {
    run("switch-side-files.sh");
}

/// 保存先に書きかけの記録が残っても、どの版も動いていなければ、巻き戻して続ける（#1895）。
#[test]
fn deckctl_switches_after_a_torn_write() {
    run("switch-torn.sh");
}

/// サービスが設定の隣から読む名前は、`CONFIG_SIDE_FILES` に全部あり、deckctl が写す名前と同じ（#866）。
#[test]
fn deckctl_knows_every_file_beside_the_config() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let deckctl = std::fs::read_to_string(root.join("../../deploy/deckctl")).unwrap();
    let copied = deckctl
        .lines()
        .find_map(|line| line.strip_prefix("SIDE_FILES=\"")?.strip_suffix('"'))
        .unwrap();
    let sorted = |names: Vec<&str>| {
        let mut names: Vec<String> = names.into_iter().map(str::to_owned).collect();
        names.sort();
        names
    };
    assert_eq!(
        sorted(copied.split(' ').collect()),
        sorted(deck_service::CONFIG_SIDE_FILES.to_vec())
    );

    // 「あるファイルの隣」を作る式（`….with_file_name(名前)` と `….parent().unwrap_or(Path::new("")).join(名前)`）の
    // 名前を全部拾う。設定の隣のものは一覧の定数に、ほかのファイルの隣のものは `ELSEWHERE` に入っている。
    const ELSEWHERE: [&str; 10] = [
        "MCP_LAUNCH_FILE",
        "results::MEASUREMENT_RESULTS_FILE",
        "\"claude-account-limits.json\"",
        "\"attention-pushes.json\"",
        "\"interrupted.json\"",
        "\"gateway.json\"",
        "\"gateway-events.json\"",
        "\"gateway-reads.json\"",
        "\"gateway-answers.json\"",
        "REVIEW_COSTS_FILE",
    ];
    let mut found = Vec::new();
    sources(&root.join("src"), &mut |text| {
        let text = text.split("#[cfg(test)]\nmod ").next().unwrap();
        let code: String = text.split_whitespace().collect();
        for start in [
            ".with_file_name(",
            ".parent().unwrap_or(Path::new(\"\")).join(",
        ] {
            for rest in code.split(start).skip(1) {
                found.push(rest.split(')').next().unwrap().to_owned());
            }
        }
        // 設定のファイルのフォルダを変数に取ると、上の式では拾えない。
        let folder = code.matches("config_path.parent()").count();
        let joined = code
            .matches("config_path.parent().unwrap_or(Path::new(\"\")).join(")
            .count();
        assert_eq!(folder, joined, "設定の隣は、上のどちらかの式で作る");
    });
    let config = std::fs::read_to_string(root.join("src/config.rs")).unwrap();
    let list = config.split_once("CONFIG_SIDE_FILES: ").unwrap().1;
    let list = list.split_once("];").unwrap().0;
    let (elsewhere, beside): (Vec<_>, Vec<_>) = found
        .iter()
        .partition(|name| ELSEWHERE.contains(&name.as_str()));
    assert_eq!(elsewhere.len(), ELSEWHERE.len(), "{elsewhere:?}");
    for name in &beside {
        assert!(
            list.contains(name.as_str()),
            "{name} は、設定の隣なら CONFIG_SIDE_FILES に、ほかのファイルの隣なら ELSEWHERE に足す"
        );
    }
    assert_eq!(beside.len(), deck_service::CONFIG_SIDE_FILES.len());
}

/// `dir` の下の Rust のファイルを、1つずつ `each` に渡す。
fn sources(dir: &Path, each: &mut dyn FnMut(&str)) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, each);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            each(&std::fs::read_to_string(&path).unwrap());
        }
    }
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
