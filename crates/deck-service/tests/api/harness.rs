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
    // 必ず聞く操作（`--settings`）は権限のモードで決まるので、モードをそろえて比べる（#842）。
    let core = core_args(&LaunchSpec {
        permission_mode: layered.permission_mode.clone(),
        ..default.clone()
    });
    for flag in [
        "--permission-prompt-tool",
        "--allowedTools",
        "--settings",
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

/// #2 の Track を、#1 の Track の PR が merge されたら自動で始める形にする（始める直前まで）。
async fn waiting_track(h: &Harness) {
    h.service.poll_works().unwrap();
    let state = h.state().await;
    let first = card_of(&state, 1).track.id;
    let second = card_of(&state, 2).track.id;
    let after = SetTrackAfterRequest {
        after: vec![first.clone()],
        auto_start: true,
        prompt: None,
        idempotency_key: key("after"),
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{second}/after"), &after).await).await;
    // 始めるのは、利用者が採用した Track だけ（#845）。
    adopt(h, &second.0, "adopt-2").await;
    let link = link_request(TrackItem::Pr(item(7)), "link");
    let _: Track = read(h.post(&format!("/v2/tracks/{first}/links"), &link).await).await;
    let mut work = work_summary(1, Column::Todo);
    work.updated_at = Some(at(T0));
    work.pr = Some(pr(PrState::Merged));
    h.emit(vec![DeckEvent::WorkUpdated(work)]);
}

/// 開いている「ハーネスを読めない」判断待ち。
async fn harness_asks(h: &Harness) -> Vec<AttentionItem> {
    h.state()
        .await
        .attention
        .into_iter()
        .filter(|item| item.id.0.starts_with("harness-unreadable:"))
        .collect()
}

/// 閉じた判断待ち。
fn closed(h: &Harness, id: &AttentionId) -> AttentionItem {
    h.service
        .resolved_attention()
        .unwrap()
        .items
        .into_iter()
        .find(|item| &item.id == id)
        .unwrap_or_else(|| panic!("{} が閉じていない", id.0))
}

/// #2 の Track の自動で始めた結果。
async fn second_started(h: &Harness) -> Option<AutoStarted> {
    card_of(&h.state().await, 2)
        .track
        .auto_start
        .and_then(|auto| auto.started)
}

fn choose(index: u32) -> AttentionAnswer {
    AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![index],
        edits: None,
        reason: None,
    })
}

/// `loop` を選び、作業の追記を消して読めなくした企画で、#2 の Track を始める直前にする。
async fn broken_loop(dir: &Path) -> (Harness, PathBuf) {
    let (append, _) = loop_harness(dir);
    let h = harness_built(MemoryStore::default(), None, true, None);
    enable(&h, dir);
    waiting_track(&h).await;
    read::<HarnessesResponse>(
        h.post("/v2/project-harness", &set("p", Some(pick("loop")), "h1"))
            .await,
    )
    .await;
    std::fs::remove_file(&append).unwrap();
    (h, append)
}

/// 自動の開始で、企画が選んだハーネスを読めなければ始めず、Deck が判断待ちを1つだけ出す（何度見回っても
/// 重ねない）。判断パケットの材料（選択肢2つ・推す案・前提）がそろい、「組み込みに戻す」と答えると
/// 企画のハーネスが組み込みに戻り、次の見回りで止めていた作業が組み込みのハーネスで始まる。
#[tokio::test]
async fn an_unreadable_harness_asks_once_and_the_answer_can_go_back_to_built_in() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let (h, _) = broken_loop(&dir).await;

    let before = starts(&h);
    for _ in 0..3 {
        h.service.start_ready_tracks().unwrap();
        h.advance(60);
    }
    assert_eq!(starts(&h), before, "始めない");
    assert_eq!(second_started(&h).await, None, "Track は待ったまま");
    let asks = harness_asks(&h).await;
    let [ask] = asks.as_slice() else {
        panic!("1件だけ: {asks:?}");
    };
    assert!(
        ask.id.0.starts_with("harness-unreadable:p:skills:loop:"),
        "{}",
        ask.id.0
    );
    assert!(!ask.id.0.contains('/'), "URL の道のりに置ける");
    assert_eq!(ask.kind, AttentionKind::Decision);
    assert_eq!(ask.options, ["組み込みのハーネスに戻す", "直すまで待つ"]);
    assert_eq!(ask.recommended, Some(0));
    assert!(
        ask.ask
            .contains("企画 p が選んだハーネス skills/loop を読めない"),
        "{}",
        ask.ask
    );
    let premise = ask.premise.clone().unwrap();
    assert!(premise.contains("work.md"), "{premise}");
    assert_eq!(ask.on_timeout, TimeoutDefault::Hold);
    assert_eq!(ask.deadline, None);
    assert!(!ask.lacks_rollback());

    // 手で始めるときは、今までどおり断るだけ（判断待ちは増やさない）。
    error(
        h.post("/v2/sessions", &start_request(SessionRole::Work, "w1"))
            .await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert_eq!(harness_asks(&h).await.len(), 1);

    let id = ask.id.clone();
    let answered: AttentionItem = read(answer(&h, &id, choose(0), "a1").await).await;
    assert_eq!(answered.status, AttentionStatus::Answered);
    let listed: HarnessesResponse = read(h.get("/v2/harnesses").await).await;
    assert!(listed.selected.is_empty(), "組み込みに戻した");

    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h), before + 1, "次の見回りで始める");
    let spec = last_start(&h);
    assert!(spec.system_prompt_files.is_empty());
    assert!(spec.plugin_dirs.is_empty());
    let started = second_started(&h).await.unwrap();
    assert!(started.session.is_some());
    assert_eq!(started.error, None);
    assert!(harness_asks(&h).await.is_empty());
}

/// 「直すまで待つ」は閉じるだけで、同じ理由のあいだは出し直さない。ハーネスを直すと、次の見回りで
/// 選んだハーネスのまま始める。
#[tokio::test]
async fn waiting_for_a_fix_starts_the_work_once_the_harness_reads_again() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let (h, append) = broken_loop(&dir).await;
    let before = starts(&h);
    h.service.start_ready_tracks().unwrap();
    let id = harness_asks(&h).await[0].id.clone();
    h.advance(60);
    let _: AttentionItem = read(answer(&h, &id, choose(1), "a1").await).await;
    let listed: HarnessesResponse = read(h.get("/v2/harnesses").await).await;
    assert_eq!(listed.selected.len(), 1, "選択は変えない");

    for _ in 0..2 {
        h.advance(60);
        h.service.start_ready_tracks().unwrap();
    }
    assert!(
        harness_asks(&h).await.is_empty(),
        "待つと答えたので出し直さない"
    );
    assert_eq!(starts(&h), before);
    assert_eq!(second_started(&h).await, None);

    std::fs::write(&append, "追記").unwrap();
    h.advance(60);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h), before + 1);
    assert_eq!(last_start(&h).system_prompt_files, [append]);
}

/// 開いている判断待ちは、ハーネスが読めるようになると Deck が失効させて閉じる。理由が変わったら、前の
/// ものを失効させて出し直す（同じ企画・ハーネスで2件は開かない）。
#[tokio::test]
async fn the_ask_closes_itself_once_the_harness_reads_and_follows_a_new_reason() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let (h, append) = broken_loop(&dir).await;
    h.service.start_ready_tracks().unwrap();
    let first = harness_asks(&h).await[0].id.clone();

    // 理由が変わった（作業の追記は戻したが、始めの文が欠けた）。
    let start = append.with_file_name("start.md");
    std::fs::write(&append, "追記").unwrap();
    std::fs::remove_file(&start).unwrap();
    h.advance(60);
    h.service.start_ready_tracks().unwrap();
    let asks = harness_asks(&h).await;
    let [second] = asks.as_slice() else {
        panic!("1件だけ: {asks:?}");
    };
    assert_ne!(second.id, first);
    assert_eq!(second.replaces.as_ref(), Some(&first));
    assert!(second.premise.as_deref().unwrap().contains("start.md"));
    let old = closed(&h, &first);
    assert_eq!(old.resolution, Some(AttentionResolution::Superseded));

    // 直すと、開いていたものは閉じ、作業が始まる。
    std::fs::write(&start, "{issue} を回す").unwrap();
    h.advance(60);
    let before = starts(&h);
    h.service.start_ready_tracks().unwrap();
    assert!(harness_asks(&h).await.is_empty());
    let done = closed(&h, &second.id);
    assert_eq!(done.status, AttentionStatus::Dismissed);
    assert_eq!(done.resolution, Some(AttentionResolution::Superseded));
    assert_eq!(starts(&h), before + 1);
}

/// 取り下げも「待つ」と同じに閉じるだけ。そのあと一度でもハーネスを読めてから、同じ理由でまた読めなく
/// なったら、出し直す。
#[tokio::test]
async fn after_waiting_a_new_breakage_asks_again() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let (h, append) = broken_loop(&dir).await;
    h.service.start_ready_tracks().unwrap();
    let first = harness_asks(&h).await[0].id.clone();
    h.advance(60);
    let dismiss = AttentionAnswer::Dismiss(DismissAnswer { reason: None });
    let _: AttentionItem = read(answer(&h, &first, dismiss, "a1").await).await;
    h.advance(60);
    h.service.start_ready_tracks().unwrap();
    assert!(
        harness_asks(&h).await.is_empty(),
        "取り下げのあとは出し直さない"
    );

    // 直して、手で始める作業で一度読めた。
    std::fs::write(&append, "追記").unwrap();
    h.advance(60);
    h.start(SessionRole::Work, "w1").await;
    // 同じ理由でまた読めなくなった。
    std::fs::remove_file(&append).unwrap();
    h.advance(60);
    h.service.start_ready_tracks().unwrap();
    let asks = harness_asks(&h).await;
    let [again] = asks.as_slice() else {
        panic!("1件だけ: {asks:?}");
    };
    assert_ne!(again.id, first);
}

/// 同じ企画で止めた Track が2つあっても、判断待ちは1件。企画のハーネスを選び直す（ここでは画面から
/// 組み込みに戻す）と、開いている判断待ちを閉じて、両方を始める。
#[tokio::test]
async fn two_waiting_tracks_share_one_ask_and_choosing_again_closes_it() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let (h, _) = broken_loop(&dir).await;
    // #3 の Track も、#1 の Track のあとに自動で始める。
    h.emit(vec![DeckEvent::WorkUpdated(work_summary(3, Column::Todo))]);
    let made = new_track("三つめ", vec![TrackItem::Issue(item(3))], "t3");
    let third: Track = read(h.post("/v2/tracks", &made).await).await;
    let first = card_of(&h.state().await, 1).track.id;
    let after = SetTrackAfterRequest {
        after: vec![first],
        auto_start: true,
        prompt: None,
        idempotency_key: key("after3"),
    };
    let _: Track = read(
        h.post(&format!("/v2/tracks/{}/after", third.id), &after)
            .await,
    )
    .await;
    adopt(&h, &third.id.0, "adopt-3").await;

    let before = starts(&h);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h), before);
    let asks = harness_asks(&h).await;
    assert_eq!(asks.len(), 1, "{asks:?}");
    let id = asks[0].id.clone();

    read::<HarnessesResponse>(h.post("/v2/project-harness", &set("p", None, "h2")).await).await;
    h.advance(60);
    h.service.start_ready_tracks().unwrap();
    assert!(harness_asks(&h).await.is_empty());
    assert_eq!(
        closed(&h, &id).resolution,
        Some(AttentionResolution::Superseded)
    );
    assert_eq!(starts(&h), before + 2);
}

/// 止めていた Track の自動の開始を外すと、待つものがないので判断待ちを閉じる（あとで答えて企画の
/// ハーネスが変わらないように）。
#[tokio::test]
async fn the_ask_closes_when_no_track_waits_for_it() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let (h, _) = broken_loop(&dir).await;
    h.service.start_ready_tracks().unwrap();
    let id = harness_asks(&h).await[0].id.clone();
    let state = h.state().await;
    let first = card_of(&state, 1).track.id;
    let second = card_of(&state, 2).track.id;
    let off = SetTrackAfterRequest {
        after: vec![first],
        auto_start: false,
        prompt: None,
        idempotency_key: key("off"),
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{second}/after"), &off).await).await;
    h.advance(60);
    h.service.start_ready_tracks().unwrap();
    assert!(harness_asks(&h).await.is_empty());
    assert_eq!(
        closed(&h, &id).resolution,
        Some(AttentionResolution::Superseded)
    );
    let listed: HarnessesResponse = read(h.get("/v2/harnesses").await).await;
    assert_eq!(listed.selected.len(), 1, "選択は変えない");
}

/// 止まっていた Track の採用を取り消したら、判断待ちを閉じる。Todo に戻すと、まだ読めなければ聞き直す（#1668）。
#[tokio::test]
async fn the_ask_closes_when_the_waiting_track_is_no_longer_adopted() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let (h, _) = broken_loop(&dir).await;
    h.service.start_ready_tracks().unwrap();
    let id = harness_asks(&h).await[0].id.clone();

    let second = card_of(&h.state().await, 2).track.id;
    let idea = UpdateTrackRequest {
        column: Some(Column::Idea),
        ..track_change("idea")
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{second}"), &idea).await).await;
    h.advance(60);
    h.service.start_ready_tracks().unwrap();
    assert!(harness_asks(&h).await.is_empty());
    assert_eq!(
        closed(&h, &id).resolution,
        Some(AttentionResolution::Superseded)
    );

    adopt(&h, &second.0, "todo-again").await;
    h.advance(60);
    h.service.start_ready_tracks().unwrap();
    let again = harness_asks(&h).await;
    assert_eq!(again.len(), 1, "{again:?}");
    assert_ne!(again[0].id, id);
}
