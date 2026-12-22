//! `claude` の起動の引数。

use std::path::PathBuf;

use deck_agent::{AgentError, LaunchSpec, StartFrom, claude_args};
use deck_api::{Effort, SessionId};

fn value_of<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let at = args.iter().position(|arg| arg == flag)?;
    args.get(at + 1).map(String::as_str)
}

fn with_id(mut spec: LaunchSpec) -> LaunchSpec {
    spec.session_id = Some(SessionId("new-id".into()));
    spec
}

#[test]
fn work_session_asks_deck_for_permission() {
    let mut spec = with_id(LaunchSpec::work("/work"));
    spec.model = Some("haiku".into());
    spec.effort = Some(Effort::Xhigh);
    spec.allowed_tools = vec!["Read".into(), "Bash(git status)".into()];
    let args = claude_args(&spec).unwrap();
    assert_eq!(value_of(&args, "--input-format"), Some("stream-json"));
    assert_eq!(value_of(&args, "--output-format"), Some("stream-json"));
    assert_eq!(value_of(&args, "--session-id"), Some("new-id"));
    assert_eq!(value_of(&args, "--permission-prompt-tool"), Some("stdio"));
    assert_eq!(value_of(&args, "--model"), Some("haiku"));
    assert_eq!(value_of(&args, "--effort"), Some("xhigh"));
    assert_eq!(
        value_of(&args, "--allowedTools"),
        Some("Read,Bash(git status)")
    );
    assert_eq!(
        value_of(&args, "--permission-mode"),
        None,
        "利用者の設定に従う"
    );
    assert!(!args.iter().any(|arg| arg == "--restricted"));
}

/// 作業用のセッションは、毎回使う開発のコマンドを権限の確認なしで使える。外へ出ていくものは入れない。
#[test]
fn work_session_allows_dev_commands_without_asking() {
    let args = claude_args(&with_id(LaunchSpec::work("/work"))).unwrap();
    let allowed: Vec<&str> = value_of(&args, "--allowedTools")
        .unwrap()
        .split(',')
        .collect();
    for tool in [
        "Bash(cargo:*)",
        "Bash(just:*)",
        "Bash(git commit:*)",
        "Bash(gh pr create:*)",
    ] {
        assert!(allowed.contains(&tool), "{tool}");
    }
    for tool in allowed {
        assert!(
            !["git push", "gh api", "rm", "python", "node", "sh "]
                .iter()
                .any(|bad| tool.contains(bad)),
            "{tool}"
        );
    }
}

#[test]
fn chat_session_cannot_be_given_writing_tools() {
    let mut spec = with_id(LaunchSpec::chat("/repo"));
    spec.allowed_tools
        .extend(["Edit", "Write", "Bash", "NotebookEdit", "mcp__ws"].map(String::from));
    spec.permission_mode = Some("bypassPermissions".into());
    let args = claude_args(&spec).unwrap();
    assert_eq!(value_of(&args, "--tools"), Some("Read,Glob,Grep"));
    assert_eq!(value_of(&args, "--permission-mode"), Some("dontAsk"));
    for flag in [
        "--restricted",
        "--strict-mcp-config",
        "--disable-slash-commands",
    ] {
        assert!(args.iter().any(|arg| arg == flag), "{flag}");
    }
    for flag in ["--allowedTools", "--permission-prompt-tool"] {
        assert!(!args.iter().any(|arg| arg == flag), "{flag}");
    }
    assert!(
        !args
            .iter()
            .any(|arg| arg.contains("bypass") || arg.contains("mcp__"))
    );
    assert!(
        value_of(&args, "--settings")
            .unwrap()
            .contains("Read(**/.env)")
    );

    spec.allowed_tools.clear();
    assert_eq!(
        value_of(&claude_args(&spec).unwrap(), "--tools"),
        Some(""),
        "指定がなければツールなし"
    );
}

/// 統括 dot は承認なしに書き込めない。呼ぶ側が何を指定しても、読み取りのツールと
/// Deck を読む MCP のツールだけで、確認が要る操作は断る。
#[test]
fn coordinator_session_cannot_be_given_writing_tools() {
    let mut spec = with_id(LaunchSpec::coordinator("/dot"));
    spec.allowed_tools
        .extend(["Edit", "Write", "Bash", "mcp__ws__job_run"].map(String::from));
    spec.permission_mode = Some("bypassPermissions".into());
    spec.model = Some("opus".into());
    spec.mcp_config = Some(r#"{"mcpServers":{"deck":{}}}"#.into());
    spec.add_dirs = vec![PathBuf::from("/repo")];
    let args = claude_args(&spec).unwrap();
    assert_eq!(value_of(&args, "--model"), Some("opus"));
    assert_eq!(value_of(&args, "--tools"), Some("Read,Glob,Grep"));
    assert_eq!(value_of(&args, "--permission-mode"), Some("dontAsk"));
    assert_eq!(
        value_of(&args, "--allowedTools"),
        Some(
            "mcp__deck__deck_state,mcp__deck__deck_work,mcp__deck__read_session,\
             mcp__deck__read_slack,mcp__deck__create_track,\
             mcp__deck__move_track,mcp__deck__start_track_session,mcp__deck__send_to_session,mcp__deck__create_issue,mcp__deck__review_idea,mcp__deck__ask_user,mcp__deck__supersede_asks,mcp__deck__request_go_ahead,\
             mcp__deck__enqueue_pr,mcp__deck__post_to_gateway"
        )
    );
    assert_eq!(value_of(&args, "--add-dir"), Some("/repo"));
    assert_eq!(
        value_of(&args, "--mcp-config"),
        Some(r#"{"mcpServers":{"deck":{}}}"#)
    );
    for flag in [
        "--restricted",
        "--strict-mcp-config",
        "--disable-slash-commands",
    ] {
        assert!(args.iter().any(|arg| arg == flag), "{flag}");
    }
    assert!(!args.iter().any(|arg| arg == "--permission-prompt-tool"));
    assert!(
        !args
            .iter()
            .any(|arg| arg.contains("bypass") || arg.contains("mcp__ws"))
    );
    assert!(
        value_of(&args, "--settings")
            .unwrap()
            .contains("Read(~/.ssh/**)")
    );

    spec.add_dirs = vec![PathBuf::from("--dangerously-skip-permissions")];
    assert!(matches!(claude_args(&spec), Err(AgentError::Spawn(_))));
}

#[test]
fn resume_and_fork() {
    let mut spec = LaunchSpec::work("/work");
    spec.start = StartFrom::Resume(SessionId("old-id".into()));
    let args = claude_args(&spec).unwrap();
    assert_eq!(value_of(&args, "--resume"), Some("old-id"));
    assert!(
        !args
            .iter()
            .any(|arg| arg == "--session-id" || arg == "--fork-session")
    );

    spec = with_id(spec);
    spec.start = StartFrom::Fork(SessionId("old-id".into()));
    let args = claude_args(&spec).unwrap();
    assert_eq!(value_of(&args, "--resume"), Some("old-id"));
    assert_eq!(value_of(&args, "--session-id"), Some("new-id"));
    assert!(args.iter().any(|arg| arg == "--fork-session"));

    spec.start = StartFrom::Resume(SessionId("--dangerously-skip-permissions".into()));
    assert!(matches!(claude_args(&spec), Err(AgentError::Spawn(_))));
    // 引数に紛れ込める形（空白、パスの区切り、空）も断る。
    for id in ["a b", "../x", "", "x;rm"] {
        spec.start = StartFrom::Resume(SessionId(id.into()));
        assert!(
            matches!(claude_args(&spec), Err(AgentError::Spawn(_))),
            "{id:?}"
        );
        spec.start = StartFrom::Fork(SessionId(id.into()));
        assert!(
            matches!(claude_args(&spec), Err(AgentError::Spawn(_))),
            "{id:?}"
        );
    }
}

#[test]
fn missing_files_and_ids_are_errors() {
    assert!(
        claude_args(&LaunchSpec::work("/work")).is_err(),
        "ID がない"
    );
    let mut spec = with_id(LaunchSpec::work("/work"));
    spec.system_prompt_files = vec![PathBuf::from("/nonexistent/memory.md")];
    assert!(matches!(claude_args(&spec), Err(AgentError::Spawn(_))));
}

/// 新しく付けるセッションの ID も、引数に紛れ込める形なら断る（#17）。
#[test]
fn a_new_session_id_that_reads_as_another_flag_is_refused() {
    for start in [StartFrom::New, StartFrom::Fork(SessionId("old-id".into()))] {
        for id in ["--dangerously-skip-permissions", "a b", "../x", "", "x;rm"] {
            let mut spec = LaunchSpec::work("/work");
            spec.start = start.clone();
            spec.session_id = Some(SessionId(id.into()));
            assert!(
                matches!(claude_args(&spec), Err(AgentError::Spawn(_))),
                "{id:?}"
            );
        }
    }
}

fn all_values<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
    args.windows(2)
        .filter(|pair| pair[0] == flag)
        .map(|pair| pair[1].as_str())
        .collect()
}

fn with_plugins(mut spec: LaunchSpec) -> LaunchSpec {
    spec.plugin_dirs = vec![
        PathBuf::from("/deck/agent-config/skills/abc123/plugins/project-dev"),
        PathBuf::from("/deck/agent-config/skills/abc123/plugins/common"),
    ];
    spec
}

/// 作業用のセッションは、AI の構成のプラグインを並べた順に `--plugin-dir` で読む（#292）。
#[test]
fn work_session_loads_plugin_dirs_in_order() {
    let args = claude_args(&with_plugins(with_id(LaunchSpec::work("/work")))).unwrap();
    assert_eq!(
        all_values(&args, "--plugin-dir"),
        [
            "/deck/agent-config/skills/abc123/plugins/project-dev",
            "/deck/agent-config/skills/abc123/plugins/common",
        ]
    );
    let mut resumed = with_plugins(LaunchSpec::work("/work"));
    resumed.start = StartFrom::Resume(SessionId("old".into()));
    let args = claude_args(&resumed).unwrap();
    assert_eq!(all_values(&args, "--plugin-dir").len(), 2, "再開でも読む");
}

/// プラグインを渡しても、作業用のセッションの芯の引数（権限の確認を Deck に回す、選択式の質問を外す、
/// 許すツールの一覧）は変わらない。
#[test]
fn plugin_dirs_leave_the_core_work_args_alone() {
    let plain = claude_args(&with_id(LaunchSpec::work("/work"))).unwrap();
    let with = claude_args(&with_plugins(with_id(LaunchSpec::work("/work")))).unwrap();
    let without_plugins: Vec<&String> = {
        let mut skip = false;
        with.iter()
            .filter(|arg| {
                if skip {
                    skip = false;
                    return false;
                }
                if *arg == "--plugin-dir" {
                    skip = true;
                    return false;
                }
                true
            })
            .collect()
    };
    assert_eq!(without_plugins, plain.iter().collect::<Vec<_>>());
    assert_eq!(value_of(&with, "--permission-prompt-tool"), Some("stdio"));
    assert_eq!(
        value_of(&with, "--disallowedTools"),
        Some("AskUserQuestion")
    );
}

/// 会話用と統括 dot は skill を読まないので、プラグインを渡されても足さない（`--disable-slash-commands`
/// と `--restricted` のまま）。
#[test]
fn chat_and_coordinator_never_load_plugins() {
    for spec in [LaunchSpec::chat("/chat"), LaunchSpec::coordinator("/dot")] {
        let args = claude_args(&with_plugins(with_id(spec))).unwrap();
        assert!(!args.iter().any(|arg| arg == "--plugin-dir"), "{args:?}");
        assert!(args.iter().any(|arg| arg == "--disable-slash-commands"));
        assert!(args.iter().any(|arg| arg == "--restricted"));
    }
}

/// プラグインのフォルダは、制御文字のない絶対パスだけを受ける。
#[test]
fn bad_plugin_dirs_are_refused() {
    for dir in ["relative/plugin", "-x", "/deck/a\nb"] {
        let mut spec = with_id(LaunchSpec::work("/work"));
        spec.plugin_dirs = vec![PathBuf::from(dir)];
        assert!(
            matches!(claude_args(&spec), Err(AgentError::Spawn(_))),
            "{dir:?}"
        );
    }
}

/// Deck が組み立てた案内の文は、ファイルの中身の後ろに `--append-system-prompt` で足す（#292）。
#[test]
fn system_prompt_texts_follow_the_files() {
    let mut spec = with_id(LaunchSpec::work("/work"));
    spec.system_prompt_texts = vec!["案内".to_string()];
    let args = claude_args(&spec).unwrap();
    assert_eq!(all_values(&args, "--append-system-prompt"), ["案内"]);

    let file = std::env::temp_dir().join(format!("deck-args-{}.md", std::process::id()));
    std::fs::write(&file, "記憶").unwrap();
    spec.system_prompt_files = vec![file.clone()];
    let args = claude_args(&spec).unwrap();
    std::fs::remove_file(&file).unwrap();
    assert_eq!(
        all_values(&args, "--append-system-prompt"),
        ["記憶\n\n案内"]
    );
}

/// 許可待ちで止めない決まり（#810）を渡した作業用のセッションは、すべてのコマンドと編集を Deck に聞く。
#[test]
fn an_autonomous_work_session_sends_every_command_to_deck() {
    let mut spec = with_id(LaunchSpec::work("/work"));
    spec.permission_mode = Some("bypassPermissions".into());
    let before = claude_args(&spec).unwrap();
    spec.autonomy = Some(deck_agent::WorkAutonomy::new(Some("develop")).unwrap());
    let args = claude_args(&spec).unwrap();
    assert_eq!(all_values(&args, "--permission-mode"), ["default"]);
    assert_eq!(value_of(&args, "--permission-prompt-tool"), Some("stdio"));
    assert_eq!(value_of(&args, "--allowedTools"), None);
    let settings: serde_json::Value =
        serde_json::from_str(all_values(&args, "--settings")[0]).unwrap();
    let ask = settings["permissions"]["ask"].as_array().unwrap();
    for tool in [
        "Bash",
        "Edit",
        "Write",
        "NotebookEdit",
        "Agent",
        "WebFetch",
        "WebSearch",
        "Read(**/*.pem)",
        "Read(**/secrets/**)",
    ] {
        assert!(ask.iter().any(|rule| rule == tool), "{tool}");
    }
    // これが `true` だと、sandbox の中の Bash は聞く規則があっても Deck に届かない。
    assert_eq!(settings["sandbox"]["autoAllowBashIfSandboxed"], false);
    let deny = settings["permissions"]["deny"].as_array().unwrap();
    assert!(deny.iter().any(|rule| rule == "Read(~/.aws/**)"));
    let off = value_of(&args, "--disallowedTools").unwrap();
    for tool in [
        "AskUserQuestion",
        "EnterWorktree",
        "Monitor",
        "ExitPlanMode",
        "ScheduleWakeup",
        "mcp__*__answer_attention",
    ] {
        assert!(off.split(',').any(|name| name == tool), "{tool}");
    }

    // 別の端末で動くセッションと、作業用でないセッションでは使わない。
    let mut chat = with_id(LaunchSpec::chat("/work"));
    let plain = claude_args(&chat).unwrap();
    chat.autonomy = spec.autonomy.clone();
    assert_eq!(claude_args(&chat).unwrap(), plain);
    // 渡さなければ今までどおり。
    spec.autonomy = None;
    assert_eq!(claude_args(&spec).unwrap(), before);
    assert_eq!(
        value_of(&before, "--permission-mode"),
        Some("bypassPermissions")
    );
    assert!(value_of(&before, "--allowedTools").is_some());
}
