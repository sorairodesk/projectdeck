use crate::common::*;

fn created_count(h: &Harness) -> usize {
    h.github.state().issues.len()
}

#[tokio::test]
async fn ideas_are_saved_as_markdown_without_touching_github() {
    let h = harness();
    let idea: Idea = read(h.create_idea("  思いつき\r\n詳しく  ", "i1").await).await;
    assert_eq!(idea.text, "思いつき\n詳しく");
    assert_eq!(idea.state, IdeaState::Saved);
    assert_eq!(idea.draft, Some(IdeaDraft::Pending));
    let idea = h.drafted(&idea.id).await;
    let again: Idea = read(h.create_idea("思いつき\n詳しく", "i1").await).await;
    assert_eq!(again, idea);
    error(h.create_idea("別", "i1").await, ApiErrorKind::Conflict).await;
    assert_eq!(h.ideas().await, vec![idea.clone()]);
    let file = h
        .home
        .path()
        .join("ideas")
        .join(format!("{}.md", idea.id.0));
    let content = std::fs::read_to_string(file).unwrap();
    assert!(content.ends_with("---\n\n思いつき\n詳しく\n"), "{content}");
    assert!(h.github.state().calls.is_empty());

    let response = h.get("/v2/ideas").await;
    let etag = response.headers()[header::ETAG].clone();
    let request = Request::get("/v2/ideas")
        .header(header::IF_NONE_MATCH, etag)
        .body(Body::empty())
        .unwrap();
    assert_eq!(h.raw(request).await.status(), StatusCode::NOT_MODIFIED);
}

#[tokio::test]
async fn idea_input_is_checked() {
    let h = harness();
    let long = "a".repeat(IDEA_TEXT_MAX_CHARS + 1);
    for text in ["", "  \n ", "bell\u{7}", long.as_str()] {
        error(h.create_idea(text, "k").await, ApiErrorKind::Invalid).await;
    }
    error(h.create_idea("a", "").await, ApiErrorKind::Invalid).await;
    // 別のサイトのページからは書き込めない。
    let request = Request::post("/v2/ideas")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ORIGIN, "https://example.com")
        .body(Body::from(r#"{"text":"a","idempotency_key":"k"}"#))
        .unwrap();
    error(h.raw(request).await, ApiErrorKind::Forbidden).await;
    assert!(h.ideas().await.is_empty());

    // 設定にない作成先には書かない。
    let idea: Idea = read(h.create_idea("a", "k").await).await;
    let path = format!("/v2/ideas/{}/issue", idea.id.0);
    let elsewhere = PromoteIdeaRequest {
        project: ProjectId("p".into()),
        repo: Some(RepoRef {
            owner: "other".into(),
            name: "r".into(),
        }),
        content: None,
    };
    error(h.post(&path, &elsewhere).await, ApiErrorKind::Invalid).await;
    let unknown = Idea {
        id: IdeaId("..".into()),
        ..idea
    };
    error(h.promote(&unknown).await, ApiErrorKind::NotFound).await;
    assert!(h.github.state().calls.is_empty());
}

#[tokio::test]
async fn promoting_creates_one_issue_in_the_idea_column() {
    let h = harness();
    let idea: Idea = read(h.create_idea("思いつき\n詳しく", "i1").await).await;
    h.drafted(&idea.id).await;
    let promoted: Idea = read(h.promote(&idea).await).await;
    assert_eq!(promoted.state, IdeaState::Promoted);
    assert_eq!(promoted.issue.as_ref().unwrap().number, IssueNumber(101));
    assert_eq!(promoted.target.as_ref().unwrap().repo, work_ref(1).repo);
    // 2度目は何も書かずに同じ結果を返す。
    let calls = h.github.state().calls.len();
    assert_eq!(read::<Idea>(h.promote(&idea).await).await, promoted);
    assert_eq!(h.github.state().calls.len(), calls);
    assert_eq!(created_count(&h), 1);
    {
        let github = h.github.state();
        assert!(github.calls[0].contains(&"title=思いつき".to_string()));
        assert!(github.issues[0].starts_with("思いつき\n詳しく\n\n<!-- project-deck-idea: "));
        assert!(
            github
                .calls
                .last()
                .unwrap()
                .contains(&"option=idea-option".to_string())
        );
    }
    assert_eq!(h.ideas().await, vec![promoted]);
}

/// Issue にした直後から Track がある。次の GitHub の取得を待たずに作業を始められる（#474）。
#[tokio::test]
async fn promoting_puts_the_issue_on_a_track_at_once() {
    let h = harness();
    let idea: Idea = read(h.create_idea("思いつき", "i1").await).await;
    h.drafted(&idea.id).await;
    let promoted: Idea = read(h.promote(&idea).await).await;
    let number = promoted.issue.unwrap().number;
    let issue = TrackItem::Issue(GitHubItem::new(work_ref(1).repo, number));
    let state = h.state().await;
    let holders: Vec<_> = state
        .tracks
        .iter()
        .filter(|card| card.track.links.iter().any(|l| l.item == issue))
        .collect();
    assert_eq!(holders.len(), 1, "Issue の Track は1つ");
    assert_eq!(holders[0].track.column, Column::Idea);
    assert_eq!(holders[0].track.title, "思いつき");
    // 2度目の Issue 化は、Track を増やさない。
    let _: Idea = read(h.promote(&idea).await).await;
    assert_eq!(h.state().await.tracks.len(), state.tracks.len());
}

#[tokio::test]
async fn an_unknown_result_is_resolved_without_a_second_issue() {
    let h = harness();
    let idea: Idea = read(h.create_idea("a", "i1").await).await;
    {
        let mut github = h.github.state();
        github.fail_create = true;
        github.created_anyway = true;
    }
    error(h.promote(&idea).await, ApiErrorKind::Upstream).await;
    let stuck = h.ideas().await.remove(0);
    assert_eq!(stuck.state, IdeaState::Creating);
    assert!(stuck.error.is_some());

    h.github.state().fail_create = false;
    let promoted: Idea = read(h.promote(&idea).await).await;
    assert_eq!(promoted.state, IdeaState::Promoted);
    assert_eq!(promoted.error, None);
    assert_eq!(created_count(&h), 1);
}

#[tokio::test]
async fn an_issue_already_created_is_adopted_even_if_the_target_is_gone() {
    let h = harness();
    let idea: Idea = read(h.create_idea("a", "i1").await).await;
    {
        let mut github = h.github.state();
        github.fail_create = true;
        github.created_anyway = true;
    }
    error(h.promote(&idea).await, ApiErrorKind::Upstream).await;
    h.github.state().fail_create = false;
    let request = PromoteIdeaRequest {
        project: ProjectId("gone".into()),
        repo: None,
        content: None,
    };
    let path = format!("/v2/ideas/{}/issue", idea.id.0);
    let promoted: Idea = read(h.post(&path, &request).await).await;
    assert_eq!(promoted.state, IdeaState::Promoted);
    assert_eq!(created_count(&h), 1);
}

#[tokio::test]
async fn a_failed_creation_can_be_retried() {
    let h = harness();
    let idea: Idea = read(h.create_idea("a", "i1").await).await;
    h.github.state().fail_create = true;
    error(h.promote(&idea).await, ApiErrorKind::Upstream).await;
    assert_eq!(created_count(&h), 0);
    h.github.state().fail_create = false;
    let promoted: Idea = read(h.promote(&idea).await).await;
    assert_eq!(promoted.state, IdeaState::Promoted);
    assert_eq!(created_count(&h), 1);
}

#[tokio::test]
async fn a_column_failure_keeps_the_issue_and_is_retried() {
    let h = harness();
    let idea: Idea = read(h.create_idea("a", "i1").await).await;
    h.github.state().fail_column = true;
    let pending: Idea = read(h.promote(&idea).await).await;
    assert_eq!(pending.state, IdeaState::ColumnPending);
    assert!(pending.issue.is_some() && pending.error.is_some());
    h.github.state().fail_column = false;
    let promoted: Idea = read(h.promote(&idea).await).await;
    assert_eq!(promoted.state, IdeaState::Promoted);
    assert_eq!(created_count(&h), 1);
    let works = h.state().await.works;
    assert!(
        works
            .iter()
            .any(|w| w.work == work_ref(101) && w.column == Column::Idea)
    );
}

#[tokio::test]
async fn concurrent_promotions_create_one_issue() {
    let h = harness();
    let idea: Idea = read(h.create_idea("a", "i1").await).await;
    let (first, second) = tokio::join!(h.promote(&idea), h.promote(&idea));
    let first: Idea = read(first).await;
    let second: Idea = read(second).await;
    // 下書きは別のタスクで書かれるので、2つの応答の間で Pending から Ready に変わることがある。
    // 確かめたいのは Issue が1つだけできることなので、下書き以外を比べる。
    assert_eq!(
        (&second.id, &second.state, &second.issue),
        (&first.id, &first.state, &first.issue)
    );
    assert_eq!(first.state, IdeaState::Promoted);
    assert_eq!(created_count(&h), 1);
}

fn issue_text(title: &str, body: &str) -> IssueText {
    IssueText {
        title: title.into(),
        body: body.into(),
    }
}

fn promote_with(content: IssueText) -> PromoteIdeaRequest {
    PromoteIdeaRequest {
        project: ProjectId("p".into()),
        repo: None,
        content: Some(content),
    }
}

#[tokio::test]
async fn a_manual_draft_is_written_to_github_only_when_asked() {
    let h = harness();
    let idea = h.create_idea_for_project("検索を足す", "i1").await;
    assert_eq!(idea.draft, Some(IdeaDraft::Pending));
    let drafted = h.drafted(&idea.id).await;
    assert_eq!(
        drafted.draft,
        Some(IdeaDraft::Ready(issue_text(
            "下書き: 検索を足す",
            "## 目的\n検索を足す"
        )))
    );
    assert_eq!(drafted.state, IdeaState::Saved);
    assert!(h.github.state().calls.is_empty());
    assert_eq!(h.drafter.ideas(), vec!["検索を足す"]);

    // 画面で直した内容で作る。形の合わない内容は断る。
    let path = format!("/v2/ideas/{}/issue", idea.id.0);
    for content in [issue_text(" ", "本文"), issue_text("1行目\n2行目", "本文")] {
        error(
            h.post(&path, &promote_with(content)).await,
            ApiErrorKind::Invalid,
        )
        .await;
    }
    assert!(h.github.state().calls.is_empty());
    let edited = promote_with(issue_text("直した題", "直した本文"));
    let promoted: Idea = read(h.post(&path, &edited).await).await;
    assert_eq!(promoted.state, IdeaState::Promoted);
    assert_eq!(created_count(&h), 1);
    {
        let github = h.github.state();
        assert!(github.calls[0].contains(&"title=直した題".to_string()));
        assert!(github.issues[0].starts_with("直した本文\n\n<!-- project-deck-idea: "));
    }
    let works = h.state().await.works;
    assert!(
        works
            .iter()
            .any(|w| w.work == work_ref(101) && w.title == "直した題")
    );
}

#[tokio::test]
async fn auto_mode_creates_one_issue_from_the_draft() {
    let h = harness();
    h.set_mode(ApprovalMode::Auto, "s1").await;
    let idea = h.create_idea_for_project("検索を足す", "i1").await;
    let promoted = h
        .settled(&idea.id, |idea| idea.state == IdeaState::Promoted)
        .await;
    assert_eq!(promoted.issue.as_ref().unwrap().number, IssueNumber(101));
    assert!(h.github.state().calls[0].contains(&"title=下書き: 検索を足す".to_string()));
    // 同じ要求の再送も、手で作る操作も、2つ目を作らない。
    h.create_idea_for_project("検索を足す", "i1").await;
    assert_eq!(read::<Idea>(h.promote(&idea).await).await, promoted);
    assert_eq!(created_count(&h), 1);
    assert_eq!(h.drafter.ideas().len(), 1);
}

#[tokio::test]
async fn auto_mode_needs_a_chosen_project() {
    let h = harness();
    h.set_mode(ApprovalMode::Auto, "s1").await;
    let idea: Idea = read(h.create_idea("どこかの話", "i1").await).await;
    let drafted = h.drafted(&idea.id).await;
    assert!(matches!(drafted.draft, Some(IdeaDraft::Ready(_))));
    // 反映は同じロックの中なので、続けて呼ぶ操作が返れば自動の処理も終わっている。
    let again: Idea = read(h.post(&format!("/v2/ideas/{}/draft", idea.id.0), &()).await).await;
    assert_eq!(again.state, IdeaState::Saved);
    assert!(h.github.state().calls.is_empty());
}

#[tokio::test]
async fn a_failed_draft_keeps_the_idea_and_creates_nothing() {
    let h = harness();
    h.set_mode(ApprovalMode::Auto, "s1").await;
    h.drafter.fail(Some("返事がない"));
    let idea = h.create_idea_for_project("検索を足す", "i1").await;
    let failed = h.drafted(&idea.id).await;
    assert!(
        matches!(&failed.draft, Some(IdeaDraft::Failed(reason)) if reason.contains("返事がない"))
    );
    assert_eq!(failed.state, IdeaState::Saved);
    assert!(h.github.state().calls.is_empty());

    // 作り直した下書きは、自動の設定でも画面で確かめてから作る。
    h.drafter.fail(None);
    let path = format!("/v2/ideas/{}/draft", idea.id.0);
    let again: Idea = read(h.post(&path, &()).await).await;
    assert_eq!(again.draft, Some(IdeaDraft::Pending));
    let drafted = h.drafted(&idea.id).await;
    assert!(matches!(drafted.draft, Some(IdeaDraft::Ready(_))));
    assert!(h.github.state().calls.is_empty());

    // 一言そのままでも作れる。作ったあとは下書きを作り直せない。
    let promoted: Idea = read(h.promote(&idea).await).await;
    assert_eq!(promoted.state, IdeaState::Promoted);
    assert!(h.github.state().calls[0].contains(&"title=検索を足す".to_string()));
    error(h.post(&path, &()).await, ApiErrorKind::Conflict).await;
}

#[tokio::test]
async fn a_failed_auto_creation_is_not_retried() {
    let h = harness();
    h.set_mode(ApprovalMode::Auto, "s1").await;
    h.github.state().fail_create = true;
    let idea = h.create_idea_for_project("検索を足す", "i1").await;
    let stuck = h.settled(&idea.id, |idea| idea.error.is_some()).await;
    assert_eq!(stuck.state, IdeaState::Creating);
    assert!(matches!(stuck.draft, Some(IdeaDraft::Ready(_))));
    assert_eq!(h.github.state().calls.len(), 1);
    assert_eq!(created_count(&h), 0);
}

#[tokio::test]
async fn saving_does_not_wait_for_the_draft_and_settings_keep_ideas() {
    let h = harness();
    h.drafter.pause(true);
    let idea = h.create_idea_for_project("遅い下書き", "i1").await;
    assert_eq!(idea.draft, Some(IdeaDraft::Pending));
    assert_eq!(h.ideas().await, vec![idea.clone()]);

    assert!(h.state().await.idea_issue_settings.is_empty());
    h.set_mode(ApprovalMode::Auto, "s1").await;
    assert_eq!(
        h.state().await.idea_issue_settings,
        vec![IdeaIssueSetting {
            project: ProjectId("p".into()),
            mode: ApprovalMode::Auto,
        }]
    );
    h.set_mode(ApprovalMode::Manual, "s2").await;
    assert!(h.state().await.idea_issue_settings.is_empty());
    assert_eq!(h.ideas().await, vec![idea.clone()]);

    h.drafter.pause(false);
    let drafted = h.drafted(&idea.id).await;
    h.set_mode(ApprovalMode::Auto, "s3").await;
    // 設定を変えても、保存した Idea と下書きは変わらず、あとから Issue も作らない。
    assert_eq!(h.ideas().await, vec![drafted]);
    assert!(h.github.state().calls.is_empty());

    let unknown = SetIdeaIssueSettingRequest {
        project: ProjectId("gone".into()),
        mode: ApprovalMode::Auto,
        idempotency_key: key("s4"),
    };
    error(
        h.post("/v2/idea-issue-settings", &unknown).await,
        ApiErrorKind::NotFound,
    )
    .await;
}

fn text_path(idea: &Idea) -> String {
    format!("/v2/ideas/{}/text", idea.id.0)
}

fn update(text: &str) -> UpdateIdeaRequest {
    UpdateIdeaRequest { text: text.into() }
}

#[tokio::test]
async fn an_idea_can_be_rewritten_until_its_issue_is_started() {
    let h = harness();
    h.set_mode(ApprovalMode::Auto, "s1").await;
    let idea: Idea = read(h.create_idea("検策を足す", "i1").await).await;
    h.drafted(&idea.id).await;
    let path = text_path(&idea);
    for text in ["", "bell\u{7}"] {
        error(h.put(&path, &update(text)).await, ApiErrorKind::Invalid).await;
    }
    let edited: Idea = read(h.put(&path, &update(" 検索を足す\r\n ")).await).await;
    assert_eq!(edited.text, "検索を足す");
    assert_eq!(edited.draft, Some(IdeaDraft::Pending));
    let drafted = h.drafted(&idea.id).await;
    assert!(
        matches!(&drafted.draft, Some(IdeaDraft::Ready(text)) if text.title == "下書き: 検索を足す")
    );
    // 同じ本文なら下書きを作り直さない。作り直した下書きは自動の設定でも Issue にしない。
    let same: Idea = read(h.put(&path, &update("検索を足す")).await).await;
    assert_eq!(same, drafted);
    assert_eq!(h.drafter.ideas().len(), 2);
    assert!(h.github.state().calls.is_empty());
    let file = h
        .home
        .path()
        .join("ideas")
        .join(format!("{}.md", idea.id.0));
    assert!(
        std::fs::read_to_string(file)
            .unwrap()
            .ends_with("---\n\n検索を足す\n")
    );

    // Issue にしたあとは直せない（Issue の方を直す）。ない Idea は NotFound。
    read::<Idea>(h.promote(&idea).await).await;
    error(
        h.put(&path, &update("もう一度")).await,
        ApiErrorKind::Conflict,
    )
    .await;
    let unknown = Idea {
        id: IdeaId("19990101-000000-1".into()),
        ..idea
    };
    error(
        h.put(&text_path(&unknown), &update("a")).await,
        ApiErrorKind::NotFound,
    )
    .await;
}

#[tokio::test]
async fn a_draft_of_the_old_text_is_not_shown_after_a_rewrite() {
    let h = harness();
    h.drafter.pause(true);
    let idea: Idea = read(h.create_idea("古い", "i1").await).await;
    read::<Idea>(h.put(&text_path(&idea), &update("新しい")).await).await;
    h.drafter.pause(false);
    let drafted = h.drafted(&idea.id).await;
    assert_eq!(drafted.text, "新しい");
    assert!(
        matches!(&drafted.draft, Some(IdeaDraft::Ready(text)) if text.title == "下書き: 新しい")
    );
}

#[tokio::test]
async fn a_deleted_idea_leaves_the_list_and_its_issue_stays() {
    let h = harness();
    let kept: Idea = read(h.create_idea("残す", "i1").await).await;
    let gone: Idea = read(h.create_idea("消す", "i2").await).await;
    let kept = h.drafted(&kept.id).await;
    let gone = h.drafted(&gone.id).await;
    let path = format!("/v2/ideas/{}/delete", gone.id.0);
    assert_eq!(read::<Idea>(h.post(&path, &()).await).await, gone);
    assert_eq!(h.ideas().await, vec![kept.clone()]);
    error(h.post(&path, &()).await, ApiErrorKind::NotFound).await;
    let moved = h
        .home
        .path()
        .join("ideas")
        .join(".deleted")
        .join(format!("{}.md", gone.id.0));
    assert!(std::fs::read_to_string(moved).unwrap().ends_with("消す\n"));

    // Issue にした Idea も消せる。Issue は GitHub に残す。
    read::<Idea>(h.promote(&kept).await).await;
    let calls = h.github.state().calls.len();
    read::<Idea>(
        h.post(&format!("/v2/ideas/{}/delete", kept.id.0), &())
            .await,
    )
    .await;
    assert!(h.ideas().await.is_empty());
    assert_eq!(h.github.state().calls.len(), calls);
    assert_eq!(created_count(&h), 1);
}

#[tokio::test]
async fn an_idea_in_the_middle_of_its_issue_is_not_deleted() {
    let h = harness();
    let idea: Idea = read(h.create_idea("a", "i1").await).await;
    h.drafted(&idea.id).await;
    h.github.state().fail_create = true;
    h.promote(&idea).await;
    let path = format!("/v2/ideas/{}/delete", idea.id.0);
    error(h.post(&path, &()).await, ApiErrorKind::Conflict).await;
    assert_eq!(h.ideas().await[0].state, IdeaState::Creating);
}

#[tokio::test]
async fn a_draft_does_not_bring_back_a_deleted_idea() {
    let h = harness();
    h.drafter.pause(true);
    let idea: Idea = read(h.create_idea("消す", "i1").await).await;
    read::<Idea>(
        h.post(&format!("/v2/ideas/{}/delete", idea.id.0), &())
            .await,
    )
    .await;
    h.drafter.pause(false);
    // 下書きは1件ずつ作るので、次の Idea の下書きができたら前の下書きも返っている。
    let next: Idea = read(h.create_idea("次", "i2").await).await;
    let next = h.drafted(&next.id).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(h.ideas().await, vec![next]);
}
