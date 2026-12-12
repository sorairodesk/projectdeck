//! 値はすべて架空。

use std::fs;
use std::path::Path;
use std::sync::Mutex;

use serde_json::json;

use super::*;
use crate::CommandOutput;
use crate::path_policy::has_excluded_component;

const BOT_CHAT: &str = "00000000-0000-4000-8000-000000000001";
const WORKER: &str = "00000000-0000-4000-8000-000000000002";
const CLOSED: &str = "00000000-0000-4000-8000-000000000003";
const BUSINESS: &str = "00000000-0000-4000-8000-000000000004";
const SAME_REPO: &str = "00000000-0000-4000-8000-000000000005";
const WORK_BOT_CHAT: &str = "00000000-0000-4000-8000-000000000006";
const REMOTE: &str = "00000000-0000-4000-8000-000000000007";
const NOW_MILLIS: i64 = 1_796_117_400_000;

/// 受けた呼び出しを残し、コマンドの先頭で応答を引く偽の CLI。
#[derive(Default)]
struct Orca {
    responses: Vec<(String, String)>,
    calls: Mutex<Vec<(String, Vec<String>)>>,
}

impl Orca {
    fn on(mut self, command: &str, result: Value) -> Self {
        self.responses.push((
            command.to_string(),
            json!({ "ok": true, "result": result }).to_string(),
        ));
        self
    }

    fn calls(&self) -> Vec<Vec<String>> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|(_, args)| args.clone())
            .collect()
    }
}

impl CommandRunner for Orca {
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, SourceError> {
        self.calls.lock().unwrap().push((
            program.to_string(),
            args.iter().map(|arg| arg.to_string()).collect(),
        ));
        let line = args.join(" ");
        let suffix = " --environment local --json";
        let command = line.strip_suffix(suffix).expect("読み取り先を固定する");
        let stdout = self
            .responses
            .iter()
            .find(|(known, _)| command == known)
            .map(|(_, stdout)| stdout.clone())
            .unwrap_or_else(|| panic!("応答を決めていないコマンド: {line}"));
        Ok(CommandOutput {
            code: Some(0),
            stdout,
            stderr: String::new(),
        })
    }
}

fn worktree(id: &str, path: &str, bot: Option<&str>, home: bool, panes: Value) -> Value {
    json!({
        "worktreeId": id,
        "workspaceKind": if home { "folder-workspace" } else { "git" },
        "repoId": id.split("::").next().unwrap(),
        "hostId": "local",
        "repo": "r",
        "path": path,
        "displayName": id,
        "bot": bot,
        "botHome": home,
        "agents": panes,
    })
}

fn pane(session: &str, key: &str, parent: Option<&str>) -> Value {
    json!({ "orcaSessionId": session, "paneKey": key, "parentPaneKey": parent,
            "toolInput": "ツールの入力は読まない" })
}

fn agent(session: &str, worktree: &str) -> Value {
    json!({
        "orcaSessionId": session, "kind": "chat", "state": "working", "worktreeId": worktree,
        "hostId": "local", "title": format!("t-{}", &session[35..]),
        "lastAssistantMessage": "架空の返事", "updatedAt": NOW_MILLIS,
    })
}

/// 通常の bot と worker、company の workspace、company のリポジトリを使う bot がある状態。
fn fixture() -> Orca {
    let home = "/home/u";
    Orca::default()
        .on(
            "agent list",
            json!({ "agents": [
                agent(BOT_CHAT, "folder:dot"),
                agent(WORKER, "repoA::w"),
                agent(BUSINESS, "repoB::main"),
                agent(SAME_REPO, "repoB::outside"),
                agent(WORK_BOT_CHAT, "folder:work-dot"),
                { "orcaSessionId": REMOTE, "worktreeId": "repoA::w", "hostId": "mac", "title": "x" },
                { "orcaSessionId": "00000000-0000-4000-8000-000000000008", "worktreeId": "unknown",
                  "hostId": "local", "title": "パスが分からない" },
            ]}),
        )
        .on(
            "worktree ps --limit 1000",
            json!({ "worktrees": [
                worktree("folder:dot", &format!("{home}/.orca/bots/dot"), Some("dot"), true,
                         json!([pane(BOT_CHAT, "p1", None)])),
                worktree("repoA::w", &format!("{home}/Projects/worktrees/a/w"), None, false,
                         json!([pane(WORKER, "p2", Some("p1"))])),
                worktree("repoB::main", &format!("{home}/company/company-repo"), Some("work-dot"), false,
                         json!([pane(BUSINESS, "p3", None)])),
                // 同じリポジトリの worktree は、company の外に置かれていても出さない。
                worktree("repoB::outside", &format!("{home}/orca/workspaces/company-repo/x"), None, false,
                         json!([pane(SAME_REPO, "p4", None)])),
                worktree("folder:work-dot", &format!("{home}/.orca/bots/work-dot"), Some("work-dot"),
                         true, json!([pane(WORK_BOT_CHAT, "p5", None)])),
            ]}),
        )
        .on(
            "bot list",
            json!({ "bots": [
                { "name": "dot", "specialty": "架空", "paused": false },
                { "name": "work-dot", "paused": false },
                { "name": "-bad", "paused": false },
            ]}),
        )
        .on(
            "bot chats --bot dot --all",
            json!({ "chats": [
                { "id": BOT_CHAT, "title": "統括", "home": true, "closed": false },
                { "id": CLOSED, "title": "前のチャット", "lastActivityAt": NOW_MILLIS - 1000,
                  "lastSaid": "架空", "closed": true },
                // 除外した workspace で開いているチャットは出さない。
                { "id": BUSINESS, "title": "業務", "closed": false },
            ]}),
        )
}

fn cli(runner: Arc<Orca>) -> OrcaCli {
    let policy = PathPolicy::new(Path::new("/home/u"), Vec::new(), Vec::new())
        .with_excluded_names(["company".to_string()]);
    OrcaCli::new("/opt/orca-ide", runner, policy)
}

fn now() -> Timestamp {
    Timestamp::from_unix_secs(NOW_MILLIS / 1000).unwrap()
}

fn id(text: &str) -> OrcaSessionId {
    OrcaSessionId::parse(text).unwrap()
}

#[test]
fn hides_business_workspaces_and_their_bot_and_repository() {
    let runner = Arc::new(fixture());
    let inventory = cli(runner.clone()).inventory(now()).unwrap();

    let mut shown: Vec<&str> = inventory.agents.iter().map(|a| a.id.0.as_str()).collect();
    shown.sort();
    assert_eq!(shown, [BOT_CHAT, WORKER, CLOSED]);
    let bots: Vec<&str> = inventory.bots.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(bots, ["dot"]);
    let text = format!("{:?}{:?}", inventory.agents, inventory.bots);
    assert!(
        !text.contains("company") && !text.contains("company-repo") && !text.contains("work-dot")
    );

    let chat = inventory.agent(&id(BOT_CHAT)).unwrap();
    assert_eq!(
        (chat.role, chat.home, chat.open, chat.title.as_str()),
        (OrcaAgentRole::BotChat, true, true, "統括")
    );
    let worker = inventory.agent(&id(WORKER)).unwrap();
    assert_eq!(worker.role, OrcaAgentRole::Worker);
    assert_eq!(worker.parent, Some(id(BOT_CHAT)));
    assert_eq!(worker.bot.as_deref(), Some("dot"), "親の bot の下に置く");
    assert_eq!(worker.updated_at, Some(now()));
    let closed = inventory.agent(&id(CLOSED)).unwrap();
    assert_eq!(
        (closed.open, closed.state),
        (false, OrcaAgentState::Unknown)
    );

    // 隠した bot のチャットと Item は取りに行かない。
    assert!(
        !runner
            .calls()
            .iter()
            .any(|args| args.contains(&"work-dot".to_string()))
    );
    // 見えないエージェントの会話は読まない。
    let before = runner.calls().len();
    for hidden in [BUSINESS, SAME_REPO, WORK_BOT_CHAT, REMOTE] {
        let read = cli(runner.clone())
            .conversation(&inventory, &id(hidden))
            .unwrap();
        assert!(read.is_none(), "{hidden}");
    }
    assert_eq!(runner.calls().len(), before);
}

#[test]
fn policy_excludes_business_paths_however_they_are_written() {
    let dir = std::env::temp_dir().join(format!("deck-orca-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let home = dir.join("home");
    fs::create_dir_all(home.join("company/repo/.git")).unwrap();
    fs::create_dir_all(home.join("Projects/mine")).unwrap();
    fs::create_dir_all(home.join("orca/workspaces/x")).unwrap();
    std::os::unix::fs::symlink(home.join("company/repo"), home.join("Projects/link")).unwrap();
    // 除外した場所のリポジトリから作った worktree。
    fs::write(
        home.join("orca/workspaces/x/.git"),
        format!(
            "gitdir: {}\n",
            home.join("company/repo/.git/worktrees/x").display()
        ),
    )
    .unwrap();

    // allow に company を書いても、除外名に指定していれば出さない。
    let policy = PathPolicy::new(&home, vec![home.clone(), home.join("company")], Vec::new())
        .with_excluded_names(["company".to_string()]);
    for excluded in [
        home.join("company"),
        home.join("company/repo"),
        home.join("Projects/link"),
        home.join("orca/workspaces/x"),
        home.join("work/company/other"),
        home.join("Projects/mine/../../company/repo"),
        Path::new("relative/path").to_path_buf(),
    ] {
        assert_eq!(policy.verdict(&excluded), Verdict::Excluded, "{excluded:?}");
    }
    assert_eq!(
        policy.verdict(&home.join("Projects/mine")),
        Verdict::Allowed
    );
    assert_eq!(policy.verdict(Path::new("/etc")), Verdict::Outside);

    // `~/company` の外に clone した除外対象のリポジトリは、remote で見分ける。
    let clone = home.join("Projects/clone");
    fs::create_dir_all(clone.join(".git")).unwrap();
    fs::write(
        clone.join(".git/config"),
        "[remote \"origin\"]\n\turl = git@github.com:my-company/x.git\n",
    )
    .unwrap();
    assert_eq!(policy.verdict(&clone), Verdict::Excluded);
    // 除外する場所を中に含む workspace は出さない。
    assert_eq!(policy.verdict(&home), Verdict::Outside);

    let narrowed = PathPolicy::new(
        &home,
        vec![home.join("Projects")],
        vec![home.join("Projects/mine")],
    );
    assert_eq!(
        narrowed.verdict(&home.join("Projects/mine")),
        Verdict::Excluded
    );
    assert_eq!(narrowed.verdict(&home.join("orca")), Verdict::Outside);
    fs::remove_dir_all(&dir).unwrap();
}

/// 呼び出しは読み取りのコマンドだけで、書き込みのコマンドと `--from` を使わない。
#[test]
fn calls_only_read_commands() {
    let runner = Arc::new(
        fixture()
            .on(
                "agent read 00000000-0000-4000-8000-000000000001 --limit 100",
                json!({ "entries": [], "limited": false }),
            )
            .on(
                "bot item list --bot dot --status needs_you --limit 100",
                json!({ "items": [] }),
            ),
    );
    let orca = cli(runner.clone());
    let inventory = orca.inventory(now()).unwrap();
    orca.conversation(&inventory, &id(BOT_CHAT)).unwrap();
    orca.questions(&inventory).unwrap();

    let calls = runner.calls();
    assert!(calls.len() >= 6);
    for args in calls {
        let head = format!("{} {}", args[0], args[1]);
        let head = if head == "bot item" {
            format!("{head} {}", args[2])
        } else {
            head
        };
        assert!(
            [
                "agent list",
                "agent read",
                "worktree ps",
                "bot list",
                "bot chats",
                "bot item list"
            ]
            .contains(&head.as_str()),
            "{args:?}"
        );
        assert!(!args.iter().any(|arg| arg == "--from"), "{args:?}");
    }
    assert!(
        runner
            .calls
            .lock()
            .unwrap()
            .iter()
            .all(|(program, _)| program == "/opt/orca-ide")
    );
}

/// このファイルの本体に、書き込みのコマンドの語がないこと。
#[test]
fn source_has_no_write_commands() {
    let source = include_str!("../orca.rs");
    for word in [
        "\"send\"",
        "\"reply\"",
        "\"comment\"",
        "\"set\"",
        "\"approve\"",
        "\"deny\"",
        "\"gate-resolve\"",
        "\"--from\"",
        "\"terminal\", ",
        "\"pair\"",
        "\"launch\"",
        "\"orchestration\"",
    ] {
        assert!(!source.contains(word), "{word} がある");
    }
}

#[test]
fn reads_entries_and_separates_mail_from_user_messages() {
    let sep = "─".repeat(60);
    let mail = format!(
        "──── From: ORCA_SESSION_ID:{upper} (orca_session_id:{WORKER}) (status) ────\n\
         Subject: 架空の件名\n架空の本文\n[Payload: {{\"taskId\":\"x\"}}]\n\
         [Reply: orca orchestration reply --id msg_x --body \"...\"]\n{sep}\n\n[Agent mail. 定型文]",
        upper = WORKER.to_uppercase()
    );
    let worker_mail =
        "──── From: STRUCTWORKER_AB (structworker_ab) (question) ────\nSubject: q\n本文";
    let runner = Arc::new(fixture().on(
        "agent read 00000000-0000-4000-8000-000000000001 --limit 100",
        json!({ "limited": true, "entries": [
            { "kind": "message", "role": "user", "text": "利用者の依頼" },
            { "kind": "message", "role": "user", "text": mail },
            { "kind": "message", "role": "user", "text": worker_mail },
            { "kind": "message", "role": "assistant", "text": "──── From: A (b) (status) ────" },
            { "kind": "tool", "name": "Bash", "state": "failed", "input": "秘密" },
            { "kind": "error", "text": "架空の失敗" },
            { "kind": "something_new", "text": "知らない種類" },
        ]}),
    ));
    let orca = cli(runner);
    let inventory = orca.inventory(now()).unwrap();
    let read = orca
        .conversation(&inventory, &id(BOT_CHAT))
        .unwrap()
        .unwrap();
    assert!(read.limited);
    assert_eq!(read.entries.len(), 6);
    assert!(matches!(&read.entries[0], OrcaEntry::Message(m) if m.role == OrcaRole::User));
    assert_eq!(
        read.entries[1],
        OrcaEntry::Mail(OrcaMail {
            from: "t-2".into(),
            mail_type: "status".into(),
            subject: Some("架空の件名".into()),
            text: "架空の本文".into(),
            shortened: false,
        })
    );
    assert!(
        matches!(&read.entries[2], OrcaEntry::Mail(m) if m.from == "worker" && m.text == "本文")
    );
    assert!(matches!(&read.entries[3], OrcaEntry::Message(m) if m.role == OrcaRole::Assistant));
    assert_eq!(
        read.entries[4],
        OrcaEntry::Tool(OrcaTool {
            name: "Bash".into(),
            state: OrcaToolState::Failed
        })
    );
    assert!(!format!("{:?}", read.entries).contains("秘密"));
}

#[test]
fn needs_you_items_drop_those_pointing_at_hidden_places() {
    let item = |number: u32, chat: &str, link: &str| {
        json!({
            "number": number, "title": format!("項目{number}"), "status": "needs_you",
            "chat": { "id": chat, "kind": "chat" },
            "links": [{ "kind": "pr", "ref": link }],
            "question": { "text": "背景の全文", "gist": "要点",
                          "decisions": [{ "question": "どちら", "replies": [{ "label": "A", "recommended": true }] }] },
            "updatedAt": NOW_MILLIS,
        })
    };
    let runner = Arc::new(fixture().on(
        "bot item list --bot dot --status needs_you --limit 100",
        json!({ "items": [
            item(1, BOT_CHAT, "pr:me/mine#1"),
            item(2, BOT_CHAT, "https://github.com/company/x/pull/1"),
            item(3, BUSINESS, "pr:me/mine#2"),
            item(4, "00000000-0000-4000-8000-00000000ffff", "pr:me/mine#3"),
        ]}),
    ));
    let orca = cli(runner);
    let inventory = orca.inventory(now()).unwrap();
    let questions = orca.questions(&inventory).unwrap();
    let numbers: Vec<u32> = questions.iter().map(|q| q.question.item_number).collect();
    assert_eq!(numbers, [1, 4]);
    assert_eq!(questions[0].question.chat, Some(id(BOT_CHAT)));
    assert_eq!(questions[0].question.context.as_deref(), Some("背景の全文"));
    assert_eq!(questions[0].gist.as_deref(), Some("要点"));
    assert!(questions[0].question.decisions[0].replies[0].recommended);
    assert_eq!(
        questions[1].question.chat, None,
        "読めないチャットは指さない"
    );
}

#[test]
fn failures_do_not_carry_command_output() {
    struct Broken(&'static str);
    impl CommandRunner for Broken {
        fn run(&self, _: &str, _: &[&str]) -> Result<CommandOutput, SourceError> {
            Ok(CommandOutput {
                code: Some(1),
                stdout: self.0.to_string(),
                stderr: "会話の本文".into(),
            })
        }
    }
    for stdout in [
        "会話の本文",
        r#"{"ok":false,"error":{"code":"agent_unknown","message":"会話の本文"}}"#,
        r#"{"ok":true,"result":{"agents":"会話の本文"}}"#,
    ] {
        let orca = OrcaCli::new(
            "orca",
            Arc::new(Broken(stdout)),
            PathPolicy::new(Path::new("/home/u"), Vec::new(), Vec::new()),
        );
        let message = orca.inventory(now()).unwrap_err().to_string();
        assert!(!message.contains("会話の本文"), "{message}");
        assert!(message.contains("agent list"), "{message}");
    }
}

/// このPCの本物の Orca を読む。表示するのは件数だけで、題や本文は出さない。
#[test]
#[ignore = "本物の Orca を呼ぶ"]
fn real_orca_reads_without_business_workspaces() {
    let home = std::path::PathBuf::from(std::env::var("HOME").unwrap());
    let runner = Arc::new(crate::SystemRunner::default());
    let orca = OrcaCli::new(
        "/opt/Orca/resources/bin/orca-ide",
        runner,
        PathPolicy::new(&home, Vec::new(), Vec::new()).with_excluded_names(["company".to_string()]),
    );
    let inventory = orca.inventory(now()).unwrap();
    let open = inventory.agents.iter().filter(|a| a.open).count();
    assert!(!inventory.bots.is_empty() && open > 0);
    for agent in &inventory.agents {
        assert!(!has_excluded_component(
            Path::new(&agent.workspace.path),
            &["company".to_string()]
        ));
    }
    let (mut read, mut messages, mut mails, mut tools) = (0, 0, 0, 0);
    for agent in &inventory.agents {
        let transcript = orca.conversation(&inventory, &agent.id).unwrap().unwrap();
        read += 1;
        for entry in transcript.entries {
            match entry {
                OrcaEntry::Message(_) => messages += 1,
                OrcaEntry::Mail(_) => mails += 1,
                OrcaEntry::Tool(_) => tools += 1,
                OrcaEntry::Failure(_) => {}
            }
        }
    }
    let questions = orca.questions(&inventory).unwrap();
    println!(
        "bot {}、エージェント {}（開いている {open}）、会話 {read} 件（発言 {messages}、メール {mails}、ツール {tools}）、Needs you {}",
        inventory.bots.len(),
        inventory.agents.len(),
        questions.len()
    );
}

/// 除外した workspace のエージェントは、親（依頼した側）と子も出さない。
#[test]
fn hides_parents_and_children_of_hidden_agents() {
    let parent = "00000000-0000-4000-8000-00000000000a";
    let child = "00000000-0000-4000-8000-00000000000b";
    let grandchild = "00000000-0000-4000-8000-00000000000c";
    let other = "00000000-0000-4000-8000-00000000000d";
    let runner = Arc::new(
        Orca::default()
            .on(
                "agent list",
                json!({ "agents": [
                    agent(parent, "a::w"), agent(child, "b::main"),
                    agent(grandchild, "a::w"), agent(other, "a::w"),
                ]}),
            )
            .on(
                "worktree ps --limit 1000",
                json!({ "worktrees": [
                    worktree("a::w", "/home/u/Projects/a", None, false, json!([
                        pane(parent, "p1", None),
                        pane(grandchild, "p3", Some("p2")),
                        pane(other, "p4", None),
                    ])),
                    worktree("b::main", "/home/u/company/b", None, false,
                             json!([pane(child, "p2", Some("p1"))])),
                ]}),
            )
            .on("bot list", json!({ "bots": [] })),
    );
    let inventory = cli(runner).inventory(now()).unwrap();
    let shown: Vec<&str> = inventory.agents.iter().map(|a| a.id.0.as_str()).collect();
    assert_eq!(shown, [other]);
}

#[test]
fn excluded_bot_names_and_truncated_lists() {
    let runner = Arc::new(fixture());
    let policy = PathPolicy::new(Path::new("/home/u"), Vec::new(), Vec::new())
        .with_excluded_names(["company".to_string()])
        .without_bots(["dot".to_string()]);
    let inventory = OrcaCli::new("orca", runner, policy)
        .inventory(now())
        .unwrap();
    assert!(inventory.bots.is_empty());
    assert!(inventory.agents.is_empty(), "{:?}", inventory.agents);

    let truncated = Arc::new(
        Orca::default()
            .on("agent list", json!({ "agents": [] }))
            .on(
                "worktree ps --limit 1000",
                json!({ "worktrees": [], "truncated": true }),
            )
            .on("bot list", json!({ "bots": [] })),
    );
    assert!(cli(truncated).inventory(now()).is_err());
}

#[test]
fn revalidate_applies_the_current_rules_without_calling_the_cli() {
    let runner = Arc::new(fixture());
    let reader = cli(runner.clone());
    let inventory = reader.inventory(now()).unwrap();
    let calls = runner.calls().len();

    // 同じ決まりなら、同じ内容のまま。
    let same = reader.revalidate(&inventory);
    assert_eq!(same.agents, inventory.agents);
    assert_eq!(same.bots, inventory.bots);

    // 取得のあとで除く対象になった bot は、チャットも出さない。
    let bot = inventory.bots[0].name.clone();
    let strict = OrcaCli::new(
        "/opt/orca-ide",
        runner.clone(),
        PathPolicy::new(Path::new("/home/u"), Vec::new(), Vec::new()).without_bots([bot.clone()]),
    );
    let narrowed = strict.revalidate(&inventory);
    assert!(narrowed.bots.iter().all(|b| b.name != bot));
    assert!(narrowed.agents.iter().all(|a| a.bot.as_ref() != Some(&bot)));
    assert!(narrowed.agents.len() < inventory.agents.len());
    assert_eq!(runner.calls().len(), calls);
}
