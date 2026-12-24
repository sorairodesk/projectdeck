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
    "ntfy": {"topic": "deck-topic-x7"},
    "projects": [
        {"id": "p", "name": "P", "column": "todo", "repos": [{"owner": "o", "name": "r"}]},
        {"id": "LAB-0001", "name": "Hidden Tool（ひみつの道具）", "column": "todo",
         "repos": [{"owner": "hidden-org", "name": "parts-kit"}]}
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
    lab_harness_with(CONFIG).await
}

async fn lab_harness_with(config: &str) -> (Harness, Router) {
    let h = harness_built(MemoryStore::default(), None, true, None);
    {
        let mut works = h.works.lock().unwrap();
        let mut other = project();
        other.id = lab();
        other.name = "Hidden Tool（ひみつの道具）".into();
        works.projects.push(other);
        let repo = RepoRef {
            owner: "hidden-org".into(),
            name: "parts-kit".into(),
        };
        let mut work = work_summary(9, Column::Todo);
        work.work.project = lab();
        work.work.repo = repo;
        work.title = "ひみつの部品の長さを工場で測り直す".into();
        works.works.push(work);
        works.works[0].title = "判断待ちに答えると一覧の先頭に戻る".into();
        works.works[1].title = "看板のカードが Done のあとも残る".into();
        works.works[1].column = Column::Done;
    }
    h.service.poll_works().unwrap();
    let create = CreateCoordinatorRequest { project: lab() };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    let config = FileConfig::parse(config).unwrap();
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
        r#"[{"owner": "hidden-org", "name": "parts-kit"}]"#,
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
    for part in ["LAB-0001", "Hidden", "hidden-org", "fake-session"] {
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

/// どの bot が頼んでも、設定が「自動」でも、利用者が見るまで作らない。
#[tokio::test]
async fn every_bots_report_waits_even_when_everything_is_automatic() {
    let (h, app) = lab_harness().await;
    all_auto(&h).await;
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    for (dot, title) in [
        (LAB_DOT, "起動のたびに知らせの音が2回鳴る"),
        ("global", "検索の欄に貼ると改行が消える"),
        ("project-p", "配色を選んでも前の色のまま"),
    ] {
        let (is_error, text) = tool(
            &app,
            dot,
            "report_deck_issue",
            with(json!({"title": title})),
        )
        .await;
        assert!(!is_error, "{text}");
        let item = asked(&h, &serde_json::from_str(&text).unwrap()).await;
        assert!(item.ask.contains("設定が自動でも"), "{dot}: {}", item.ask);
    }
    assert!(h.github.state().calls.is_empty());
}

/// 公開の場所に出せないものは、設定が自動でも断り、GitHub に何も書かない。
#[tokio::test]
async fn private_things_are_refused_in_every_field() {
    let (h, app) = lab_harness().await;
    all_auto(&h).await;
    let token = format!("ghp_{}", "a1".repeat(18));
    let key = "Zx9".repeat(12);
    for (text, why) in [
        ("Hidden Tool の看板で起きる", "企画の名前"),
        ("hidden-tool の看板で起きる", "企画の名前"),
        ("ひみつの道具の看板で起きる", "企画の名前"),
        ("LAB-0001 の看板で起きる", "企画の ID"),
        ("parts-kit の Issue が出ない", "リポジトリの名前"),
        ("Ｐａｒｔｓ－ｋｉｔ の Issue が出ない", "リポジトリの名前"),
        ("hidden-org/x の Issue が出ない", "GitHub の持ち主"),
        ("「ひみつの部品の長さを工場で測り直す」が出ない", "作業の題"),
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
        ("db.internal.example.org につながらない", "IP アドレス"),
        ("会話 0199aaaa-1111-7222-8333-444455556666 が消える", "ID"),
        ("@taro2 に聞いた", "@名前"),
        ("a ` b @taro2", "@名前"),
        ("<!-- deck-idea-decline --> が出る", "HTML のコメント"),
        ("hanako@lab.ac.jp に届かない", "メールアドレス"),
        (token.as_str(), "GitHub のトークン"),
        ("sk-proj-Ab1Ab1Ab1Ab1Ab1Ab1 が出る", "鍵の形"),
        ("xapp-1-A0B1B1B1B1B1 が出る", "鍵の形"),
        ("AIzaSyAb1-Ab1-Ab1-Ab1-Ab1 が出る", "鍵の形"),
        ("password=hunter2-lab が出る", "鍵の形"),
        ("session_01EJwpX1nGpm4Rd4KvcWj1cr が消える", "鍵の形"),
        ("deck-topic-x7 に届かない", "通知の宛先"),
        (
            "github.com/another-org/private-game/issues/3 で起きる",
            "URL",
        ),
        ("docs.google.com/document/d/abc で起きる", "URL"),
        ("![x](//evil.example/a.png)", "URL"),
        ("another-org/private-game#12 と同じ", "リポジトリへの参照"),
        ("$HOME/lab/plan が出る", "フォルダの道のり"),
        ("/data/lab/plan が出る", "フォルダの道のり"),
        ("/workspace/unreleased/main.rs で落ちる", "フォルダの道のり"),
        ("D:/lab/plan で落ちる", "フォルダの道のり"),
        ("\\\\nas\\lab で落ちる", "フォルダの道のり"),
        ("Documents/draft.tex が出る", "フォルダの道のり"),
        ("2001:db8:1:2::5 につながらない", "IP アドレス"),
        ("ひみつの部品の長さを工場て\u{3099}測り直す", "作業の題"),
        ("ta\u{200b}ro で起きる", "見えない文字"),
        ("普通の\u{202e}文\u{202c}", "見えない文字"),
        ("普通の文\u{e0061}\u{e0062}", "見えない文字"),
        ("\\`@octocat\\` に聞いた", "@名前"),
        ("` @octocat ``", "@名前"),
        ("保存先は/data2/lab/plan が出る", "フォルダの道のり"),
        ("保存先：/data2/lab/plan が出る", "フォルダの道のり"),
        ("discord.gg/abcd で聞いた", "URL"),
        ("Authorization: Bearer abc123def456ghi789", "鍵の形"),
        ("aws_secret_access_key = wJalrXUtnFEMI", "鍵の形"),
        ("普通\u{fe01}の\u{2028}文", "見えない文字"),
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
        "`std::fs::read` が失敗し、`session_withheld` が true になる",
        "/web/#/projects と /v2/state と /mcp/global を開く。/compact と /goal は使える",
        "看板/一覧/Track/Issue の並びと、macOS の ✔️ の印",
        "`settings.local.json` と、token: 200000 と、`` a ` @b `` と、👨\u{200d}👩\u{200d}👧 の絵文字",
        "github.com/o/r/pull/3 と o/r#12 のあと、09:00:00 に起きる",
    ]
    .into_iter()
    .enumerate()
    {
        let report = with(json!({"title": format!("{index}"), "happened": text}));
        let item = asked(&h, &sent(&app, report).await).await;
        // 作る直前の検査も通る。
        let response = answer(&h, &item.id, allow(), &format!("w{index}")).await;
        assert!(
            response.status().is_success(),
            "{text}: 許可したのに作られない"
        );
    }
}

#[tokio::test]
async fn text_edited_while_approving_is_checked_again() {
    let (h, app) = lab_harness().await;
    let item = asked(&h, &sent(&app, report()).await).await;
    let preview = item.permission.as_ref().unwrap().input_preview.clone();
    let mut edited: Value = serde_json::from_str(&preview).unwrap();
    edited["body"] = "parts-kit で起きた".into();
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

    // 種類や作成先を変えて検査を逃れることもできない（直せるのは題と本文だけ）。
    for (field, value) in [
        ("op", json!("create_issue")),
        ("project", json!("LAB-0001")),
        ("repo", json!({"owner": "hidden-org", "name": "parts-kit"})),
    ] {
        let mut changed: Value = serde_json::from_str(&preview).unwrap();
        changed[field] = value;
        let failed = answer(&h, &item.id, allow_edited(&changed), field).await;
        assert!(!failed.status().is_success(), "{field}");
    }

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
    asked(&h, &sent(&app, distinct).await).await;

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

/// 「自動」は、その企画の Idea をその企画のリポジトリに作る許し。ほかの企画の中身が、だれも見ないまま公開の
/// Issue になってはいけない（独立レビュー P1-1）。待つ間も、bot は元の作業を続けられる。
#[tokio::test]
async fn another_projects_report_never_goes_out_unseen_and_does_not_block_its_bot() {
    let (h, app) = lab_harness().await;
    all_auto(&h).await;
    let secret = "「作品X」の発売日を早める作業のカードで、題が途中で切れて出る。";
    let reply = sent(
        &app,
        with(json!({"title": "カードの題が途中で切れる", "happened": secret})),
    )
    .await;
    assert!(
        h.github.state().issues.is_empty(),
        "利用者が見ないまま公開された: {reply}"
    );
    let item = asked(&h, &reply).await;
    assert!(item.ask.contains("設定が自動でも"), "{}", item.ask);
    assert!(
        reply["message"]
            .as_str()
            .unwrap()
            .contains("元の作業を続ける"),
        "{reply}"
    );

    // 承認が開いたままでも、自分の企画の書き込みはそのまま行える。
    let (is_error, text) = tool(
        &app,
        LAB_DOT,
        "create_track",
        json!({"title": "測り直しの段取り"}),
    )
    .await;
    assert!(!is_error, "{text}");
    let track: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(track["status"], "done", "{track}");
    let (is_error, text) = tool(&app, LAB_DOT, "deck_state", json!({})).await;
    assert!(!is_error, "{text}");
    asked(&h, &reply).await;
}

/// 承認の画面には、題と、改行したままの本文を出す（JSON の中の `\n` でつながった1行にしない）。
#[tokio::test]
async fn the_user_reads_the_report_as_text() {
    let (h, app) = lab_harness().await;
    let item = asked(&h, &sent(&app, report()).await).await;
    let shown = item.display.unwrap().permission_input.unwrap();
    assert!(shown.contains("モデルの選択を保存しても"), "{shown}");
    assert!(shown.contains("\n\n## 期待したこと\n\n"), "{shown}");
    assert!(!shown.contains("\\n"), "{shown}");
}

/// Deck が足す決まり文句や、ふつうの製品名と同じ名前の端末・企画があっても、報告は作れる（P1-2）。
#[tokio::test]
async fn names_that_are_ordinary_words_do_not_stop_reports() {
    let devices = r#""devices": [{"id": "iphone", "name": "iPhone", "kind": "phone"},
        {"id": "env", "name": "環境", "kind": "phone"}, {"id": "ipad", "name": "iPad", "kind": "phone"},"#;
    let titles = [
        "配色の保存",
        "通知の音",
        "時計の表示",
        "費用の合計",
        "添付の大きさ",
        "書類の並び",
    ];
    for name in [
        "作業", "研究", "検索", "Report", "Search", "Board", "環境", "時刻", "機能",
    ] {
        let (h, app) = lab_harness_with(&CONFIG.replace(r#""devices": ["#, devices)).await;
        h.works.lock().unwrap().projects[1].name = name.into();
        h.service.poll_works().unwrap();
        for (index, surface) in ["web", "mac", "ios", "cli", "bot", "other"]
            .iter()
            .enumerate()
        {
            let reply = sent(
                &app,
                with(json!({
                    "title": titles[index],
                    "surface": surface,
                    "happened": "iPhone の検索の欄で作業のカードを開くと、board の search が report と違う。研究ではない",
                })),
            )
            .await;
            let item = asked(&h, &reply).await;
            let response = answer(&h, &item.id, allow(), &format!("a{index}")).await;
            assert!(
                response.status().is_success(),
                "{name} {surface}: 許可したのに作られない"
            );
        }
        assert_eq!(h.github.state().issues.len(), 6, "{name}");
    }

    // ほかの企画の名前かもしれない一般の言葉は、断らずに、承認の問いに書く。
    let (h, app) = lab_harness().await;
    h.works.lock().unwrap().projects[1].name = "検索".into();
    h.service.poll_works().unwrap();
    let reply = sent(&app, with(json!({"happened": "検索の欄が消える"}))).await;
    let item = asked(&h, &reply).await;
    assert!(item.ask.contains("企画の名前「検索」"), "{}", item.ask);
}

/// Deck の持ち主やリポジトリの名前の一部と同じ名前の企画も、見つける。
#[tokio::test]
async fn a_name_inside_decks_own_name_is_still_private() {
    let own = r#"{"owner": "sorairodesk", "name": "projectdeck"}"#;
    let config = CONFIG.replace(r#"{"owner": "o", "name": "r"}"#, own);
    let config = FileConfig::parse(&config).unwrap();
    let h = harness_built(MemoryStore::default(), None, true, None);
    {
        let mut other = project();
        other.id = lab();
        other.name = "Sorairo".into();
        h.works.lock().unwrap().projects.push(other);
    }
    h.service.poll_works().unwrap();
    let create = CreateCoordinatorRequest { project: lab() };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    let reports =
        DeckReports::from_config(&config, running(Some("sorairodesk/projectdeck"))).unwrap();
    h.service.enable_deck_reports(reports).unwrap();
    let app = mcp_router(h.service.clone());
    let (is_error, text) = send(&app, with(json!({"happened": "Sorairo の看板で起きる"}))).await;
    assert!(is_error, "企画の名前が通った: {text}");
}

/// 似た報告が待っていても、別の不具合だと確かめたら出せる。待ちは増えすぎない。
#[tokio::test]
async fn a_different_trouble_can_wait_beside_a_similar_one_up_to_a_limit() {
    let (h, app) = lab_harness().await;
    let _ = sent(
        &app,
        with(json!({"title": "企画の設定でモデルを保存すると元に戻る"})),
    )
    .await;
    let other = with(json!({
        "title": "企画の設定で配色を保存すると元に戻る",
        "distinct_from_waiting": true,
    }));
    let reply = sent(&app, other).await;
    assert_eq!(h.state().await.attention.len(), 2, "{reply}");
    let titles = [
        "看板の並べ替え",
        "検索の結果",
        "通知の音",
        "添付の大きさ",
        "時計の表示",
        "書類の一覧",
        "端末の追加",
        "費用の合計",
        "会話の見出し",
        "アイコンの色",
    ];
    for title in titles {
        sent(&app, with(json!({"title": title}))).await;
    }
    assert_eq!(h.state().await.attention.len(), 10);
    let reply = sent(&app, with(json!({"title": "起動の遅さ"}))).await;
    assert_eq!(reply["status"], "unchanged", "{reply}");
}

/// 利用者が直した文が断られても、その文に書いた言葉は、頼んだ bot に伝えない。
#[tokio::test]
async fn words_the_user_typed_are_not_told_to_the_bot() {
    let (h, app) = lab_harness().await;
    let item = asked(&h, &sent(&app, report()).await).await;
    let preview = &item.permission.as_ref().unwrap().input_preview;
    let mut edited: Value = serde_json::from_str(preview).unwrap();
    edited["body"] = "thinkbox で起きた".into();
    let allow = AttentionAnswer::Allow(AllowAnswer {
        remember: false,
        edited_input: Some(edited.to_string()),
        edited_risk: None,
    });
    let failed = answer(&h, &item.id, allow, "e").await;
    assert!(!failed.status().is_success());
    let shown = String::from_utf8(
        failed
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(shown.contains("thinkbox"), "利用者には示す: {shown}");
    let told: Vec<String> = h.sent().into_iter().map(|(_, text)| text).collect();
    assert!(
        told.iter().any(|t| t.contains("行えませんでした")),
        "{told:?}"
    );
    assert!(!told.iter().any(|t| t.contains("thinkbox")), "{told:?}");
}

/// 前の版は知らない種類の書き込みとして読めず、勝手に作らない（ふつうの `create_issue` と読ませない）。
#[tokio::test]
async fn an_older_version_cannot_take_a_waiting_report_for_an_ordinary_issue() {
    let (h, app) = lab_harness().await;
    let item = asked(&h, &sent(&app, report()).await).await;
    let preview = &item.permission.as_ref().unwrap().input_preview;
    let shown: Value = serde_json::from_str(preview).unwrap();
    assert_eq!(shown["op"], "report_deck_issue", "{shown}");
}

/// 型の付いた製品の名前の端末も、断らない。手元で付けた名前は断る。
#[tokio::test]
async fn product_names_with_a_model_do_not_stop_reports() {
    for (id, name) in [
        ("iphone-15-pro", "iPhone 15 Pro"),
        ("iphone-16e", "iPhone 16e"),
        ("galaxy-z", "Galaxy Z Flip6"),
        ("macbook-air", "MacBook Air M3"),
        ("mac-mini", "Mac mini"),
        ("galaxy", "Galaxy S24"),
        ("thinkpad", "ThinkPad"),
        ("raspberry-pi", "Raspberry Pi 5"),
        ("tablet", "タブレット"),
        ("notepc", "ノートPC"),
        ("phone", "スマホ"),
    ] {
        let device = format!(r#""devices": [{{"id": "{id}", "name": "{name}", "kind": "phone"}},"#);
        let (h, app) = lab_harness_with(&CONFIG.replace(r#""devices": ["#, &device)).await;
        let text = format!("{name} で開くと崩れる。{id} でも同じ");
        let item = asked(&h, &sent(&app, with(json!({"happened": text}))).await).await;
        let response = answer(&h, &item.id, allow(), "a").await;
        assert!(response.status().is_success(), "{name}");
    }
    let device = r#""devices": [{"id": "taro-iphone", "name": "たろうの iPhone", "kind": "phone"},
        {"id": "max", "name": "Max", "kind": "phone"},
        {"id": "desktop-a123456", "name": "neo-macbook", "kind": "other"},
        {"id": "pixel-server", "name": "Pixel", "kind": "other"},"#;
    let (_h, app) = lab_harness_with(&CONFIG.replace(r#""devices": ["#, device)).await;
    for text in [
        "taro-iphone で崩れる",
        "たろうの iPhone で崩れる",
        "pixel-server で崩れる",
        "max で崩れる",
        "neo-macbook で崩れる",
        "DESKTOP-A123456 で崩れる",
    ] {
        let (is_error, reply) = send(&app, with(json!({"happened": text}))).await;
        assert!(is_error && reply.contains("PC の名前"), "{text}: {reply}");
    }
}

/// 頼んだあとで同じ題の Track ができても、許可した報告は作れる。利用者が直して新しく入れた題は断る。
#[tokio::test]
async fn a_title_made_after_the_report_does_not_stop_the_approval() {
    let (h, app) = lab_harness().await;
    let item = asked(&h, &sent(&app, report()).await).await;
    let title = json!({"title": report()["title"]});
    let (is_error, text) = tool(&app, LAB_DOT, "create_track", title).await;
    assert!(!is_error, "{text}");
    let preview = &item.permission.as_ref().unwrap().input_preview;
    let edit = |body: &str| {
        let mut edited: Value = serde_json::from_str(preview).unwrap();
        edited["body"] = body.into();
        AttentionAnswer::Allow(AllowAnswer {
            remember: false,
            edited_input: Some(edited.to_string()),
            edited_risk: None,
        })
    };
    let failed = answer(
        &h,
        &item.id,
        edit("ひみつの部品の長さを工場で測り直す"),
        "e",
    )
    .await;
    assert!(!failed.status().is_success());
    assert!(h.github.state().issues.is_empty());
    let told: Vec<String> = h.sent().into_iter().map(|(_, text)| text).collect();
    assert!(
        told.iter().any(|t| t.contains("行えませんでした")),
        "{told:?}"
    );
    assert!(!told.iter().any(|t| t.contains("測り直す")), "{told:?}");
    let response = answer(&h, &item.id, edit("直した本文"), "a").await;
    assert!(response.status().is_success(), "許可したのに作られない");
}

/// Deck のリポジトリの名前で始まる、別のリポジトリも見つける。
#[tokio::test]
async fn a_repository_that_extends_decks_own_name_is_private() {
    let (h, app) = lab_harness().await;
    h.works.lock().unwrap().projects[1].repos = vec![RepoRef {
        owner: "o".into(),
        name: "r-lab".into(),
    }];
    h.service.poll_works().unwrap();
    let (is_error, reply) = send(&app, with(json!({"happened": "o/r-lab で起きる"}))).await;
    assert!(is_error && reply.contains("リポジトリの名前"), "{reply}");
}

/// bot の停止中（#773）は、承認の判断待ちも開かない。
#[tokio::test]
async fn a_paused_bot_reports_nothing() {
    let (h, app) = lab_harness().await;
    pause_bot(&h);
    let (is_error, text) = send(&app, report()).await;
    assert!(is_error && text.contains("bot_pause_fenced"), "{text}");
    assert!(h.state().await.attention.is_empty());
    resume_bot(&h);
    asked(&h, &sent(&app, report()).await).await;
}

/// 報告の Issue に付けるラベルの結果が分からなければ、bot は停止済みにならない（#1186）。
#[tokio::test]
async fn a_label_whose_result_is_unknown_holds_the_pause() {
    for refused in [false, true] {
        let (h, app) = lab_harness().await;
        let item = asked(&h, &sent(&app, report()).await).await;
        {
            let mut github = h.github.state();
            github.fail_label = true;
            github.refused = refused;
        }
        let response = answer(&h, &item.id, allow(), "a").await;
        assert!(response.status().is_success(), "Issue はできている");
        register_sessions(&h, None);
        pause_bot(&h);
        let expected = match refused {
            true => BotPhase::Paused,
            false => BotPhase::Pausing,
        };
        assert_eq!(h.service.bot_drive().unwrap(), expected);
        if refused {
            continue;
        }
        // 利用者が今のラベルを見て、確かめて閉じれば停止済みになる。
        h.clock.0.fetch_add(300, Ordering::SeqCst);
        let shown = crate::bot_tools::closed_by_owner(&h);
        assert!(shown.contains("のラベル：なし"), "{shown}");
        assert_eq!(h.service.bot_drive().unwrap(), BotPhase::Paused);
    }
}
