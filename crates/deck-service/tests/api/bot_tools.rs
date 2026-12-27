//! 統括 bot の道具の GitHub への書き込みと、bot の一時停止（#1186）。どれも停止の台帳に残り、結果の分からない
//! ものがある間は停止済みにならない。後ろのほうは、道具の引数の確かめ（#1816）と、
//! `deck_state` の短い要約（#1815）。

use serde_json::{Value, json};

use crate::bot_control::pause;
use crate::common::*;
use crate::dot::{card_by_id, dot_harness, new_project_dot_harness, written};
use crate::duet::{duet_mcp, duet_tool};
use crate::gateway::{agent_token, enable_cloud, gateway_tool};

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

/// `deck_state` を呼んだ結果。
async fn state_of(app: &Router, dot: &str, arguments: Value) -> Value {
    let (is_error, text) = tool(app, dot, "deck_state", arguments).await;
    assert!(!is_error, "{text}");
    serde_json::from_str(&text).unwrap()
}

/// `overview` の並び（`ready` か `blocked`）の Track の ID。
fn ids(overview: &Value, list: &str) -> Vec<String> {
    let rows = overview[list].as_array().unwrap().iter();
    rows.map(|row| row["id"].as_str().unwrap().into()).collect()
}

/// 名指ししたときだけ、列ごとの件数と、詰まり・始められるものだけを返す（#1815）。
#[tokio::test]
async fn the_overview_counts_the_columns_and_names_only_what_is_blocked_or_ready() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let state = h.state().await;
    let [first, second] = [1, 2].map(|issue| card_of(&state, issue).track.id.0);
    // 名指ししなければ、今までの応答のまま。
    for arguments in [Value::Null, json!({}), json!({ "sections": ["tracks"] })] {
        let state = state_of(&app, "project-p", arguments).await;
        assert!(state.get("overview").is_none(), "{state}");
        assert!(state["tracks"].is_array());
        assert!(state["note"].as_str().unwrap().contains("sources"));
    }

    let ask = json!({ "sections": ["overview"] });
    let state = state_of(&app, "project-p", ask.clone()).await;
    let overview = &state["overview"];
    assert_eq!(
        overview["columns"],
        json!({ "idea": 0, "todo": 2, "in_progress": 0, "preview": 0, "done": 0 })
    );
    let mut ready = ids(overview, "ready");
    ready.sort_unstable();
    let mut both = [first.clone(), second.clone()];
    both.sort_unstable();
    assert_eq!(ready, both);
    assert!(ids(overview, "blocked").is_empty(), "{overview}");
    assert!(state.get("tracks").is_none() && state.get("works").is_none());
    assert!(state["note"].as_str().unwrap().contains("columns"));
    let full = state_of(&app, "project-p", json!({ "sections": ["tracks"] })).await;
    assert!(state["overview"].to_string().len() < full["tracks"].to_string().len());

    // 前の Track を待つものは、わけを添えて詰まりに入れる。
    let after = SetTrackAfterRequest {
        after: vec![TrackId(first.clone())],
        auto_start: false,
        prompt: None,
        idempotency_key: key("after"),
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{second}/after"), &after).await).await;
    let state = state_of(&app, "project-p", ask.clone()).await;
    assert_eq!(ids(&state["overview"], "ready"), [first.as_str()]);
    assert_eq!(ids(&state["overview"], "blocked"), [second.as_str()]);
    let why = &state["overview"]["blocked"][0]["why"];
    assert_eq!(why, &json!({ "waiting_after": [first] }));

    // 前の Track が終われば、順番のある Track も始められるものに出る。
    let mut ended = card_by_id(&h.state().await, &first).track.clone();
    let before = ended.clone();
    ended.column = Column::Done;
    h.emit(vec![DeckEvent::TrackUpdated(ended)]);
    let state = state_of(&app, "project-p", ask.clone()).await;
    assert_eq!(ids(&state["overview"], "ready"), [second.as_str()]);
    assert!(ids(&state["overview"], "blocked").is_empty(), "{state}");
    h.emit(vec![DeckEvent::TrackUpdated(before)]);

    // 区画を待つものも。作業の動いている Track は、どちらにも出さない。
    let clear = SetTrackAfterRequest {
        after: Vec::new(),
        idempotency_key: key("clear"),
        ..after
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{second}/after"), &clear).await).await;
    for (track, status) in [(&first, "done"), (&second, "waiting")] {
        let start = json!({ "track": track, "prompt": "進める", "lanes": ["tracks"] });
        let started = written(&app, "start_track_session", start).await;
        assert_eq!(started["status"], status, "{started}");
    }
    let state = state_of(&app, "project-p", ask).await;
    let overview = &state["overview"];
    assert!(ids(overview, "ready").is_empty(), "{overview}");
    assert_eq!(ids(overview, "blocked"), [second]);
    let lane = &overview["blocked"][0]["why"]["waiting_lanes"][0];
    assert_eq!(lane, &json!({ "lane": "tracks", "track": first }));
}

/// 自動の開始に失敗して止まったものは、わけを付けて詰まりに出す。始めたあと会話の終わったものと、前の Track をしまった
/// ものは、始められる（#1815）。
#[tokio::test]
async fn the_overview_names_what_no_longer_starts_by_itself() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let state = h.state().await;
    let [first, second] = [1, 2].map(|issue| card_of(&state, issue).track);
    let ask = json!({ "sections": ["overview"] });
    let started = |error: Option<&str>| AutoStart {
        prompt: None,
        started: Some(AutoStarted {
            at: at(T0),
            session: None,
            error: error.map(Into::into),
        }),
    };
    for (error, blocked) in [(Some("作業フォルダを用意できない"), true), (None, false)]
    {
        let mut track = second.clone();
        track.auto_start = Some(started(error));
        h.emit(vec![DeckEvent::TrackUpdated(track)]);
        let state = state_of(&app, "project-p", ask.clone()).await;
        let overview = &state["overview"];
        let list = if blocked { "blocked" } else { "ready" };
        assert!(ids(overview, list).contains(&second.id.0), "{overview}");
        if blocked {
            let why = &overview["blocked"][0]["why"];
            assert_eq!(why, &json!({ "auto_start_failed": true }));
        }
    }
    // 失敗のあとに始め直した会話が終わっていれば、もう失敗は出さない。前からの会話と、始められずに
    // 終わった会話は数えない（#2393）。会話の `started_at` は、Deck が初めて記録した時刻になる。
    let to_track = BindingTarget::Track(second.id.clone());
    // 画面の作業の「始める」は、Track でなく、つないだ Issue の作業に結び付ける。
    let to_work = BindingTarget::Work(work_ref(2));
    let worked = |id: &str, state: SessionState, target: &BindingTarget| {
        let mut worked = session(id, state);
        worked.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
        worked.role = Some(SessionRole::Work);
        let binding = WorkBinding {
            target: target.clone(),
            session: worked.id.clone(),
        };
        h.emit(vec![
            DeckEvent::SessionUpdated(worked),
            DeckEvent::BindingAdded(binding),
        ]);
    };
    worked("before", SessionState::Done, &to_track);
    h.advance(60);
    let mut track = second.clone();
    track.auto_start = Some(AutoStart {
        prompt: None,
        started: Some(AutoStarted {
            at: at(T0 + 60),
            session: None,
            error: Some("作業フォルダを用意できない".into()),
        }),
    });
    h.emit(vec![DeckEvent::TrackUpdated(track)]);
    worked("failed", SessionState::Failed, &to_track);
    let state = state_of(&app, "project-p", ask.clone()).await;
    assert_eq!(ids(&state["overview"], "blocked"), [second.id.0.as_str()]);
    h.advance(60);
    worked("again", SessionState::Done, &to_work);
    let state = state_of(&app, "project-p", ask.clone()).await;
    assert!(ids(&state["overview"], "blocked").is_empty(), "{state}");
    assert!(ids(&state["overview"], "ready").contains(&second.id.0));
    let mut waiting = second.clone();
    waiting.after = vec![first.id.clone()];
    let mut archived = first;
    archived.archived_at = Some(at(T0));
    h.emit(vec![
        DeckEvent::TrackUpdated(waiting),
        DeckEvent::TrackUpdated(archived),
    ]);
    let state = state_of(&app, "project-p", ask).await;
    assert_eq!(ids(&state["overview"], "ready"), [second.id.0], "{state}");
}

/// bot の停止中と、リポジトリの保護中は、始められないことが要約だけで分かる（#1815）。
#[tokio::test]
async fn the_overview_tells_when_nothing_can_start() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let ask = json!({ "sections": ["overview"] });
    let state = h.state().await;
    let [first, second] = [1, 2].map(|issue| card_of(&state, issue).track.id.0);
    let start = json!({ "track": first, "prompt": "進める" });
    let started = written(&app, "start_track_session", start).await;
    assert_eq!(started["status"], "done", "{started}");
    let session = SessionId(started["session"].as_str().unwrap().into());
    let running = state_of(&app, "global", ask.clone()).await;
    assert!(running["overview"].get("bots_paused").is_none());
    assert_eq!(ids(&running["overview"], "ready"), [second.as_str()]);
    // 動いている作業が終わったと確かめられないまま停止を取り消すと、そのリポジトリは保護される。
    register_sessions(&h, Some(&session));
    pause_bot(&h);
    let paused = state_of(&app, "global", ask.clone()).await;
    assert_eq!(paused["overview"]["bots_paused"], true, "{paused}");
    assert_eq!(ids(&paused["overview"], "ready"), [second.as_str()]);

    cancel_bot_pause(&h);
    let held = state_of(&app, "global", ask).await;
    let overview = &held["overview"];
    assert!(overview.get("bots_paused").is_none(), "{held}");
    assert!(ids(overview, "ready").is_empty(), "{held}");
    assert_eq!(ids(overview, "blocked"), [second]);
    let why = &overview["blocked"][0]["why"];
    assert_eq!(why, &json!({ "start_wait": "protected" }));

    // 自動の開始の失敗と重なっても、保護しているわけは隠れない（#2393）。
    let mut track = card_of(&h.state().await, 2).track;
    track.auto_start = Some(AutoStart {
        prompt: None,
        started: Some(AutoStarted {
            at: at(T0),
            session: None,
            error: Some("作業フォルダを用意できない".into()),
        }),
    });
    h.emit(vec![DeckEvent::TrackUpdated(track)]);
    let held = state_of(&app, "global", json!({ "sections": ["overview"] })).await;
    let why = &held["overview"]["blocked"][0]["why"];
    let both = json!({ "auto_start_failed": true, "start_wait": "protected" });
    assert_eq!(why, &both, "{held}");
}

/// 要約にも、受け持ちの範囲と企画の絞りが効く。判断待ちは数だけで、中身も、どの Track のものかも出さない（#1815）。
#[tokio::test]
async fn the_overview_shows_nothing_the_other_sections_hide() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let mut other = project();
    other.id = ProjectId("q".into());
    let mut work = work_summary(9, Column::Todo);
    work.work.project = other.id.clone();
    let mut track = card_of(&h.state().await, 1).track;
    track.id = TrackId("other-track".into());
    track.project = other.id.clone();
    track.title = "ほかの企画の作業".into();
    track.links = Vec::new();
    // 企画 p の Track が、ほかの企画の Track を待つ。
    let mut waiting = card_of(&h.state().await, 2).track;
    waiting.after = vec![track.id.clone()];
    let mut ask = attention("secret-ask", AttentionKind::Question);
    ask.ask = "ほかの企画の問い".into();
    ask.work = Some(work.work.clone());
    h.emit(vec![
        DeckEvent::ProjectUpdated(other),
        DeckEvent::WorkUpdated(work),
        DeckEvent::TrackUpdated(track.clone()),
        DeckEvent::TrackUpdated(waiting.clone()),
        DeckEvent::AttentionOpened(ask),
    ]);

    let overview = json!({ "sections": ["overview"] });
    let own = state_of(&app, "project-p", overview.clone()).await;
    assert_eq!(own["overview"]["columns"]["todo"], 2, "{own}");
    assert_eq!(own["overview"]["open_attention"], 0);
    // ほかの企画の Track が終わったかは、企画の bot に見せない。
    assert!(ids(&own["overview"], "blocked").is_empty(), "{own}");
    assert!(!own.to_string().contains("other-track"), "{own}");
    let outside = json!({ "sections": ["overview"], "project": "q" });
    let outside = state_of(&app, "project-p", outside).await;
    assert_eq!(outside["overview"]["columns"]["todo"], 0, "{outside}");

    let all = state_of(&app, "global", overview.clone()).await;
    assert_eq!(all["overview"]["columns"]["todo"], 3, "{all}");
    assert_eq!(all["overview"]["open_attention"], 1);
    assert_eq!(ids(&all["overview"], "blocked"), [waiting.id.0]);
    let only = json!({ "sections": ["overview"], "project": "q" });
    let only = state_of(&app, "global", only).await;
    assert_eq!(only["overview"]["columns"]["todo"], 1, "{only}");
    let only = json!({ "sections": ["overview"], "project": "p" });
    let only = state_of(&app, "global", only).await;
    let why = &only["overview"]["blocked"][0]["why"];
    assert_eq!(why, &json!({ "waiting_after": ["other-track"] }), "{only}");

    // クラウドの窓口でも、同じ要約を返す。
    let _dir = enable_cloud(&h);
    let duet = agent_token(&h, "duet").await;
    let cloud = cloud_router(h.service.clone());
    let (is_error, seen) = gateway_tool(&cloud, &duet, "deck_state", overview).await;
    assert!(!is_error, "{seen}");
    assert_eq!(seen["overview"], all["overview"]);
    for hidden in ["secret-ask", "ほかの企画の問い"] {
        assert!(!seen.to_string().contains(hidden), "{seen}");
    }

    // ほかの企画の Track がしまわれても、企画の bot には分からない。全体の bot には、始められるものに出る。
    track.archived_at = Some(at(T0));
    h.emit(vec![DeckEvent::TrackUpdated(track)]);
    let ask = json!({ "sections": ["overview"] });
    let still = state_of(&app, "project-p", ask.clone()).await;
    assert_eq!(still["overview"], own["overview"]);
    let all = state_of(&app, "global", ask).await;
    assert_eq!(ids(&all["overview"], "ready").len(), 2, "{all}");
}

/// 題の付いた、取り込み済みの Issue。
fn an_issue_titled(issue: u32, title: &str, column: Column) -> WorkSummary {
    WorkSummary {
        title: title.into(),
        ..work_summary(issue, column)
    }
}

const SCROLL: &str = "bot との会話の欄に横のスクロールが出る";

/// 題の似た Issue があれば、作らずに番号と題を返す。違うと確かめたと番号で伝えれば作れる（#969）。
#[tokio::test]
async fn a_similar_issue_is_named_before_the_bot_makes_another() {
    let (h, app) = auto_harness().await;
    let mut outside = an_issue_titled(2, SCROLL, Column::Idea);
    outside.outside_author = Some("stranger".into());
    h.emit(vec![
        DeckEvent::WorkUpdated(an_issue_titled(1, SCROLL, Column::Done)),
        DeckEvent::WorkUpdated(outside),
    ]);
    let title = "Web 版の bot との会話の欄で、横のスクロールが出ないようにする";
    let ask =
        |distinct: &[u32]| json!({ "title": title, "body": "詳しく", "distinct_from": distinct });
    let called = h.github.state().calls.len();
    for distinct in [&[] as &[u32], &[2, 7]] {
        let reply = written(&app, "create_issue", ask(distinct)).await;
        assert_eq!(reply["status"], "similar", "{reply}");
        // 外の人が書いた Issue（#2）は、似ていても見せない。
        let found = reply["similar"].as_array().unwrap();
        assert_eq!(found.len(), 1, "{reply}");
        assert_eq!(found[0]["number"], 1);
        assert_eq!(found[0]["title"], SCROLL);
        assert_eq!(found[0]["done"], true);
        assert!(reply["message"].as_str().unwrap().contains("distinct_from"));
    }
    let github = h.github.state().calls.len();
    assert_eq!(
        github, called,
        "Deck が持っている題と比べ、GitHub は読まない"
    );
    assert!(h.ideas().await.is_empty(), "Idea も残さない");

    let reply = written(&app, "create_issue", ask(&[1])).await;
    assert_eq!(reply["status"], "done", "{reply}");
    // 似ていないものは、聞かずにそのまま作る。
    let reply = written(&app, "create_issue", an_issue()).await;
    assert_eq!(reply["status"], "done", "{reply}");
    assert_eq!(h.github.state().issues.len(), 2);
}

/// 似た Issue が一度に見せる数より多くても、返事の `distinct_from` をそのまま渡していけば作れる（#969）。
#[tokio::test]
async fn following_the_replies_always_ends_in_a_new_issue() {
    let (h, app) = auto_harness().await;
    let many = (1..=5).map(|n| DeckEvent::WorkUpdated(an_issue_titled(n, SCROLL, Column::Todo)));
    h.emit(many.collect());
    let mut ask = json!({ "title": SCROLL, "body": "詳しく", "distinct_from": null });
    for seen in [json!([1, 2, 3]), json!([1, 2, 3, 4, 5])] {
        let reply = written(&app, "create_issue", ask.clone()).await;
        assert_eq!(reply["status"], "similar", "{reply}");
        assert_eq!(reply["distinct_from"], seen, "{reply}");
        ask["distinct_from"] = reply["distinct_from"].clone();
    }
    let reply = written(&app, "create_issue", ask).await;
    assert_eq!(reply["status"], "done", "{reply}");
}

/// 承認待ちを経る道でも、似ているかを聞くのは頼んだときの1回だけ。作りかけの Issue の頼み直しは、できた
/// Issue 自身に似ていると言って止めない（#969）。
#[tokio::test]
async fn a_similar_issue_is_not_asked_about_again_after_the_request() {
    let (h, app) = new_project_dot_harness(MemoryStore::default()).await;
    let known = an_issue_titled(1, SCROLL, Column::Todo);
    h.emit(vec![DeckEvent::WorkUpdated(known)]);
    let title = "bot との会話の欄の横のスクロールを、スマホでもなくす";
    let plain = json!({ "title": title, "body": "詳しく" });
    let reply = written(&app, "create_issue", plain.clone()).await;
    assert_eq!(reply["status"], "similar", "{reply}");
    assert!(h.state().await.attention.is_empty(), "承認も求めない");

    let distinct = json!({ "title": title, "body": "詳しく", "distinct_from": [1] });
    let waiting = written(&app, "create_issue", distinct.clone()).await;
    assert_eq!(waiting["status"], "awaiting_approval", "{waiting}");
    let again = written(&app, "create_issue", distinct).await;
    assert_eq!(again["attention"], waiting["attention"], "増やさない");
    let id = AttentionId(waiting["attention"].as_str().unwrap().into());
    let _: AttentionItem = read(answer(&h, &id, allow(), "a").await).await;
    assert_eq!(h.github.state().issues.len(), 1, "許可したら作る");

    // できた Issue を取得したあとで同じ頼みが来ても、今までどおり、その Issue を返す。
    let made = h.ideas().await[0].issue.clone().unwrap().number;
    let work = an_issue_titled(made.0, title, Column::Idea);
    h.emit(vec![DeckEvent::WorkUpdated(work)]);
    h.set_mode(ApprovalMode::Auto, "auto").await;
    let reply = written(&app, "create_issue", plain).await;
    assert_eq!(reply["status"], "done", "{reply}");
    assert_eq!(reply["issue"]["number"], made.0);
    assert_eq!(h.github.state().issues.len(), 1);
}
