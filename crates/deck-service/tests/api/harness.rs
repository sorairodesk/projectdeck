//! 企画ごとに選ぶハーネス（#296、docs/harness.md）の選択と保存。

use std::path::{Path, PathBuf};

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

fn last_start(h: &Harness) -> LaunchSpec {
    match h
        .runtime
        .calls()
        .into_iter()
        .rev()
        .find(|call| matches!(call, RuntimeCall::Start(_)))
    {
        Some(RuntimeCall::Start(spec)) => spec,
        other => panic!("起動していない: {other:?}"),
    }
}

fn starts(h: &Harness) -> usize {
    h.runtime
        .calls()
        .iter()
        .filter(|call| matches!(call, RuntimeCall::Start(_)))
        .count()
}

/// ハーネスで足せる引数を除いた、芯の引数（フラグと値の組）。
fn core_args(spec: &LaunchSpec) -> Vec<(String, Option<String>)> {
    const LAYERED: [&str; 6] = [
        "--append-system-prompt",
        "--plugin-dir",
        "--model",
        "--effort",
        "--permission-mode",
        "--session-id",
    ];
    let mut spec = spec.clone();
    spec.session_id = Some(SessionId("same".into()));
    let args = deck_agent::claude_args(&spec).unwrap();
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].clone();
        let value = args
            .get(i + 1)
            .filter(|next| !next.starts_with("--"))
            .cloned();
        i += 1 + usize::from(value.is_some());
        if !LAYERED.contains(&flag.as_str()) {
            out.push((flag, value));
        }
    }
    out
}

const LOOP: &str = r#"{
    "version": 1,
    "work": {"append": "work.md", "start": "start.md", "plugins": ["plugins/loop"],
             "model": "haiku", "effort": "high", "permission_mode": "acceptEdits"},
    "review": {"append": "review.md"}
}"#;

/// `loop` のハーネスと、そのファイル・プラグインを A の commit に置く。
fn loop_harness(dir: &Path) -> (PathBuf, PathBuf) {
    harnesses(dir, &[("loop", LOOP)]);
    let commit = dir.join("skills").join(A);
    let root = commit.join("harnesses/loop");
    std::fs::write(root.join("work.md"), "追記").unwrap();
    std::fs::write(root.join("start.md"), "{issue} を回す").unwrap();
    std::fs::write(root.join("review.md"), "決まり").unwrap();
    let plugin = commit.join("plugins/loop");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        r#"{"name": "loop"}"#,
    )
    .unwrap();
    (root.join("work.md"), plugin)
}

/// 既定（選んでいない）・別リポジトリのハーネス・読めないハーネスの3通りで作業を始め、起動の設定と
/// `claude` の引数を比べる。ハーネスは追記とプラグインを足し、既定のモデルなどを重ねるだけで、芯の
/// 引数は変わらない。
#[tokio::test]
async fn a_picked_harness_layers_onto_work_launches_without_touching_the_core() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let (append, plugin) = loop_harness(&dir);
    let h = harness();
    enable(&h, &dir);

    // 既定：選んでいない企画は、今までどおり。
    let plain = h.start(SessionRole::Work, "w0").await;
    let default = last_start(&h);
    assert!(plain.agent_configs.is_empty());
    assert!(default.system_prompt_files.is_empty());
    assert!(default.plugin_dirs.is_empty());
    assert_eq!(default.model.as_deref(), Some("sonnet"));
    assert_eq!(default.effort, None);
    assert_eq!(
        default.permission_mode.as_deref(),
        Some("bypassPermissions")
    );

    // 別リポジトリのハーネス。
    read::<HarnessesResponse>(
        h.post("/v2/project-harness", &set("p", Some(pick("loop")), "h1"))
            .await,
    )
    .await;
    let started = h.start(SessionRole::Work, "w1").await;
    let layered = last_start(&h);
    assert_eq!(layered.system_prompt_files, std::slice::from_ref(&append));
    assert_eq!(layered.plugin_dirs, std::slice::from_ref(&plugin));
    assert_eq!(layered.model.as_deref(), Some("haiku"));
    assert_eq!(layered.effort, Some(Effort::High));
    // 本番の設定より狭めるときだけ効く。
    assert_eq!(layered.permission_mode.as_deref(), Some("acceptEdits"));
    // モデルを決めた層も残る（#613）。
    let source = |response: &SessionResponse| response.launches.last().and_then(|s| s.model_source);
    assert_eq!(source(&plain), Some(ModelSource::RoleDefault));
    assert_eq!(source(&started), Some(ModelSource::Harness));
    let core = core_args(&default);
    for flag in [
        "--permission-prompt-tool",
        "--disallowedTools",
        "--input-format",
    ] {
        assert!(core.iter().any(|(f, _)| f == flag), "{flag} を比べている");
    }
    assert_eq!(core_args(&layered), core, "芯の引数は同じ");
    assert_eq!(layered.allowed_tools, default.allowed_tools);
    assert_eq!(layered.risk_policy, default.risk_policy);
    // どのハーネスの、どの commit で動いたかが、セッションの記録に残る。
    assert_eq!(
        started.agent_configs,
        [AgentConfigUse {
            name: "skills/harnesses/loop".into(),
            commit: A.into(),
            at: at(T0),
        }]
    );

    // 企画の設定はハーネスの既定より先。
    h.set(project_target(), Some("opus"), Some(Effort::Low), "s1")
        .await;
    let by_project = h.start(SessionRole::Work, "w2").await;
    assert_eq!(source(&by_project), Some(ModelSource::Project));
    let set_by_project = last_start(&h);
    assert_eq!(set_by_project.model.as_deref(), Some("opus"));
    assert_eq!(set_by_project.effort, Some(Effort::Low));

    // 会話用には重ねない。
    h.start(SessionRole::Chat, "c1").await;
    let chat = last_start(&h);
    assert!(chat.system_prompt_files.is_empty());
    assert!(chat.plugin_dirs.is_empty());

    // 読めないハーネス：黙って既定に戻さず、始めない。
    std::fs::remove_file(append).unwrap();
    let before = starts(&h);
    error(
        h.post("/v2/sessions", &start_request(SessionRole::Work, "w3"))
            .await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert_eq!(starts(&h), before, "起動しない");

    // 組み込みに戻すと、また始められる。
    read::<HarnessesResponse>(h.post("/v2/project-harness", &set("p", None, "h2")).await).await;
    h.start(SessionRole::Work, "w4").await;
    let back = last_start(&h);
    assert!(back.system_prompt_files.is_empty());
    assert!(back.plugin_dirs.is_empty());
    assert_eq!(back.permission_mode.as_deref(), Some("bypassPermissions"));
}

/// 企画の統括 bot には、選んだハーネスの `coordinator.append` を芯の指示のあとに足す。全体の bot には
/// 足さない。読めないときも bot は止めず、追記なしで起動して、そのことを指示に書き添える。
#[tokio::test]
async fn a_picked_harness_appends_to_the_project_bot_only() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    harnesses(
        &dir,
        &[(
            "bot",
            r#"{"version": 1, "coordinator": {"append": "bot.md"}}"#,
        )],
    );
    let append = dir.join("skills").join(A).join("harnesses/bot/bot.md");
    std::fs::write(&append, "追記").unwrap();
    let h = harness();
    enable(&h, &dir);
    read::<HarnessesResponse>(
        h.post("/v2/project-harness", &set("p", Some(pick("bot")), "h1"))
            .await,
    )
    .await;
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    let prompt_of =
        |spec: &LaunchSpec| std::fs::read_to_string(&spec.system_prompt_files[0]).unwrap();

    // 全体の bot：足さない。
    h.say("/v2/coordinators/global/messages", "相談", "d1")
        .await;
    let global = h.launched().pop().unwrap();
    assert_eq!(global.system_prompt_files.len(), 1);
    // `--mcp-config` は bot ごとの窓口の URL なので比べない。
    let without_mcp = |spec: &LaunchSpec| {
        let mut args = core_args(spec);
        args.retain(|(flag, _)| flag != "--mcp-config");
        args
    };
    let core = without_mcp(&global);
    assert!(core.iter().any(|(flag, _)| flag == "--tools"));

    // 企画の bot：芯の指示（本文）のあとに足す。芯の引数は全体の bot と同じ。
    let path = "/v2/coordinators/project-p/messages";
    h.say(path, "相談", "d2").await;
    let own = h.launched().pop().unwrap();
    assert_eq!(own.system_prompt_files.len(), 2);
    assert!(own.system_prompt_files[0].ends_with("system-prompt.md"));
    assert_eq!(own.system_prompt_files[1], append);
    assert!(!prompt_of(&own).contains("企画のハーネス"));
    assert_eq!(without_mcp(&own), core, "芯の引数は同じ");
    assert_eq!(own.allowed_tools, global.allowed_tools);

    // 読めないハーネス：bot は起動し、追記は足さずに、そのことを書き添える。
    let h = harness();
    enable(&h, &dir);
    read::<HarnessesResponse>(
        h.post("/v2/project-harness", &set("p", Some(pick("bot")), "h1"))
            .await,
    )
    .await;
    std::fs::remove_file(&append).unwrap();
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    h.say(path, "相談", "d3").await;
    let broken = h.launched().pop().unwrap();
    assert_eq!(broken.system_prompt_files.len(), 1);
    assert!(prompt_of(&broken).contains("今は読めない"));
}
