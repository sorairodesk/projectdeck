//! 偽の `claude` で、リポジトリの課題（`evals/golden`）を回す。課題・採点・数え方・前回との比べの
//! 配線を確かめる。本物の `claude` は呼ばない。

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const EXE: &str = env!("CARGO_BIN_EXE_deck-eval");

fn golden() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals/golden")
}

struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("deck-eval-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn eval(args: &[&str]) -> (Output, String) {
    let output = Command::new(EXE).args(args).output().unwrap();
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output, text)
}

fn run_fake(out: &Path, extra: &[&str]) -> (Output, String) {
    let tasks = golden();
    let mut args = vec![
        "run",
        "--fake",
        "--tasks",
        tasks.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
    ];
    args.extend_from_slice(extra);
    eval(&args)
}

fn results(out: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(out.join("results/fake"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    paths
}

/// 始まりのままでは、どの課題の採点も通らない（何もしなくても通る課題は物差しにならない）。
#[test]
fn every_check_fails_on_the_starting_files() {
    let temp = Temp::new("start");
    for entry in std::fs::read_dir(golden()).unwrap() {
        let task = entry.unwrap().path();
        let work = temp.0.join(task.file_name().unwrap());
        let status = Command::new("cp")
            .arg("-R")
            .arg(task.join("repo"))
            .arg(&work)
            .status()
            .unwrap();
        assert!(status.success());
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(&work)
                .args(["-c", "user.name=t", "-c", "user.email=t@invalid"])
                .args(args)
                .output()
                .unwrap()
                .status;
            assert!(status.success(), "{args:?}");
        };
        git(&["init", "--quiet"]);
        git(&["add", "-A"]);
        git(&["commit", "--quiet", "-m", "start"]);
        let checked = Command::new("sh")
            .arg(task.join("check.sh"))
            .current_dir(&work)
            .output()
            .unwrap();
        assert!(
            !checked.status.success(),
            "{} は始まりのままで通ってしまう",
            task.display()
        );
    }
}

/// 手本で全部通り、2回目は前回と比べて「変わらず」になる。判断待ちが増えた前回と比べると悪化になり、
/// --strict なら終了コード 2。
#[test]
fn the_fake_passes_every_task_and_compares_with_the_last_run() {
    let temp = Temp::new("runs");
    let (first, text) = run_fake(&temp.0, &["--label", "base"]);
    assert!(first.status.success(), "{text}");
    assert!(text.contains("全試行で通った課題 3/3"), "{text}");
    assert!(text.contains("前回の結果がない"), "{text}");

    let (second, text) = run_fake(&temp.0, &["--label", "again"]);
    assert!(second.status.success(), "{text}");
    assert!(text.contains("前回（base）との比べ"), "{text}");
    assert!(text.contains("悪化 0 件"), "{text}");
    assert!(
        text.contains("| fix-sum-off-by-one | 変わらず | 1/1 → 1/1"),
        "{text}"
    );

    let saved = results(&temp.0);
    assert_eq!(saved.len(), 2);
    let mut record: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&saved[1]).unwrap()).unwrap();
    assert_eq!(record["claude"], "fake");
    assert_eq!(record["variant"]["model"], "sonnet");
    let trial = &record["tasks"][0]["trials"][0];
    assert_eq!(trial["passed"], true);
    assert_eq!(trial["attention"], 1, "偽の claude は権限の確認を1回出す");
    assert_eq!(trial["tool_calls"], 1);
    assert_eq!(trial["turns"], 1);
    assert_eq!(trial["cost_usd"], 0.01);
    assert!(saved[1].with_extension("md").is_file(), "表も残す");

    // 前回は判断待ちが0回だったことにする。
    for task in record["tasks"].as_array_mut().unwrap() {
        task["trials"][0]["attention"] = 0.into();
    }
    record["label"] = "quiet".into();
    let quiet = temp.0.join("quiet.json");
    std::fs::write(&quiet, record.to_string()).unwrap();
    let (worse, text) = run_fake(
        &temp.0,
        &[
            "--compare",
            quiet.to_str().unwrap(),
            "--strict",
            "--only",
            "fix-sum-off-by-one",
        ],
    );
    assert_eq!(worse.status.code(), Some(2), "{text}");
    assert!(text.contains("悪化（判断待ち）"), "{text}");
    assert!(
        text.contains("find-port-variable は今回回していない"),
        "{text}"
    );

    // 2つのファイルを比べるだけもできる。
    let (compared, text) = eval(&[
        "compare",
        saved[0].to_str().unwrap(),
        saved[1].to_str().unwrap(),
        "--strict",
    ]);
    assert!(compared.status.success(), "{text}");
    assert!(text.contains("悪化 0 件"), "{text}");
}

/// ハーネスは作業セッションと同じ読み方で読み、名前と既定のモデルを結果に残す（置き場所は残さない）。
#[test]
fn a_harness_is_loaded_and_recorded_by_name() {
    let temp = Temp::new("harness");
    let commit = temp.0.join("commit");
    let dir = commit.join("harnesses/trial");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("work.md"), "追記\n").unwrap();
    std::fs::write(
        dir.join("harness.json"),
        r#"{ "version": 1, "work": { "append": "work.md", "model": "opus" } }"#,
    )
    .unwrap();
    let out = temp.0.join("out");
    let (run, text) = run_fake(
        &out,
        &[
            "--harness-dir",
            commit.to_str().unwrap(),
            "--harness",
            "trial",
            "--only",
            "find-port-variable",
        ],
    );
    assert!(run.status.success(), "{text}");
    let saved = results(&out);
    let body = std::fs::read_to_string(&saved[0]).unwrap();
    let record: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(record["variant"]["harness"], "trial");
    assert_eq!(record["variant"]["model"], "opus");
    assert!(
        !body.contains(commit.to_str().unwrap()),
        "置き場所は書かない"
    );

    // 読めないハーネスは回さない。
    let (missing, text) = run_fake(
        &out,
        &[
            "--harness-dir",
            commit.to_str().unwrap(),
            "--harness",
            "nope",
        ],
    );
    assert!(!missing.status.success(), "{text}");
}
