//! 企画ごとに選ぶハーネス（#296、docs/harness.md）の選択と保存。

use std::path::Path;

use crate::common::*;
use deck_service::{AgentPlugins, AgentRepoConfig};

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// `<dir>/skills/<A>/harnesses/<name>/harness.json` を書き、`current` を A に向ける。
fn harnesses(dir: &Path, list: &[(&str, &str)]) {
    let commit = dir.join("skills").join(A);
    for (name, json) in list {
        let root = commit.join("harnesses").join(name);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("harness.json"), json).unwrap();
    }
    std::os::unix::fs::symlink(A, dir.join("skills/current")).unwrap();
}

fn enable(h: &Harness, dir: &Path) {
    // `other` は current がまだない（選べるものに出さない）。
    let repos: Vec<AgentRepoConfig> = serde_json::from_str(
        r#"[{"name": "skills", "path": "/srv/skills"}, {"name": "other", "path": "/srv/other"}]"#,
    )
    .unwrap();
    h.service
        .enable_agent_plugins(AgentPlugins::new(Some(dir.to_path_buf()), &repos))
        .unwrap();
}

fn pick(name: &str) -> HarnessRef {
    HarnessRef {
        repo: "skills".into(),
        name: name.into(),
    }
}

fn set(project: &str, harness: Option<HarnessRef>, k: &str) -> SetProjectHarnessRequest {
    SetProjectHarnessRequest {
        project: ProjectId(project.into()),
        harness,
        idempotency_key: key(k),
    }
}

/// 選べるのは別リポジトリの今の commit にある、決まりを守るハーネスだけ。選択は企画ごとに残り、省くと
/// 組み込みに戻す。
#[tokio::test]
async fn a_project_picks_a_harness_from_the_current_commit_and_can_go_back() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    harnesses(
        &dir,
        &[
            ("loop", r#"{"version": 1, "description": "回して直す"}"#),
            ("graph", r#"{"version": 1}"#),
        ],
    );
    let h = harness();
    enable(&h, &dir);

    let listed: HarnessesResponse = read(h.get("/v2/harnesses").await).await;
    let choice = |name: &str, description: Option<&str>| HarnessChoice {
        harness: pick(name),
        commit: A.into(),
        description: description.map(str::to_string),
    };
    assert_eq!(
        listed,
        HarnessesResponse {
            choices: vec![choice("graph", None), choice("loop", Some("回して直す"))],
            selected: Vec::new(),
        }
    );

    let calls = h.runtime.calls().len();
    let chosen: HarnessesResponse = read(
        h.post("/v2/project-harness", &set("p", Some(pick("loop")), "h1"))
            .await,
    )
    .await;
    let selected = vec![ProjectHarness {
        project: ProjectId("p".into()),
        harness: pick("loop"),
        updated_at: at(T0),
    }];
    assert_eq!(chosen.selected, selected);
    assert_eq!(h.runtime.calls().len(), calls, "保存では何も起動しない");
    // 同じ鍵の再送は、同じ応答。
    let again: HarnessesResponse = read(
        h.post("/v2/project-harness", &set("p", Some(pick("loop")), "h1"))
            .await,
    )
    .await;
    assert_eq!(again, chosen);
    let listed: HarnessesResponse = read(h.get("/v2/harnesses").await).await;
    assert_eq!(listed.selected, selected);

    // 選べないもの・知らない企画は断り、選択を変えない。
    for (project, harness, k) in [
        ("p", pick("nothing"), "h2"),
        (
            "p",
            HarnessRef {
                repo: "other".into(),
                name: "loop".into(),
            },
            "h3",
        ),
        ("p", pick("../loop"), "h4"),
    ] {
        error(
            h.post("/v2/project-harness", &set(project, Some(harness), k))
                .await,
            ApiErrorKind::Invalid,
        )
        .await;
    }
    error(
        h.post(
            "/v2/project-harness",
            &set("ghost", Some(pick("loop")), "h5"),
        )
        .await,
        ApiErrorKind::NotFound,
    )
    .await;
    let listed: HarnessesResponse = read(h.get("/v2/harnesses").await).await;
    assert_eq!(listed.selected, selected);

    // 省くと組み込みに戻す。
    let back: HarnessesResponse =
        read(h.post("/v2/project-harness", &set("p", None, "h6")).await).await;
    assert!(back.selected.is_empty());
}

/// 決まりを守らないハーネスが1つでもある commit からは選ばせない（deckctl が付け替えの前に断るものと同じ）。
#[tokio::test]
async fn a_commit_with_a_broken_harness_offers_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    harnesses(
        &dir,
        &[
            ("loop", r#"{"version": 1}"#),
            (
                "bad",
                r#"{"version": 1, "work": {"permission_mode": "bypassPermissions"}}"#,
            ),
        ],
    );
    let h = harness();
    enable(&h, &dir);
    let listed: HarnessesResponse = read(h.get("/v2/harnesses").await).await;
    assert!(listed.choices.is_empty());
    error(
        h.post("/v2/project-harness", &set("p", Some(pick("loop")), "h1"))
            .await,
        ApiErrorKind::Invalid,
    )
    .await;
}

/// AI の構成を渡していなければ、選べるものはなく、組み込みに戻すことだけができる。
#[tokio::test]
async fn without_agent_config_only_the_built_in_harness_is_there() {
    let h = harness();
    let listed: HarnessesResponse = read(h.get("/v2/harnesses").await).await;
    assert_eq!(
        listed,
        HarnessesResponse {
            choices: Vec::new(),
            selected: Vec::new(),
        }
    );
    error(
        h.post("/v2/project-harness", &set("p", Some(pick("loop")), "h1"))
            .await,
        ApiErrorKind::Invalid,
    )
    .await;
    read::<HarnessesResponse>(h.post("/v2/project-harness", &set("p", None, "h2")).await).await;
}
