//! 統括 bot の道具の GitHub への書き込みと、bot の一時停止（#1186）。どれも停止の台帳に残り、結果の分からない
//! ものがある間は停止済みにならない。終わりの2つは、道具の引数の確かめ（#1816）。

use serde_json::{Value, json};

use crate::bot_control::pause;
use crate::common::*;
use crate::dot::{new_project_dot_harness, written};
use crate::duet::{duet_mcp, duet_tool};

/// 企画の dot。Issue を作るのも精査を書くのも、承認を挟まない。
async fn auto_harness() -> (Harness, Router) {
    let (h, app) = new_project_dot_harness(MemoryStore::default()).await;
    h.set_mode(ApprovalMode::Auto, "auto").await;
    (h, app)
}

/// 照合の間隔をあけて、停止を進める。
fn drive(h: &Harness) -> BotPhase {
    h.clock.0.fetch_add(20, Ordering::SeqCst);
    h.service.bot_drive().unwrap()
}

/// 停止して進める。
fn paused(h: &Harness) -> BotPhase {
    pause(&h.service);
    drive(h)
}

/// 停止を妨げている書き込みの説明。
fn held_by(h: &Harness) -> Vec<String> {
    let status = h.service.bot_status().unwrap();
    status.unresolved.into_iter().map(|u| u.detail).collect()
}

/// GitHub に送った書き込みのうち、パスか語が `what` で終わるものの数。
fn sends(h: &Harness, what: &str) -> usize {
    let state = h.github.state();
    let writes = state
        .calls
        .iter()
        .filter(|c| !c.iter().any(|a| a == "--paginate"));
    writes
        .filter(|c| c[..2].iter().any(|a| a.ends_with(what)))
        .count()
}

fn an_issue() -> Value {
    json!({ "title": "通知を減らす", "body": "詳しく" })
}

/// #1 の Idea の Track への精査。
async fn a_review(h: &Harness) -> Value {
    let track = card_of(&h.state().await, 1).track.id.0;
    json!({ "track": track, "recommend": "adopt", "text": "良い点: 早い" })
}

async fn refused(app: &Router, name: &str, arguments: Value) -> String {
    let (is_error, text) = tool(app, "project-p", name, arguments).await;
    assert!(is_error, "{text}");
    text
}

/// Issue の作成の応答が失われたら、できたかを確かめるまで停止済みにせず、作り直しもしない。
#[tokio::test]
async fn an_issue_whose_result_is_unknown_holds_the_pause_and_is_never_made_twice() {
    for arrives_late in [false, true] {
        let (h, app) = auto_harness().await;
        {
            let mut github = h.github.state();
            github.fail_create = true;
            github.created_anyway = !arrives_late;
        }
        let text = refused(&app, "create_issue", an_issue()).await;
        assert!(text.contains("できたか分からない"), "{text}");
        if arrives_late {
            // まだ見つからない間は、もう1度頼まれても作らない。
            h.github.state().fail_create = false;
            let text = refused(&app, "create_issue", an_issue()).await;
            assert!(text.contains("できたか分からない"), "{text}");
            let shown = h.ideas().await[0].error.clone().unwrap();
            assert!(shown.contains("見つからなければ作り直す"), "{shown}");
            assert_eq!(paused(&h), BotPhase::Pausing);
            assert!(
                held_by(&h)[0].contains("目印のある Issue"),
                "{:?}",
                held_by(&h)
            );
            let mut github = h.github.state();
            let sent = github.calls.iter().find(|c| c[1].ends_with("/issues"));
            let body = sent.unwrap().iter().find_map(|a| a.strip_prefix("body="));
            let body = body.unwrap().to_string();
            github.issues.push(body);
        } else {
            pause(&h.service);
        }
        assert_eq!(drive(&h), BotPhase::Paused);
        assert_eq!(sends(&h, "/issues"), 1);

        // 再開したあとに同じ内容を頼むと、できた Issue を使う。
        resume_bot(&h);
        h.github.state().fail_create = false;
        let reply = written(&app, "create_issue", an_issue()).await;
        assert_eq!(reply["issue"]["number"], FIRST_NUMBER, "{reply}");
        assert_eq!(sends(&h, "/issues"), 1);
    }
}

/// GitHub が断った書き込みは反映されないので、停止を妨げず、すぐ頼み直せる。
#[tokio::test]
async fn a_refused_write_holds_nothing_and_may_be_asked_again() {
    let (h, app) = auto_harness().await;
    let review = a_review(&h).await;
    {
        let mut github = h.github.state();
        github.refused = true;
        github.fail_create = true;
        github.fail_comment = true;
    }
    refused(&app, "create_issue", an_issue()).await;
    refused(&app, "review_idea", review.clone()).await;
    assert_eq!(paused(&h), BotPhase::Paused);
    resume_bot(&h);
    {
        let mut github = h.github.state();
        github.fail_create = false;
        github.fail_comment = false;
    }
    written(&app, "create_issue", an_issue()).await;
    written(&app, "review_idea", review).await;
    assert_eq!((sends(&h, "/issues"), sends(&h, "/comments")), (2, 2));
}

/// 精査のコメントの応答が失われたら、届いたかを確かめるまで停止済みにせず、書き直しもしない。届いていたと
/// 分かったあとは、わざともう1度書ける。
#[tokio::test]
async fn a_comment_whose_result_is_unknown_holds_the_pause_and_is_not_repeated() {
    let (h, app) = auto_harness().await;
    let review = a_review(&h).await;
    h.github.state().fail_comment = true;
    let text = refused(&app, "review_idea", review.clone()).await;
    assert!(text.contains("届いたか分からない"), "{text}");
    h.github.state().fail_comment = false;
    let text = refused(&app, "review_idea", review.clone()).await;
    assert!(text.contains("届いたか分からない"), "{text}");
    assert_eq!(paused(&h), BotPhase::Pausing);
    assert!(held_by(&h)[0].contains("コメント"), "{:?}", held_by(&h));
    {
        let mut github = h.github.state();
        let sent = github.calls.iter().find(|c| c[1].ends_with("/comments"));
        let sent = sent.unwrap().clone();
        let body = sent.iter().find_map(|a| a.strip_prefix("body=")).unwrap();
        github.comments.push((sent[1].clone(), body.to_string()));
    }
    assert_eq!(drive(&h), BotPhase::Paused);
    resume_bot(&h);
    let reply = written(&app, "review_idea", review.clone()).await;
    assert!(reply["written"][0]["url"].is_string(), "{reply}");
    assert_eq!(sends(&h, "/comments"), 1, "届いていたコメントを使う");
    written(&app, "review_idea", review).await;
    assert_eq!(sends(&h, "/comments"), 2);
}

/// Issue を作っている途中で停止したら、結果が出るまで停止済みにしない。Issue は記録し、続きの書き込み（Idea の
/// 列）は送らない。
#[tokio::test]
async fn a_pause_while_the_issue_is_being_made_waits_for_it_and_stops_the_rest() {
    let (h, app) = auto_harness().await;
    let seen = Arc::new(Mutex::new(None));
    let (service, during) = (h.service.clone(), seen.clone());
    h.github.state().during_write = Some(Box::new(move || {
        pause(&service);
        let phase = service.bot_drive().unwrap();
        *during.lock().unwrap() = Some((phase, service.bot_status().unwrap().unresolved));
    }));
    let reply = written(&app, "create_issue", an_issue()).await;
    let (phase, unresolved) = seen.lock().unwrap().take().unwrap();
    assert_eq!(phase, BotPhase::Pausing);
    assert!(unresolved[0].detail.contains("送信中"), "{unresolved:?}");
    assert_eq!(reply["issue"]["number"], FIRST_NUMBER, "{reply}");
    assert!(
        reply["warning"].as_str().unwrap().contains("停止中"),
        "{reply}"
    );
    assert_eq!(sends(&h, "graphql"), 0);
    assert_eq!(drive(&h), BotPhase::Paused);
    assert_eq!(h.ideas().await[0].state, IdeaState::ColumnPending);
}

/// 看板の列の書き込みも、結果が分からなければ停止済みにしない。停止を取り消したあとは、そのリポジトリを守る。
#[tokio::test]
async fn a_column_whose_result_is_unknown_holds_the_pause() {
    let (h, app) = auto_harness().await;
    h.github.state().fail_column = true;
    let reply = written(&app, "create_issue", an_issue()).await;
    let warning = reply["warning"].as_str().unwrap();
    assert!(warning.contains("届いたか分からない"), "{reply}");
    assert_eq!(paused(&h), BotPhase::Pausing);
    assert!(held_by(&h)[0].contains("idea-column"), "{:?}", held_by(&h));
    cancel_bot_pause(&h);
    let another = json!({ "title": "別の件", "body": "" });
    let text = refused(&app, "create_issue", another).await;
    assert!(text.contains("保護"), "{text}");
    assert_eq!(sends(&h, "/issues"), 1);
    assert_eq!(h.ideas().await.len(), 1, "送れない頼みの Idea を残さない");
}

/// コメントは届いたのに応答だけが失われたとき、頼み直すと、届いたコメントを使う。
#[tokio::test]
async fn a_comment_that_arrived_without_a_reply_is_used_when_asked_again() {
    let (h, app) = auto_harness().await;
    let review = a_review(&h).await;
    {
        let mut github = h.github.state();
        github.fail_comment = true;
        github.commented_anyway = true;
    }
    refused(&app, "review_idea", review.clone()).await;
    let reply = written(&app, "review_idea", review).await;
    assert!(reply["written"][0]["url"].is_string(), "{reply}");
    assert_eq!(sends(&h, "/comments"), 1);
    assert_eq!(paused(&h), BotPhase::Paused);
}

/// 看板を読めなかっただけなら、何も送っていないので、停止を妨げない。
#[tokio::test]
async fn an_unreadable_board_holds_nothing() {
    let (h, app) = auto_harness().await;
    h.github.state().unreadable_board = true;
    let reply = written(&app, "create_issue", an_issue()).await;
    let warning = reply["warning"].as_str().unwrap();
    assert!(warning.contains("送る前に"), "{reply}");
    assert_eq!(paused(&h), BotPhase::Paused);
}

/// 列だけが残った Idea の頼みも、停止中に許可されたら、行ったことにせず、判断待ちを開いたままにする。
#[tokio::test]
async fn an_approval_for_the_column_alone_also_waits_for_the_resume() {
    let (h, app) = new_project_dot_harness(MemoryStore::default()).await;
    let idea: Idea = read(h.create_idea("思いつき", "k").await).await;
    let request = PromoteIdeaRequest {
        project: ProjectId("p".into()),
        repo: None,
        content: None,
    };
    h.github.state().unreadable_board = true;
    let path = format!("/v2/ideas/{}/issue", idea.id.0);
    let left: Idea = read(h.post(&path, &request).await).await;
    assert_eq!(left.state, IdeaState::ColumnPending);
    h.github.state().unreadable_board = false;
    let mut asked = an_issue();
    asked["idea"] = idea.id.0.clone().into();
    let reply = written(&app, "create_issue", asked).await;
    let id = AttentionId(reply["attention"].as_str().unwrap().into());
    assert_eq!(paused(&h), BotPhase::Paused);
    let failed = answer(&h, &id, allow(), "paused").await;
    error(failed, ApiErrorKind::Conflict).await;
    resume_bot(&h);
    let _: AttentionItem = read(answer(&h, &id, allow(), "resumed").await).await;
    assert_eq!(h.ideas().await[0].state, IdeaState::Promoted);
}

/// 停止中に利用者が許可しても、Issue も精査も書かず、判断待ちは開いたまま残る。再開したあとに行える。
#[tokio::test]
async fn an_approval_during_the_pause_writes_nothing_until_the_resume() {
    let (h, app) = new_project_dot_harness(MemoryStore::default()).await;
    let mut asked = Vec::new();
    for (name, arguments) in [
        ("create_issue", an_issue()),
        ("review_idea", a_review(&h).await),
    ] {
        let reply = written(&app, name, arguments).await;
        assert_eq!(reply["status"], "awaiting_approval", "{reply}");
        asked.push(AttentionId(reply["attention"].as_str().unwrap().into()));
    }
    assert_eq!(paused(&h), BotPhase::Paused);
    for id in &asked {
        let failed = answer(&h, id, allow(), &format!("paused-{}", id.0)).await;
        error(failed, ApiErrorKind::Conflict).await;
    }
    assert_eq!((sends(&h, "/issues"), sends(&h, "/comments")), (0, 0));
    assert!(h.ideas().await.is_empty());
    resume_bot(&h);
    for id in &asked {
        let _: AttentionItem =
            read(answer(&h, id, allow(), &format!("resumed-{}", id.0)).await).await;
    }
    assert_eq!((sends(&h, "/issues"), sends(&h, "/comments")), (1, 1));
}

/// 利用者が画面から Issue にするのは bot の書き込みではないので、停止中もできる。結果が分からなくても、停止を
/// 妨げない。
#[tokio::test]
async fn the_users_own_issue_is_not_held_by_the_pause() {
    let (h, _app) = new_project_dot_harness(MemoryStore::default()).await;
    let idea: Idea = read(h.create_idea("思いつき", "k").await).await;
    assert_eq!(paused(&h), BotPhase::Paused);
    let request = PromoteIdeaRequest {
        project: ProjectId("p".into()),
        repo: None,
        content: None,
    };
    let idea: Idea = read(
        h.post(&format!("/v2/ideas/{}/issue", idea.id.0), &request)
            .await,
    )
    .await;
    assert_eq!(idea.state, IdeaState::Promoted);
}

/// 停止を妨げている書き込みを、所有者として見て、確かめて閉じる。見せた文を返す。
pub(crate) fn closed_by_owner(h: &Harness) -> String {
    let mut look = bot_command(&h.service, BotOperation::ResolveHandoff);
    look.operation_id = Some(h.service.bot_status().unwrap().unresolved[0].target.clone());
    let shown = try_bot_command(&h.service, look.clone()).unwrap().status;
    let mut close = bot_command(&h.service, BotOperation::ResolveHandoff);
    close.operation_id = look.operation_id;
    close.confirm = true;
    close.evidence_ref = Some("GitHub の画面で見た".into());
    let closed = try_bot_command(&h.service, close).unwrap().status;
    assert!(closed.unresolved.is_empty(), "{closed:?}");
    let closing = shown.unresolved[0].closing.as_ref().unwrap();
    closing.seen.as_ref().unwrap().text.clone()
}

/// 道具の書き込みが届かないまま分からなくなっても、利用者が確かめて閉じれば停止済みになり、そのあとは頼み直せる。
#[tokio::test]
async fn the_owner_closes_tool_writes_that_never_arrived() {
    for what in ["issue", "comment", "column"] {
        let (h, app) = auto_harness().await;
        let review = a_review(&h).await;
        let sent = {
            let mut github = h.github.state();
            match what {
                "issue" => github.fail_create = true,
                "comment" => github.fail_comment = true,
                _ => github.fail_column = true,
            }
            match what {
                "comment" => ("review_idea", review),
                _ => ("create_issue", an_issue()),
            }
        };
        let (_, text) = tool(&app, "project-p", sent.0, sent.1.clone()).await;
        assert!(text.contains("分からない"), "{what}: {text}");
        assert_eq!(paused(&h), BotPhase::Pausing, "{what}");
        h.clock.0.fetch_add(3600, Ordering::SeqCst);
        let shown = closed_by_owner(&h);
        let expected = match what {
            "issue" => "目印のある Issue は見つからない",
            "comment" => "目印のあるコメントは見つからない",
            _ => "看板 o/3：入っていない",
        };
        assert!(shown.contains(expected), "{what}: {shown}");
        assert_eq!(drive(&h), BotPhase::Paused, "{what}");

        resume_bot(&h);
        {
            let mut github = h.github.state();
            github.fail_create = false;
            github.fail_comment = false;
            github.fail_column = false;
        }
        let (is_error, text) = tool(&app, "project-p", sent.0, sent.1).await;
        assert!(!is_error, "{what}: {text}");
    }
}

/// bot の作成の結果が分からないうちに、利用者が別のリポジトリへ作ろうとしても、あとで見つかった Issue は、できた
/// リポジトリのものとして扱う。
#[tokio::test]
async fn a_found_issue_belongs_to_the_repository_it_was_made_in() {
    let h = harness_with_two_repos(MemoryStore::default());
    h.service.poll_works().unwrap();
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    let app = mcp_router(h.service.clone());
    h.set_mode(ApprovalMode::Auto, "auto").await;
    {
        let mut github = h.github.state();
        github.fail_create = true;
        github.issues_in = Some("o/r".into());
    }
    let mut first = an_issue();
    first["repo"] = "o/r".into();
    refused(&app, "create_issue", first).await;
    let idea = h.ideas().await[0].id.clone();
    let elsewhere = PromoteIdeaRequest {
        project: ProjectId("p".into()),
        repo: Some(RepoRef {
            owner: "o".into(),
            name: "r2".into(),
        }),
        content: None,
    };
    h.github.state().refused = true;
    let path = format!("/v2/ideas/{}/issue", idea.0);
    assert!(!h.post(&path, &elsewhere).await.status().is_success());
    {
        let mut github = h.github.state();
        github.fail_create = false;
        github.refused = false;
        let sent = github.calls.iter().find(|c| c[1] == "repos/o/r/issues");
        let body = sent.unwrap().iter().find_map(|a| a.strip_prefix("body="));
        let body = body.unwrap().to_string();
        github.issues.push(body);
    }
    // 照合が、できた Issue を見つける。
    assert_eq!(paused(&h), BotPhase::Paused);
    resume_bot(&h);
    let mut again = an_issue();
    again["repo"] = "o/r2".into();
    again["idea"] = idea.0.clone().into();
    let reply = written(&app, "create_issue", again).await;
    assert_eq!(reply["issue"]["number"], FIRST_NUMBER, "{reply}");
    let target = h.ideas().await[0].target.clone().unwrap();
    assert_eq!(target.repo.name, "r");
}

/// マージキューの設定がなくても、1時間ごとの処理が、あとから見つかった結果で保護を外す。
#[tokio::test]
async fn the_hourly_run_settles_the_ledger_without_a_merge_queue() {
    let (h, app) = auto_harness().await;
    {
        let mut github = h.github.state();
        github.fail_create = true;
        github.created_anyway = true;
        github.issues_in = Some("o/hidden".into());
    }
    refused(&app, "create_issue", an_issue()).await;
    assert_eq!(paused(&h), BotPhase::Pausing);
    cancel_bot_pause(&h);
    assert!(!h.service.bot_status().unwrap().unresolved.is_empty());
    h.github.state().issues_in = None;
    h.clock.0.fetch_add(3600, Ordering::SeqCst);
    h.service.bot_hourly().unwrap();
    let status = h.service.bot_status().unwrap();
    assert!(status.unresolved.is_empty(), "{status:?}");
}

/// 道具の定義の引数（名前と形）。
fn properties(tool: &Value) -> serde_json::Map<String, Value> {
    let properties = tool["inputSchema"]["properties"].as_object();
    properties.cloned().unwrap_or_default()
}

/// bot と Duet の窓口の道具を、名前で呼ぶ。
async fn call(app: &Router, duet: bool, name: &str, arguments: Value) -> (bool, String) {
    match duet {
        true => duet_tool(app, name, arguments).await,
        false => tool(app, "project-p", name, arguments).await,
    }
}

/// bot と Duet の窓口の、引数を受ける道具の定義。
async fn tools_with_arguments(app: &Router) -> Vec<(bool, Value)> {
    let dot = mcp(app, "project-p", "tools/list", json!({})).await;
    let duet = duet_mcp(app, "tools/list", json!({})).await;
    let list = |reply: &Value| reply["result"]["tools"].as_array().unwrap().clone();
    let dot = list(&dot).into_iter().map(|tool| (false, tool));
    let duet = list(&duet).into_iter().map(|tool| (true, tool));
    dot.chain(duet)
        .filter(|(_, tool)| !properties(tool).is_empty())
        .collect()
}

/// 間違った引数を黙って捨てず、違うところと正しい形を返す。引数なしは今までどおり通る（#1816）。
#[tokio::test]
async fn a_wrong_argument_comes_back_with_the_right_form() {
    let (h, app) = new_project_dot_harness(MemoryStore::default()).await;
    for (duet, name, arguments, words) in [
        (
            false,
            "deck_state",
            json!({ "section": ["tracks"] }),
            ["`section`", "sections（文字列の配列で sources・"],
        ),
        (
            true,
            "deck_state",
            json!({ "include_done": "true" }),
            ["expected a boolean", "include_done（true か false）"],
        ),
        (
            false,
            "deck_state",
            json!(["tracks"]),
            ["object にする", "project（文字列）"],
        ),
        (
            false,
            "deck_work",
            json!({ "project": "p", "repo": "o/r", "number": 1 }),
            ["`number`", "issue（整数、必ず要る）"],
        ),
        (
            true,
            "deck_work",
            json!({ "project": "p", "repo": "r", "issue": 1 }),
            ["owner/name", "repo"],
        ),
        (
            false,
            "read_session",
            json!({ "limit": 5 }),
            ["missing field `session`", "session（文字列、必ず要る）"],
        ),
        (
            false,
            "read_session",
            json!({ "session": "s", "after": 5 }),
            ["`after`", "before（整数）"],
        ),
        (
            true,
            "read_dot",
            json!({ "dot": "global", "limit": "5" }),
            ["expected u32", "limit（整数）"],
        ),
        (
            true,
            "send_to_dot",
            json!({ "bot": "global", "text": "進めて" }),
            ["`bot`", "dot（文字列）"],
        ),
    ] {
        let (is_error, text) = call(&app, duet, name, arguments).await;
        assert!(is_error, "{name}: {text}");
        for word in words {
            assert!(text.contains(word), "{name} に {word} がない: {text}");
        }
    }
    assert!(h.sent().is_empty(), "間違った引数では送らない");
    let (is_error, text) = call(&app, false, "deck_state", Value::Null).await;
    assert!(!is_error, "{text}");
    let empty = json!({ "sections": null, "project": "", "include_done": null });
    let (is_error, text) = call(&app, true, "deck_state", empty).await;
    assert!(!is_error, "{text}");
}

/// 定義に書いた引数と、受け取る引数が、名前も形も同じ。定義どおりに渡した bot を断らない（#1816）。
#[tokio::test]
async fn the_tools_take_exactly_the_arguments_they_describe() {
    let (_h, app) = new_project_dot_harness(MemoryStore::default()).await;
    let mut read = Vec::new();
    for (duet, tool) in tools_with_arguments(&app).await {
        let name = tool["name"].as_str().unwrap();
        let properties = properties(&tool);
        let (is_error, text) = call(&app, duet, name, json!({ "no_such": 1 })).await;
        assert!(is_error, "{name}: {text}");
        let mut taken: Vec<&str> = text.split('`').skip(1).step_by(2).collect();
        assert_eq!(taken.remove(0), "no_such", "{name}: {text}");
        taken.sort_unstable();
        let mut described: Vec<&str> = properties.keys().map(String::as_str).collect();
        described.sort_unstable();
        assert_eq!(taken, described, "{name}");

        // 読む道具は、引数を1つずつ、定義どおりの値と違う形の値で呼んでみる。
        if tool["annotations"]["readOnlyHint"] != true {
            continue;
        }
        read.push(name.to_string());
        let value = |property: &Value| match property["type"].as_str().unwrap() {
            "string" => json!("o/r"),
            "integer" => json!(1),
            "boolean" => json!(true),
            "array" => json!([property["items"]["enum"][0]]),
            other => panic!("{name}: {other}"),
        };
        let required = tool["inputSchema"]["required"].as_array();
        let base: serde_json::Map<String, Value> = required
            .into_iter()
            .flatten()
            .map(|key| key.as_str().unwrap().to_string())
            .map(|key| (key.clone(), value(&properties[&key])))
            .collect();
        for (key, property) in &properties {
            let mut arguments = base.clone();
            arguments.insert(key.clone(), value(property));
            let (_, text) = call(&app, duet, name, arguments.clone().into()).await;
            assert!(!text.contains("引数が正しくない"), "{name} {key}: {text}");
            arguments.insert(key.clone(), json!({ "wrong": 1 }));
            let (is_error, text) = call(&app, duet, name, arguments.into()).await;
            assert!(is_error, "{name} {key}: {text}");
            assert!(text.contains("引数が正しくない"), "{name} {key}: {text}");
        }
    }
    let expected = [
        "deck_state",
        "deck_work",
        "read_session",
        "deck_state",
        "deck_work",
        "read_dot",
    ];
    assert_eq!(read, expected);
}
