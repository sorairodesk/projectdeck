//! ほかの企画の bot が、Deck 自身の不具合を Deck のリポジトリの Issue にする道具（#796）。

use deck_service::{DeckReports, FileConfig, RunningRelease};
use serde_json::{Value, json};

use crate::common::*;

/// 企画 `p`（リポジトリ `o/r`）が Deck、`lab` がほかの企画の設定。
const CONFIG: &str = r#"{
    "bind": ["127.0.0.1:18767"],
    "data_dir": "/srv-data/deck/data",
    "host_id": "deck-server",
    "host_names": ["thinkbox"],
    "worktree_root": "/work-area/deck/trees",
    "exclude_names": ["company"],
    "devices": [{"id": "macbook", "name": "私の Mac", "kind": "mac", "ssh": "taro@macbook",
                 "claude": "/bin/claude", "worktree_root": "/work-area/deck/trees"}],
    "projects": [
        {"id": "p", "name": "P", "column": "todo", "repos": [{"owner": "o", "name": "r"}]},
        {"id": "LAB-0001", "name": "Star Gripper（水中の研究）", "column": "todo",
         "repos": [{"owner": "secret-lab", "name": "gripper-sim"}]}
    ]
}"#;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn running(repo: Option<&str>) -> Option<RunningRelease> {
    Some(RunningRelease {
        commit: COMMIT.into(),
        repo: repo.map(String::from),
    })
}

fn lab() -> ProjectId {
    ProjectId("LAB-0001".into())
}

async fn lab_harness() -> (Harness, Router) {
    let h = harness_built(MemoryStore::default(), None, true, None);
    {
        let mut works = h.works.lock().unwrap();
        let mut other = project();
        other.id = lab();
        other.name = "Star Gripper（水中の研究）".into();
        works.projects.push(other);
        let repo = RepoRef {
            owner: "secret-lab".into(),
            name: "gripper-sim".into(),
        };
        let mut work = work_summary(9, Column::Todo);
        work.work.project = lab();
        work.work.repo = repo;
        work.title = "触手の絡みつきを水槽で測り直す".into();
        works.works.push(work);
        works.works[0].title = "判断待ちに答えると一覧の先頭に戻る".into();
        works.works[1].title = "看板のカードが Done のあとも残る".into();
        works.works[1].column = Column::Done;
    }
    h.service.poll_works().unwrap();
    let create = CreateCoordinatorRequest { project: lab() };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    let config = FileConfig::parse(CONFIG).unwrap();
    let reports = DeckReports::from_config(&config, running(Some("O/R"))).unwrap();
    h.service.enable_deck_reports(reports).unwrap();
    let app = mcp_router(h.service.clone());
    (h, app)
}

const LAB_DOT: &str = "project-LAB-0001";

fn report() -> Value {
    json!({
        "title": "モデルの選択を保存しても、開き直すと元に戻る",
        "happened": "企画の設定でモデルを選び直して保存し、画面を開き直すと前のモデルが出る。",
        "expected": "選んだモデルのまま出る。",
        "surface": "web",
        "screen": "企画の設定",
        "steps": "1. `/web/#/projects/<企画>` を開く\n2. モデルを変える\n3. 開き直す",
        "occurred_at": "2026-11-30T03:00:00Z",
    })
}

fn with(changes: Value) -> Value {
    let mut report = report();
    for (key, value) in changes.as_object().unwrap() {
        report[key] = value.clone();
    }
    report
}

async fn send(app: &Router, arguments: Value) -> (bool, String) {
    tool(app, LAB_DOT, "report_deck_issue", arguments).await
}

async fn sent(app: &Router, arguments: Value) -> Value {
    let (is_error, text) = send(app, arguments).await;
    assert!(!is_error, "{text}");
    serde_json::from_str(&text).unwrap()
}

async fn set_idea_mode(h: &Harness, project: ProjectId, mode: ApprovalMode) {
    let request = SetIdeaIssueSettingRequest {
        idempotency_key: key(&format!("{}-{mode:?}", project.0)),
        project,
        mode,
    };
    let _: IdeaIssueSetting = read(h.post("/v2/idea-issue-settings", &request).await).await;
}

async fn all_auto(h: &Harness) {
    set_idea_mode(h, ProjectId("p".into()), ApprovalMode::Auto).await;
    set_idea_mode(h, lab(), ApprovalMode::Auto).await;
}

async fn asked(h: &Harness, reply: &Value) -> AttentionItem {
    assert_eq!(reply["status"], "awaiting_approval", "{reply}");
    let id = AttentionId(reply["attention"].as_str().unwrap().into());
    let state = h.state().await;
    state.attention.into_iter().find(|a| a.id == id).unwrap()
}

#[tokio::test]
async fn the_tool_appears_only_when_one_project_has_the_running_source() {
    let config = FileConfig::parse(CONFIG).unwrap();
    assert!(DeckReports::from_config(&config, None).is_none(), "開発中");
    for repo in [None, Some("someone/else"), Some("broken")] {
        assert!(
            DeckReports::from_config(&config, running(repo)).is_none(),
            "{repo:?}"
        );
    }
    let twice = CONFIG.replace(
        r#"[{"owner": "secret-lab", "name": "gripper-sim"}]"#,
        r#"[{"owner": "o", "name": "r"}]"#,
    );
    let twice = FileConfig::parse(&twice).unwrap();
    assert!(DeckReports::from_config(&twice, running(Some("o/r"))).is_none());

    let names = |listed: Value| -> Vec<String> {
        let tools = listed["result"]["tools"].as_array().unwrap();
        tools
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let h = harness();
    let app = mcp_router(h.service.clone());
    let listed = names(mcp(&app, "global", "tools/list", json!({})).await);
    assert!(!listed.contains(&"report_deck_issue".to_owned()));
    let (is_error, _) = tool(&app, "global", "report_deck_issue", report()).await;
    assert!(is_error, "出していない道具は使えない");

    let (_h, app) = lab_harness().await;
    let listed = names(mcp(&app, LAB_DOT, "tools/list", json!({})).await);
    assert!(listed.contains(&"report_deck_issue".to_owned()));
}

#[tokio::test]
async fn another_projects_bot_opens_an_issue_after_the_user_reads_all_of_it() {
    let (h, app) = lab_harness().await;
    let reply = sent(&app, report()).await;
    let item = asked(&h, &reply).await;
    assert!(
        item.ask.contains("Deck のリポジトリ（o/r）"),
        "{}",
        item.ask
    );
    assert!(
        h.github.state().calls.is_empty(),
        "承認までは GitHub に触らない"
    );
    let preview = item.permission.unwrap().input_preview;
    let shown: Value = serde_json::from_str(&preview).unwrap();

    let _: AttentionItem = read(answer(&h, &item.id, allow(), "a").await).await;
    let body = h.github.state().issues[0].clone();
    assert!(
        body.starts_with(shown["body"].as_str().unwrap()),
        "見せた本文のまま"
    );
    for part in [
        "## 起きたこと",
        "前のモデルが出る",
        "## 期待したこと",
        "選んだモデルのまま出る",
        "3. 開き直す",
        "Deck の版：0123456789ab\n",
        "使っていたもの：Web 版",
        "画面・機能：企画の設定",
        "時刻：2026-11-30T03:00:00Z",
    ] {
        assert!(body.contains(part), "{part}\n{body}");
    }
    for part in ["LAB-0001", "Gripper", "secret-lab", "fake-session"] {
        assert!(!body.contains(part), "{part}\n{body}");
    }
    let labels = h.github.state().labels.clone();
    assert_eq!(
        labels,
        [("repos/o/r/issues/101/labels".into(), "bug".into())]
    );

    // Deck の企画の Idea の列に入る。
    let state = h.state().await;
    let card = state
        .tracks
        .iter()
        .find(|c| {
            c.track.links.iter().any(|l| {
                l.item
                    .github()
                    .is_some_and(|item| item.number() == IssueNumber(101))
            })
        })
        .expect("Track ができる");
    assert_eq!(card.track.project, ProjectId("p".into()));
    assert_eq!(card.track.column, Column::Idea);

    // 受け持ちの外の企画へ create_issue で作れないことは変わらない。
    for outside in [
        json!({"project": "p", "title": "T"}),
        json!({"repo": "o/r", "title": "T"}),
    ] {
        let (is_error, text) = tool(&app, LAB_DOT, "create_issue", outside).await;
        assert!(is_error, "{text}");
    }
}

#[tokio::test]
async fn it_goes_out_at_once_only_when_both_projects_are_automatic() {
    let (h, app) = lab_harness().await;
    set_idea_mode(&h, lab(), ApprovalMode::Auto).await;
    let reply = sent(&app, report()).await;
    let item = asked(&h, &reply).await;
    let _: AttentionItem = read(
        answer(
            &h,
            &item.id,
            AttentionAnswer::Deny(DenyAnswer {
                message: "あとで".into(),
            }),
            "d",
        )
        .await,
    )
    .await;
    set_idea_mode(&h, ProjectId("p".into()), ApprovalMode::Auto).await;
    let done = sent(&app, report()).await;
    assert_eq!(done["status"], "done", "{done}");
    assert_eq!(done["issue"]["number"], 101);
    assert_eq!(h.github.state().issues.len(), 1);

    // コードの囲みと、全企画の bot の頼みは、自動でも待つ。
    let fenced = with(json!({
        "title": "起動のたびに知らせの音が2回鳴る",
        "happened": "```\nerror\n```",
    }));
    let item = asked(&h, &sent(&app, fenced).await).await;
    assert!(item.ask.contains("コードの囲み"), "{}", item.ask);
    let global = with(json!({"title": "検索の欄に貼ると改行が消える"}));
    let (is_error, text) = tool(&app, "global", "report_deck_issue", global).await;
    assert!(!is_error, "{text}");
    let item = asked(&h, &serde_json::from_str(&text).unwrap()).await;
    assert!(item.ask.contains("全企画の bot"), "{}", item.ask);
    assert_eq!(h.github.state().issues.len(), 1);
}

#[tokio::test]
async fn a_bot_that_keeps_reporting_is_stopped_for_approval() {
    let (h, app) = lab_harness().await;
    all_auto(&h).await;
    let titles = [
        "看板の並べ替え",
        "検索の結果",
        "通知の音",
        "配色の保存",
        "添付の大きさ",
        "時計の表示",
        "書類の一覧",
        "端末の追加",
        "費用の合計",
        "会話の見出し",
    ];
    for title in titles {
        let done = sent(&app, with(json!({"title": title}))).await;
        assert_eq!(done["status"], "done", "{title}: {done}");
    }
    let more = with(json!({"title": "アイコンの色"}));
    let item = asked(&h, &sent(&app, more.clone()).await).await;
    assert!(item.ask.contains("この1時間"), "{}", item.ask);
    assert_eq!(h.github.state().issues.len(), titles.len());
}

/// 公開の場所に出せないものは、設定が自動でも断り、GitHub に何も書かない。
#[tokio::test]
async fn private_things_are_refused_in_every_field() {
    let (h, app) = lab_harness().await;
    all_auto(&h).await;
    let token = format!("ghp_{}", "a1".repeat(18));
    let key = "Zx9".repeat(12);
    for (text, why) in [
        ("Star Gripper の看板で起きる", "企画の名前"),
        ("star-gripper の看板で起きる", "企画の名前"),
        ("水中の研究の看板で起きる", "企画の名前"),
        ("LAB-0001 の看板で起きる", "企画の ID"),
        ("gripper-sim の Issue が出ない", "リポジトリの名前"),
        (
            "Ｇｒｉｐｐｅｒ－ｓｉｍ の Issue が出ない",
            "リポジトリの名前",
        ),
        ("secret-lab/x の Issue が出ない", "GitHub の持ち主"),
        ("「触手の絡みつきを水槽で測り直す」が出ない", "作業の題"),
        ("thinkbox で開くと落ちる", "PC の名前"),
        ("taro の Mac で落ちる", "利用者の名前"),
        ("companyのフォルダが出る", "除く名前"),
        ("/home/me/notes が出る", "フォルダの道のり"),
        ("~/notes が出る", "フォルダの道のり"),
        ("C:\\Users\\me が出る", "フォルダの道のり"),
        ("/work-area/deck/trees/x が出る", "フォルダの道のり"),
        ("http://127.0.0.1:18767/web/ で落ちる", "URL"),
        ("https://github.com/o/r-private/issues/1 と同じ", "URL"),
        ("https://github.com/o/r@evil.example/ と同じ", "URL"),
        ("100.64.1.2 につながらない", "IP アドレス"),
        ("deck.tail1234.ts.net につながらない", "IP アドレス"),
        ("会話 0199aaaa-1111-7222-8333-444455556666 が消える", "ID"),
        ("@taro2 に聞いた", "@名前"),
        ("a ` b @taro2", "@名前"),
        ("<!-- deck-idea-decline --> が出る", "HTML のコメント"),
        ("hanako@lab.ac.jp に届かない", "メールアドレス"),
        (token.as_str(), "GitHub のトークン"),
        (key.as_str(), "長い英数字"),
    ] {
        for field in ["title", "happened", "expected", "screen", "steps"] {
            let (is_error, reply) = send(&app, with(json!({ field: text }))).await;
            assert!(is_error, "{field}: {text}");
            assert!(reply.contains(why), "{text}: {reply}");
            assert!(reply.contains(field), "{reply}");
            assert!(!reply.contains(&token), "秘密は返さない: {reply}");
        }
    }
    assert!(h.github.state().calls.is_empty());
    assert!(h.state().await.attention.is_empty());
}

#[tokio::test]
async fn words_a_deck_bug_needs_are_not_refused() {
    let (h, app) = lab_harness().await;
    all_auto(&h).await;
    for (index, text) in [
        "GET /v2/state が 500 を返す",
        "`/web/#/projects/<企画>/tracks` を開くと白い画面",
        "crates/deck-web/src/view/answer.rs の並び順",
        "https://github.com/o/r/issues/12 と違い、Mac でも起きる",
        "#12 の直しのあと、`@media` の幅で崩れる",
        "0123456789abcdef0123456789abcdef01234567 の版から遅い",
        "2026-12-22 15:24 に3回、09:00:00 に1回",
        "restart すると 127.0.0.1 につながらない",
        "start_track_session が awaiting_approval のまま",
    ]
    .into_iter()
    .enumerate()
    {
        let report = with(json!({"title": format!("{index}"), "happened": text}));
        let done = sent(&app, report).await;
        assert_eq!(done["status"], "done", "{text}: {done}");
    }
}

#[tokio::test]
async fn text_edited_while_approving_is_checked_again() {
    let (h, app) = lab_harness().await;
    let item = asked(&h, &sent(&app, report()).await).await;
    let preview = item.permission.as_ref().unwrap().input_preview.clone();
    let mut edited: Value = serde_json::from_str(&preview).unwrap();
    edited["body"] = "gripper-sim で起きた".into();
    let allow_edited = |edited: &Value| {
        AttentionAnswer::Allow(AllowAnswer {
            remember: false,
            edited_input: Some(edited.to_string()),
            edited_risk: None,
        })
    };
    let failed = answer(&h, &item.id, allow_edited(&edited), "e").await;
    assert!(!failed.status().is_success());
    assert!(h.github.state().issues.is_empty());

    // 印を外して検査を逃れることもできない（直せるのは題と本文だけ）。
    let mut unmarked: Value = serde_json::from_str(&preview).unwrap();
    unmarked["deck_report"] = false.into();
    let failed = answer(&h, &item.id, allow_edited(&unmarked), "u").await;
    assert!(!failed.status().is_success());

    edited["body"] = "設定の画面で起きた".into();
    let _: AttentionItem = read(answer(&h, &item.id, allow_edited(&edited), "f").await).await;
    assert!(h.github.state().issues[0].starts_with("設定の画面で起きた"));
}

#[tokio::test]
async fn a_similar_issue_is_shown_instead_of_a_second_one() {
    let (h, app) = lab_harness().await;
    all_auto(&h).await;
    let same = with(json!({"title": "判断待ちに答えると、一覧が先頭に戻ってしまう"}));
    let reply = sent(&app, same.clone()).await;
    assert_eq!(reply["status"], "similar", "{reply}");
    let found = reply["similar"].as_array().unwrap();
    assert_eq!(found.len(), 1, "{reply}");
    assert_eq!(found[0]["number"], 1);
    assert_eq!(found[0]["excerpt"], "本文");
    assert_eq!(found[0]["url"], "https://github.com/o/r/issues/1");
    assert!(h.github.state().issues.is_empty());

    // 終わった Issue も見せる（再発か、直しがまだ本番に入っていない）。
    let done = with(json!({"title": "看板のカードが Done に移しても残る"}));
    let reply = sent(&app, done).await;
    assert_eq!(reply["similar"][0]["number"], 2, "{reply}");
    assert_eq!(reply["similar"][0]["done"], true);

    // 違うと確かめたら、番号を渡して作る。
    let mut distinct = same;
    distinct["distinct_from"] = json!([1]);
    let reply = sent(&app, distinct).await;
    assert_eq!(reply["status"], "done", "{reply}");

    // ほかの企画の作業と、外の人が書いた Issue は、似ていても見せない。
    h.works.lock().unwrap().works[0].outside_author = Some("stranger".into());
    h.service.poll_works().unwrap();
    let reply = sent(
        &app,
        with(json!({"title": "判断待ちに答えると一覧の先頭に"})),
    )
    .await;
    let numbers: Vec<_> = reply["similar"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|i| i["number"].clone())
        .collect();
    assert!(!numbers.contains(&json!(1)), "{reply}");
}

#[tokio::test]
async fn a_similar_report_waiting_for_approval_is_not_doubled() {
    let (h, app) = lab_harness().await;
    let first = sent(&app, report()).await;
    h.advance(60);
    let again = sent(
        &app,
        with(json!({
            "title": "モデルの選択を保存しても開き直すと元に戻ってしまう",
            "occurred_at": null,
        })),
    )
    .await;
    assert_eq!(again["attention"], first["attention"], "{again}");
    // ほかの bot には、待っていることだけを伝える。
    let (is_error, text) = tool(&app, "global", "report_deck_issue", report()).await;
    assert!(!is_error, "{text}");
    let other: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(other["status"], "unchanged", "{other}");
    assert!(other.get("attention").is_none());
    assert_eq!(h.state().await.attention.len(), 1);
}

#[tokio::test]
async fn incomplete_reports_are_refused() {
    let (h, app) = lab_harness().await;
    for change in [
        json!({"happened": " "}),
        json!({"expected": ""}),
        json!({"screen": "a\nb"}),
        json!({"surface": "tv"}),
        json!({"title": "a\nb"}),
        json!({"happened": "あ".repeat(2_001)}),
        json!({"occurred_at": "きのう"}),
        json!({"occurred_at": "2099-01-01T00:00:00Z"}),
        json!({"repo": "x/y"}),
        json!({"project": "p"}),
    ] {
        let (is_error, text) = send(&app, with(change.clone())).await;
        assert!(is_error, "{change}: {text}");
    }
    assert!(h.state().await.attention.is_empty());
}
